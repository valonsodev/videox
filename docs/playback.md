# Playback

## Controls and timing

Use `play` and `pause` to control playback, `seek_to_chapter` to jump between chapters, and `set_volume` to adjust the volume.

| Method | Values |
| --- | --- |
| `seek` | `Duration` or signed `Timestamp`, clamped to the container duration. Past the last picture, that picture is shown. |
| `position()` | A nonnegative `Timestamp` |
| `set_subtitle_delay` | Signed `SubtitleDelay`, limited to 24 hours in either direction |
| `set_speed` | Finite rates clamped to 0.25–4.0. Nonfinite values are ignored. |

Frames and chapters use the same `Timestamp`. Call `as_secs_f64()` or `as_micros()` on it when your UI needs a number.

`Event::Ended` arrives when both the last frame and the last audio sample have played, so sound that outlasts the picture is not cut off.

Both stepping methods pause playback. `step_forward` advances by one decoded video frame. Calling `play()` or restarting playback cancels a pending step. `step_backward` shows the previous video frame at any frame rate, including variable ones. It decodes from the keyframe before it, so it needs a seekable source. If you call it again before the frame arrives, the steps add up.

Playback follows CPAL's predicted audio timestamp. When audio is off or unavailable, the player uses a monotonic clock. If you lose the audio device, the player retries the default output in the background. Playback may briefly rebuffer when audio returns.

Use `PlayerBuilder::audio(false)` to start without opening an audio device. Later, call `select_audio(Some(id))` or pass an audio track to `select(selection)` to open the default output asynchronously. The resampler adapts to changes in sample format, rate, and channel layout.

## Tracks and subtitles

`player.info()` lists the `video`, `audio` and `subtitles` tracks in container order. Each kind has its own ID type, so you can't select an audio track as video.

```rust
let info = player.info();
let english = info.audio.iter().find(|t| t.language.as_deref() == Some("eng"));
if let Some(id) = english.map(|t| t.id) {
    player.select_audio(Some(id))?;
}
player.select_subtitle(None)?;
```

The kind-specific fields are in `track.format`, such as `width` for video or `channels` for audio. A new player starts with the tracks marked as default, or the first of each kind.

Pass `None` to `select_audio` for silent playback or to `select_subtitle` to turn off embedded subtitles. To update multiple tracks in one reconfiguration, edit the `Selection` returned by `selection()` and pass it to `select`.

The video decoder composites bitmap subtitles and uses `libass` with embedded fonts for styled text. During playback, `set_subtitle_delay` and `set_subtitle_style` affect newly rendered frames, and up to four queued frames keep their old timing and style. `SubtitleStyle` applies to tracks whose `format` is `SubtitleFormat::Text` (SRT, WebVTT and similar). ASS and SSA tracks keep their author's styles. To style the first frame too, use `PlayerBuilder::subtitle_style`. Each `Frame` reports normalized text subtitle bounds in `subtitle_bounds` (coded orientation).

While paused on a seekable source, changing the subtitle delay, the subtitle style or the output size draws the current picture again. Pick up the new frame with `prepare_frame` as usual. You can call these setters on every step of a slider or window resize, because only one redraw runs at a time. Each redraw decodes from the previous keyframe, which means another request for network sources.

Call `set_external_subtitles` with a local file up to 32 MiB. This clears the embedded subtitle selection. Set the same path again to reload a changed file, or call `clear_external_subtitles` to remove it. Changing the subtitle track or file reconfigures the video decoder.

When you seek in a local Matroska file, the player looks back up to 30 seconds for active cues, or less if that part of the file is larger than 64 MiB. Cues that began earlier may be missing.

## Orientation

Apply `rotation` and `display_aspect()` from the selected video track's `format` in your renderer. [Thumbnails](thumbnails.md#precision-sizing-and-rotation) already include rotation.

## HTTP and HLS

Build request headers with `Headers::new().with("Authorization", value)?` and pass them to `Player::builder(url).headers(headers).open()?`. FFmpeg also sends those headers when fetching HLS playlists and media segments. Check where playlists point before attaching credentials. `Debug` on `Location` and `Headers` redacts URL credentials, query strings, fragments, and header values.

`variants()` lists video tracks that advertise a bitrate. Choose `Quality::Fixed(variant.track)` for a specific rendition. The default, `Quality::Auto`, estimates throughput between keyframes and checks buffered duration. It waits for three consecutive observations before switching to a higher bitrate.

When a variant has its own audio renditions, a quality change keeps the language of the selected audio track if the variant offers it.

On seekable sources, a track change restarts playback at the current position. On live streams, the player waits for a keyframe on the requested variant, drains buffered video, then switches decoders. Playback may jump briefly if playlists have different timelines or the live window moves.

To seek in a plain HTTP file, the server must support range requests even if the duration is known.

## Replacing a device

After GPU device loss, recreate the device and call `set_output(device, hdr)`. The player discards textures tied to the old device.

For non-seekable streams, the player retains up to 1,024 compressed packets or 32 MiB of payload. The new decoder starts at a retained keyframe and skips frames before the playhead. If the keyframe has left the buffer, playback resumes at the next incoming keyframe.

## Color and HDR

Video without a color matrix tag is read as BT.601 below 1280 pixels wide and up to 576 lines, and as BT.709 above that, on the GPU and the CPU alike.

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

Use `stats()` to check the active `DecoderKind` and `DecodePath`, audio clock status, frame counts, render cost, and presentation timing error. `Frame::path()` and `Frame::cost` report the same for a single frame. The `dropped` count includes `skipped_before_render`, the late frames discarded before color conversion and subtitle composition.

`Event::Error(PlaybackError)` pauses playback. To restart, seek on a seekable source or reopen the player. Calling `play()` or `step_forward()` alone has no effect.

`Setup`, `Input`, and `Video` errors carry a `MediaError`. Use `is_invalid_data()` to identify corrupt input. Workers skip isolated invalid packets and report an error after 16 consecutive failures. `WorkerStopped` means a playback worker exited.
