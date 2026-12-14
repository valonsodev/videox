use std::{
    sync::{Arc, mpsc},
    time::Duration,
};
use wgpu_video::{FrameLease, Kind, Options, Pixels, Player, Source, thumbnail::*};

fn at(ms: u64) -> ThumbnailRequest {
    ThumbnailRequest {
        position: Duration::from_millis(ms),
        ..Default::default()
    }
}
fn accurate(ms: u64) -> ThumbnailRequest {
    ThumbnailRequest {
        precision: Precision::Accurate,
        ..at(ms)
    }
}
fn receive<T>(rx: &mpsc::Receiver<T>) -> T {
    rx.recv_timeout(Duration::from_secs(8))
        .expect("worker timeout")
}

#[test]
fn latest_pending_fast_results_and_duplicate_ids() {
    let (wake, wakes) = mpsc::channel();
    let (started, starts) = mpsc::channel();
    let (release, releases) = mpsc::channel();
    let mut worker = ThumbnailWorker::with_provider(
        Arc::new(move || wake.send(()).unwrap()),
        move |req, cancel| {
            started.send(req).unwrap();
            receive(&releases);
            assert!(!cancel.is_cancelled());
            Ok(req.position)
        },
    )
    .unwrap();
    let first = worker.request(at(0)).unwrap();
    assert_eq!(receive(&starts), at(0));
    worker.request(at(1)).unwrap();
    assert_eq!(worker.request(at(0)).unwrap(), first);
    for ms in 1..1000 {
        worker.request(at(ms)).unwrap();
    }
    let last = worker.request(at(1000)).unwrap();
    assert_eq!(last, worker.request(at(1000)).unwrap());
    assert!(worker.poll().is_none());
    release.send(()).unwrap();
    receive(&wakes);
    assert_eq!(receive(&starts), at(1000));
    assert_eq!(worker.poll().unwrap().id, first);
    release.send(()).unwrap();
    receive(&wakes);
    let result = worker.poll().unwrap();
    assert_eq!(result.id, last);
    assert_eq!(result.result.unwrap(), Duration::from_secs(1));
}

#[test]
fn cancellation_errors_and_unread_replacement() {
    let (wake, wakes) = mpsc::channel();
    let (started, starts) = mpsc::channel();
    let (release, releases) = mpsc::channel();
    let mut worker = ThumbnailWorker::with_provider(
        Arc::new(move || wake.send(()).unwrap()),
        move |req, cancel| {
            if req.position.is_zero() {
                started.send(()).unwrap();
                receive(&releases);
                assert!(cancel.is_cancelled());
            }
            anyhow::ensure!(req != at(1), "provider error");
            Ok(req.position)
        },
    )
    .unwrap();
    worker.request(accurate(0)).unwrap();
    receive(&starts);
    let error = worker.request(at(1)).unwrap();
    release.send(()).unwrap();
    receive(&wakes);
    let result = worker.poll().unwrap();
    assert_eq!(result.id, error);
    assert!(result.result.is_err());
    worker.request(at(0)).unwrap();
    receive(&starts);
    worker.request(at(1)).unwrap();
    worker.cancel();
    release.send(()).unwrap();
    worker.request(at(2)).unwrap();
    receive(&wakes);
    worker.request(at(3)).unwrap();
    receive(&wakes);
    assert_eq!(worker.poll().unwrap().request, at(3));
    worker.request(at(4)).unwrap();
    receive(&wakes);
    worker.cancel();
    assert!(worker.poll().is_none());
    assert!(wakes.try_recv().is_err());
}

#[test]
fn drop_signals_shutdown_without_waiting_for_provider() {
    let (started, starts) = mpsc::channel();
    let (release, releases) = mpsc::channel();
    let (done, finished) = mpsc::channel();
    let mut worker =
        ThumbnailWorker::with_provider(Arc::new(|| panic!("stale wake")), move |_, cancel| {
            started.send(()).unwrap();
            receive(&releases);
            done.send(cancel.is_cancelled()).unwrap();
            Ok(())
        })
        .unwrap();
    worker.request(at(0)).unwrap();
    receive(&starts);
    drop(worker);
    release.send(()).unwrap();
    assert!(receive(&finished));
}

