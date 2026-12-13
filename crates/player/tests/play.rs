use std::time::{Duration, Instant};
use wgpu_video::*;

fn frame(p: &mut Player) -> FrameLease {
    let end = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some((_, f)) = p.prepare_frame(Default::default()) {
            return f;
        }
        while let Some(e) = p.event() {
            if let Event::Error(msg) = e {
                panic!("{msg}")
            }
        }
        assert!(Instant::now() < end, "timeout at {:?}", p.position());
        std::thread::sleep(Duration::from_millis(2));
    }
}
#[test]
#[ignore = "run scripts/fixture.sh first"]
fn playback() {
    let mut p = Player::with_options(
        "../../fixtures/main10.mkv",
        Options {
            audio: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(p.info().chapters.len(), 2);
    assert_eq!(p.info().tracks[0].depth, 10);
    assert!(p.info().first(Kind::Attachment).is_some());
    let first = frame(&mut p);
    assert!(matches!(first.pixels, Pixels::Rgba(_)));
    assert!(p.prepare_frame(Default::default()).is_none());
    p.play();
    assert!(frame(&mut p).pts > first.pts);
    p.pause();
    for pos in (0..50).map(|i| i % 5).chain([1, 3, 2]) {
        p.seek(Duration::from_secs(pos)).unwrap()
    }
    let f = frame(&mut p);
    assert!((1_999_000..2_100_000).contains(&f.pts), "{}", f.pts);
    p.select(Selection {
        subtitle: -1,
        ..p.selection()
    })
    .unwrap();
    let clean = frame(&mut p);
    assert_eq!(clean.pts, f.pts);
    if let (Pixels::Rgba(a), Pixels::Rgba(b)) = (f.pixels, clean.pixels) {
        assert_ne!(
            a.iter().map(|&x| x as u64).sum::<u64>(),
            b.iter().map(|&x| x as u64).sum::<u64>()
        )
    }
    p.chapter(0).unwrap();
    assert!(frame(&mut p).pts < 100000);
}
#[test]
fn bad_input() {
    assert!(Player::open("missing/file.mkv").is_err());
}
#[test]
#[ignore = "run scripts/hls.sh first"]
fn hls() {
    let source =
        std::env::var("VIDEO_TEST_HLS").unwrap_or_else(|_| "../../fixtures/hls/master.m3u8".into());
    let mut p = Player::with_options(
        &source,
        Options {
            audio: false,
            ..Default::default()
        },
    )
    .unwrap();
    let variants = p.variants();
    assert_eq!(variants.len(), 2, "{:?}", p.info());
    let first = frame(&mut p);
    assert_eq!(first.width, 320);
    p.seek(Duration::from_secs(3)).unwrap();
    let pos = frame(&mut p).pts;
    p.set_quality(Quality::Track(variants[1].0)).unwrap();
    let next = frame(&mut p);
    assert_eq!(next.width, 640);
    assert!((next.pts - pos).abs() < 50000, "{} -> {}", pos, next.pts);
    p.set_quality(Quality::Track(variants[0].0)).unwrap();
    assert_eq!(frame(&mut p).width, 320);
}

#[test]
#[ignore = "run scripts/hdr.sh first"]
fn hdr_sdr_fallback() {
    let mut p = Player::with_options(
        "../../fixtures/hdr.mkv",
        Options {
            audio: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(p.info().tracks[0].transfer, 16);
    let Pixels::Rgba(bytes) = frame(&mut p).pixels else {
        panic!("expected CPU conversion")
    };
    assert_eq!(bytes.len(), 640 * 360 * 4);
    assert!(
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[0] > 100 && p[3] == 255)
    );
}
#[test]
#[ignore = "run scripts/fixture.sh first"]
fn external_subtitles() {
    let mut p = Player::with_options(
        "../../fixtures/main10.mkv",
        Options {
            audio: false,
            ..Default::default()
        },
    )
    .unwrap();
    p.select(Selection {
        subtitle: -1,
        ..p.selection()
    })
    .unwrap();
    p.seek(Duration::from_secs(1)).unwrap();
    let no = frame(&mut p);
    p.external_subtitles(Some("../../fixtures/test.ass".into()));
    let sub = frame(&mut p);
    assert_eq!(sub.pts, no.pts);
    match (no.pixels, sub.pixels) {
        (Pixels::Rgba(a), Pixels::Rgba(b)) => assert!(a != b),
        _ => panic!(),
    }
}
#[test]
#[ignore = "run scripts/hls.sh first"]
fn hls_automatic() {
    let source =
        std::env::var("VIDEO_TEST_HLS").unwrap_or_else(|_| "../../fixtures/hls/master.m3u8".into());
    let mut p = Player::with_options(
        &source,
        Options {
            audio: false,
            ..Default::default()
        },
    )
    .unwrap();
    p.play();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if frame(&mut p).width == 640 {
            break;
        }
        assert!(Instant::now() < deadline, "no automatic upgrade");
    }
    assert_eq!(p.quality(), Quality::Auto);
}
#[test]
#[ignore = "run scripts/network.py for a sliding playlist"]
fn live_window() {
    let Ok(source) = std::env::var("VIDEO_TEST_HLS") else {
        return;
    };
    let mut p = Player::with_options(
        &source,
        Options {
            audio: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!p.info().seekable);
    let list = p.variants();
    p.set_quality(Quality::Track(list[0].0)).unwrap();
    p.play();
    assert_eq!(frame(&mut p).width, 320);
    let until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < until {
        frame(&mut p);
    }
    let previous = frame(&mut p).pts;
    p.set_output(None, true);
    let resumed = frame(&mut p);
    assert!(
        (1..125_000).contains(&(resumed.pts - previous)),
        "live output gap {previous} -> {}",
        resumed.pts
    );
    let before = p.position();
    p.set_quality(Quality::Track(list[1].0)).unwrap();
    // Already queued frames must play through the next keyframe.
    let first = frame(&mut p);
    assert!(first.pts - (before.as_micros() as i64) < 120_000);
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut previous = first.pts;
    loop {
        let next = frame(&mut p);
        assert!(
            (1..125_000).contains(&(next.pts - previous)),
            "live switch gap {previous} -> {}",
            next.pts
        );
        previous = next.pts;
        if next.width == 640 {
            break;
        }
        assert!(Instant::now() < deadline);
    }
    assert!(p.position() >= before);
}

#[test]
#[ignore = "run scripts/fixture.sh first"]
fn resampled_audio() {
    let mut source = Source::open("../../fixtures/main10.mkv").unwrap();
    let audio = source.info().first(Kind::Audio).unwrap();
    source.select(-1, audio, -1);
    let mut decoder = source.audio(audio, 48000, 2).unwrap();
    let mut previous = None;
    let mut samples = 0;
    let mut peak = 0.0f32;
    loop {
        let mut packet = source.read().unwrap();
        if packet.as_ref().is_some_and(|p| p.stream != audio) {
            continue;
        }
        decoder.send(packet.as_mut()).unwrap();
        while decoder.receive().unwrap().is_some() {
            let (pts, data) = decoder.audio().unwrap();
            assert!(previous.is_none_or(|last| pts > last));
            previous = Some(pts);
            assert!(data.len().is_multiple_of(2));
            for x in &data {
                assert!(x.is_finite());
                peak = peak.max(x.abs());
            }
            samples += data.len() / 2;
        }
        if packet.is_none() {
            break;
        }
    }
    assert!(peak > 0.01 && peak < 1.0);
    assert!(samples.abs_diff(6 * 48000) < 3000, "{samples}");
}

#[test]
#[ignore = "run scripts/hdr.sh first"]
fn replay_and_stale_feedback() {
    let mut p = Player::with_options(
        "../../fixtures/hdr.mkv",
        Options {
            audio: false,
            ..Default::default()
        },
    )
    .unwrap();
    let first = frame(&mut p);
    let id = p.stats().frames;
    let previous = p.selection();
    assert!(
        p.select(Selection {
            video: -1,
            ..previous
        })
        .is_err()
    );
    assert_eq!(p.selection(), previous);
    assert!(p.chapter(999).is_err());
    assert!(p.set_quality(Quality::Track(999)).is_err());
    assert_eq!(p.quality(), Quality::Auto);
    p.set_volume(5.0);
    assert_eq!(p.volume(), 1.0);
    p.set_volume(f32::NAN);
    assert_eq!(p.volume(), 1.0);
    p.seek(Duration::from_millis(750)).unwrap();
    p.report_presented(Feedback {
        id,
        presented: Instant::now(),
    });
    assert_eq!(p.stats().feedback_count, 0);
    assert!(frame(&mut p).pts >= 749000);
    assert!(p.next_deadline(Default::default()).is_none());
    p.play();
    let end = Instant::now() + Duration::from_secs(3);
    while !p.ended() {
        p.prepare_frame(Default::default());
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(!p.playing());
    assert_eq!(
        std::iter::from_fn(|| p.event())
            .filter(|e| matches!(e, Event::Ended))
            .count(),
        1
    );
    p.play();
    assert_eq!(frame(&mut p).pts, first.pts);
    assert!(!p.ended());
}

#[test]
#[ignore = "run scripts/fixture.sh first"]
fn subtitles_survive_seek_across_keyframe() {
    let mut p = Player::with_options(
        "../../fixtures/main10.mkv",
        Options {
            audio: false,
            ..Default::default()
        },
    )
    .unwrap();
    // The second line starts at 2 s and continues past the next keyframe at 4 s.
    p.seek(Duration::from_millis(4500)).unwrap();
    let styled = frame(&mut p);
    p.select(Selection {
        subtitle: -1,
        ..p.selection()
    })
    .unwrap();
    let plain = frame(&mut p);
    assert_eq!(styled.pts, plain.pts);
    match (styled.pixels, plain.pixels) {
        (Pixels::Rgba(a), Pixels::Rgba(b)) => assert!(a != b, "active dialogue missing after seek"),
        _ => panic!(),
    }
}

#[test]
#[ignore = "run scripts/fixture.sh first"]
fn host_output_size_and_delay() {
    let mut p = Player::with_options(
        "../../fixtures/main10.mkv",
        Options {
            audio: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(p.set_output_size(Some((0, 100))).is_err());
    p.set_output_size(Some((480, 270))).unwrap();
    p.seek(Duration::from_secs(1)).unwrap();
    let f = frame(&mut p);
    assert_eq!((f.width, f.height), (480, 270));
    let Pixels::Rgba(styled) = f.pixels else {
        panic!()
    };
    assert_eq!(styled.len(), 480 * 270 * 4);
    p.set_subtitle_delay(5_000_000);
    assert!(p.prepare_frame(Default::default()).is_none());
    p.seek(Duration::from_secs(1)).unwrap();
    let Pixels::Rgba(delayed) = frame(&mut p).pixels else {
        panic!()
    };
    assert!(styled != delayed);
    p.set_output_size(None).unwrap();
    p.chapter(0).unwrap();
    assert_eq!(frame(&mut p).width, p.info().tracks[0].width);
}

#[test]
#[ignore = "run scripts/network.py for HTTP without Range"]
fn no_range() {
    let Ok(url) = std::env::var("VIDEO_TEST_HLS") else {
        return;
    };
    let mut p = Player::with_options(
        &url,
        Options {
            audio: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(p.info().duration.is_some() && !p.info().seekable);
    assert!(p.seek(Duration::from_secs(1)).is_err());
    p.play();
    let first = frame(&mut p);
    p.set_subtitle_delay(1_000_000);
    let mut previous = frame(&mut p).pts;
    assert!(previous > first.pts);
    // Rebuilding the output must resume from the playhead even though
    // the demuxer has read ahead on a non-seekable connection.
    for hdr in [true, false] {
        std::thread::sleep(Duration::from_millis(45));
        p.set_output(None, hdr);
        let next = frame(&mut p);
        assert!(
            (1..125_000).contains(&(next.pts - previous)),
            "output switch gap {previous} -> {}",
            next.pts
        );
        previous = next.pts;
    }
    // Continue across the boundary between cached packets and new reads.
    while previous < 2_500_000 {
        let next = frame(&mut p);
        assert!(
            (1..125_000).contains(&(next.pts - previous)),
            "replay gap {previous} -> {}",
            next.pts
        );
        previous = next.pts;
    }
}

#[test]
#[ignore = "run scripts/hls.sh first"]
fn late_frames_skip_composition() {
    let mut p = Player::with_options(
        "../../fixtures/hls/variant0.m3u8",
        Options {
            audio: false,
            ..Default::default()
        },
    )
    .unwrap();
    p.play();
    frame(&mut p);
    std::thread::sleep(Duration::from_millis(650));
    let end = Instant::now() + Duration::from_secs(2);
    while p.stats().skipped_before_render == 0 {
        p.prepare_frame(Default::default());
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(p.stats().dropped >= p.stats().skipped_before_render);
}

#[test]
#[ignore = "run scripts/hls.sh first"]
fn damaged_packet_does_not_end_playback() {
    let mut p = Player::with_options(
        "../../fixtures/hls/damaged.avi",
        Options {
            audio: false,
            ..Default::default()
        },
    )
    .unwrap();
    let mut warned = false;
    let mut last = 0;
    let end = Instant::now() + Duration::from_secs(5);
    p.play();
    while !p.ended() {
        if let Some((_, f)) = p.prepare_frame(Default::default()) {
            last = f.pts;
        }
        while let Some(event) = p.event() {
            match event {
                Event::Error(msg) => panic!("{msg}"),
                Event::Warning(msg) => warned |= msg.contains("corrupt video"),
                _ => {}
            }
        }
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(warned && last >= 1_800_000, "warning={warned}, last={last}");
}
