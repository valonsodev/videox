use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use videox::*;
use videox_native::Source;

const MAIN: &str = "../../fixtures/main10.mkv";
/// Small enough to decode well within [`QUIET`].
const SMALL: &str = "../../fixtures/formats/multitrack.mkv";
const QUIET: Duration = Duration::from_millis(500);

fn silent(path: &str) -> Player {
    Player::builder(path).audio(false).open().unwrap()
}

fn rgba(frame: Frame) -> Vec<u8> {
    let Pixels::Rgba(bytes) = frame.pixels else {
        panic!("expected CPU pixels")
    };
    bytes
}

fn frame(p: &mut Player) -> Frame {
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
#[ignore = "run `cargo xtask fixtures` first"]
fn playback() {
    let path = Path::new("../../fixtures/main10.mkv");
    let mut p = Player::builder(path).audio(false).open().unwrap();
    assert_eq!(p.location().as_path(), Some(path));
    assert!(p.duration().unwrap().abs_diff(Duration::from_secs(6)) < Duration::from_millis(100));
    assert_eq!(p.info().chapters.len(), 2);
    assert_eq!(p.info().video[0].format.color.depth, 10);
    let first = frame(&mut p);
    assert!(matches!(first.pixels, Pixels::Rgba(_)));
    assert!(p.prepare_frame(Default::default()).is_none());
    p.play();
    assert!(frame(&mut p).pts.as_micros() > first.pts.as_micros());
    p.pause();
    for pos in (0..50).map(|i| i % 5).chain([1, 3, 2]) {
        p.seek(Duration::from_secs(pos)).unwrap()
    }
    let f = frame(&mut p);
    assert!(
        (1_999_000..2_100_000).contains(&f.pts.as_micros()),
        "{}",
        f.pts.as_micros()
    );
    p.select_subtitle(None).unwrap();
    let clean = frame(&mut p);
    assert_eq!(clean.pts.as_micros(), f.pts.as_micros());
    if let (Pixels::Rgba(a), Pixels::Rgba(b)) = (f.pixels, clean.pixels) {
        assert_ne!(
            a.iter().map(|&x| x as u64).sum::<u64>(),
            b.iter().map(|&x| x as u64).sum::<u64>()
        )
    }
    p.seek_to_chapter(0).unwrap();
    assert!(frame(&mut p).pts.as_micros() < 100000);
}
#[test]
fn bad_input() {
    assert!(matches!(
        Player::open("missing/file.mkv"),
        Err(Error::Open(_))
    ));
    assert!(matches!(
        Player::open(Path::new("missing/http:file.mkv")),
        Err(Error::Open(_))
    ));
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let path = Path::new(std::ffi::OsStr::from_bytes(b"missing/\xff.mkv"));
        assert!(matches!(Player::open(path), Err(Error::InvalidPath(_))));
    }
}
#[test]
#[ignore = "run `cargo xtask fixtures` first"]
fn hls() {
    let source =
        std::env::var("VIDEO_TEST_HLS").unwrap_or_else(|_| "../../fixtures/hls/master.m3u8".into());
    let mut p = Player::builder(&source).audio(false).open().unwrap();
    let variants = p.variants();
    assert_eq!(variants.len(), 2, "{:?}", p.info());
    assert!(matches!(
        p.set_quality(Quality::Fixed(VideoTrackId::from_index(u32::MAX))),
        Err(Error::UnknownVariant(_))
    ));
    assert_eq!(p.quality(), Quality::Auto);
    let first = frame(&mut p);
    assert_eq!(first.width, 320);
    // Local playlists opened as paths resolve their segments as files too.
    let mut local = Player::builder(Path::new("../../fixtures/hls/master.m3u8"))
        .audio(false)
        .open()
        .unwrap();
    assert_eq!(local.variants(), variants);
    assert_eq!(frame(&mut local).width, 320);
    p.seek(Duration::from_secs(3)).unwrap();
    let pos = frame(&mut p).pts.as_micros();
    assert!(variants[0].bitrate < variants[1].bitrate);
    p.set_quality(Quality::Fixed(variants[1].track)).unwrap();
    let next = frame(&mut p);
    assert_eq!(next.width, 640);
    assert!(
        (next.pts.as_micros() - pos).abs() < 50000,
        "{} -> {}",
        pos,
        next.pts.as_micros()
    );
    p.set_quality(Quality::Fixed(variants[0].track)).unwrap();
    assert_eq!(frame(&mut p).width, 320);
}

