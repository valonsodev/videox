//! Headless seek-bar thumbnail example covering filmstrips, hover coalescing,
//! idle accurate refinement, and caching.
use anyhow::{Context, Result};
use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
    time::Duration,
};
use videox::{Error, Frame, thumbnail::*};

/// This CPU host keeps the frames. A GPU host would import a texture here.
fn import(frame: Frame) -> Result<Arc<Frame>, Error> {
    Ok(Arc::new(frame))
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
    let cache = ThumbnailCache::new(32);
    // On a loader thread, build a small host-owned filmstrip. Skip this step
    // and call into_cached_worker directly to defer all opening and probing.
    let duration = decoder.open()?.duration.context("unknown duration")?;
    let mut strip = vec![];
    for i in 0..6 {
        let request = ThumbnailRequest::at(duration / 6 * i);
        let prepared = decoder.prepare(request, None)?;
        strip.push(prepared.cached(&cache)?.import(&cache, import)?);
    }
    println!("{} filmstrip positions, {:?}", strip.len(), decoder.stats());

    // A real host would wake its event loop here and call poll() on redraw.
    let (tx, rx) = mpsc::sync_channel(1);
    let mut previews = decoder.into_cached_worker(&cache, move || {
        let _ = tx.try_send(());
    })?;
    let mut hover = ThumbnailRequest::default();
    for i in 1..=50 {
        hover.position = (duration / 100 * i).into();
        previews.request(hover)?;
    }
    for precision in [Precision::Fast, Precision::Accurate] {
        hover.precision = precision;
        let wanted = previews.request(hover)?;
        loop {
            rx.recv_timeout(Duration::from_secs(30))?;
            if let Some(done) = previews.poll() {
                let frame = done.result?.import(&cache, import)?;
                println!(
                    "{:?} {:?} -> {}, {}x{}",
                    done.request.precision,
                    done.request.position,
                    frame.pts,
                    frame.width,
                    frame.height
                );
                // Replace the displayed image. The cache keeps earlier ones.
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
