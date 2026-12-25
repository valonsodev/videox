use super::*;

fn open(path: &str) -> Player {
    Player::builder(path).audio(false).open().unwrap()
}

#[test]
fn players_can_open_on_a_loader_thread() {
    fn assert_send<T: Send>() {}
    assert_send::<Player>();
}

#[test]
fn a_quality_change_keeps_the_language() {
    let track = |index, language: &str, bitrate| videox_core::AudioTrack {
        id: AudioTrackId::from_index(index),
        codec: "aac".into(),
        language: (!language.is_empty()).then(|| language.into()),
        title: None,
        bitrate,
        is_default: false,
        is_forced: false,
        format: Default::default(),
    };
    let (low, high) = (Some(1), Some(2));
    let info = MediaInfo {
        audio: vec![
            track(0, "eng", low),
            track(1, "spa", low),
            track(2, "eng", high),
            track(3, "spa", high),
            track(4, "fra", low),
        ],
        ..Default::default()
    };
    let pick = |from, bitrate| rendition(&info, AudioTrackId::from_index(from), bitrate).index();
    assert_eq!(
        [pick(0, 2), pick(1, 2), pick(2, 1), pick(3, 1)],
        [2, 3, 0, 1]
    );
    assert_eq!(pick(1, 1), 1, "already part of the variant");
    assert_eq!(pick(4, 2), 2, "the variant lacks the language");
    assert_eq!(pick(1, 3), 1, "the variant has no renditions");
}

#[test]
#[ignore = "run `cargo xtask fixtures` first"]
fn fatal_error_freezes_the_clock_until_restart() {
    let mut p = open("../../fixtures/main10.mkv");
    p.play();
    let (tx, rx) = bounded(1);
    p.messages = rx;
    tx.send(Message::Error(PlaybackError::WorkerStopped))
        .unwrap();
    assert!(p.prepare_frame(Default::default()).is_none());
    assert!(matches!(
        p.event(),
        Some(Event::Error(PlaybackError::WorkerStopped))
    ));
    let stopped = p.position();
    p.play();
    p.step_forward();
    assert!(!p.is_playing() && !p.is_ended() && !p.state.step_pending());
    assert_eq!(p.position(), stopped);
    assert!(p.next_deadline(Default::default()).is_none());
    p.seek(Duration::ZERO).unwrap();
    p.play();
    assert!(p.is_playing());
}

#[test]
#[ignore = "run `cargo xtask fixtures` first"]
fn audio_can_be_selected_after_opening_silently() {
    let mut p = open("../../fixtures/main10.mkv");
    assert!(p.selection.audio.is_none());
    let audio = p.info.audio[0].id;
    p.select_audio(Some(audio)).unwrap();
    assert_eq!(p.selection.audio, Some(audio));
    assert!(matches!(p.output, Output::Closed { retry_at } if retry_at <= Instant::now()));
}

#[test]
#[ignore = "requires an active audio output and `cargo xtask fixtures`"]
fn recover_audio_device() {
    if std::env::var_os("VIDEO_TEST_AUDIO").is_none() {
        return;
    }
    let mut p = Player::open("../../fixtures/main10.mkv").unwrap();
    p.set_volume(0.);
    p.play();
    let end = Instant::now() + Duration::from_secs(10);
    let mut failed = false;
    while Instant::now() < end {
        p.prepare_frame(Default::default());
        if !failed && p.stats().audio_clock {
            p.sound.failed.store(true, Ordering::Release);
            failed = true;
        } else if failed && p.stats().audio_clock && p.sound.generation.load(Ordering::Acquire) > 1
        {
            assert_eq!(p.volume(), 0.);
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("no audio clock recovery, failure injected={failed}");
}
