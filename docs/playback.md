# Playback

## Controls and timing

Use `play` and `pause` to control playback, `chapter` to jump between chapters, and `set_volume` to adjust the volume.

| Method | Values |
| --- | --- |
| `seek` | `Duration` or signed `Timestamp`, clamped to the container duration |
| `position()` | A nonnegative `Timestamp` |
| `set_subtitle_delay` | Signed `SubtitleDelay`, limited to 24 hours in either direction |
| `set_speed` | Finite rates clamped to 0.25–4.0. Nonfinite values are ignored. |

`FrameLease.pts` and chapter start times use `i64` microseconds.

Both stepping methods pause playback. `step_forward` advances by one decoded video frame. Calling `play()` or restarting playback cancels a pending step. `step_backward` seeks back by an estimated frame duration, so it needs a seekable source and can miss the previous frame on variable-rate streams.

Playback follows CPAL's predicted audio timestamp. When audio is off or unavailable, the player uses a monotonic clock. If you lose the audio device, the player retries the default output in the background. Playback may briefly rebuffer when audio returns.

Use `PlayerBuilder::audio(false)` to start without opening an audio device. Later, call `select_audio(Some(id))` or pass an audio track to `select(selection)` to open the default output asynchronously. The resampler adapts to changes in sample format, rate, and channel layout.

## Tracks and subtitles

Import `MediaInfoExt` to list tracks by kind. Each iterator yields `(TypedId, &Track)` in container order.

```rust
use videox::MediaInfoExt;

let second = player.info().audio_tracks().nth(1).map(|(id, _)| id);
if let Some(id) = second {
    player.select_audio(Some(id))?;
}
player.select_subtitle(None)?;
```

Pass `None` to `select_audio` for silent playback or to `select_subtitle` to turn off embedded subtitles. To update multiple tracks in one reconfiguration, edit the `Selection` returned by `selection()` and pass it to `select`.

The video decoder composites bitmap subtitles and uses `libass` with embedded fonts for styled text. `set_subtitle_delay` and `set_subtitle_style` affect newly rendered frames. Frames already in the queue keep their original timing and style. `SubtitleStyle` applies to plain text tracks (SRT, WebVTT and similar) and can also be configured on `PlayerBuilder::subtitle_style` before the first frame decodes; ASS and SSA tracks keep their author's styles. Each `FrameLease` reports normalized text subtitle bounds in `subtitle_bounds` (coded orientation).

Call `set_external_subtitles` with a local file up to 32 MiB. This clears the embedded subtitle selection. Call `clear_external_subtitles` to remove the file. Changing the subtitle track or file reconfigures the video decoder.

When you seek in a local Matroska file, the player looks back up to 30 seconds for active cues. It stops after 64 MiB or 8,192 packets, whichever comes first. Cues that began earlier may be missing.

## Orientation

Apply the selected track's `Track::rotation` and `Track::display_aspect()` in your renderer. [Thumbnails](thumbnails.md#precision-sizing-and-rotation) already include rotation.

## HTTP and HLS

Build request headers with `Headers::new().with("Authorization", value)?` and pass them to `Player::builder(url).headers(headers).open()?`. FFmpeg also sends those headers when fetching HLS playlists and media segments. Check where playlists point before attaching credentials. `Debug` on `Location` and `Headers` redacts URL credentials, query strings, fragments, and header values.

`variants()` lists video tracks that advertise a bitrate. Choose `Quality::Fixed(variant.track)` for a specific rendition. The default, `Quality::Auto`, estimates throughput between keyframes and checks buffered duration. It waits for three consecutive observations before switching to a higher bitrate.

On seekable sources, a track change restarts playback at the current position. On live streams, the player waits for a keyframe on the requested variant, drains buffered video, then switches decoders. Playback may jump briefly if playlists have different timelines or the live window moves.

To seek in a plain HTTP file, the server must support range requests even if the duration is known.

## Replacing a device

After GPU device loss, recreate the device and call `set_output(device, hdr)`. The player discards textures tied to the old device.

For non-seekable streams, the player retains up to 1,024 compressed packets or 32 MiB of payload. The new decoder starts at a retained keyframe and skips frames before the playhead. If the keyframe has left the buffer, playback resumes at the next incoming keyframe.

## Color and HDR

SDR GPU frames use sRGB-encoded `Rgba8Unorm`. Enable `Player::builder(url).hdr(true)` only when your presentation surface uses BT.2100 PQ. GPU frames then render as PQ-encoded `Rgba16Float`. If playback falls back to software RGBA (`Pixels::Rgba`), present the frame as SDR.

## Frame selection, queues, and cancellation

When frame duration and the scaled refresh period differ by at most 1 ms, the scheduler picks the closest frame. A margin of up to 1.5 ms around the midpoint prevents jitter from causing alternating repeats and drops. For other ratios, the scheduler picks the latest frame due at the predicted display time.

If one track runs out of packets, the demuxer can read ahead up to 8 seconds for seekable inputs or 3 seconds for live streams. Each queue holds up to 32 MiB or 512 packets. Up to four decoded frames can wait for display.

During rapid seeks or track changes, the latest request replaces pending work and interrupts active decoding, including blocking FFmpeg reads. Keep showing the last texture until the first new frame arrives.

## Diagnostics and fallbacks

Drain `player.event()` after each `prepare_frame` call. `Event::Warning` reports recoverable problems. `Event::DecodePath` tells you when the player switches paths.

| `DecodePath` | Decode | Conversion | Pixel transfer |
| --- | --- | --- | --- |
| `Hardware` | GPU | GPU | None through host memory |
| `SoftwareGpu` | CPU | GPU | Upload |
| `HardwareDownload` | GPU | CPU | Download |
| `Software` | CPU | CPU | RGBA output |

Use `stats()` to check the active `DecoderKind` and `DecodePath`, audio clock status, frame counts, bytes transferred, and presentation timing error. The `dropped` count includes `skipped_before_render`, the late frames discarded before color conversion and subtitle composition.

`Event::Error(PlaybackError)` pauses playback. To restart, seek on a seekable source or reopen the player. Calling `play()` or `step_forward()` alone has no effect.

`Setup`, `Input`, and `Video` errors carry a `MediaError`. Use `is_invalid_data()` to identify corrupt input. Workers skip isolated invalid packets and report an error after 16 consecutive failures. `WorkerStopped` means a playback worker exited.
