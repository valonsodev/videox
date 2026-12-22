#[cfg(target_os = "linux")]
mod presentation;

use anyhow::{Context, Result};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use videox::{Player, PresentationTiming, Quality, Track};
use videox_examples::{output, url};
use videox_wgpu::wgpu30::{Output, wgpu as w};
use winit::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    window::{Window, WindowId},
};

struct Video {
    player: Player,
    output: Output,
    texture: Option<egui::TextureId>,
    scrubbing: Option<f64>,
    size: egui::Vec2,
}
fn label<Id, Format>(track: &Track<Id, Format>) -> String {
    let tag = |tag: &Option<String>| tag.clone().unwrap_or_default();
    let (language, title) = (tag(&track.language), tag(&track.title));
    format!("{} • {language} {title}", track.codec)
}

impl Video {
    fn prepare(
        &mut self,
        renderer: &mut egui_wgpu::Renderer,
        timing: PresentationTiming,
    ) -> Result<Option<u64>> {
        let Some((id, frame)) = self.player.prepare_frame(timing) else {
            return Ok(None);
        };
        let device = self.output.device();
        self.size = egui::vec2(frame.width as f32, frame.height as f32);
        let texture = self.output.texture(frame)?;
        let view = texture.create_view(&Default::default());
        let filter = w::FilterMode::Linear;
        match self.texture {
            Some(old) => renderer.update_egui_texture_from_wgpu_texture(device, &view, filter, old),
            None => self.texture = Some(renderer.register_native_texture(device, &view, filter)),
        }
        Ok(Some(id))
    }
    fn ui(&mut self, ui: &mut egui::Ui) {
        let player = &mut self.player;
        ui.horizontal(|ui| {
            if ui
                .button(if player.is_playing() { "Pause" } else { "Play" })
                .clicked()
                || ui.input(|i| i.key_pressed(egui::Key::Space))
            {
                if player.is_playing() {
                    player.pause()
                } else {
                    player.play()
                }
            }
            let mut pos = self
                .scrubbing
                .unwrap_or_else(|| player.position().as_secs_f64());
            if let Some(duration) = player.duration() {
                let end = duration.as_secs_f64();
                let response = ui.add(egui::Slider::new(&mut pos, 0.0..=end).show_value(false));
                if response.dragged() {
                    self.scrubbing = Some(pos);
                } else if response.drag_stopped() || response.changed() || response.clicked() {
                    self.scrubbing = None;
                    let _ = player.seek(Duration::from_secs_f64(pos));
                }
                ui.label(format!("{pos:.1} / {end:.1} s"));
            }
            let mut volume = player.volume();
            if ui
                .add(egui::Slider::new(&mut volume, 0.0..=1.0).text("Volume"))
                .changed()
            {
                player.set_volume(volume)
            }
            ui.menu_button("Tracks", |ui| {
                let mut selection = player.selection();
                ui.selectable_value(&mut selection.subtitle, None, "Subtitles off");
                for track in &player.info().audio {
                    ui.selectable_value(&mut selection.audio, Some(track.id), label(track));
                }
                for track in &player.info().subtitles {
                    ui.selectable_value(&mut selection.subtitle, Some(track.id), label(track));
                }
                if selection != player.selection() {
                    let _ = player.select(selection);
                }
                for i in 0..player.info().chapters.len() {
                    let title = player.info().chapters[i].title.clone();
                    let title = title.unwrap_or_else(|| format!("Chapter {}", i + 1));
                    if ui.button(title).clicked() {
                        let _ = player.seek_to_chapter(i);
                    }
                }
                if !player.variants().is_empty() {
                    let mut quality = player.quality();
                    ui.selectable_value(&mut quality, Quality::Auto, "Auto");
                    for variant in player.variants() {
                        ui.selectable_value(
                            &mut quality,
                            Quality::Fixed(variant.track),
                            format!("{} kbps", variant.bitrate / 1000),
                        );
                    }
                    if player.quality() != quality {
                        let _ = player.set_quality(quality);
                    }
                }
            });
            ui.label(format!(
                "{:?} • {} dropped",
                player.stats().path,
                player.stats().dropped
            ));
        });
        if let Some(id) = self.texture {
            let avail = ui.available_size();
            let scale = (avail.x / self.size.x).min(avail.y / self.size.y);
            ui.centered_and_justified(|ui| ui.image((id, self.size * scale)));
        }
    }
}

