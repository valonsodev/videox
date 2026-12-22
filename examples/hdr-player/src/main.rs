//! Minimal host for the PQ texture contract. It owns every surface operation.
use anyhow::{Context, Result};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use videox::{Pixels, Player};
use videox_examples::{output, url};
use videox_wgpu::wgpu30::{Blitter, Output, wgpu as w};
use winit::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    window::{Window, WindowId},
};

struct Host {
    window: Arc<Window>,
    output: Output,
    player: Player,
    blit: Blitter,
    surface: w::Surface<'static>,
    config: w::SurfaceConfiguration,
    sdr: w::SurfaceConfiguration,
    current: Option<w::TextureView>,
}
impl Host {
    fn open(event_loop: &ActiveEventLoop) -> Result<Self> {
        let window = Arc::new(
            event_loop.create_window(
                Window::default_attributes()
                    .with_title("videox • HDR")
                    .with_inner_size(winit::dpi::LogicalSize::new(960, 540)),
            )?,
        );
        let instance = w::Instance::default();
        let surface = instance.create_surface(window.clone())?;
        let adapter = pollster::block_on(instance.request_adapter(&w::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))?;
        let output = output(&adapter)?;
        let size = window.inner_size();
        let mut sdr = surface
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .context("no surface")?;
        let caps = surface.get_capabilities(&adapter);
        sdr.format = caps
            .formats
            .iter()
            .find(|f| !f.is_srgb())
            .copied()
            .context("requires UNORM surface")?;
        let mut config = sdr.clone();
        let format = [
            w::TextureFormat::Rgb10a2Unorm,
            w::TextureFormat::Rgba16Float,
        ]
        .into_iter()
        .find(|f| {
            caps.color_spaces(*f)
                .contains(w::SurfaceColorSpaces::BT2100_PQ)
        });
        let hdr = format.is_some() && output.native().is_some();
        if let Some(format) = format.filter(|_| hdr) {
            config.format = format;
            config.color_space = w::SurfaceColorSpace::Bt2100Pq;
        }
        eprintln!(
            "Output: {:?} {:?}, display {:?}",
            config.color_space,
            config.format,
            surface.display_hdr_info(&adapter)
        );
        surface.configure(output.device(), &config);
        let blit = Blitter::new(output.device(), config.format);
        let redraw = window.clone();
        let mut player = Player::builder(url())
            .device(output.native())
            .hdr(hdr)
            .wake(move || redraw.request_redraw())
            .open()?;
        if std::env::var_os("VIDEO_MUTE").is_some() {
            player.set_volume(0.)
        }
        player.play();
        Ok(Self {
            window,
            output,
            player,
            blit,
            surface,
            config,
            sdr,
            current: None,
        })
    }
    fn render(&mut self, el: &ActiveEventLoop) -> Result<()> {
        let size = self.window.inner_size();
        if size.width == 0 || size.height == 0 {
            return Ok(());
        }
        let (device, queue) = (self.output.device(), self.output.queue());
        if let Some((_, frame)) = self.player.prepare_frame(Default::default()) {
            if self.config.color_space == w::SurfaceColorSpace::Bt2100Pq
                && !matches!(&frame.pixels,Pixels::Gpu(g) if g.hdr())
            {
                eprintln!("Returning to SDR after a decoder fallback");
                self.config = self.sdr.clone();
                self.surface.configure(device, &self.config);
                self.blit = Blitter::new(device, self.config.format);
                self.player.set_output(None, false);
            }
            self.current = Some(self.output.texture(frame)?.create_view(&Default::default()));
        }
        while let Some(event) = self.player.event() {
            eprintln!("{event:?}")
        }
        if self.player.is_ended() && std::env::var_os("VIDEO_EXIT").is_some() {
            eprintln!("{:?}", self.player.stats());
            el.exit();
            return Ok(());
        }
        let Some(view) = &self.current else {
            return Ok(());
        };
        if (self.config.width, self.config.height) != (size.width, size.height) {
            self.config.width = size.width;
            self.config.height = size.height;
            self.surface.configure(device, &self.config);
        }
        let target = match self.surface.get_current_texture() {
            w::CurrentSurfaceTexture::Success(t) | w::CurrentSurfaceTexture::Suboptimal(t) => t,
            w::CurrentSurfaceTexture::Outdated => {
                self.surface.configure(device, &self.config);
                self.window.request_redraw();
                return Ok(());
            }
            w::CurrentSurfaceTexture::Timeout | w::CurrentSurfaceTexture::Occluded => return Ok(()),
            err => anyhow::bail!("surface error {err:?}"),
        };
        let mut encoder = device.create_command_encoder(&Default::default());
        self.blit.draw(
            device,
            &mut encoder,
            view,
            &target.texture.create_view(&Default::default()),
        );
        queue.submit([encoder.finish()]);
        self.window.pre_present_notify();
        queue.present(target);
        Ok(())
    }
}
#[derive(Default)]
struct App(Option<Host>);
impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        match Host::open(el) {
            Ok(h) => {
                h.window.request_redraw();
                self.0 = Some(h)
            }
            Err(e) => {
                eprintln!("{e:#}");
                el.exit()
            }
        }
    }
    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        let Some(host) = &self.0 else { return };
        if let Some(deadline) = host.player.next_deadline(Default::default()) {
            if deadline <= Instant::now() + Duration::from_millis(1) {
                host.window.request_redraw();
            }
            el.set_control_flow(ControlFlow::WaitUntil(deadline))
        } else {
            el.set_control_flow(ControlFlow::Wait)
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        if let Some(h) = &mut self.0 {
            match event {
                WindowEvent::CloseRequested => el.exit(),
                WindowEvent::RedrawRequested => {
                    if let Err(e) = h.render(el) {
                        eprintln!("{e:#}");
                        el.exit()
                    }
                }
                _ => (),
            }
        }
    }
}
fn main() -> Result<()> {
    videox_examples::init_logging();

    EventLoop::new()?.run_app(&mut App::default())?;
    Ok(())
}
