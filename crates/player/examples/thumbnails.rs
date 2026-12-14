//! Headless seek-bar thumbnail example covering filmstrips, hover coalescing,
//! idle accurate refinement, and host-owned caching.
use anyhow::{Context, Result};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, mpsc},
    time::Duration,
};
use wgpu_video::{FrameLease, thumbnail::*};

// This CPU host owns the images. A GPU host could cache imported textures.
fn cached(
    prepared: PreparedThumbnail<'_>,
    cache: &mut HashMap<ThumbnailKey, Arc<FrameLease>>,
) -> Result<Arc<FrameLease>> {
    let Some(key) = prepared.key() else {
        return Ok(Arc::new(prepared.render()?));
    };
    if let Some(frame) = cache.get(&key) {
        return Ok(frame.clone());
    }
    let frame = Arc::new(prepared.render()?);
    if cache.len() == 32 {
        cache.clear();
    }
    cache.insert(key, frame.clone());
    Ok(frame)
}

fn main() -> Result<()> {
    let path = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .context("pass a seekable media file")?;
    let mut builder = ThumbnailDecoder::builder(path);
    if let Some(preview) = std::env::args_os().nth(2) {
        builder = builder.preview_track(ThumbnailDecoder::builder(PathBuf::from(preview)));
    }
    let mut decoder = builder.build();
    // On a loader thread, build a small host-owned filmstrip. Skip this step
    // and call into_worker directly to defer all opening and probing.
    let duration = decoder.open()?.duration.context("unknown duration")? as u64;
    let mut cache = HashMap::new();
    let mut strip = vec![];
    for i in 0..6 {
        let request = ThumbnailRequest::at(Duration::from_micros(duration / 6 * i));
        strip.push(cached(decoder.prepare(request)?, &mut cache)?);
    }
    println!("{} filmstrip positions, {:?}", strip.len(), decoder.stats());

    // A real host would wake its event loop here and call poll() on redraw.
    let (tx, rx) = mpsc::sync_channel(1);
    let wake: Wake = Arc::new(move || {
        let _ = tx.try_send(());
    });
    let mut previews = ThumbnailWorker::with_provider(wake, move |request, cancel| {
        cached(decoder.prepare_with_cancel(request, cancel)?, &mut cache)
    })?;
    let mut hover = ThumbnailRequest::default();
    for i in 1..=50 {
        hover.position = Duration::from_micros(duration / 100 * i).into();
        previews.request(hover)?;
    }
    for precision in [Precision::Fast, Precision::Accurate] {
        hover.precision = precision;
        let wanted = previews.request(hover)?;
        loop {
            rx.recv_timeout(Duration::from_secs(30))?;
            if let Some(done) = previews.poll() {
                let frame = done.result?;
                println!(
                    "{:?} {:?} -> {} us, {}x{}",
                    done.request.precision,
                    done.request.position,
                    frame.pts,
                    frame.width,
                    frame.height
                );
                // Replace a single displayed image, or retain it in a bounded host cache.
                if done.id == wanted {
                    break;
                }
            }
        }
        // In a UI, submit Accurate from the host's hover-idle timer.
    }
    previews.cancel();
    Ok(())
}
