//! Headless hover, idle refinement and caller-scheduled filmstrip examples.
use anyhow::{Context, Result};
use std::{
    collections::HashMap,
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
    let path = std::env::args()
        .nth(1)
        .context("pass a seekable media file")?;
    let mut decoder = ThumbnailDecoder::new(&path, Default::default());
    if let Some(preview) = std::env::args().nth(2) {
        decoder = decoder.with_preview_track(&preview, Default::default());
    }
    // On a loader thread, build a small host-owned filmstrip. Skip this step
    // and call into_worker directly to defer all opening and probing.
    let duration = decoder.open()?.duration.context("unknown duration")? as u64;
    let mut cache = HashMap::new();
    let mut strip = vec![];
    for i in 0..6 {
        let request = ThumbnailRequest {
            position: Duration::from_micros(duration / 6 * i),
            ..Default::default()
        };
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
        hover.position = Duration::from_micros(duration / 100 * i);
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
