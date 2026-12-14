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
    assert!(p.set_quality(Quality::Track(-1)).is_err());
    assert_eq!(p.quality(), Quality::Auto);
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
fn decoder_rejects_invalid_stream_ids() {
    let source = Source::open("../../fixtures/main10.mkv").unwrap();
    let info = source.info();
    let video = info.first(Kind::Video).unwrap();
    let audio = info.first(Kind::Audio).unwrap();
    for id in [-1, audio, info.tracks.len() as i32, i32::MAX] {
        assert!(source.video(id, -1, None).is_err());
    }
    assert!(source.video(video, audio, None).is_err());
    assert!(source.audio(video, 48000, 2).is_err());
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
    assert_eq!(f.upload_bytes, styled.len() as u64);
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

#[test]
#[ignore = "run scripts/fixture.sh first"]
fn rapid_seeks_still_play_to_eof() {
    let mut p = Player::with_options(
        "../../fixtures/main10.mkv",
        Options {
            audio: false,
            ..Default::default()
        },
    )
    .unwrap();
    p.play();
    frame(&mut p);
    // Interrupt active demux reads repeatedly, then play all the way to EOF.
    for i in 0..24 {
        let target_ms = ((i * 230) % 4500) as u64;
        p.seek(Duration::from_millis(target_ms)).unwrap();
        std::thread::sleep(Duration::from_millis(4));
        p.prepare_frame(Default::default());
        while let Some(e) = p.event() {
            if let Event::Error(msg) = e {
                panic!("unexpected error during rapid seeks: {msg}");
            }
        }
    }
    p.seek(Duration::from_secs(4)).unwrap();
    let mut last_pts = 0;
    let deadline = Instant::now() + Duration::from_secs(6);
    while !p.ended() {
        if let Some((_, f)) = p.prepare_frame(Default::default()) {
            last_pts = f.pts;
        }
        while let Some(e) = p.event() {
            if let Event::Error(msg) = e {
                panic!("playback failed after seek: {msg}");
            }
        }
        assert!(
            Instant::now() < deadline,
            "did not reach EOF, last_pts={last_pts}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(last_pts >= 5_800_000, "stopped early at {last_pts} us");
}

#[test]
#[ignore = "run scripts/fixture.sh and scripts/formats.sh first"]
fn format_matrix() {
    let dir = std::path::Path::new("../../fixtures/formats");
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            matches!(
                p.extension().and_then(|s| s.to_str()),
                Some("mp4" | "mkv" | "webm" | "ts" | "mov")
            )
        })
        .collect();
    files.sort();
    assert!(!files.is_empty());
    for path in files {
        let label = path.file_name().unwrap().to_string_lossy().into_owned();
        let mut p = Player::with_options(
            path.to_str().unwrap(),
            Options {
                audio: true,
                ..Default::default()
            },
        )
        .unwrap_or_else(|e| panic!("{label}: open failed: {e:#}"));
        p.set_volume(0.0);
        let first = frame(&mut p);
        assert!(first.width > 0 && first.height > 0, "{label}: zero size");
        // Seek to ~40% of duration (or 1.5s) and verify a frame arrives near target.
        let dur_us = p.info().duration.unwrap_or(3_000_000);
        let target_us = (dur_us * 2 / 5)
            .max(500_000)
            .min(dur_us.saturating_sub(500_000));
        if p.info().seekable {
            p.seek(Duration::from_micros(target_us as u64))
                .unwrap_or_else(|e| panic!("{label}: seek failed: {e:#}"));
            let s = frame(&mut p);
            assert!(
                (s.pts - target_us).abs() < 350_000,
                "{label}: seek target={target_us}, got={}",
                s.pts
            );
        }
        // Seek near end and play cleanly to EOF with zero errors.
        if p.info().seekable && dur_us > 1_000_000 {
            let near_end = dur_us - 600_000;
            p.seek(Duration::from_micros(near_end as u64)).unwrap();
        }
        p.play();
        let deadline = Instant::now() + Duration::from_secs(6);
        let mut played = 0u32;
        while !p.ended() {
            if p.prepare_frame(Default::default()).is_some() {
                played += 1;
            }
            while let Some(e) = p.event() {
                if let Event::Error(msg) = e {
                    panic!("{label}: playback error: {msg}");
                }
            }
            assert!(
                Instant::now() < deadline,
                "{label}: did not reach EOF (pos={:?}, dur={:?}, played={played})",
                p.position(),
                p.info().duration
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        eprintln!(
            "OK {label}: format={} tracks={} chapters={} dur={:?} frames_tail={played}",
            p.info().format,
            p.info().tracks.len(),
            p.info().chapters.len(),
            p.info().duration
        );
    }
}

#[test]
#[ignore = "run scripts/fixture.sh and scripts/formats.sh first"]
fn controls_and_metadata() {
    // 1. Anamorphic SAR and rotation metadata display_aspect.
    let anamorphic = Source::open("../../fixtures/formats/anamorphic-16x9.mp4").unwrap();
    let vt = anamorphic
        .info()
        .tracks
        .iter()
        .find(|t| t.kind == Kind::Video)
        .unwrap()
        .clone();
    assert_eq!((vt.sar_num, vt.sar_den), (32, 27));
    assert!((vt.display_aspect().unwrap() - (16.0 / 9.0)).abs() < 0.01);

    let rotated = Source::open("../../fixtures/formats/rotated90.mp4").unwrap();
    let rt = rotated
        .info()
        .tracks
        .iter()
        .find(|t| t.kind == Kind::Video)
        .unwrap()
        .clone();
    assert_ne!(rt.rotation % 180, 0, "expected 90/270 rotation: {rt:?}");
    assert!((rt.display_aspect().unwrap() - (9.0 / 16.0)).abs() < 0.01);

    // 2. Multi-track audio + subtitle switching, chapters, frame stepping, and 2x speed.
    let mut p = Player::with_options(
        "../../fixtures/formats/multitrack.mkv",
        Options {
            audio: true,
            ..Default::default()
        },
    )
    .unwrap();
    p.set_volume(0.0);
    assert_eq!(p.info().chapters.len(), 3);
    let audios: Vec<_> = p
        .info()
        .tracks
        .iter()
        .filter(|t| t.kind == Kind::Audio)
        .map(|t| t.id)
        .collect();
    let subs: Vec<_> = p
        .info()
        .tracks
        .iter()
        .filter(|t| t.kind == Kind::Subtitle)
        .map(|t| t.id)
        .collect();
    assert_eq!(audios.len(), 2);
    assert_eq!(subs.len(), 2);

    let f0 = frame(&mut p);
    // Frame step forward twice while paused.
    p.step_forward();
    let f1 = frame(&mut p);
    assert!(f1.pts > f0.pts, "step_forward: {} <= {}", f1.pts, f0.pts);
    p.step_forward();
    let f2 = frame(&mut p);
    assert!(f2.pts > f1.pts, "step_forward 2: {} <= {}", f2.pts, f1.pts);
    // Frame step backward.
    p.step_backward().unwrap();
    let fb = frame(&mut p);
    assert!(fb.pts < f2.pts, "step_backward: {} >= {}", fb.pts, f2.pts);

    // Switch audio track (5.1 AC3 -> stereo Opus) and subtitle track (ASS -> SRT -> Off).
    p.select(Selection {
        audio: audios[1],
        subtitle: subs[1],
        ..p.selection()
    })
    .unwrap();
    let _ = frame(&mut p);
    p.set_subtitle_delay(200_000);
    // Jump to chapter 2 ("Finale", 4.0s) and play to EOF at 2.0x speed.
    p.chapter(2).unwrap();
    let chap_frame = frame(&mut p);
    assert!(
        chap_frame.pts >= 3_900_000,
        "chapter 2 pts={}",
        chap_frame.pts
    );
    p.set_speed(2.0);
    assert!((p.speed() - 2.0).abs() < 1e-4);
    let started = Instant::now();
    p.play();
    let deadline = Instant::now() + Duration::from_secs(4);
    while !p.ended() {
        p.prepare_frame(Default::default());
        while let Some(e) = p.event() {
            if let Event::Error(msg) = e {
                panic!("2x playback error: {msg}");
            }
        }
        assert!(Instant::now() < deadline, "2x playback timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
    let elapsed = started.elapsed();
    // Remaining ~2s of media at 2x speed should finish in ~1.0s (well under 1.7s).
    assert!(
        elapsed < Duration::from_millis(1700),
        "2x speed took too long: {elapsed:?}"
    );
}

#[test]
#[ignore = "run scripts/fixture.sh and scripts/formats.sh first"]
fn speed_changes_drop_no_frames() {
    for (label, refresh_us, interval_ms, speeds) in [
        (
            "144hz-350ms",
            6944u64,
            350u64,
            &[1.25, 1.5, 2.0, 0.25, 0.5, 0.75, 1.0, 2.0, 0.25, 1.0][..],
        ),
        (
            "144hz-fast-clicks",
            6944u64,
            65u64,
            &[
                1.25, 1.5, 2.0, 0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 0.25, 2.0, 0.5, 1.0,
            ][..],
        ),
        (
            "60hz-250ms",
            16699u64,
            250u64,
            &[1.25, 1.5, 2.0, 0.25, 0.5, 0.75, 1.0, 2.0, 0.25, 1.0][..],
        ),
        (
            "60hz-fast-clicks",
            16699u64,
            80u64,
            &[2.0, 0.25, 2.0, 0.5, 1.5, 0.25, 2.0, 1.0, 2.0, 0.25][..],
        ),
    ] {
        let mut p = Player::with_options(
            "../../fixtures/formats/multitrack.mkv",
            Options {
                audio: true,
                ..Default::default()
            },
        )
        .unwrap();
        p.set_volume(0.0);
        p.play();
        let _ = frame(&mut p);

        let mut idx = 0usize;
        let mut next_change = Instant::now() + Duration::from_millis(interval_ms);
        let refresh = Duration::from_micros(refresh_us);
        let start_t = Instant::now();
        let mut prev_dropped = 0u64;
        let deadline = Instant::now() + Duration::from_secs(12);
        while !p.ended() && idx < speeds.len() {
            let now = Instant::now();
            if now >= next_change {
                eprintln!(
                    "[{label}] t={:.0}ms set_speed {} -> {} (pos={:.3}s dropped={})",
                    now.duration_since(start_t).as_secs_f64() * 1000.0,
                    p.speed(),
                    speeds[idx],
                    p.position().as_secs_f64(),
                    p.stats().dropped
                );
                p.set_speed(speeds[idx]);
                idx += 1;
                next_change = now + Duration::from_millis(interval_ms);
            }
            // Simulate Wayland refresh_after(now) phase
            let elapsed_us = now.duration_since(start_t).as_micros() as u64;
            let next_vsync_us = ((elapsed_us / refresh_us) + 1) * refresh_us;
            let timing = PresentationTiming {
                predicted: Some(start_t + Duration::from_micros(next_vsync_us)),
                refresh,
            };
            if let Some((id, f)) = p.prepare_frame(timing) {
                p.report_presented(Feedback {
                    id,
                    presented: start_t + Duration::from_micros(next_vsync_us),
                });
                if p.stats().dropped > prev_dropped {
                    eprintln!(
                        "[{label}] DROP at t={:.0}ms: dropped={} skipped={} pts={:.3}s pos={:.3}s speed={} audio_clk={}",
                        now.duration_since(start_t).as_secs_f64() * 1000.0,
                        p.stats().dropped,
                        p.stats().skipped_before_render,
                        f.pts as f64 / 1e6,
                        p.position().as_secs_f64(),
                        p.speed(),
                        p.stats().audio_clock
                    );
                    prev_dropped = p.stats().dropped;
                }
            }
            while let Some(e) = p.event() {
                if let Event::Error(msg) = e {
                    panic!("[{label}] playback error during speed changes: {msg}");
                }
            }
            assert!(Instant::now() < deadline, "[{label}] timed out");
            let sleep_until = p
                .next_deadline(timing)
                .map(|d| d.min(next_change))
                .unwrap_or(next_change);
            let wait = sleep_until.saturating_duration_since(Instant::now());
            if !wait.is_zero() {
                std::thread::sleep(wait);
            }
        }
        let stats = p.stats();
        eprintln!("[{label}] final stats: {stats:?}");
        assert_eq!(
            stats.dropped, 0,
            "[{label}] dropped {} frames (skipped_before_render={})",
            stats.dropped, stats.skipped_before_render
        );
    }

    // Simulate Wayland 60Hz Pacer::press() compose-ahead: clicks arrive mid-refresh
    // while a previous commit already occupies `next_vsync`, so the held frame targets
    // `next_vsync + refresh`. Also play through EOF and replay at 2x speed.
    {
        let mut p = Player::with_options(
            "../../fixtures/formats/multitrack.mkv",
            Options {
                audio: true,
                ..Default::default()
            },
        )
        .unwrap();
        p.set_volume(0.0);
        p.play();
        let _ = frame(&mut p);

        let refresh_us = 16_699u64;
        let refresh = Duration::from_micros(refresh_us);
        let start_t = Instant::now();
        let speeds = [1.25, 1.5, 2.0, 0.25, 0.5, 1.5, 2.0, 1.0, 2.0];
        let mut idx = 0usize;
        let mut committed_refresh = Some(start_t + refresh);
        let mut next_click = start_t + Duration::from_millis(140);
        let mut replayed = false;
        let deadline = Instant::now() + Duration::from_secs(14);
        while !p.ended() || !replayed {
            if p.ended() {
                replayed = true;
                p.set_speed(2.0);
                p.play();
                let _ = frame(&mut p);
                committed_refresh = Some(Instant::now() + refresh);
                continue;
            }
            let now = Instant::now();
            let elapsed_us = now.duration_since(start_t).as_micros() as u64;
            let mut next_vsync =
                start_t + Duration::from_micros(((elapsed_us / refresh_us) + 1) * refresh_us);
            let clicked = now >= next_click && idx < speeds.len();
            if clicked {
                p.set_speed(speeds[idx]);
                idx += 1;
                next_click = now + Duration::from_millis(140);
            }
            if let Some(committed) = committed_refresh
                && next_vsync <= committed + refresh / 2
            {
                next_vsync += refresh;
            }
            let timing = PresentationTiming {
                predicted: Some(next_vsync),
                refresh,
            };
            if let Some((id, _)) = p.prepare_frame(timing) {
                committed_refresh = Some(next_vsync);
                p.report_presented(Feedback {
                    id,
                    presented: next_vsync,
                });
            } else if clicked {
                // Click still commits a UI frame for `next_vsync`.
                committed_refresh = Some(next_vsync);
            }
            while let Some(e) = p.event() {
                if let Event::Error(msg) = e {
                    panic!("[60hz-compose-ahead] playback error: {msg}");
                }
            }
            assert!(Instant::now() < deadline, "[60hz-compose-ahead] timed out");
            // Wake either on the next refresh or mid-refresh for the simulated click.
            let next_refresh =
                start_t + Duration::from_micros(((elapsed_us / refresh_us) + 1) * refresh_us);
            let sleep_until = if idx < speeds.len() {
                next_refresh.min(next_click)
            } else {
                next_refresh
            };
            let wait = sleep_until.saturating_duration_since(Instant::now());
            if !wait.is_zero() {
                std::thread::sleep(wait);
            }
        }
        let stats = p.stats();
        eprintln!("[60hz-compose-ahead+replay] final stats: {stats:?}");
        assert_eq!(
            stats.dropped, 0,
            "[60hz-compose-ahead+replay] dropped {} frames (skipped_before_render={})",
            stats.dropped, stats.skipped_before_render
        );
    }
}
