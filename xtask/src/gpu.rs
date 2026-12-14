//! Hardware probes for both wgpu bridges. Each probe decodes on the GPU,
//! imports the frames into wgpu and fails on any host pixel transfer.

use crate::{capture, cargo, cmd, run};
use anyhow::{Context, Result, bail, ensure};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const VERSIONS: [&str; 2] = ["30", "31"];
const STRESS_TIMEOUT: Duration = Duration::from_secs(45);
const PLAYBACK: &str = "decoded_download=0 decoded_upload=0";
const THUMBNAILS: &str = "thumbnail imports passed";
const STRESS: &str = "concurrent playback passed";

struct Case {
    name: &'static str,
    file: &'static str,
    env: &'static [(&'static str, &'static str)],
    expect: &'static str,
}

const CASES: &[Case] = &[
    Case {
        name: "playback",
        file: "fixtures/main10.mkv",
        env: &[],
        expect: PLAYBACK,
    },
    Case {
        name: "hdr",
        file: "fixtures/hdr.mkv",
        env: &[("VIDEO_HDR", "1")],
        expect: PLAYBACK,
    },
    Case {
        name: "thumbnails",
        file: "fixtures/main10.mkv",
        env: &[("VIDEO_THUMBNAILS", "1")],
        expect: THUMBNAILS,
    },
    #[cfg(target_os = "linux")]
    Case {
        name: "stress",
        file: "fixtures/main10.mkv",
        env: &[("VIDEO_STRESS", "1")],
        expect: STRESS,
    },
    #[cfg(target_os = "linux")]
    Case {
        name: "shared-queue",
        file: "fixtures/main10.mkv",
        env: &[("WGPU_VIDEO_QUEUE", "shared")],
        expect: PLAYBACK,
    },
    #[cfg(target_os = "linux")]
    Case {
        name: "shared-queue-stress",
        file: "fixtures/main10.mkv",
        env: &[("WGPU_VIDEO_QUEUE", "shared"), ("VIDEO_STRESS", "1")],
        expect: STRESS,
    },
];

fn target_dir() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| "target".into(), PathBuf::from)
}

fn logs() -> Result<PathBuf> {
    let dir = target_dir().join("xtask");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Build `probe30` and `probe31` and return their paths.
fn build(release: bool) -> Result<Vec<(&'static str, PathBuf)>> {
    let profile = if release { "release" } else { "debug" };
    VERSIONS
        .iter()
        .map(|v| {
            let (feature, example) = (format!("wgpu{v}"), format!("probe{v}"));
            let mut args = vec![
                "build",
                "--locked",
                "-p",
                "wgpu-video-wgpu",
                "--features",
                &feature,
                "--example",
                &example,
            ];
            if release {
                args.push("--release");
            }
            run(cargo(&args))?;
            let exe = target_dir()
                .join(profile)
                .join("examples")
                .join(format!("{example}{}", std::env::consts::EXE_SUFFIX));
            Ok((*v, exe))
        })
        .collect()
}

fn require(files: &[&str]) -> Result<()> {
    for f in files {
        ensure!(
            Path::new(f).exists(),
            "{f} is missing; run `cargo xtask fixtures` first"
        );
    }
    Ok(())
}

fn probe_command(exe: &Path, file: &str, env: &[(&str, &str)]) -> Command {
    let mut c = cmd(exe, [file]);
    c.envs(env.iter().copied());
    c
}

/// The probe's summary line, without per-sample output.
fn summary(log: &str) -> &str {
    log.lines()
        .rev()
        .find(|l| l.starts_with("frames=") || l.contains("passed") || l.starts_with("Error"))
        .unwrap_or("")
}

/// Run the release probes across every mode and require zero host pixel
/// transfers. With `formats`, also report the decode path for each file in
/// `fixtures/formats`; software fallbacks there are reported, not failures.
pub fn probe(formats: bool) -> Result<()> {
    require(&["fixtures/main10.mkv", "fixtures/hdr.mkv"])?;
    let probes = build(true)?;
    let dir = logs()?;
    let mut failed = Vec::new();
    let mut report = Vec::new();
    for (v, exe) in &probes {
        for case in CASES {
            let log = dir.join(format!("probe{v}-{}.log", case.name));
            let c = probe_command(exe, case.file, case.env);
            let (status, text) = capture(c, &log, Some(STRESS_TIMEOUT))?;
            let ok = status.success() && text.contains(case.expect);
            report.push(format!(
                "wgpu{v} {:<20} {} {}",
                case.name,
                if ok { "ok  " } else { "FAIL" },
                summary(&text)
            ));
            if !ok {
                failed.push(log);
            }
        }
        if formats {
            for file in format_fixtures()? {
                let name = file.file_name().unwrap().to_string_lossy().into_owned();
                let log = dir.join(format!("probe{v}-format-{name}.log"));
                let (status, text) = capture(
                    probe_command(exe, &file.to_string_lossy(), &[]),
                    &log,
                    Some(STRESS_TIMEOUT),
                )?;
                let path = if status.success() && text.contains(PLAYBACK) {
                    "zero-copy"
                } else if text.contains("unexpected software path") {
                    "fallback"
                } else {
                    failed.push(log);
                    "FAIL"
                };
                report.push(format!("wgpu{v} {name:<20} {path:<9} {}", summary(&text)));
            }
        }
    }
    println!("{}", report.join("\n"));
    if !failed.is_empty() {
        bail!(
            "{} probe runs failed; see {}",
            failed.len(),
            failed
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    println!("all probes passed with zero host pixel transfers");
    Ok(())
}

fn format_fixtures() -> Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir("fixtures/formats")
        .context("fixtures/formats is missing; run `cargo xtask fixtures` first")?
        .map(|e| e.map(|e| e.path()))
        .collect::<Result<_, _>>()?;
    files.retain(|p| {
        p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e, "mkv" | "mp4" | "mov" | "webm" | "ts"))
    });
    files.sort();
    Ok(files)
}

