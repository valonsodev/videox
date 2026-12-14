use super::bridge;
use anyhow::{Context, Result, ensure};
use bridge::wgpu as w;
use wgpu_video::{Kind, Pixels, Source};

struct Log;
impl log::Log for Log {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Warn
    }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            eprintln!("{}: {}", r.level(), r.args());
        }
    }
    fn flush(&self) {}
}

pub fn run() -> Result<()> {
    let _ = log::set_logger(&Log);
    log::set_max_level(log::LevelFilter::Warn);
    let hdr = std::env::var_os("VIDEO_HDR").is_some();
    let mut held = None;
    let url = std::env::args().nth(1).context("pass a media path")?;
    let instance = w::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))?;
    eprintln!("adapter: {:?}", adapter.get_info().name);
    let output = bridge::Output::negotiate(&adapter, &Default::default())?;
    #[cfg(target_os = "linux")]
    if std::env::var("WGPU_VIDEO_QUEUE").as_deref() == Ok("shared") {
        let native = output.native().context("missing native device")?;
        ensure!(
            native.host_queue() == 0 && native.internally_synchronized(),
            "expected an internally synchronized shared queue"
        );
    }
    #[cfg(target_os = "linux")]
    if std::env::var_os("VIDEO_STRESS").is_some() {
        return stress(&output, &url);
    }
    if let Ok(mode) = std::env::var("VIDEO_THUMBNAILS") {
        use std::time::{Duration, Instant};
        use wgpu_video::thumbnail::{
            Precision, ThumbnailDecoder, ThumbnailOptions, ThumbnailRequest,
        };
        if mode == "bench" {
            let mut previews = ThumbnailDecoder::new(
                &url,
                ThumbnailOptions {
                    device: output.native(),
                    ..Default::default()
                },
            );
            let start = Instant::now();
            previews.prewarm(Duration::from_millis(137), Default::default())?;
            println!("prewarm_ms={:.3}", start.elapsed().as_secs_f64() * 1000.);
            let mut extract = Vec::new();
            let mut ready = Vec::new();
            for i in 1..=96 {
                let start = Instant::now();
                let frame = previews.extract(ThumbnailRequest {
                    position: Duration::from_millis((i * 7919 + 137) % 120_000),
                    ..Default::default()
                })?;
                extract.push(start.elapsed().as_secs_f64() * 1000.);
                ensure!(frame.hardware && frame.upload_bytes == 0 && frame.download_bytes == 0);
                if i == 1 {
                    println!("decoder={:?}", frame.decoder);
                }
                let _texture = output.texture(frame)?;
                output.device().poll(w::PollType::wait_indefinitely())?;
                ready.push(start.elapsed().as_secs_f64() * 1000.);
            }
            for (name, mut samples) in [("extract", extract), ("import_and_wait", ready)] {
                samples.sort_by(f64::total_cmp);
                println!("{name} p50_ms={:.3} p95_ms={:.3}", samples[47], samples[91]);
            }
            return Ok(());
        }
        let player = wgpu_video::Player::with_options(
            &url,
            wgpu_video::Options {
                audio: false,
                device: output.native(),
                ..Default::default()
            },
        )?;
        let mut previews = player.thumbnail_decoder();
        drop(player);
        previews.prewarm(Duration::ZERO, Default::default())?;
        let mut retained = None;
        for (index, ms) in [0, 497, 2700, 501, 3110, 1450].into_iter().enumerate() {
            let frame = previews.extract(ThumbnailRequest {
                position: std::time::Duration::from_millis(ms),
                precision: if index % 2 == 0 {
                    Precision::Fast
                } else {
                    Precision::Accurate
                },
                ..Default::default()
            })?;
            ensure!(
                frame.download_bytes == 0
                    && frame.upload_bytes == 0
                    && matches!(frame.pixels, Pixels::Gpu(_))
            );
            ensure!(frame.width <= 240 && frame.height <= 135);
            let texture = output.texture(frame)?;
            if index == 0 {
                retained = Some(texture);
            }
            output.device().poll(w::PollType::Poll)?;
        }
        drop(previews);
        drop(retained);
        output.device().poll(w::PollType::wait_indefinitely())?;
        println!("thumbnail imports passed");
        return Ok(());
    }
    let (device, queue) = (output.device(), output.queue());
    let mut source = Source::open(&url)?;
    let info = source.info();
    let v = info.first(Kind::Video).context("no video")?;
    let sub = info.first(Kind::Subtitle).unwrap_or(-1);
    source.select(v, -1, sub);
    let mut decoder = source.video(v, sub, output.native())?;
    // Diagnostic only. Read a four-byte aggregate at startup and during
    // drain. Decoded and converted video pixels stay on the GPU.
    let shader = device.create_shader_module(w::ShaderModuleDescriptor {
        label: None,
        source: w::ShaderSource::Wgsl(
            r#"
@group(0) @binding(0) var frame:texture_2d<f32>;
@group(0) @binding(1) var<storage, read_write> total: atomic<u32>;
@compute @workgroup_size(8,8)
fn main(@builtin(global_invocation_id) id:vec3<u32>){
  let rgb=textureLoad(frame,vec2<i32>(id.xy*textureDimensions(frame)/8u),0).rgb;
  atomicAdd(&total,u32(dot(rgb,vec3<f32>(50.0))));
}"#
            .into(),
        ),
    });
    let pipeline = device.create_compute_pipeline(&w::ComputePipelineDescriptor {
        label: None,
        layout: None,
        module: &shader,
        entry_point: Some("main"),
        compilation_options: Default::default(),
        cache: None,
    });
    let buffer = |usage| {
        device.create_buffer(&w::BufferDescriptor {
            label: None,
            size: 4,
            usage,
            mapped_at_creation: false,
        })
    };
    let sum = buffer(w::BufferUsages::STORAGE | w::BufferUsages::COPY_SRC);
    let result = buffer(w::BufferUsages::MAP_READ | w::BufferUsages::COPY_DST);
    let mut count = 0u64;
    let (mut gpu, mut masks, mut downloads, mut uploads) = (0, 0, 0, 0);
    let start = std::time::Instant::now();
    loop {
        let mut pkt = source.read()?;
        if pkt
            .as_ref()
            .is_some_and(|p| p.stream != v && p.stream != sub)
        {
            continue;
        }
        decoder.send(pkt.as_mut())?;
        while decoder.receive()?.is_some() {
            let frame = decoder.render(hdr, 0)?;
            ensure!(
                frame.hardware && matches!(frame.pixels, Pixels::Gpu(_)),
                "unexpected software path: hardware={}, downloads={}, uploads={}",
                frame.hardware,
                frame.download_bytes,
                frame.upload_bytes
            );
            if count == 0 {
                eprintln!(
                    "decoder={:?}, source={:?}",
                    frame.decoder, frame.source_color
                );
            }
            gpu += frame.pass_ns;
            masks += frame.mask_bytes;
            downloads += frame.download_bytes;
            uploads += frame.upload_bytes;
            let texture = output.texture(frame)?;
            if count == 0 {
                held = Some(texture.clone())
            }
            if count == 15 {
                drop(held.take())
            }
            let view = texture.create_view(&Default::default());
            let group = device.create_bind_group(&w::BindGroupDescriptor {
                label: None,
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[
                    w::BindGroupEntry {
                        binding: 0,
                        resource: w::BindingResource::TextureView(&view),
                    },
                    w::BindGroupEntry {
                        binding: 1,
                        resource: sum.as_entire_binding(),
                    },
                ],
            });
            let mut encoder = device.create_command_encoder(&Default::default());
            {
                let mut pass = encoder.begin_compute_pass(&Default::default());
                pass.set_pipeline(&pipeline);
                pass.set_bind_group(0, &group, &[]);
                pass.dispatch_workgroups(1, 1, 1);
            }
            queue.submit([encoder.finish()]);
            count += 1;
            if count.is_multiple_of(4) {
                device.poll(w::PollType::Poll)?;
            }
            if count == 1 || pkt.is_none() {
                let mut encoder = device.create_command_encoder(&Default::default());
                encoder.copy_buffer_to_buffer(&sum, 0, &result, 0, 4);
                queue.submit([encoder.finish()]);
                result.slice(..).map_async(w::MapMode::Read, |r| r.unwrap());
                device.poll(w::PollType::wait_indefinitely())?;
                let value =
                    u32::from_ne_bytes(result.slice(..).get_mapped_range()?[..].try_into()?);
                result.unmap();
                eprintln!("sample at {count}: {value}");
                ensure!(value > 0, "empty GPU sample");
            }
        }
        if pkt.is_none() {
            break;
        }
    }
    device.poll(w::PollType::wait_indefinitely())?;
    ensure!(count > 0 && downloads == 0 && uploads == 0);
    println!(
        "frames={count} elapsed_ms={:.2} gpu_pass_ms/frame={:.4} subtitle_bytes={masks} decoded_download={downloads} decoded_upload={uploads}",
        start.elapsed().as_secs_f64() * 1000.,
        gpu as f64 / count as f64 / 1e6
    );
    Ok(())
}