#[test]
#[ignore = "run `cargo xtask fixtures` first"]
fn hdr_sdr_fallback() {
    let mut p = silent("../../fixtures/hdr.mkv");
    assert!(p.info().video[0].format.color.is_hdr());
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
#[ignore = "run `cargo xtask fixtures` first"]
fn external_subtitles() {
    let mut p = silent(MAIN);
    p.select_subtitle(None).unwrap();
    p.seek(Duration::from_secs(1)).unwrap();
    let no = frame(&mut p);
    p.set_external_subtitles("../../fixtures/test.ass").unwrap();
    assert_eq!(
        p.external_subtitles(),
        Some(Path::new("../../fixtures/test.ass"))
    );
    let sub = frame(&mut p);
    assert_eq!(sub.pts.as_micros(), no.pts.as_micros());
    match (no.pixels, sub.pixels) {
        (Pixels::Rgba(a), Pixels::Rgba(b)) => assert!(a != b),
        _ => panic!(),
    }
}
#[test]
#[ignore = "run `cargo xtask fixtures` first"]
fn hls_automatic() {
    let source =
        std::env::var("VIDEO_TEST_HLS").unwrap_or_else(|_| "../../fixtures/hls/master.m3u8".into());
    let mut p = Player::builder(&source).audio(false).open().unwrap();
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
#[ignore = "run `cargo xtask network` for a sliding playlist"]
fn live_window() {
    let Ok(source) = std::env::var("VIDEO_TEST_HLS") else {
        return;
    };
    let mut p = Player::builder(&source).audio(false).open().unwrap();
    assert!(!p.info().seekable);
    let list = p.variants();
    p.set_quality(Quality::Fixed(list[0].track)).unwrap();
    p.play();
    assert_eq!(frame(&mut p).width, 320);
    let until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < until {
        frame(&mut p);
    }
    let previous = frame(&mut p).pts.as_micros();
    p.set_output(None, true);
    let resumed = frame(&mut p);
    assert!(
        (1..125_000).contains(&(resumed.pts.as_micros() - previous)),
        "live output gap {previous} -> {}",
        resumed.pts.as_micros()
    );
    let before = p.position();
    p.set_quality(Quality::Fixed(list[1].track)).unwrap();
    // Already queued frames must play through the next keyframe.
    let first = frame(&mut p);
    assert!(first.pts.as_micros() - before.as_micros() < 120_000);
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut previous = first.pts.as_micros();
    loop {
        let next = frame(&mut p);
        assert!(
            (1..125_000).contains(&(next.pts.as_micros() - previous)),
            "live switch gap {previous} -> {}",
            next.pts.as_micros()
        );
        previous = next.pts.as_micros();
        if next.width == 640 {
            break;
        }
        assert!(Instant::now() < deadline);
    }
    assert!(p.position() >= before);
}

#[test]
#[ignore = "run `cargo xtask fixtures` first"]
fn resampled_audio() {
    let mut source = Source::open("../../fixtures/main10.mkv").unwrap();
    let audio = source.info().audio[0].id;
    source.select(None, Some(audio), None);
    let mut decoder = source.audio(audio, 48000, 2).unwrap();
    let mut previous = None;
    let mut samples = 0;
    let mut peak = 0.0f32;
    let mut data = Vec::new();
    loop {
        let packet = source.read().unwrap();
        if packet.as_ref().is_some_and(|p| p.stream() != audio.index()) {
            continue;
        }
        decoder.send(packet.as_ref()).unwrap();
        while let Some(pts) = decoder.receive(&mut data).unwrap() {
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
#[ignore = "run `cargo xtask fixtures` first"]
fn replay_and_stale_feedback() {
    let mut p = silent("../../fixtures/hdr.mkv");
    let first = frame(&mut p);
    let id = p.stats().frames;
    let previous = p.selection();
    assert!(matches!(
        p.select_video(VideoTrackId::from_index(999)),
        Err(Error::UnknownTrack {
            kind: TrackKind::Video,
            index: 999
        })
    ));
    assert!(p.select_audio(Some(AudioTrackId::from_index(0))).is_err());
    assert_eq!(p.selection(), previous);
    assert!(matches!(
        p.seek_to_chapter(999),
        Err(Error::UnknownChapter(999))
    ));
    assert!(
        p.set_quality(Quality::Fixed(VideoTrackId::from_index(999)))
            .is_err()
    );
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
    assert!(frame(&mut p).pts.as_micros() >= 749000);
    assert!(p.next_deadline(Default::default()).is_none());
    p.play();
    let end = Instant::now() + Duration::from_secs(3);
    while !p.is_ended() {
        p.prepare_frame(Default::default());
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(!p.is_playing());
    assert_eq!(
        std::iter::from_fn(|| p.event())
            .filter(|e| matches!(e, Event::Ended))
            .count(),
        1
    );
    p.play();
    assert_eq!(frame(&mut p).pts.as_micros(), first.pts.as_micros());
    assert!(!p.is_ended());
}

#[test]
#[ignore = "run `cargo xtask fixtures` first"]
fn subtitles_survive_seek_across_keyframe() {
    let mut p = silent(MAIN);
    // The second line starts at 2 s and continues past the next keyframe at 4 s.
    p.seek(Duration::from_millis(4500)).unwrap();
    let styled = frame(&mut p);
    p.select_subtitle(None).unwrap();
    let plain = frame(&mut p);
    assert_eq!(styled.pts.as_micros(), plain.pts.as_micros());
    match (styled.pixels, plain.pixels) {
        (Pixels::Rgba(a), Pixels::Rgba(b)) => assert!(a != b, "active dialogue missing after seek"),
        _ => panic!(),
    }
}

#[test]
#[ignore = "run `cargo xtask fixtures` first"]
fn host_output_size_and_delay() {
    let mut p = silent(MAIN);
    assert!(matches!(
        p.set_output_size(Some((0, 100))),
        Err(Error::InvalidSize {
            width: 0,
            height: 100
        })
    ));
    p.set_output_size(Some((480, 270))).unwrap();
    assert_eq!(p.output_size(), Some((480, 270)));
    p.seek(Duration::from_secs(1)).unwrap();
    let f = frame(&mut p);
    assert_eq!((f.width, f.height), (480, 270));
    let upload = f.cost.upload_bytes;
    let Pixels::Rgba(styled) = f.pixels else {
        panic!()
    };
    assert_eq!(styled.len(), 480 * 270 * 4);
    assert_eq!(upload, styled.len() as u64);
    p.set_subtitle_delay(Duration::from_secs(5));
    assert_eq!(p.subtitle_delay(), SubtitleDelay::from_millis(5000));
    assert!(p.prepare_frame(Default::default()).is_none());
    p.seek(Duration::from_secs(1)).unwrap();
    let Pixels::Rgba(delayed) = frame(&mut p).pixels else {
        panic!()
    };
    assert!(styled != delayed);
    p.set_output_size(None).unwrap();
    assert_eq!(p.output_size(), None);
    p.seek_to_chapter(0).unwrap();
    assert_eq!(frame(&mut p).width, p.info().video[0].format.width);
}

#[test]
#[ignore = "run `cargo xtask network` for HTTP without Range"]
fn no_range() {
    let Ok(url) = std::env::var("VIDEO_TEST_HLS") else {
        return;
    };
    let mut p = Player::builder(&url).audio(false).open().unwrap();
    assert!(p.info().duration.is_some() && !p.info().seekable);
    assert!(!p.is_seekable());
    assert!(matches!(
        p.seek(Duration::from_secs(1)),
        Err(Error::NotSeekable)
    ));
    assert!(matches!(p.step_backward(), Err(Error::NotSeekable)));
    p.play();
    let first = frame(&mut p);
    p.set_subtitle_delay(SubtitleDelay::from_micros(1_000_000));
    let mut previous = frame(&mut p).pts.as_micros();
    assert!(previous > first.pts.as_micros());
    // Rebuilding the output must resume from the playhead even though
    // the demuxer has read ahead on a non-seekable connection.
    for hdr in [true, false] {
        std::thread::sleep(Duration::from_millis(45));
        p.set_output(None, hdr);
        let next = frame(&mut p);
        assert!(
            (1..125_000).contains(&(next.pts.as_micros() - previous)),
            "output switch gap {previous} -> {}",
            next.pts.as_micros()
        );
        previous = next.pts.as_micros();
    }
    // Continue across the boundary between cached packets and new reads.
    while previous < 2_500_000 {
        let next = frame(&mut p);
        assert!(
            (1..125_000).contains(&(next.pts.as_micros() - previous)),
            "replay gap {previous} -> {}",
            next.pts.as_micros()
        );
        previous = next.pts.as_micros();
    }
}

#[test]
#[ignore = "run `cargo xtask fixtures` first"]
fn late_frames_skip_composition() {
    let mut p = Player::builder("../../fixtures/hls/variant0.m3u8")
        .audio(false)
        .open()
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
#[ignore = "run `cargo xtask fixtures` first"]
fn damaged_packet_does_not_end_playback() {
    let mut p = Player::builder("../../fixtures/hls/damaged.avi")
        .audio(false)
        .open()
        .unwrap();
    let mut warned = false;
    let mut last = 0;
    let end = Instant::now() + Duration::from_secs(5);
    p.play();
    while !p.is_ended() {
        if let Some((_, f)) = p.prepare_frame(Default::default()) {
            last = f.pts.as_micros();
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
#[ignore = "run `cargo xtask fixtures` first"]
fn rapid_seeks_still_play_to_eof() {
    let mut p = silent(MAIN);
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
    while !p.is_ended() {
        if let Some((_, f)) = p.prepare_frame(Default::default()) {
            last_pts = f.pts.as_micros();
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
#[ignore = "run `cargo xtask fixtures` first"]
fn format_matrix() {
    let dir = Path::new("../../fixtures/formats");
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
        let mut p = Player::builder(path.to_str().unwrap())
            .audio(true)
            .open()
            .unwrap_or_else(|e| panic!("{label}: open failed: {e:#}"));
        p.set_volume(0.0);
        let first = frame(&mut p);
        assert!(first.width > 0 && first.height > 0, "{label}: zero size");
        // Seek to ~40% of duration (or 1.5s) and verify a frame arrives near target.
        let dur_us = p.duration().map_or(3_000_000, |d| d.as_micros() as i64);
        let target_us = (dur_us * 2 / 5)
            .max(500_000)
            .min(dur_us.saturating_sub(500_000));
        if p.info().seekable {
            p.seek(Timestamp::from_micros(target_us))
                .unwrap_or_else(|e| panic!("{label}: seek failed: {e:#}"));
            let s = frame(&mut p);
            assert!(
                (s.pts.as_micros() - target_us).abs() < 350_000,
                "{label}: seek target={target_us}, got={}",
                s.pts.as_micros()
            );
        }
        // Seek near end and play cleanly to EOF with zero errors.
        if p.info().seekable && dur_us > 1_000_000 {
            let near_end = dur_us - 600_000;
            p.seek(Timestamp::from_micros(near_end)).unwrap();
        }
        p.play();
        let deadline = Instant::now() + Duration::from_secs(6);
        let mut played = 0u32;
        while !p.is_ended() {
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
            p.info().video.len() + p.info().audio.len() + p.info().subtitles.len(),
            p.info().chapters.len(),
            p.info().duration
        );
    }
}

#[test]
#[ignore = "run `cargo xtask fixtures` first"]
fn controls_and_metadata() {
    // 1. Anamorphic SAR and rotation metadata display_aspect.
    let format = |path| Source::open(path).unwrap().info().video[0].format;
    let anamorphic = format("../../fixtures/formats/anamorphic-16x9.mp4");
    assert!((anamorphic.pixel_aspect - 32.0 / 27.0).abs() < 1e-9);
    assert!((anamorphic.display_aspect().unwrap() - (16.0 / 9.0)).abs() < 0.01);
    let rotated = format("../../fixtures/formats/rotated90.mp4");
    assert!(
        rotated.is_sideways(),
        "expected 90/270 rotation: {rotated:?}"
    );
    assert!((rotated.display_aspect().unwrap() - (9.0 / 16.0)).abs() < 0.01);

    // 2. Multi-track audio + subtitle switching, chapters, frame stepping, and 2x speed.
    let mut p = Player::builder("../../fixtures/formats/multitrack.mkv")
        .audio(true)
        .open()
        .unwrap();
    p.set_volume(0.0);
    assert_eq!(p.info().chapters.len(), 3);
    let audios: Vec<_> = p.info().audio.iter().map(|t| t.id).collect();
    let subs: Vec<_> = p.info().subtitles.iter().map(|t| t.id).collect();
    assert_eq!(audios.len(), 2);
    assert_eq!(subs.len(), 2);

    let f0 = frame(&mut p);
    // Frame step forward twice while paused.
    p.step_forward();
    let f1 = frame(&mut p);
    assert!(
        f1.pts.as_micros() > f0.pts.as_micros(),
        "step_forward: {} <= {}",
        f1.pts.as_micros(),
        f0.pts.as_micros()
    );
    p.step_forward();
    let f2 = frame(&mut p);
    assert!(
        f2.pts.as_micros() > f1.pts.as_micros(),
        "step_forward 2: {} <= {}",
        f2.pts.as_micros(),
        f1.pts.as_micros()
    );
    // Frame step backward.
    p.step_backward().unwrap();
    let fb = frame(&mut p);
    assert!(
        fb.pts.as_micros() < f2.pts.as_micros(),
        "step_backward: {} >= {}",
        fb.pts.as_micros(),
        f2.pts.as_micros()
    );

    // Switch audio track (5.1 AC3 -> stereo Opus) and subtitle track (ASS -> SRT -> Off).
    p.select(
        p.selection()
            .with_audio(Some(audios[1]))
            .with_subtitle(Some(subs[1])),
    )
    .unwrap();
    assert_eq!(p.selection().audio, Some(audios[1]));
    let _ = frame(&mut p);
    p.set_subtitle_delay(SubtitleDelay::from_millis(200));
    // Jump to chapter 2 ("Finale", 4.0s) and play to EOF at 2.0x speed.
    p.seek_to_chapter(2).unwrap();
    let chap_frame = frame(&mut p);
    assert!(
        chap_frame.pts >= Timestamp::from_millis(3_900),
        "chapter 2 pts={}",
        chap_frame.pts
    );
    p.set_speed(2.0);
    assert!((p.speed() - 2.0).abs() < 1e-4);
    let started = Instant::now();
    p.play();
    let deadline = Instant::now() + Duration::from_secs(4);
    while !p.is_ended() {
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
#[ignore = "run `cargo xtask fixtures` first"]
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
        let mut p = Player::builder("../../fixtures/formats/multitrack.mkv")
            .audio(true)
            .open()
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
        while !p.is_ended() && idx < speeds.len() {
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
                        f.pts.as_micros() as f64 / 1e6,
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
        let mut p = Player::builder("../../fixtures/formats/multitrack.mkv")
            .audio(true)
            .open()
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
        while !p.is_ended() || !replayed {
            if p.is_ended() {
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

#[test]
#[ignore = "run `cargo xtask fixtures` first"]
fn step_backward_mid_frame_and_extreme_refresh() {
    let mut p = silent(MAIN);
    // Clearing nonexistent external subtitles should be a no-op.
    p.clear_external_subtitles();
    // Extreme refresh duration must never panic in Predictor or prepare_frame.
    let _ = p.prepare_frame(PresentationTiming {
        predicted: None,
        refresh: Duration::MAX,
    });
    p.seek(Duration::from_secs(1)).unwrap();
    p.play();
    let mut current = frame(&mut p);
    while current.pts.as_micros() < 1_200_000 {
        current = frame(&mut p);
    }
    // Wait past the middle of the current frame, then step backward while playing.
    std::thread::sleep(Duration::from_millis(25));
    p.step_backward().unwrap();
    let prev = frame(&mut p);
    assert!(
        prev.pts.as_micros() < current.pts.as_micros(),
        "step_backward while mid-frame must step backward: {} >= {}",
        prev.pts.as_micros(),
        current.pts.as_micros()
    );
    // Repeated step_backward from paused state must continue moving backward.
    p.step_backward().unwrap();
    let prev2 = frame(&mut p);
    assert!(
        prev2.pts.as_micros() < prev.pts.as_micros(),
        "second step_backward must step backward: {} >= {}",
        prev2.pts.as_micros(),
        prev.pts.as_micros()
    );
}

#[test]
#[ignore = "run `cargo xtask fixtures` first"]
fn subtitle_style_and_bounds_on_srt_and_ass() {
    let srt_path = temp_subtitles("style", "Hello draggable subtitles");

    // 1. ASS track in main10.mkv must ignore SubtitleStyle overrides.
    let mut ass_default = Player::builder("../../fixtures/main10.mkv")
        .audio(false)
        .open()
        .unwrap();
    ass_default.seek(Duration::from_secs(2)).unwrap();
    let f_ass_plain = frame(&mut ass_default);

    let big_top_left = SubtitleStyle::default()
        .with_scale(2.0)
        .with_text(SubtitleColor::rgb(255, 225, 75))
        .with_edge(SubtitleEdge::Outline)
        .with_edge_width(0.01)
        .with_background(SubtitleColor::rgba(0, 0, 0, 128))
        .with_position(Some(SubtitlePosition::Top(0.08)))
        .with_align(SubtitleAlign::CenterAt(0.25))
        .with_bold(true);

    let mut ass_styled = Player::builder("../../fixtures/main10.mkv")
        .audio(false)
        .subtitle_style(big_top_left.clone())
        .open()
        .unwrap();
    assert_eq!(ass_styled.subtitle_style(), Some(big_top_left.clone()));
    ass_styled.seek(Duration::from_secs(2)).unwrap();
    let f_ass_styled = frame(&mut ass_styled);
    if let (Pixels::Rgba(a), Pixels::Rgba(b)) = (&f_ass_plain.pixels, &f_ass_styled.pixels) {
        assert_eq!(a, b, "ASS tracks must keep their author's styles");
    }

    // 2. Plain text SRT sidecar respects builder style, position, CenterAt, bounds, and reset.
    let mut p = silent(MAIN);
    p.set_external_subtitles(&srt_path).unwrap();
    p.seek(Duration::from_secs(1)).unwrap();
    let f_default = frame(&mut p);
    let b_default = f_default
        .subtitle_bounds
        .expect("SRT frame should report subtitle bounds");
    assert!(
        b_default.y > 0.7,
        "default SRT sits near bottom: {b_default:?}"
    );
    assert!(
        (0.0..=1.0).contains(&b_default.x)
            && (0.0..=1.0).contains(&b_default.y)
            && b_default.x + b_default.width <= 1.0001
            && b_default.y + b_default.height <= 1.0001,
        "bounds must be normalized: {b_default:?}"
    );

    // Apply top-left CenterAt + scaled style.
    p.set_subtitle_style(Some(big_top_left.clone()));
    p.seek(Duration::from_secs(1)).unwrap();
    let f_top_left = frame(&mut p);
    let b_top_left = f_top_left
        .subtitle_bounds
        .expect("styled SRT should report bounds");
    assert!(
        b_top_left.y < 0.25,
        "Top(0.08) should place cue near top: {b_top_left:?}"
    );
    let cx = b_top_left.x + b_top_left.width * 0.5;
    assert!(
        (cx - 0.25).abs() < 0.08,
        "CenterAt(0.25) should centre cue near 0.25, got {cx} ({b_top_left:?})"
    );
    assert!(
        b_top_left.height > b_default.height * 1.3,
        "scale=2.0 should enlarge cue height: {b_top_left:?} vs {b_default:?}"
    );

    // Non-finite and extreme inputs must clamp safely without NaN bounds or zero-width collapse.
    let wild = SubtitleStyle::default()
        .with_scale(f32::INFINITY)
        .with_edge_width(f32::NAN)
        .with_position(Some(SubtitlePosition::Bottom(-5.0)))
        .with_align(SubtitleAlign::CenterAt(0.0));
    p.set_subtitle_style(Some(wild));
    p.seek(Duration::from_secs(1)).unwrap();
    let f_wild = frame(&mut p);
    let b_wild = f_wild
        .subtitle_bounds
        .expect("clamped wild style should still render");
    assert!(
        b_wild.x.is_finite() && b_wild.y.is_finite() && b_wild.width > 0.0 && b_wild.height > 0.0,
        "bounds must stay finite and non-empty: {b_wild:?}"
    );

    // Resetting to None restores original style and bounds.
    p.set_subtitle_style(None);
    assert_eq!(p.subtitle_style(), None);
    p.seek(Duration::from_secs(1)).unwrap();
    let f_reset = frame(&mut p);
    assert_eq!(
        f_reset.subtitle_bounds, f_default.subtitle_bounds,
        "resetting to None must restore original bounds"
    );

    // Disabling subtitles clears subtitle_bounds on subsequent frames.
    p.clear_external_subtitles();
    p.select_subtitle(None).unwrap();
    p.seek(Duration::from_secs(1)).unwrap();
    let f_none = frame(&mut p);
    assert_eq!(f_none.subtitle_bounds, None);

    let _ = std::fs::remove_file(&srt_path);
}

/// Poll a paused player until it is idle, returning the last new frame.
fn settle(p: &mut Player) -> Option<Frame> {
    let mut last = None;
    let mut quiet = Instant::now();
    while quiet.elapsed() < QUIET {
        if let Some((_, f)) = p.prepare_frame(Default::default()) {
            last = Some(f);
            quiet = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    last
}

fn ends(p: &mut Player) -> usize {
    std::iter::from_fn(|| p.event())
        .filter(|e| matches!(e, Event::Ended))
        .count()
}

#[test]
#[ignore = "run `cargo xtask fixtures` first"]
fn seeking_to_the_end_shows_the_last_picture() {
    let mut p = silent(SMALL);
    p.select_subtitle(None).unwrap();
    frame(&mut p);
    let duration = p.duration().unwrap();
    p.seek(duration).unwrap();
    let last = settle(&mut p).expect("a picture at the end");
    let gap = duration.as_micros() as i64 - last.pts.as_micros();
    assert!(
        (0..100_000).contains(&gap),
        "{:?} at {duration:?}",
        last.pts
    );
    // The playhead stays where the host put it, and playback is over.
    assert_eq!(p.position(), Timestamp::from(duration));
    assert!(p.is_ended() && !p.is_playing());
    assert_eq!(ends(&mut p), 1);
    // Changing how the last picture looks does not end playback again.
    p.set_output_size(Some((320, 180))).unwrap();
    let resized = settle(&mut p).expect("a redraw at the end");
    assert_eq!((resized.pts, resized.width), (last.pts, 320));
    assert!(p.is_ended());
    assert_eq!(ends(&mut p), 0);
    // Playing rewinds, even while the last picture is still being redrawn.
    p.set_output_size(None).unwrap();
    assert!(p.is_ended());
    p.play();
    assert_eq!(frame(&mut p).pts, Timestamp::ZERO);
    assert!(p.is_playing() && !p.is_ended());
}

#[test]
#[ignore = "run `cargo xtask fixtures` first"]
fn step_backward_visits_every_frame() {
    // 24 fps up to 2 s, and 8 fps with B-frames after that.
    let mut p = silent("../../fixtures/thumbnail.mp4");
    p.seek(Duration::from_millis(1_500)).unwrap();
    let mut forward = vec![frame(&mut p).pts];
    while forward.last().unwrap().as_micros() < 3_000_000 {
        p.step_forward();
        forward.push(frame(&mut p).pts);
    }
    forward.pop();
    let backward = forward.iter().map(|_| {
        p.step_backward().unwrap();
        frame(&mut p).pts
    });
    let mut backward: Vec<_> = backward.collect();
    backward.reverse();
    assert_eq!(backward, forward);
    // Playing resumes from the picture on screen.
    p.play();
    assert_eq!(frame(&mut p).pts, forward[0]);
    assert!(frame(&mut p).pts > forward[0]);
    // Steps add up when the first picture has not arrived yet.
    p.pause();
    p.seek(Duration::from_secs(1)).unwrap();
    let start = frame(&mut p).pts.as_micros();
    for _ in 0..3 {
        p.step_backward().unwrap();
    }
    let moved = start - frame(&mut p).pts.as_micros();
    assert!((124_000..126_000).contains(&moved), "{moved}");
}

#[test]
#[ignore = "run `cargo xtask fixtures` first"]
fn step_backward_crosses_hls_segments() {
    let mut p = silent("../../fixtures/hls/master.m3u8");
    let variant = p.selection().video;
    p.set_quality(Quality::Fixed(variant)).unwrap();
    // Segments start at whole seconds, slightly before their first timestamp.
    p.seek(Duration::from_secs(3)).unwrap();
    let mut previous = frame(&mut p).pts.as_micros();
    for _ in 0..3 {
        p.step_backward().unwrap();
        let pts = frame(&mut p).pts.as_micros();
        assert!((41_000..43_000).contains(&(previous - pts)), "{pts}");
        previous = pts;
    }
}

#[test]
#[ignore = "run `cargo xtask fixtures` first"]
fn untagged_sd_video_is_bt601() {
    let f = frame(&mut silent("../../fixtures/sd-bars.mkv"));
    let (width, pixels) = (f.width as usize, rgba(f));
    // The second to fourth of seven bars.
    for (bar, expected) in [(1, [192, 192, 0]), (2, [0, 192, 192]), (3, [0, 192, 0])] {
        let offset = (60 * width + bar * width / 7 + 20) * 4;
        let color = &pixels[offset..][..3];
        assert!(
            color.iter().zip(expected).all(|(&a, b)| a.abs_diff(b) <= 6),
            "bar {bar}: {color:?}"
        );
    }
}

#[test]
#[ignore = "run `cargo xtask fixtures` first"]
fn paused_track_changes_keep_the_picture() {
    let mut p = silent(SMALL);
    let subtitle = p.selection().subtitle;
    for i in 0..6 {
        p.seek(Duration::from_millis(500 + 300 * i)).unwrap();
        p.play();
        let shown = frame(&mut p);
        // Pause somewhere inside the picture.
        std::thread::sleep(Duration::from_millis(20));
        p.pause();
        let track = subtitle.filter(|_| p.selection().subtitle.is_none());
        p.select_subtitle(track).unwrap();
        assert_eq!(frame(&mut p).pts, shown.pts);
    }
}

#[test]
#[ignore = "run `cargo xtask fixtures` first"]
fn paused_pictures_follow_the_render_settings() {
    let mut p = silent(SMALL);
    p.seek(Duration::from_secs(1)).unwrap();
    let before = settle(&mut p).unwrap();
    assert_ne!(before.width, 320);
    // Only the latest of a burst of changes has to be drawn.
    for width in (300..=320).rev().step_by(2).chain([320]) {
        p.set_output_size(Some((width, 180))).unwrap();
        p.prepare_frame(Default::default());
    }
    let resized = settle(&mut p).expect("a redraw at the new size");
    assert_eq!((resized.width, resized.height), (320, 180));
    assert_eq!(resized.pts, before.pts);
    let subtitled = rgba(resized);
    p.set_subtitle_delay(Duration::from_secs(5));
    let delayed = settle(&mut p).expect("a redraw without the delayed cue");
    assert_eq!(delayed.pts, before.pts);
    assert!(rgba(delayed) != subtitled);
    // Nothing changed, so there is nothing to draw.
    p.set_subtitle_delay(Duration::from_secs(5));
    p.set_output_size(Some((320, 180))).unwrap();
    assert!(settle(&mut p).is_none());
    assert!(!p.is_playing());
}

#[test]
#[ignore = "run `cargo xtask fixtures` first"]
fn cues_survive_seeking_at_a_high_bitrate() {
    // The 30 seconds before the target hold more than the 64 MiB that the
    // player is willing to scan, so it has to favor the cues nearest to it.
    let mut p = silent("../../fixtures/high-bitrate.mkv");
    p.seek(Duration::from_millis(8_500)).unwrap();
    let f = frame(&mut p);
    assert!(f.subtitle_bounds.is_some(), "cue missing at {:?}", f.pts);
}

#[test]
#[ignore = "requires an active audio output and `cargo xtask fixtures`"]
fn audio_after_the_last_picture_plays_out() {
    let mut p = Player::open("../../fixtures/audio-tail.mkv").unwrap();
    p.set_volume(0.0);
    p.play();
    let start = Instant::now();
    while !p.is_ended() {
        p.prepare_frame(Default::default());
        assert!(start.elapsed() < Duration::from_secs(6));
        std::thread::sleep(Duration::from_millis(2));
    }
    if p.stats().audio_clock_frames == 0 {
        eprintln!("skipped, no audio output");
        return;
    }
    let position = p.position().as_secs_f64();
    assert!((1.9..2.3).contains(&position), "ended at {position}");
}

#[test]
#[ignore = "run `cargo xtask fixtures` first"]
fn external_subtitles_survive_seeks_and_reload() {
    let path = temp_subtitles("reload", "First version");
    let mut p = silent(SMALL);
    p.set_external_subtitles(&path).unwrap();
    p.seek(Duration::from_secs(1)).unwrap();
    let first = frame(&mut p).subtitle_bounds.expect("cue");
    p.seek(Duration::from_secs(3)).unwrap();
    assert_eq!(frame(&mut p).subtitle_bounds, Some(first));
    // Setting the same path again picks up a changed file.
    std::fs::write(&path, cue("A second and much longer version")).unwrap();
    p.set_external_subtitles(&path).unwrap();
    let second = frame(&mut p).subtitle_bounds.expect("reloaded cue");
    assert!(second.width > first.width, "{second:?} vs {first:?}");
    std::fs::remove_file(&path).unwrap();
}

fn cue(text: &str) -> String {
    format!("1\n00:00:00,000 --> 00:00:05,000\n{text}\n")
}

fn temp_subtitles(name: &str, text: &str) -> PathBuf {
    // A colon must not make FFmpeg mistake the path for a URL.
    let name = format!("videox:{name}-{}.srt", std::process::id());
    let path = std::env::temp_dir().join(name);
    std::fs::write(&path, cue(text)).unwrap();
    path
}