#[test]
fn lazy_errors_and_validation() {
    let mut decoder = ThumbnailDecoder::new("missing/movie", Default::default());
    let bad = ThumbnailRequest {
        size: Size::Fit(0, 100),
        ..at(0)
    };
    assert!(
        decoder
            .extract(bad)
            .err()
            .unwrap()
            .to_string()
            .contains("dimensions")
    );
    assert!(decoder.open().is_err());
    let (wake, wakes) = mpsc::channel();
    let mut worker = decoder
        .into_worker(Arc::new(move || wake.send(()).unwrap()))
        .unwrap();
    assert!(worker.request(bad).is_err());
    let id = worker.request(at(0)).unwrap();
    receive(&wakes);
    let result = worker.poll().unwrap();
    assert_eq!(id, result.id);
    assert!(result.result.is_err());
}

const VFR: &str = "../../fixtures/thumbnail.mp4";
fn rgba(frame: FrameLease) -> Vec<u8> {
    let Pixels::Rgba(bytes) = frame.pixels else {
        panic!("expected RGBA")
    };
    assert_eq!(bytes.len(), (frame.width * frame.height * 4) as usize);
    bytes
}

#[test]
#[ignore = "run scripts/thumbnails.sh first"]
fn accurate_matches_linear_decode_and_reuses_lookahead() {
    let mut source = Source::open(VFR).unwrap();
    let id = source.info().first(Kind::Video).unwrap();
    let mut video = source.video(id, -1, None).unwrap();
    let mut reference = vec![];
    loop {
        let mut packet = source.read().unwrap();
        video.send(packet.as_mut()).unwrap();
        while let Some(pts) = video.receive().unwrap() {
            reference.push((
                pts,
                rgba(video.render_at(false, 0, Some((160, 90))).unwrap()),
            ));
        }
        if packet.is_none() {
            break;
        }
    }
    assert!(reference.windows(2).any(|p| p[1].0 - p[0].0 > 100_000));
    let mut decoder = ThumbnailDecoder::new(VFR, Default::default());
    let positions = [
        0,
        5,
        50,
        78,
        1980,
        2010,
        2110,
        2130,
        3011,
        2999,
        4000,
        u64::MAX,
        0,
    ];
    for ms in positions {
        let req = ThumbnailRequest {
            size: Size::Fit(160, 160),
            ..accurate(ms)
        };
        let frame = decoder.extract(req).unwrap();
        let wanted = reference
            .iter()
            .rev()
            .find(|(pts, _)| *pts as u128 <= req.position.as_micros())
            .unwrap();
        assert_eq!((frame.width, frame.height), (160, 90));
        assert_eq!(frame.pts, wanted.0, "target {ms}");
        assert!(rgba(frame) == wanted.1, "wrong picture for {ms}");
        if ms == 78 {
            assert_eq!(decoder.stats().seeks, 1);
            assert_eq!(decoder.stats().decoded_frames, 3);
        }
    }
    assert_eq!(decoder.stats().rendered_frames, positions.len() as u64);
    let before = decoder.stats().decoded_frames;
    let fast = decoder.extract(at(1500)).unwrap();
    assert_eq!(fast.pts, 1_000_000);
    assert_eq!(decoder.stats().decoded_frames - before, 1);
}

