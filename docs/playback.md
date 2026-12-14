# Playback

## Controls and timing

`play`, `pause`, `seek`, `position`, `set_volume` and `chapter` control playback. Seek positions use `Duration`. Frame timestamps, chapter start times and subtitle delay use microseconds. `set_speed` clamps finite rates to 0.25× through 4× and ignores nonfinite values. Both stepping methods pause playback. `step_forward` advances one decoded frame. `step_backward` seeks back by an estimated frame duration, so it requires a seekable input and can miss the previous frame on variable-rate video.

The playback clock follows CPAL's predicted audio playback timestamp and falls back to monotonic time if audio is unavailable. If CPAL reports a failed device, the player retries the default output in the background. Recovery can rebuffer. The resampler follows changes to the decoded sample format, rate and channel layout.

## Tracks and subtitles

Use `info().tracks` and `select` for video, audio and subtitles. A track ID of -1 disables audio or subtitles. Embedded fonts are passed to libass. `set_subtitle_delay` takes effect on subsequent renders and leaves already queued frames intact. Replacing a subtitle track or file reconfigures the decoder. `external_subtitles` accepts a local file up to 32 MiB. The native decoder also accepts bitmap subtitles. When seeking within a local Matroska file, the player scans up to 30 seconds of preceding packets to recover active dialogue. It stops at 64 MiB or 8,192 packets. Cues outside that window can be missed.

## HTTP and HLS

Set `Options::headers` to CRLF-terminated header lines for authenticated requests. FFmpeg also sends them to HLS playlists and segments. Check where those URLs point before sending credentials.

`variants()` lists advertised bitrates. Choose `Quality::Track(id)` or leave the default `Quality::Auto`. Automatic selection uses bytes and time spent reading between keyframes, buffered duration and upgrade hysteresis. Seekable inputs restart at the current position when changing tracks. For a live switch the player continues decoding the current playlist until a keyframe arrives on the requested variant, then drains buffered video before replacing the decoders. This can delay the switch. Live windows and unaligned playlists can still cause discontinuities. Ordinary HTTP files need seek support from the server even when the duration is known.

## Replacing a device

After device loss, rebuild the host device and pass the replacement to `set_output`. Replacing the output discards textures tied to the old device. For non-seekable inputs, the player retains references to up to 1,024 compressed packets with a 32 MiB payload limit. The replacement decoder replays from a retained keyframe and skips frames preceding the playhead. If the required keyframe has already been evicted, playback can jump to the next available one.

## Color and HDR

SDR textures use sRGB-encoded RGBA8 UNORM. Request `Options::hdr` only with a BT.2100 PQ presentation path. GPU output then uses PQ-encoded RGBA16F. If a frame falls back to software RGBA, switch the target to SDR. The caller owns display configuration.

## Frame selection

If frame and refresh periods differ by at most 1 ms, the scheduler chooses the nearest frame and uses up to 1.5 ms of hysteresis around the midpoint. This can display a frame slightly early. For other rates it selects the latest frame due at the predicted display time.

Compressed queues use byte, duration and packet limits. The demuxer can read farther ahead when one track is starved, up to 8 seconds for seekable media or 3 seconds for live sources, subject to a 32 MiB threshold and 512 packets per queue. Four decoded frames can wait in the player channel. Seeks replace pending work and invalidate old audio and frame queues. A host may retain an older imported texture during this transition.

## Diagnostics

`stats()` reports the decoder, path, clock, frame drops, transfers and timing. `skipped_before_render` counts late frames skipped before color conversion and composition and is included in `dropped`. The workers skip isolated FFmpeg invalid-data errors and escalate after 16 consecutive failures. Hardware decode can still require a download on an incompatible device. Software decoding can feed either the GPU renderer or the RGBA path. Missing codecs, corrupt inputs and failed network reads can still report errors.
