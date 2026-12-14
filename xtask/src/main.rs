//! Development tasks for wgpu-video. Run `cargo xtask help` for the list.

mod checks;
mod fixtures;
mod gpu;
mod network;

use anyhow::{Context, Result, bail, ensure};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

const HELP: &str = "\
Usage: cargo xtask <task> [options]

Fixtures:
  fixtures [--size WxH] [--fps N] [--seconds N] [--nvenc]
                         Generate every synthetic fixture under fixtures/.
                         The size, rate and length apply to fixtures/main10.mkv
                         (default 3840x2160, 24 fps, 6 s).
  thumbnail-track <input> <output.mkv>
                         Write an all-intra MJPEG preview track that keeps the
                         input's keyframe spacing.

Checks:
  features [--check-only]
                         Check crate feature combinations and that wgpu-video
                         stays free of UI and wgpu dependencies.
  semver [--strict-baseline]
                         Run cargo-semver-checks against a published release
                         or a v*.*.* tag, when one exists.
  native-test            Build and run the C media layer tests with ASan and UBSan.
  network                Run the HTTP and HLS tests against a loopback server.

GPU (needs a hardware decoder and fixtures):
  probe [--formats]      Run probe30 and probe31 in release mode across playback,
                         HDR, thumbnail, concurrent and shared-queue modes and
                         require zero host pixel transfers. --formats also
                         reports the decode path for fixtures/formats.
  validate [--trace]     Run the probes under Vulkan validation with
                         synchronization checks. --trace also records the
                         LunarG API dump and fails on GPU-to-host image copies.
  cuda-trace             Record CUDA copies with CUPTI and fail on host transfers.
";

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let task = args.next().unwrap_or_default();
    let args: Vec<String> = args.collect();
    // Paths given by the user are relative to where cargo was invoked.
    let invoked = std::env::current_dir()?;
    std::env::set_current_dir(root()).context("entering the workspace root")?;
    match task.as_str() {
        "fixtures" => fixtures::all(fixtures::Options::parse(&args)?),
        "thumbnail-track" => match args.as_slice() {
            [input, output] => {
                fixtures::thumbnail_track(&invoked.join(input), &invoked.join(output))
            }
            _ => bail!("usage: cargo xtask thumbnail-track <input> <output.mkv>"),
        },
        "features" => checks::features(flag(&args, "--check-only")?),
        "semver" => checks::semver(flag(&args, "--strict-baseline")?),
        "native-test" => no_args(&args).and_then(|()| checks::native_test()),
        "network" => no_args(&args).and_then(|()| network::serve()),
        "probe" => gpu::probe(flag(&args, "--formats")?),
        "validate" => gpu::validate(flag(&args, "--trace")?),
        "cuda-trace" => no_args(&args).and_then(|()| gpu::cuda_trace()),
        "" | "help" | "-h" | "--help" => {
            print!("{HELP}");
            Ok(())
        }
        other => bail!("unknown task `{other}`\n\n{HELP}"),
    }
}

/// The workspace root, one level above this crate.
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives inside the workspace")
        .to_owned()
}

fn flag(args: &[String], name: &str) -> Result<bool> {
    match args {
        [] => Ok(false),
        [a] if a == name => Ok(true),
        _ => bail!("unexpected arguments {args:?}; this task accepts only {name}"),
    }
}

fn no_args(args: &[String]) -> Result<()> {
    ensure!(args.is_empty(), "unexpected arguments {args:?}");
    Ok(())
}

/// A command builder that echoes what it runs and fails on a non-zero exit.
fn cmd(program: impl AsRef<OsStr>, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Command {
    let mut c = Command::new(program);
    c.args(args);
    c
}

fn describe(c: &Command) -> String {
    let mut s = c.get_program().to_string_lossy().into_owned();
    for a in c.get_args() {
        s.push(' ');
        s.push_str(&a.to_string_lossy());
    }
    s
}

fn check(status: ExitStatus, c: &Command) -> Result<()> {
    ensure!(status.success(), "`{}` failed with {status}", describe(c));
    Ok(())
}

/// Run a command with inherited stdio.
fn run(mut c: Command) -> Result<()> {
    eprintln!("$ {}", describe(&c));
    let status = c
        .status()
        .with_context(|| format!("starting `{}`", describe(&c)))?;
    check(status, &c)
}

/// Run a command and return its stdout.
fn read(mut c: Command) -> Result<String> {
    let out = c
        .stderr(Stdio::inherit())
        .output()
        .with_context(|| format!("starting `{}`", describe(&c)))?;
    check(out.status, &c)?;
    String::from_utf8(out.stdout).context("command output is not UTF-8")
}

/// Run a command with a deadline, capturing stdout and stderr together in
/// `log`. Returns the exit status and the log text.
fn capture(mut c: Command, log: &Path, timeout: Option<Duration>) -> Result<(ExitStatus, String)> {
    eprintln!("$ {} > {}", describe(&c), log.display());
    let file = std::fs::File::create(log).with_context(|| format!("creating {}", log.display()))?;
    let mut child = c
        .stdin(Stdio::null())
        .stdout(file.try_clone()?)
        .stderr(file)
        .spawn()
        .with_context(|| format!("starting `{}`", describe(&c)))?;
    let status = wait(&mut child, timeout, &c)?;
    Ok((status, std::fs::read_to_string(log)?))
}

fn wait(
    child: &mut std::process::Child,
    timeout: Option<Duration>,
    c: &Command,
) -> Result<ExitStatus> {
    let Some(timeout) = timeout else {
        return Ok(child.wait()?);
    };
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("`{}` timed out after {timeout:?}", describe(c));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Run a command with inherited stdio and a deadline.
fn run_timeout(mut c: Command, timeout: Duration) -> Result<()> {
    eprintln!("$ {}", describe(&c));
    let mut child = c
        .spawn()
        .with_context(|| format!("starting `{}`", describe(&c)))?;
    let status = wait(&mut child, Some(timeout), &c)?;
    check(status, &c)
}

fn cargo(args: &[&str]) -> Command {
    cmd(
        std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()),
        args,
    )
}