#[test]
#[ignore = "run scripts/thumbnails.sh first"]
fn rotation_sizing_and_warmed_worker() {
    let mut decoder =
        ThumbnailDecoder::new("../../fixtures/thumbnail-rotated.mp4", Default::default());
    let track = &decoder.open().unwrap().tracks[0];
    assert_eq!(track.rotation, 270);
    let original = decoder
        .extract(ThumbnailRequest {
            size: Size::Original,
            ..at(0)
        })
        .unwrap();
    assert_eq!((original.width, original.height), (120, 213));
    let fit = decoder
        .extract(ThumbnailRequest {
            size: Size::Fit(160, 160),
            ..at(0)
        })
        .unwrap();
    assert_eq!((fit.width, fit.height), (90, 160));
    let (wake, wakes) = mpsc::channel();
    let mut worker = decoder
        .into_worker(Arc::new(move || wake.send(()).unwrap()))
        .unwrap();
    worker
        .request(ThumbnailRequest {
            size: Size::Exact(72, 101),
            ..accurate(55)
        })
        .unwrap();
    receive(&wakes);
    let rotated = rgba(worker.poll().unwrap().result.unwrap());
    let mut plain = ThumbnailDecoder::new(VFR, Default::default());
    let pixels = rgba(
        plain
            .extract(ThumbnailRequest {
                size: Size::Exact(101, 72),
                ..accurate(55)
            })
            .unwrap(),
    );
    for y in 0..72 {
        for x in 0..101 {
            let from = (y * 101 + x) * 4;
            let to = ((100 - x) * 72 + y) * 4;
            assert_eq!(rotated[to..to + 4], pixels[from..from + 4]);
        }
    }
}

#[test]
#[ignore = "run scripts/fixture.sh first"]
fn previews_do_not_move_or_reconfigure_playback() {
    let path = "../../fixtures/main10.mkv";
    let mut player = Player::with_options(
        path,
        Options {
            audio: false,
            ..Default::default()
        },
    )
    .unwrap();
    let selection = player.selection();
    let mut decoder = player.thumbnail_decoder();
    let frame = decoder.extract(at(3720)).unwrap();
    assert_eq!((frame.width, frame.height, frame.mask_bytes), (240, 135, 0));
    assert_eq!(player.position(), Duration::ZERO);
    assert!(!player.playing());
    player.play();
    player.seek(Duration::from_secs(2)).unwrap();
    let preview = decoder.extract(accurate(105)).unwrap();
    assert!(preview.pts <= 105_000);
    assert_eq!(player.selection(), selection);
    assert!(player.playing());
    assert_eq!(player.position(), Duration::from_secs(2));
    let deadline = std::time::Instant::now() + Duration::from_secs(8);
    loop {
        if let Some((_, f)) = player.prepare_frame(Default::default()) {
            assert!(f.pts.abs_diff(2_000_000) < 100_000);
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
#[ignore = "run scripts/hdr.sh and scripts/hls.sh first"]
fn hdr_corruption_and_variant_selection() {
    let mut decoder = ThumbnailDecoder::new("../../fixtures/hdr.mkv", Default::default());
    rgba(decoder.extract(accurate(320)).unwrap());
    let mut decoder = ThumbnailDecoder::new("../../fixtures/hls/damaged.avi", Default::default());
    assert!(decoder.extract(accurate(550)).unwrap().pts <= 550_000);
    let path = "../../fixtures/hls/master.m3u8";
    let mut decoder = ThumbnailDecoder::new(path, Default::default());
    let track = decoder
        .open()
        .unwrap()
        .tracks
        .iter()
        .filter(|t| t.kind == Kind::Video)
        .max_by_key(|t| t.width)
        .unwrap()
        .id;
    let mut decoder = ThumbnailDecoder::new(
        path,
        ThumbnailOptions {
            video: Some(track),
            ..Default::default()
        },
    );
    let frame = decoder
        .extract(ThumbnailRequest {
            size: Size::Original,
            ..accurate(3550)
        })
        .unwrap();
    assert_eq!(frame.width, 640);
    assert!(
        (3_500_000..=3_550_000).contains(&frame.pts),
        "{}",
        frame.pts
    );
    assert!(
        ThumbnailDecoder::new(
            path,
            ThumbnailOptions {
                video: Some(-1),
                ..Default::default()
            }
        )
        .open()
        .is_err()
    );
}

#[test]
#[ignore = "run scripts/network.py for authenticated HTTP and HLS"]
fn thumbnail_network() {
    let Ok(base) = std::env::var("VIDEO_TEST_THUMBNAIL") else {
        return;
    };
    let options = ThumbnailOptions {
        headers: Some("X-Preview: allowed\r\n".into()),
        ..Default::default()
    };
    let player = Player::with_options(
        &format!("{base}/protected/movie.mp4"),
        Options {
            audio: false,
            headers: options.headers.clone(),
            ..Default::default()
        },
    )
    .unwrap();
    let mut inherited = player.thumbnail_decoder();
    assert!(inherited.extract(at(400)).is_ok());
    let mut independent = player
        .thumbnail_decoder()
        .with_preview_track(&format!("{base}/protected/movie.mp4"), Default::default());
    assert!(independent.extract(at(400)).is_err());
    for path in ["protected/movie.mp4", "protected/master.m3u8"] {
        let url = format!("{base}/{path}");
        let mut decoder = ThumbnailDecoder::new(&url, options.clone());
        for ms in [1200, 100, 2400] {
            let frame = decoder.extract(accurate(ms)).unwrap();
            assert!(
                frame.pts.abs_diff(ms as i64 * 1000) < 50_000,
                "{path} at {ms} got {}",
                frame.pts
            );
        }
    }
    let mut decoder = ThumbnailDecoder::new(&format!("{base}/norange.mp4"), options);
    assert!(
        decoder
            .open()
            .unwrap_err()
            .to_string()
            .contains("not seekable")
    );
}

#[test]
fn cancel_interrupts_blocked_probe() {
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/stall.mp4", listener.local_addr().unwrap());
    let (connected, connections) = mpsc::channel();
    let (wake, wakes) = mpsc::channel();
    let mut worker = ThumbnailDecoder::new(&url, Default::default())
        .into_worker(Arc::new(move || wake.send(()).unwrap()))
        .unwrap();
    std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut socket, _) = listener.accept().unwrap();
            let mut buf = [0; 4096];
            socket.read_exact(&mut buf[..4]).unwrap();
            assert_eq!(&buf[..4], b"GET ");
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: 30000\r\n\r\n",
                )
                .unwrap();
            connected.send(socket).unwrap();
        }
    });
    worker.request(at(0)).unwrap();
    let _first = receive(&connections);
    worker.cancel();
    worker.request(at(5)).unwrap();
    // The first socket is still open. Only an interrupted read can advance.
    let _second = connections.recv_timeout(Duration::from_secs(3)).unwrap();
    worker.cancel();
    assert!(worker.poll().is_none());
    assert!(wakes.try_recv().is_err());
}