struct Host {
    window: Arc<Window>,
    surface: w::Surface<'static>,
    config: w::SurfaceConfiguration,
    video: Video,
    renderer: egui_wgpu::Renderer,
    context: egui::Context,
    input: egui_winit::State,
    timing: PresentationTiming,
    #[cfg(target_os = "linux")]
    feedback: Option<presentation::Presentation>,
}
impl Host {
    fn new(el: &ActiveEventLoop) -> Result<Self> {
        let window = Arc::new(
            el.create_window(
                Window::default_attributes()
                    .with_title("videox • egui")
                    .with_inner_size(winit::dpi::LogicalSize::new(1024, 620)),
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
        let mut config = surface
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .context("no swapchain")?;
        if let Some(format) = surface
            .get_capabilities(&adapter)
            .formats
            .into_iter()
            .find(|f| !f.is_srgb())
        {
            config.format = format
        }
        surface.configure(output.device(), &config);
        let renderer = egui_wgpu::Renderer::new(output.device(), config.format, Default::default());
        let context = egui::Context::default();
        let input = egui_winit::State::new(
            context.clone(),
            egui::ViewportId::ROOT,
            window.as_ref(),
            Some(window.scale_factor() as _),
            None,
            None,
        );
        let redraw = window.clone();
        let mut player = Player::builder(url())
            .device(output.native())
            .wake(move || redraw.request_redraw())
            .open()?;
        if std::env::var_os("VIDEO_MUTE").is_some() {
            player.set_volume(0.0)
        }
        player.play();
        let video = Video {
            player,
            output,
            texture: None,
            scrubbing: None,
            size: egui::Vec2::ZERO,
        };
        #[cfg(target_os = "linux")]
        let feedback = presentation::Presentation::new(window.clone());
        Ok(Self {
            window,
            surface,
            config,
            video,
            renderer,
            context,
            input,
            timing: Default::default(),
            #[cfg(target_os = "linux")]
            feedback,
        })
    }
    fn draw(&mut self, el: &ActiveEventLoop) -> Result<()> {
        let size = self.window.inner_size();
        if size.width == 0 || size.height == 0 {
            return Ok(());
        }
        let (device, queue) = (
            self.video.output.device().clone(),
            self.video.output.queue().clone(),
        );
        if (self.config.width, self.config.height) != (size.width, size.height) {
            self.config.width = size.width;
            self.config.height = size.height;
            self.surface.configure(&device, &self.config);
        }
        #[cfg(target_os = "linux")]
        if let Some(feedback) = &mut self.feedback {
            let (refresh, events) = feedback.poll();
            if let Some(r) = refresh {
                self.timing.refresh = r
            }
            for f in events {
                self.video.player.report_presented(f);
                let stats = self.video.player.stats();
                if std::env::var_os("VIDEO_TRACE").is_some() {
                    println!(
                        "present,{},{},{},{}",
                        f.id,
                        stats.prediction_error_us.unwrap_or_default(),
                        stats.media_skew_us.unwrap_or_default(),
                        self.timing.refresh.as_micros()
                    );
                }
            }
        }
        let target = match self.surface.get_current_texture() {
            w::CurrentSurfaceTexture::Success(t) | w::CurrentSurfaceTexture::Suboptimal(t) => t,
            w::CurrentSurfaceTexture::Outdated | w::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&device, &self.config);
                self.window.request_redraw();
                return Ok(());
            }
            _ => return Ok(()),
        };
        let id = self.video.prepare(&mut self.renderer, self.timing)?;
        while let Some(event) = self.video.player.event() {
            eprintln!("{event:?}")
        }
        let mut out = self
            .context
            .run_ui(self.input.take_egui_input(&self.window), |ui| {
                egui::CentralPanel::default().show(ui, |ui| self.video.ui(ui));
            });
        self.input
            .handle_platform_output(&self.window, out.platform_output);
        let jobs = self.context.tessellate(out.shapes, out.pixels_per_point);
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [size.width, size.height],
            pixels_per_point: out.pixels_per_point,
        };
        let mut encoder = device.create_command_encoder(&Default::default());
        for (&id, deltas) in &out.textures_delta.set {
            for delta in deltas {
                self.renderer.update_texture(&device, &queue, id, delta)
            }
        }
        let buffers = self
            .renderer
            .update_buffers(&device, &queue, &mut encoder, &jobs, &screen);
        let view = target.texture.create_view(&Default::default());
        let mut pass = encoder
            .begin_render_pass(&w::RenderPassDescriptor {
                color_attachments: &[Some(w::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: w::Operations {
                        load: w::LoadOp::Clear(w::Color::BLACK),
                        store: w::StoreOp::Store,
                    },
                })],
                ..Default::default()
            })
            .forget_lifetime();
        self.renderer.render(&mut pass, &jobs, &screen);
        drop(pass);
        queue.submit(buffers.into_iter().chain([encoder.finish()]));
        for &id in &out.textures_delta.free {
            self.renderer.free_texture(&id)
        }
        out.textures_delta.clear();
        self.window.pre_present_notify();
        #[cfg(target_os = "linux")]
        if let (Some(id), Some(f)) = (id, &self.feedback) {
            f.arm(id)
        }
        queue.present(target);
        if self.video.player.is_ended() && std::env::var_os("VIDEO_EXIT").is_some() {
            el.exit()
        }
        Ok(())
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        eprintln!("{:?}", self.video.player.stats())
    }
}
#[derive(Default)]
struct App(Option<Host>);
impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        match Host::new(el) {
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
    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(host) = self.0.as_mut() else { return };
        if host.input.on_window_event(&host.window, &event).repaint {
            host.window.request_redraw()
        }
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::RedrawRequested => {
                if let Err(e) = host.draw(el) {
                    eprintln!("{e:#}");
                    el.exit()
                }
            }
            _ => (),
        }
    }
    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        let Some(host) = &self.0 else { return };
        if let Some(deadline) = host.video.player.next_deadline(host.timing) {
            if deadline <= Instant::now() + Duration::from_millis(1) {
                host.window.request_redraw()
            }
            el.set_control_flow(ControlFlow::WaitUntil(deadline))
        } else {
            el.set_control_flow(ControlFlow::Wait)
        }
    }
}
fn main() -> Result<()> {
    videox_examples::init_logging();
    EventLoop::new()?.run_app(&mut App::default())?;
    Ok(())
}