// Exercise the same device-wide idle wait the Vulkan swapchain uses during
// resize. Only this thread can submit host work. Decode workers use the other
// queues while two players replace their decoders and retain older leases.
#[cfg(target_os = "linux")]
fn stress(output: &bridge::Output, url: &str) -> Result<()> {
    use std::time::{Duration, Instant};
    use wgpu_video::{Event, Options, Player};
    let (device, queue) = (output.device(), output.queue());
    let open = || {
        Player::with_options(
            url,
            Options {
                device: output.native(),
                audio: false,
                ..Default::default()
            },
        )
    };
    let mut players = [open()?, open()?];
    let mut views = Vec::new();
    let mut waits = 0;
    for ms in [0, 4500, 1000, 2000] {
        for p in &mut players {
            p.seek(Duration::from_millis(ms))?;
        }
        for player in &mut players {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                // SAFETY: this is the only host queue user. The bridge's
                // dispatch table serializes the wait with media submissions.
                unsafe {
                    device
                        .as_hal::<w::hal::api::Vulkan>()
                        .unwrap()
                        .raw_device()
                        .device_wait_idle()?;
                }
                waits += 1;
                if let Some((_, f)) = player.prepare_frame(Default::default()) {
                    ensure!(
                        (f.pts - ms as i64 * 1000).abs() < 50000,
                        "wrong seek target"
                    );
                    ensure!(f.hardware && matches!(f.pixels, Pixels::Gpu(_)));
                    views.push(output.texture(f)?.create_view(&Default::default()));
                    break;
                }
                while let Some(e) = player.event() {
                    if let Event::Error(e) = e {
                        anyhow::bail!("{e}")
                    }
                }
                ensure!(Instant::now() < deadline, "timed out during seek");
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        device.poll(w::PollType::Poll)?;
    }
    drop(players);
    let format = w::TextureFormat::Rgba8Unorm;
    let target = device.create_texture(&target_descriptor! {
        label: None,
        size: w::Extent3d {
            width: 128,
            height: 72,
            depth_or_array_layers: 1,
        },
        dimension: w::TextureDimension::D2,
        format,
        mip_level_count: 1,
        sample_count: 1,
        usage: w::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let target = target.create_view(&Default::default());
    let blitter = bridge::Blitter::new(device, format);
    let mut encoder = device.create_command_encoder(&Default::default());
    for view in &views {
        blitter.draw(device, &mut encoder, view, &target)
    }
    queue.submit([encoder.finish()]);
    drop(views);
    device.poll(w::PollType::wait_indefinitely())?;
    println!("concurrent playback passed with {waits} device waits");
    Ok(())
}