#[test]
#[ignore = "run scripts/fixture.sh and scripts/formats.sh first"]
fn thumbnail_formats() {
    let dir = std::path::Path::new("../../fixtures/formats");
    for path in std::fs::read_dir(dir).unwrap().map(|p| p.unwrap().path()) {
        if !matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("mp4" | "mkv" | "webm" | "ts" | "mov")
        ) {
            continue;
        }
        let mut decoder = ThumbnailDecoder::new(path.to_str().unwrap(), Default::default());
        let Some(duration) = decoder.open().unwrap().duration else {
            continue;
        };
        let ms = duration as u64 / 2000;
        for req in [at(ms), accurate(ms), accurate(0), at(0)] {
            let frame = decoder
                .extract(req)
                .unwrap_or_else(|e| panic!("{path:?} {req:?}: {e:#}"));
            assert!(frame.width <= 240 && frame.height <= 135);
            if req.precision == Precision::Accurate {
                assert!(
                    frame.pts.abs_diff(req.position.as_micros() as i64) < 200_000,
                    "{path:?} {req:?} got {}",
                    frame.pts
                );
            }
        }
    }
}

#[test]
#[ignore = "run scripts/thumbnails.sh first"]
fn prepared_keys_and_automatic_reuse() {
    let mut decoder = ThumbnailDecoder::new(VFR, Default::default());
    let first = decoder.prepare(at(1100)).unwrap();
    let key = first.key().unwrap();
    assert_eq!(key.pts, 1_000_000);
    let picture = rgba(first.render().unwrap());
    assert_eq!(decoder.prepare(at(1400)).unwrap().key(), Some(key));
    assert_ne!(decoder.prepare(at(2200)).unwrap().key(), Some(key));
    // Both lookups were host cache hits. Neither should disturb the held frame.
    assert_eq!(decoder.stats().rendered_frames, 1);
    assert_eq!(rgba(decoder.extract(at(1500)).unwrap()), picture);
    let small = decoder
        .prepare(ThumbnailRequest {
            size: Size::Exact(80, 40),
            ..at(1200)
        })
        .unwrap();
    assert_ne!(small.key().unwrap(), key);
    assert_eq!(small.render().unwrap().width, 80);
    assert_eq!(decoder.stats().decoded_frames, 1);
    assert_eq!(decoder.stats().reused_keyframes, 2);
    assert_eq!(decoder.stats().seeks, 5);
    assert_eq!(decoder.extract(at(2200)).unwrap().pts, 2_000_000);
    assert_eq!(decoder.stats().decoded_frames, 2);

    let accurate_req = decoder.prepare(accurate(50)).unwrap();
    assert!(accurate_req.key().is_none());
    accurate_req.render().unwrap();
    // Discarding a seek must invalidate the previous accurate demux cursor.
    assert_eq!(decoder.prepare(at(1300)).unwrap().key(), Some(key));
    let before = decoder.stats().seeks;
    let new = decoder.extract(accurate(190)).unwrap();
    assert_eq!(decoder.stats().seeks, before + 1);
    assert_eq!(new.pts, 166_667);
}