fn validation_errors(log: &str) -> Vec<&str> {
    log.lines()
        .filter(|l| l.starts_with("ERROR:") || l.contains("VK_ERROR_") || l.contains("VUID-"))
        .collect()
}

/// Run the debug probes under the Khronos validation layer with
/// synchronization validation. With `trace`, also summarize a LunarG API dump
/// and fail on GPU-to-host image copies.
pub fn validate(trace: bool) -> Result<()> {
    require(&["fixtures/main10.mkv", "fixtures/hdr.mkv"])?;
    let probes = build(false)?;
    let dir = logs()?;
    let validation = [
        ("VK_INSTANCE_LAYERS", "VK_LAYER_KHRONOS_validation"),
        ("VK_LAYER_VALIDATE_SYNC", "1"),
    ];
    let mut failures = Vec::new();
    for (v, exe) in &probes {
        for case in CASES {
            let mut c = probe_command(exe, case.file, case.env);
            c.envs(validation);
            let log = dir.join(format!("validate{v}-{}.log", case.name));
            let (status, text) = capture(c, &log, Some(STRESS_TIMEOUT))?;
            if text.contains("VK_LAYER_KHRONOS_validation\" was not found") {
                bail!("the Khronos validation layer is not installed (see VK_ADD_LAYER_PATH)");
            }
            let errors = validation_errors(&text);
            let ok = status.success() && text.contains(case.expect) && errors.is_empty();
            println!(
                "wgpu{v} {:<20} {} validation_errors={} {}",
                case.name,
                if ok { "ok  " } else { "FAIL" },
                errors.len(),
                summary(&text)
            );
            if !ok {
                failures.push(log);
            }
        }
    }
    ensure!(failures.is_empty(), "validation failed; see {failures:?}");
    if trace {
        let dump = dir.join("vk-dump.txt");
        let (_, exe) = &probes[1];
        let mut c = probe_command(exe, "fixtures/main10.mkv", &[]);
        c.env("VK_INSTANCE_LAYERS", "VK_LAYER_LUNARG_api_dump");
        let (status, text) = capture(c, &dump, None)?;
        ensure!(
            !text.contains("VK_LAYER_LUNARG_api_dump\" was not found"),
            "the LunarG API dump layer is not installed"
        );
        ensure!(
            status.success(),
            "the traced probe failed; see {}",
            dump.display()
        );
        api_trace(&text)?;
    }
    println!("Vulkan validation passed");
    Ok(())
}

