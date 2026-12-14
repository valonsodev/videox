# Playback

## Controls and timing

Use `play`, `pause`, `seek`, `position`, `set_volume`, `set_speed`, and `chapter` to control playback. `seek` accepts a `Duration` or a signed `Timestamp` and clamps to the container duration. `position()` returns a nonnegative `Timestamp`. Frame timestamps (`FrameLease.pts`) and chapter start times stay in plain `i64` microseconds. Use `SubtitleDelay` for signed subtitle offsets, clamped to plus or minus 24 hours. `set_speed` clamps finite rates to 0.25 through 4.0 and ignores nonfinite values.

Both stepping methods pause playback. `step_forward` advances by one decoded video frame. Calling `play()` or restarting playback cancels a pending step. `step_backward` seeks back by an estimated frame duration, so it needs a seekable source and can miss the previous frame on variable-rate streams.

The playback clock follows CPAL's predicted audio playback timestamp and falls back to monotonic time when audio is disabled or unavailable. `PlayerBuilder::audio(false)` skips initial audio track selection and audio device opening. Calling `select_audio(Some(id))` or `select(selection)` with an audio track later lets the player open the default audio output asynchronously during playback. When CPAL reports a lost output device, the player switches to the monotonic clock and retries the default audio output in the background. Recovery can rebuffer. The audio resampler tracks changes in decoded sample format, rate, and channel layout.

## Tracks and subtitles

Import `MediaInfoExt` to list tracks by kind. Each iterator yields `(TypedId, &Track)` in container order.

```rust
use wgpu_video::MediaInfoExt;

let second = player.info().audio_tracks().nth(1).map(|(id, _)| id);
if let Some(id) = second {
    player.select_audio(Some(id))?;
}
player.select_subtitle(None)?;
```

Pass `None` to `select_audio` for silent playback or to `select_subtitle` to turn off embedded subtitles. To update multiple tracks in one reconfiguration, edit the `Selection` returned by `selection()` and pass it to `select`.

Embedded fonts are passed to `libass`. `set_subtitle_delay` applies to subsequent renders and leaves already queued frames unchanged. Changing the subtitle track or external file reconfigures the video decoder. `set_external_subtitles` loads a local file up to 32 MiB and clears the embedded subtitle selection. Call `clear_external_subtitles` to remove it. The video decoder also composites bitmap subtitle tracks. When seeking in a local Matroska file, the demuxer scans up to 30 seconds of earlier packets (capped at 64 MiB or 8,192 packets) to restore active cues. Cues starting outside that window can be missed.

## Orientation

Normal playback renders coded pixels without baking stream rotation into the frame. Inspect `Track::rotation` and `Track::display_aspect()` from `player.info()` for the selected video track, and apply rotation and display aspect ratio in your host renderer.

## HTTP and HLS

Build request headers with `Headers::new().with("Authorization", value)?` and pass them to `Player::builder(url).headers(headers).open()?`. FFmpeg also sends those headers when fetching HLS playlists and media segments. Check where playlists point before attaching credentials. `Debug` on `Location` and `Headers` redacts URL credentials, query strings, fragments, and header values.

`variants()` returns video tracks that advertise a bitrate. Pass `Quality::Fixed(variant.track)` to lock a rendition or keep the default `Quality::Auto`. Automatic selection uses bytes and time measured between keyframes, buffered duration, and three consecutive observations before upgrading. Seekable sources restart at the current position on track changes. Live streams keep decoding the current playlist until a keyframe arrives on the requested variant, drain buffered video, and then swap decoders. Live windows and unaligned playlists can still cause brief discontinuities. Plain HTTP files need range-request support from the server to seek even when duration is known.

## Replacing a device

After GPU device loss, recreate the host device and pass it to `set_output(device, hdr)`. Replacing the output discards textures tied to the old device. On non-seekable inputs, the demux worker keeps reference-counted clones of up to 1,024 compressed packets within a 32 MiB payload cap, without copying packet bytes. The new decoder replays from a retained keyframe and skips pictures before the playhead. If that keyframe was already evicted, playback resumes at the next incoming keyframe.

## Color and HDR

SDR GPU frames use sRGB-encoded `Rgba8Unorm`. Enable `Player::builder(url).hdr(true)` only when your presentation surface uses BT.2100 PQ. GPU frames then render as PQ-encoded `Rgba16Float`. If playback falls back to software RGBA (`Pixels::Rgba`), present the frame as SDR. Display configuration remains owned by the host.

## Frame selection, queues, and cancellation

When frame duration and scaled refresh period differ by at most 1 ms, the scheduler picks the closest frame with up to 1.5 ms of dead-band hysteresis around the midpoint so jitter does not cause alternating repeats and drops. For other ratios it picks the latest frame due at the predicted display time.

Compressed packet queues enforce byte, duration, and packet bounds. When one track is starved, the demuxer can read ahead up to 8 seconds for seekable inputs or 3 seconds for live inputs, bounded by 32 MiB and 512 packets per queue. Up to 4 decoded frames wait in the player channel. Rapid seeks and track changes overwrite a single pending job slot and cancel active decode work so superseded requests never pile up. Demux cancellation uses an independent `Interrupt` atomic flag so blocking FFmpeg reads abort without sharing `AVFormatContext`. Hosts can keep showing an older imported texture across a seek until the new frame arrives.

## Diagnostics and fallbacks

Drain `player.event()` after each `prepare_frame` call. A warning can accompany a recoverable fallback, and `Event::DecodePath` reports decode path changes. Fatal failures pause playback and emit `Event::Error(PlaybackError)` with variants `Setup`, `Input`, `Video`, and `WorkerStopped`. The first three carry the underlying `MediaError`, including `is_invalid_data()`. After `Event::Error`, the failed pipeline stays paused, and `play()` and `step_forward()` do nothing until a new pipeline starts (such as after a seek on a seekable source or reopening the player).

`stats()` reports the active `DecoderKind`, `DecodePath`, audio clock status, frame counts, transfer byte totals, and presentation timing error. `skipped_before_render` counts late frames dropped before color conversion and subtitle composition and is included in `dropped`. Workers skip isolated FFmpeg invalid-data packets and escalate after 16 consecutive failures. Zero host pixel copies (`DecodePath::Hardware`) happen only when hardware decode and GPU surface interop are supported for that device and codec. Hardware decode can download to host memory (`DecodePath::HardwareDownload`), and software decode can upload to the GPU renderer (`DecodePath::SoftwareGpu`) or output CPU RGBA8 (`DecodePath::Software`).
