//! Headless CPU benchmark. Run with scripts/thumbnail-bench.py.
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::HashMap,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use wgpu_video::{Event, Options, Player, thumbnail::*};

fn player(url: &str) -> Result<Player> {
    let mut player = Player::with_options(
        url,
        Options {
            audio: false,
            ..Default::default()
        },
    )?;
    player.set_output_size(Some((240, 135)))?;
    player.select(wgpu_video::Selection {
        subtitle: -1,
        ..player.selection()
    })?;
    Ok(player)
}
fn poll(player: &mut Player) -> Result<bool> {
    let got = player.prepare_frame(Default::default()).is_some();
    while let Some(event) = player.event() {
        if let Event::Error(e) = event {
            bail!("{e}")
        }
    }
    Ok(got)
}

fn request(i: u64, precision: Precision) -> ThumbnailRequest {
    ThumbnailRequest {
        position: Duration::from_millis((i * 7919 + 137) % 120_000),
        precision,
        ..Default::default()
    }
}

fn playback(url: &str, with_previews: bool) -> Result<()> {
    let mut player = player(url)?;
    let mut worker = with_previews
        .then(|| player.thumbnail_decoder().into_worker(Arc::new(|| {})))
        .transpose()?;
    player.play();
    let start = Instant::now();
    let mut next = start;
    let (mut sent, mut received) = (0, 0);
    while start.elapsed() < Duration::from_secs(5) {
        poll(&mut player)?;
        if let Some(worker) = &mut worker {
            if Instant::now() >= next {
                worker.request(request(sent, Precision::Fast))?;
                next += Duration::from_millis(50);
                sent += 1;
            }
            if let Some(result) = worker.poll() {
                result.result?;
                received += 1;
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    println!(
        "frames={} dropped={} sent={sent} previews={received}",
        player.stats().frames,
        player.stats().dropped
    );
    Ok(())
}

fn main() -> Result<()> {
    let url = std::env::args()
        .nth(1)
        .context("pass a 122-second benchmark clip")?;
    let mode = std::env::args().nth(2).context("pass a benchmark mode")?;
    if mode == "play" || mode == "both" {
        return playback(&url, mode == "both");
    }
    let mut options = ThumbnailOptions::default();
    if mode == "single" {
        options.threads = 1;
    }
    let mut decoder = ThumbnailDecoder::new(&url, options);
    if mode == "preview" {
        let path = std::env::args().nth(3).context("pass a preview track")?;
        decoder = decoder.with_preview_track(&path, Default::default());
    }
    let mut cache = HashMap::new();
    let mut player = None;
    let mut worker = None;
    let (tx, rx) = mpsc::channel();
    let mut latency = vec![];
    let mut decoded = 0;
    for i in 0..=24 {
        let start = Instant::now();
        let req = request(
            i,
            if mode == "accurate" {
                Precision::Accurate
            } else {
                Precision::Fast
            },
        );
        match mode.as_str() {
            "player" => {
                if player.is_none() {
                    player = Some(self::player(&url)?);
                }
                let p = player.as_mut().unwrap();
                p.seek(req.position)?;
                while !poll(p)? {
                    ensure!(start.elapsed() < Duration::from_secs(10), "player timeout");
                    std::thread::sleep(Duration::from_micros(100));
                }
            }
            "worker" => {
                if worker.is_none() {
                    let wake = tx.clone();
                    worker = Some(ThumbnailDecoder::new(&url, Default::default()).into_worker(
                        Arc::new(move || {
                            let _ = wake.send(());
                        }),
                    )?);
                }
                let w = worker.as_mut().unwrap();
                w.request(req)?;
                rx.recv_timeout(Duration::from_secs(10))?;
                w.poll().context("missing preview")?.result?;
            }
            "same" | "cached" => {
                let req = ThumbnailRequest {
                    position: Duration::from_millis(137 + 10 * i),
                    ..req
                };
                if mode == "cached" {
                    let prepared = decoder.prepare(req)?;
                    let key = prepared.key().context("missing key packet")?;
                    if let std::collections::hash_map::Entry::Vacant(entry) = cache.entry(key) {
                        entry.insert(prepared.render()?);
                    }
                    std::hint::black_box(&cache[&key]);
                } else {
                    decoder.extract(req)?;
                }
                decoded = decoder.stats().decoded_frames;
            }
            "fast" | "single" | "preview" | "reopen" | "accurate" => {
                if mode == "reopen" {
                    decoder = ThumbnailDecoder::new(&url, Default::default());
                }
                let before = decoder.stats().decoded_frames;
                decoder.extract(req)?;
                decoded += decoder.stats().decoded_frames - before;
            }
            _ => bail!("unknown benchmark mode"),
        }
        latency.push(start.elapsed().as_secs_f64() * 1000.);
    }
    if mode == "same" || mode == "cached" {
        ensure!(decoded == 1, "expected one shared keyframe");
        ensure!(decoder.stats().rendered_frames == if mode == "cached" { 1 } else { 25 });
    }
    let cold = latency.remove(0);
    latency.sort_by(f64::total_cmp);
    print!(
        "cold_ms={cold:.3} warm_p50_ms={:.3} warm_p95_ms={:.3}",
        latency[11], latency[22]
    );
    if decoded != 0 {
        print!(" pictures/request={:.2}", decoded as f64 / 25.);
    }
    println!();
    Ok(())
}
