use std::path::PathBuf;
use wgpu_video_native::{Kind, Pixels, Source};

fn fixture(name: &str) -> String {
    PathBuf::from("../../fixtures")
        .join(name)
        .to_string_lossy()
        .into_owned()
}

#[test]
fn open_rejects_interior_nul_without_panicking() {
    let err = Source::open("bad\0url.mkv").err().expect("expected Err");
    assert!(!err.to_string().is_empty());
}

#[test]
#[ignore = "generate test media as described in docs/build.md"]
fn interrupt_weak_handle_safe_after_drop_and_pre_open() {
    // Dropped source: Weak interrupt is a safe no-op.
    let intr = {
        let src = Source::open(&fixture("main10.mkv")).unwrap();
        src.interrupt()
    };
    intr.set(true);
    intr.set(false);

    // Pre-open interrupt registered before open/probe.
    let res = Source::open_interruptible(&fixture("main10.mkv"), None, |i| {
        i.set(true);
    });
    assert!(res.is_err(), "pre-aborted open should fail");
}

#[test]
#[ignore = "generate test media as described in docs/build.md"]
fn metadata_hdr_main10_rotated_embedded_hls() {
    // 10-bit HEVC + audio + ASS subtitle + TTF attachment + chapters
    let src = Source::open(&fixture("main10.mkv")).unwrap();
    let info = src.info();
    assert!(info.seekable);
    assert!(info.duration.is_some());
    let vid = info.tracks.iter().find(|t| t.kind == Kind::Video).unwrap();
    assert_eq!(vid.depth, 10);
    assert!(vid.width > 0 && vid.height > 0);
    assert!(vid.display_aspect().unwrap() > 0.0);
    assert!(info.first(Kind::Audio).is_some());
    assert!(info.first(Kind::Subtitle).is_some());
    assert!(
        info.tracks
            .iter()
            .any(|t| t.kind == Kind::Attachment && t.codec == "ttf")
    );
    assert_eq!(info.chapters.len(), 2);
    assert_eq!(info.chapters[0].title, "Intro");
    assert_eq!(info.chapters[1].title, "Details");

    // HDR10 color metadata
    let hdr = Source::open(&fixture("hdr.mkv")).unwrap();
    let hdr_info = hdr.info();
    let hdr_vid = hdr_info
        .tracks
        .iter()
        .find(|t| t.kind == Kind::Video)
        .unwrap();
    assert_eq!(hdr_vid.depth, 10);
    assert!(hdr_vid.transfer > 0, "expected HDR transfer characteristic");
    assert!(hdr_vid.primaries > 0, "expected HDR color primaries");

    // Rotated MP4 display matrix + non-square SAR (160x120, SAR 4:3 -> 16:9 -> rotated 9:16)
    let rot = Source::open(&fixture("thumbnail-rotated.mp4")).unwrap();
    let rot_info = rot.info();
    let rot_vid = rot_info
        .tracks
        .iter()
        .find(|t| t.kind == Kind::Video)
        .unwrap();
    assert_eq!((rot_vid.width, rot_vid.height), (160, 120));
    assert_eq!((rot_vid.sar_num, rot_vid.sar_den), (4, 3));
    assert_ne!(rot_vid.rotation % 180, 0, "expected 90/270 rotation");
    let disp = rot_vid.display_aspect().unwrap();
    assert!(
        (disp - 9.0 / 16.0).abs() < 1e-4,
        "unexpected display_aspect {disp}"
    );

    // Multi-track preview MKV (h264 + mjpeg)
    let emb = Source::open(&fixture("thumbnail-embedded.mkv")).unwrap();
    let emb_info = emb.info();
    let emb_videos: Vec<_> = emb_info
        .tracks
        .iter()
        .filter(|t| t.kind == Kind::Video)
        .collect();
    assert_eq!(emb_videos.len(), 2);
    assert!(emb_videos.iter().any(|t| t.codec == "mjpeg"));

    // HLS master playlist: seekability + variant_bitrate parsing + select/enable
    let hls_path = fixture("hls/master.m3u8");
    {
        let mut hls = Source::open(&hls_path).unwrap();
        let hls_info = hls.info();
        assert_eq!(hls_info.format, "hls");
        assert!(hls_info.seekable, "HLS VOD should be seekable via duration");
        let variants: Vec<_> = hls_info
            .tracks
            .iter()
            .filter(|t| t.kind == Kind::Video)
            .collect();
        assert!(variants.len() >= 2, "expected >=2 HLS video variants");
        assert!(
            variants.iter().any(|v| v.bitrate > 0),
            "expected parsed variant_bitrate > 0"
        );
        hls.select(variants[0].id, -1, -1);
        hls.enable(variants[1].id);
        let pkt = hls.read().unwrap().expect("expected HLS packet");
        assert!(pkt.size > 0);
    }
}

