//! Synthetic test media. Needs `ffmpeg` and `ffprobe` with libx264, libx265,
//! libopus and zscale, plus fontconfig and DejaVu Sans.

use crate::{cmd, read, run};
use anyhow::{Context, Result, bail};
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;

const ASS: &str = r"[Script Info]
ScriptType: v4.00+
PlayResX: 1920
PlayResY: 1080
[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
Style: Default,DejaVu Sans,58,&H00FFFFFF,&H0000FFFF,&H00000000,&H80000000,0,0,0,0,100,100,0,0,1,3,2,2,40,40,64,1
[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: 0,0:00:00.00,0:00:02.00,Default,,0,0,0,,{\move(600,930,1320,930)\fad(100,200)}GPU {\c&H44DDFF&}playback
Dialogue: 0,0:00:02.00,0:00:06.00,Default,,0,0,0,,{\b1}Main 10{\b0} • embedded font
";

const CHAPTERS: &str = ";FFMETADATA1
[CHAPTER]
TIMEBASE=1/1000
START=0
END=2000
title=Intro
[CHAPTER]
TIMEBASE=1/1000
START=2000
END=4000
title=Details
";

const FINALE: &str = "[CHAPTER]
TIMEBASE=1/1000
START=4000
END=6000
title=Finale
";

/// Settings for `fixtures/main10.mkv`.
pub struct Options {
    size: String,
    fps: String,
    seconds: String,
    nvenc: bool,
}

impl Options {
    pub fn parse(args: &[String]) -> Result<Self> {
        let mut o = Self {
            size: "3840x2160".into(),
            fps: "24".into(),
            seconds: "6".into(),
            nvenc: false,
        };
        let mut args = args.iter();
        while let Some(a) = args.next() {
            let mut value = || args.next().with_context(|| format!("{a} needs a value"));
            match a.as_str() {
                "--size" => o.size = value()?.clone(),
                "--fps" => o.fps = value()?.clone(),
                "--seconds" => o.seconds = value()?.clone(),
                "--nvenc" => o.nvenc = true,
                _ => bail!("unknown fixtures option `{a}`"),
            }
        }
        Ok(o)
    }
}

fn ffmpeg<S: AsRef<str>>(dir: &str, args: impl IntoIterator<Item = S>) -> Result<()> {
    let mut c = cmd("ffmpeg", ["-nostdin", "-v", "error", "-y"]);
    c.args(args.into_iter().map(|a| a.as_ref().to_owned()))
        .current_dir(dir);
    run(c)
}

fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split_whitespace()
}

pub fn all(o: Options) -> Result<()> {
    std::fs::create_dir_all("fixtures/formats")?;
    std::fs::create_dir_all("fixtures/hls")?;
    main10(&o)?;
    thumbnails()?;
    formats()?;
    hdr()?;
    hls()?;
    edge_cases()?;
    eprintln!("fixtures written to fixtures/");
    Ok(())
}

/// A 10-bit HEVC file with a styled, moving subtitle, chapters and an attached font.
fn main10(o: &Options) -> Result<()> {
    std::fs::write("fixtures/test.ass", ASS)?;
    std::fs::write("fixtures/chapters.txt", CHAPTERS)?;
    let font = match std::env::var("FONT") {
        Ok(f) => f,
        Err(_) => read(cmd("fc-match", ["-f", "%{file}", "DejaVu Sans"]))?,
    };
    let (size, fps, d) = (&o.size, &o.fps, &o.seconds);
    let codec = if o.nvenc {
        "-c:v hevc_nvenc -preset p2"
    } else {
        "-c:v libx265 -preset ultrafast -x265-params pools=6"
    };
    let mut args: Vec<String> = vec![
        "-f".into(),
        "lavfi".into(),
        "-i".into(),
        format!("testsrc2=size={size}:rate={fps}:duration={d},format=yuv420p10le"),
        "-f".into(),
        "lavfi".into(),
        "-i".into(),
        format!("sine=frequency=440:duration={d}"),
    ];
    args.extend(
        words("-i test.ass -i chapters.txt -map 0:v -map 1:a -map 2:s -map_chapters 3")
            .chain(words(codec))
            .chain(words(
                "-profile:v main10 -g 48 -c:a aac -c:s ass \
                 -color_primaries bt709 -color_trc bt709 -colorspace bt709 -attach",
            ))
            .map(String::from),
    );
    args.push(font);
    args.extend(
        words("-metadata:s:t mimetype=application/x-truetype-font main10.mkv").map(String::from),
    );
    ffmpeg("fixtures", args)
}

/// Small variable-rate video with B-frames, sparse keyframes and non-square
/// pixels, plus rotated, preview-track and embedded-preview variants.
fn thumbnails() -> Result<()> {
    ffmpeg(
        "fixtures",
        words("-f lavfi -i testsrc2=s=160x120:r=24:d=4")
            .chain(["-vf", "select='if(lt(t,2),1,not(mod(n,3)))',setsar=4/3"])
            .chain(words(
                "-fps_mode vfr -c:v libx264 -g 24 -bf 3 -sc_threshold 0 thumbnail.mp4",
            )),
    )?;
    ffmpeg(
        "fixtures",
        words("-display_rotation 90 -i thumbnail.mp4 -c copy thumbnail-rotated.mp4"),
    )?;
    let preview = Path::new("fixtures/thumbnail-preview.mkv");
    if preview.exists() {
        std::fs::remove_file(preview)?;
    }
    thumbnail_track(Path::new("fixtures/thumbnail.mp4"), preview)?;
    ffmpeg(
        "fixtures",
        words(
            "-i thumbnail.mp4 -i thumbnail-preview.mkv -map 0:v -map 1:v -c copy thumbnail-embedded.mkv",
        ),
    )
}

/// Preserve the input's keyframe spacing in an independent all-intra preview.
/// Refuses to overwrite `output`.
pub fn thumbnail_track(input: &Path, output: &Path) -> Result<()> {
    let mut c = cmd(
        "ffmpeg",
        [
            "-nostdin",
            "-n",
            "-v",
            "error",
            "-skip_frame",
            "nokey",
            "-i",
        ],
    );
    c.arg(input).args(words(
        "-map 0:V:0 -map_metadata -1 -map_chapters -1 -fps_mode passthrough \
         -vf scale=240:135:force_original_aspect_ratio=decrease:reset_sar=1 \
         -c:v mjpeg -threads 1 -q:v 3",
    ));
    c.arg(output);
    run(c)
}

fn formats() -> Result<()> {
    let dir = "fixtures/formats";
    std::fs::write(
        format!("{dir}/chapters_multi.txt"),
        format!("{CHAPTERS}{FINALE}"),
    )?;
    ffmpeg(
        dir,
        words(
            "-f lavfi -i testsrc2=s=360x240:r=24:d=3 -vf setsar=32/27 -c:v libx264 -preset ultrafast -g 24 anamorphic-16x9.mp4",
        ),
    )?;
    ffmpeg(
        dir,
        words("-display_rotation 90 -i ../thumbnail.mp4 -c copy rotated90.mp4"),
    )?;
    ffmpeg(
        dir,
        words(
            "-f lavfi -i testsrc2=s=640x360:r=24:d=6 -f lavfi -i sine=sample_rate=48000:duration=6 \
             -i ../test.ass -i chapters_multi.txt \
             -map 0:v -map 1:a -map 1:a -map 2:s -map 2:s -map_chapters 3 \
             -c:v libx264 -preset ultrafast -g 24 -c:a:0 ac3 -ac:a:0 6 -c:a:1 libopus -ac:a:1 2 \
             -c:s:0 ass -c:s:1 srt multitrack.mkv",
        ),
    )
}

/// SDR bars converted into a tagged BT.2020 PQ 10-bit signal.
fn hdr() -> Result<()> {
    ffmpeg(
        "fixtures",
        words("-f lavfi -i smptebars=s=640x360:r=24:d=1 -vf")
            .chain(["zscale=matrixin=709:transferin=709:primariesin=709:matrix=2020_ncl:transfer=smpte2084:primaries=2020:npl=203,format=yuv420p10le"])
            .chain(words(
                "-c:v libx265 -preset ultrafast -x265-params pools=3:log-level=error \
                 -color_trc smpte2084 -color_primaries bt2020 -colorspace bt2020nc hdr.mkv",
            )),
    )
}

/// A two-variant HLS VOD and an MJPEG file with one zeroed packet.
fn hls() -> Result<()> {
    let dir = "fixtures/hls";
    ffmpeg(
        dir,
        words(
            "-f lavfi -i testsrc2=s=640x360:r=24:d=12 -f lavfi -i sine=d=12 \
             -map 0:v -map 1:a -map 0:v -map 1:a -filter:v:0 scale=320:180 \
             -c:v libx264 -preset ultrafast -g 24 -sc_threshold 0 -b:v:0 250k -b:v:1 1M \
             -c:a aac -f hls -hls_time 1 -hls_list_size 0 -master_pl_name master.m3u8 \
             -var_stream_map",
        )
        .chain(["v:0,a:0 v:1,a:1", "variant%v.m3u8"]),
    )?;
    // Independent frames keep decoder recovery deterministic after one bad packet.
    ffmpeg(
        dir,
        words("-f lavfi -i testsrc2=s=160x90:r=10:d=2 -c:v mjpeg -threads 1 damaged.avi"),
    )?;
    let packets = read(cmd(
        "ffprobe",
        [
            "-v",
            "error",
            "-show_entries",
            "packet=size,pos",
            "-of",
            "csv=p=0",
            "fixtures/hls/damaged.avi",
        ],
    ))?;
    let line = packets
        .lines()
        .nth(5)
        .context("damaged.avi has fewer than six packets")?;
    let (size, pos) = line.split_once(',').context("unexpected ffprobe output")?;
    let (size, pos): (usize, u64) = (size.trim().parse()?, pos.trim().parse()?);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .open("fixtures/hls/damaged.avi")?;
    f.seek(SeekFrom::Start(pos))?;
    f.write_all(&vec![0; size])?;
    Ok(())
}

/// Files that need particular handling at one point of the timeline.
fn edge_cases() -> Result<()> {
    // About 9 MB per second, so 64 MiB span less than the time before the cue.
    std::fs::write(
        "fixtures/late-cue.srt",
        "1\n00:00:07,900 --> 00:00:09,500\nVisible across a keyframe\n",
    )?;
    ffmpeg(
        "fixtures",
        words(
            "-f lavfi -i testsrc2=s=480x270:r=50:d=10,format=yuv420p -i late-cue.srt \
             -c:v rawvideo -c:s srt high-bitrate.mkv",
        ),
    )?;
    // SD color bars that do not say which matrix they were encoded with.
    ffmpeg(
        "fixtures",
        words("-f lavfi -i smptebars=s=320x240:r=24:d=0.5 -vf").chain([
            "scale=out_color_matrix=bt601,format=yuv420p,setparams=colorspace=unknown",
            "-c:v",
            "ffv1",
            "sd-bars.mkv",
        ]),
    )?;
    // The sound outlasts the picture by more than a second.
    ffmpeg(
        "fixtures",
        words(
            "-f lavfi -i testsrc2=s=320x180:r=24:d=0.75 -f lavfi -i sine=d=2 \
             -c:v libx264 -preset ultrafast -c:a aac audio-tail.mkv",
        ),
    )
}