#[test]
#[ignore = "run scripts/thumbnails.sh first"]
fn preview_tracks_are_lazy_and_accurate_uses_original() {
    let preview = "../../fixtures/thumbnail-preview.mkv";
    let embedded = "../../fixtures/thumbnail-embedded.mkv";
    let req = ThumbnailRequest {
        size: Size::Original,
        ..at(1500)
    };
    let mut decoder = ThumbnailDecoder::new("missing/original", Default::default())
        .with_preview_track(preview, Default::default());
    decoder.prewarm(req.position, req.size).unwrap();
    assert!(decoder.open().is_err());
    let frame = decoder.extract(req).unwrap();
    assert_eq!(
        (frame.width, frame.height, frame.pts),
        (240, 135, 1_000_000)
    );
    assert_eq!(decoder.stats().reused_keyframes, 1);
    assert!(decoder.extract(accurate(1500)).is_err());

    for (main, path, video) in [(VFR, preview, None), (embedded, embedded, Some(1))] {
        let mut decoder = ThumbnailDecoder::new(main, Default::default()).with_preview_track(
            path,
            ThumbnailOptions {
                video,
                ..Default::default()
            },
        );
        let preview = decoder.extract(req).unwrap();
        assert_eq!(
            (preview.width, preview.height, preview.pts),
            (240, 135, 1_000_000)
        );
        let original = decoder
            .extract(ThumbnailRequest {
                precision: Precision::Accurate,
                ..req
            })
            .unwrap();
        assert_eq!((original.width, original.height), (213, 120));
        assert!(original.pts.abs_diff(1_500_000) < 45_000);
        assert_eq!(decoder.extract(at(1800)).unwrap().pts, preview.pts);
        assert_eq!(decoder.stats().reused_keyframes, 1);
    }
    let mut bad = ThumbnailDecoder::new(VFR, Default::default())
        .with_preview_track("missing/preview", Default::default());
    assert!(bad.extract(req).is_err());
    assert!(bad.extract(accurate(1500)).is_ok());
}

#[test]
#[ignore = "run scripts/fixture.sh first"]
fn slice_threads_match_single_thread_and_prewarm() {
    let path = "../../fixtures/main10.mkv";
    let mut single = ThumbnailDecoder::new(
        path,
        ThumbnailOptions {
            threads: 1,
            ..Default::default()
        },
    );
    let mut parallel = ThumbnailDecoder::new(path, Default::default());
    assert_eq!(ThumbnailOptions::default().threads, 4);
    parallel.prewarm(Duration::ZERO, Size::default()).unwrap();
    for req in [at(200), at(2900), accurate(135)] {
        let a = single.extract(req).unwrap();
        let b = parallel.extract(req).unwrap();
        assert_eq!(a.pts, b.pts);
        assert!(rgba(a) == rgba(b));
    }
    assert_eq!(parallel.stats().reused_keyframes, 1);
}