#[test]
#[ignore = "generate test media as described in docs/build.md"]
fn packet_clone_send_decode_and_sidecar_subtitles() {
    let mut src = Source::open(&fixture("main10.mkv")).unwrap();
    let info = src.info();
    let v_id = info.first(Kind::Video).unwrap();
    src.select(v_id, -1, -1);

    // Decode with sidecar ASS subtitles (exercises reusable AvPacket loop in with_subtitles).
    let mut dec = src
        .with_subtitles(v_id, &fixture("test.ass"), None)
        .unwrap();

    // Read packets, clone them, drop originals, decode the clones on a worker.
    let mut cloned = Vec::new();
    for _ in 0..40 {
        let Some(pkt) = src.read().unwrap() else {
            break;
        };
        if pkt.stream != v_id {
            continue;
        }
        let copy = pkt.try_clone().expect("av_packet_clone succeeded");
        assert_eq!(copy.stream, pkt.stream);
        assert_eq!(copy.size, pkt.size);
        assert_eq!(copy.duration, pkt.duration);
        assert_eq!(copy.key, pkt.key);
        assert_eq!(copy.pts, pkt.pts);
        assert_eq!(copy.position(), pkt.position());
        // Drop original `pkt` before using `copy`.
        drop(pkt);
        cloned.push(copy);
    }
    assert!(!cloned.is_empty());

    let rendered = std::thread::spawn(move || {
        for mut pkt in cloned {
            dec.send(Some(&mut pkt)).unwrap();
            if let Some(_pts) = dec.receive().unwrap() {
                let frame = dec.render(false, 0).unwrap();
                let Pixels::Rgba(buf) = frame.pixels else {
                    panic!("expected CPU RGBA pixels");
                };
                assert_eq!(buf.len(), (frame.width * frame.height * 4) as usize);
                return true;
            }
        }
        false
    })
    .join()
    .unwrap();
    assert!(
        rendered,
        "expected at least one decoded frame from cloned packets"
    );
}

#[test]
#[ignore = "generate test media as described in docs/build.md"]
fn loop_eof_reset_io_and_backward_seek() {
    let mut src = Source::open(&fixture("main10.mkv")).unwrap();
    let mut count = 0usize;
    while src.read().unwrap().is_some() {
        count += 1;
    }
    assert!(count > 0);
    src.reset_io();
    src.seek(0).unwrap();
    let after = src.read().unwrap().expect("expected packet after seek(0)");
    assert!(after.size > 0);
}

#[test]
#[ignore = "generate test media as described in docs/build.md"]
fn audio_decode_and_thumbnail_hold_render() {
    // Verify audio rate overflow rejection and safe f32 audio decoding.
    let mut src = Source::open(&fixture("main10.mkv")).unwrap();
    let info = src.info();
    let a_id = info.first(Kind::Audio).unwrap();
    assert!(src.audio(a_id, 0, 2).is_err());
    assert!(src.audio(a_id, 48_000, 0).is_err());
    assert!(src.audio(a_id, u32::MAX, 2).is_err());

    src.select(-1, a_id, -1);
    let mut adec = src.audio(a_id, 48_000, 2).unwrap();
    let mut got_audio = false;
    while let Some(mut pkt) = src.read().unwrap() {
        if pkt.stream != a_id {
            continue;
        }
        adec.send(Some(&mut pkt)).unwrap();
        if adec.receive().unwrap().is_some() {
            let (_pts, samples) = adec.audio().unwrap();
            assert!(!samples.is_empty());
            assert_eq!(samples.len() % 2, 0);
            got_audio = true;
            break;
        }
    }
    assert!(got_audio, "expected at least one decoded audio frame");

    // Verify ThumbnailVideo hold + rotated RGBA render + SwapGuard restoration.
    let mut rot = Source::open(&fixture("thumbnail-rotated.mp4")).unwrap();
    let v_id = rot.info().first(Kind::Video).unwrap();
    rot.select(v_id, -1, -1);
    assert!(rot.thumbnail_video(v_id, None, 0).is_err());
    let mut thumb = rot.thumbnail_video(v_id, None, 1).unwrap();
    let mut held = false;
    while let Some(mut pkt) = rot.read().unwrap() {
        if pkt.stream != v_id {
            continue;
        }
        thumb.send(Some(&mut pkt)).unwrap();
        if thumb.receive().unwrap().is_some() {
            thumb.hold().unwrap();
            held = true;
            break;
        }
    }
    if !held {
        thumb.send(None).unwrap();
        if thumb.receive().unwrap().is_some() {
            thumb.hold().unwrap();
            held = true;
        }
    }
    assert!(held, "expected a decoded thumbnail picture");
    // Render twice to verify SwapGuard restores the held picture cleanly.
    for _ in 0..2 {
        let frame = thumb.render((90, 160)).unwrap();
        let Pixels::Rgba(buf) = frame.pixels else {
            panic!("expected CPU RGBA thumbnail");
        };
        assert_eq!((frame.width, frame.height), (90, 160));
        assert_eq!(buf.len(), 90 * 160 * 4);
    }
}
