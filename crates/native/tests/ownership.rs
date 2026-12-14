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
        if pkt.stream() != v_id {
            continue;
        }
        let copy = pkt.try_clone().expect("av_packet_clone succeeded");
        assert_eq!(copy.stream(), pkt.stream());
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
        for pkt in cloned {
            dec.send(Some(&pkt)).unwrap();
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
    while let Some(pkt) = src.read().unwrap() {
        if pkt.stream() != a_id {
            continue;
        }
        adec.send(Some(&pkt)).unwrap();
        if let Some((_pts, samples)) = adec.receive().unwrap() {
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
    while let Some(pkt) = rot.read().unwrap() {
        if pkt.stream() != v_id {
            continue;
        }
        thumb.send(Some(&pkt)).unwrap();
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
    // Invalid sizes are rejected without losing the held picture.
    assert!(thumb.render((0, 160)).is_err());
    assert!(thumb.render((16_385, 160)).is_err());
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

#[test]
#[ignore = "generate test media as described in docs/build.md"]
fn typed_decoders_reject_mismatched_and_foreign_packets() {
    let mut src = Source::open(&fixture("main10.mkv")).unwrap();
    let info = src.info();
    let v_id = info.first(Kind::Video).unwrap();
    let a_id = info.first(Kind::Audio).unwrap();
    let s_id = info.first(Kind::Subtitle).unwrap();
    src.select(v_id, a_id, s_id);
    let mut video = src.video(v_id, s_id, None).unwrap();
    let mut audio = src.audio(a_id, 48_000, 2).unwrap();
    let mut thumb = src.thumbnail_video(v_id, None, 1).unwrap();

    let mut by_stream = std::collections::HashMap::new();
    while by_stream.len() < 3 {
        let pkt = src
            .read()
            .unwrap()
            .expect("expected video, audio and subtitle packets");
        by_stream.entry(pkt.stream()).or_insert(pkt);
    }
    let v_pkt = by_stream.remove(&v_id).unwrap();
    let a_pkt = by_stream.remove(&a_id).unwrap();
    let s_pkt = by_stream.remove(&s_id).unwrap();

    assert!(video.is_subtitle(&s_pkt));
    assert!(!video.is_subtitle(&v_pkt));
    assert!(video.send_subtitle(&v_pkt).is_err());
    assert!(video.send(Some(&a_pkt)).is_err());
    assert!(audio.send(Some(&v_pkt)).is_err());
    assert!(thumb.send(Some(&a_pkt)).is_err());
    assert!(thumb.send(Some(&s_pkt)).is_err());
    let cloned = v_pkt.try_clone().unwrap();
    assert_eq!(cloned.stream(), v_id);
    assert!(audio.send(Some(&cloned)).is_err());
    video.send(Some(&cloned)).unwrap();
    thumb.send(Some(&cloned)).unwrap();
    video.send_subtitle(&s_pkt).unwrap();
    audio.send(Some(&a_pkt)).unwrap();

    // Packets and decoders of another source with the same layout are foreign.
    let mut other = Source::open(&fixture("main10.mkv")).unwrap();
    other.select(v_id, a_id, s_id);
    let mut foreign_video = other.video(v_id, s_id, None).unwrap();
    let mut foreign_audio = other.audio(a_id, 48_000, 2).unwrap();
    let mut foreign_thumb = other.thumbnail_video(v_id, None, 1).unwrap();
    let foreign_pkt = v_pkt.try_clone().unwrap();
    assert!(foreign_video.send(Some(&foreign_pkt)).is_err());
    assert!(foreign_audio.send(Some(&a_pkt)).is_err());
    assert!(foreign_thumb.send(Some(&foreign_pkt)).is_err());
    assert!(!foreign_video.is_subtitle(&s_pkt));
    assert!(foreign_video.send_subtitle(&s_pkt).is_err());
    assert!(other.seek_video(&mut video, 0).is_err());
    other.seek_video(&mut foreign_video, 0).unwrap();
    src.seek_video(&mut video, 0).unwrap();

    // Flushing keeps the decoders usable and resets cached frame duration.
    video.flush();
    assert_eq!(video.frame_duration(), 0);
    audio.flush();
    thumb.flush();
    video.send(Some(&v_pkt)).unwrap();
}

#[test]
#[ignore = "generate test media as described in docs/build.md"]
fn sidecar_subtitles_reject_embedded_packets_and_survive_flush() {
    let mut src = Source::open(&fixture("main10.mkv")).unwrap();
    let info = src.info();
    let v_id = info.first(Kind::Video).unwrap();
    let s_id = info.first(Kind::Subtitle).unwrap();
    src.select(v_id, -1, s_id);
    let mut dec = src
        .with_subtitles(v_id, &fixture("test.ass"), None)
        .unwrap();
    let mut rendered = false;
    loop {
        let pkt = src.read().unwrap();
        match pkt.as_ref() {
            Some(p) if p.stream() == s_id => {
                assert!(!dec.is_subtitle(p));
                assert!(dec.send_subtitle(p).is_err());
                continue;
            }
            Some(p) if p.stream() != v_id => continue,
            p => dec.send(p).unwrap(),
        }
        if dec.receive().unwrap().is_some() {
            dec.render(false, 0).unwrap();
            rendered = true;
            break;
        }
        if pkt.is_none() {
            break;
        }
    }
    assert!(rendered);
    dec.flush();
    assert_eq!(dec.frame_duration(), 0);
    src.seek_video(&mut dec, 0).unwrap();
}

#[test]
#[ignore = "generate test media as described in docs/build.md"]
fn invalid_render_size_preserves_decoded_frame_and_flush_clears_duration() {
    let mut src = Source::open(&fixture("hdr.mkv")).unwrap();
    let v_id = src.info().first(Kind::Video).unwrap();
    src.select(v_id, -1, -1);
    let mut dec = src.video(v_id, -1, None).unwrap();

    let mut received = false;
    loop {
        let pkt = src.read().unwrap();
        match pkt.as_ref() {
            Some(p) if p.stream() != v_id => continue,
            p => dec.send(p).unwrap(),
        }
        if dec.receive().unwrap().is_some() {
            received = true;
            break;
        }
        if pkt.is_none() {
            break;
        }
    }
    assert!(received, "expected a decoded HDR frame");

    // Invalid explicit dimensions must not discard the valid decoded picture.
    assert!(dec.render_at(true, 0, Some((0, 180))).is_err());
    assert!(dec.render_at(false, 0, Some((320, 0))).is_err());
    assert!(dec.render_at(true, 0, Some((16_385, 180))).is_err());

    // Subsequent resized render of the same decoded picture succeeds cleanly.
    let frame = dec.render_at(true, 0, Some((320, 180))).unwrap();
    let Pixels::Rgba(buf) = frame.pixels else {
        panic!("expected CPU RGBA fallback pixels");
    };
    assert_eq!((frame.width, frame.height), (320, 180));
    assert_eq!(buf.len(), 320 * 180 * 4);

    // Rendering again without receiving another frame must fail.
    assert!(dec.render(false, 0).is_err());

    // Flushing resets cached frame duration metadata.
    dec.flush();
    assert_eq!(dec.frame_duration(), 0);
}