/// Count copy, decode and memory export calls in an API dump, and fail on
/// image-to-host transfers.
fn api_trace(dump: &str) -> Result<()> {
    const WATCHED: &[&str] = &[
        "vkCmdCopy",
        "vkCmdDecodeVideo",
        "vkCopyImageToMemory",
        "vkCopyMemoryToImage",
        "vkGetMemoryFd",
        "vkMapMemory",
    ];
    let mut calls = BTreeMap::<&str, usize>::new();
    let mut uploads = BTreeMap::<String, (usize, u64)>::new();
    let mut lines = dump.lines();
    while let Some(line) = lines.next() {
        if !line.starts_with("vk") {
            continue;
        }
        let name = line.split('(').next().unwrap_or(line);
        if WATCHED.iter().any(|w| name.starts_with(w)) {
            *calls.entry(name).or_default() += 1;
        }
        if name.starts_with("vkCmdCopyBufferToImage") {
            let (mut target, mut width) = ("unlabelled".to_owned(), None);
            for field in lines.by_ref().take_while(|f| !f.trim().is_empty()) {
                if field.contains("dstImage:")
                    && let Some(label) = field.split('[').nth(1).and_then(|s| s.split(']').next())
                {
                    target = label
                        .rsplit_once(':')
                        .map_or(
                            label,
                            |(l, n)| if n.parse::<u64>().is_ok() { l } else { label },
                        )
                        .to_owned();
                }
                let value = || {
                    field
                        .rsplit('=')
                        .next()
                        .and_then(|v| v.trim().parse::<u64>().ok())
                };
                if field.contains("width:") {
                    width = value();
                }
                if field.contains("height:")
                    && let (Some(w), Some(h)) = (width, value())
                {
                    let e = uploads.entry(target.clone()).or_default();
                    e.0 += 1;
                    e.1 = e.1.max(w * h);
                }
            }
        }
    }
    println!("Vulkan calls: {calls:?}");
    println!("buffer-to-image uploads (count, max pixels): {uploads:?}");
    ensure!(!calls.is_empty(), "empty API trace");
    ensure!(
        !calls
            .keys()
            .any(|n| n.contains("ImageToBuffer") || n.contains("ImageToMemory")),
        "GPU-to-host image transfer detected"
    );
    Ok(())
}

/// Record CUDA memory copies through CUPTI during both probes and fail on any
/// transfer that touches host memory.
pub fn cuda_trace() -> Result<()> {
    require(&["fixtures/main10.mkv"])?;
    let cuda = std::env::var("CUDA_PATH").unwrap_or_else(|_| "/opt/cuda".into());
    let cuda = format!("{cuda}/targets/x86_64-linux");
    let dir = std::fs::canonicalize(logs()?)?;
    let library = dir.join("cuda-trace.so");
    let mut c = cmd("cc", ["-std=c11", "-shared", "-fPIC"]);
    c.arg(format!("-I{cuda}/include"))
        .arg(format!("-L{cuda}/lib"))
        .arg(format!("-Wl,-rpath,{cuda}/lib"))
        .arg("xtask/c/cuda-trace.c")
        .args(["-lcupti", "-o"])
        .arg(&library);
    run(c)?;
    for (v, exe) in build(false)? {
        let mut c = probe_command(&exe, "fixtures/main10.mkv", &[]);
        c.env("CUDA_INJECTION64_PATH", &library);
        let log = dir.join(format!("cuda{v}.log"));
        let (status, text) = capture(c, &log, None)?;
        ensure!(status.success(), "probe{v} failed; see {}", log.display());
        let copies: Vec<&str> = text.lines().filter(|l| l.starts_with("cupti,")).collect();
        println!("wgpu{v}: kind,count,bytes,ns\n  {}", copies.join("\n  "));
        ensure!(
            copies.iter().any(|l| l.starts_with("cupti,device-array,")),
            "probe{v}: no CUDA copies recorded"
        );
        ensure!(
            copies.contains(&"cupti,dropped,0,0,0"),
            "probe{v}: CUPTI dropped records"
        );
        ensure!(
            !copies
                .iter()
                .any(|l| l.contains("host") || l.contains("unknown")),
            "probe{v}: CUDA copy touching host memory"
        );
    }
    println!("CUDA trace found no host transfers");
    Ok(())
}
