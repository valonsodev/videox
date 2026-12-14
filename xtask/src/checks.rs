//! Feature matrix, semver and native C checks.

use crate::{cargo, cmd, read, run};
use anyhow::{Context, Result, bail};
use std::process::Stdio;

const HOST_CRATES: &[&str] = &["egui", "wgpu", "winit", "zgui", "iced", "gpui", "bevy"];

/// Check feature combinations, including the additive `wgpu30` and `wgpu31`
/// features on wgpu-video-wgpu, and that wgpu-video depends on no host UI or
/// wgpu crate. Runs the wgpu-video-wgpu unit tests unless `check_only`.
pub fn features(check_only: bool) -> Result<()> {
    eprintln!("==> Checking wgpu-video independence (no UI or wgpu crates)");
    let tree = read(cargo(&[
        "tree",
        "--locked",
        "-p",
        "wgpu-video",
        "--prefix",
        "none",
    ]))?;
    let leaked: Vec<&str> = tree
        .lines()
        .filter(|l| {
            l.split_once(" v")
                .is_some_and(|(name, _)| HOST_CRATES.contains(&name))
        })
        .collect();
    if !leaked.is_empty() {
        bail!(
            "wgpu-video unexpectedly depends on a host UI or wgpu crate:\n{}",
            leaked.join("\n")
        );
    }

    eprintln!("==> Checking core, native and player crates");
    for pkg in ["wgpu-video-core", "wgpu-video-native", "wgpu-video"] {
        run(cargo(&[
            "check",
            "--locked",
            "-p",
            pkg,
            "--no-default-features",
            "--all-targets",
        ]))?;
        run(cargo(&["check", "--locked", "-p", pkg, "--all-targets"]))?;
    }

    eprintln!("==> Checking the wgpu-video-wgpu additive feature matrix");
    let wgpu = ["--locked", "-p", "wgpu-video-wgpu"];
    let check = |extra: &[&str]| run(cargo(&[&["check"], &wgpu[..], extra].concat()));
    check(&["--no-default-features", "--all-targets"])?;
    check(&[
        "--no-default-features",
        "--features",
        "wgpu30",
        "--lib",
        "--tests",
        "--example",
        "probe30",
    ])?;
    check(&[
        "--no-default-features",
        "--features",
        "wgpu31",
        "--lib",
        "--tests",
        "--example",
        "probe31",
    ])?;
    check(&["--all-features", "--all-targets"])?;

    if !check_only {
        eprintln!("==> Running wgpu-video-wgpu unit tests across feature combinations");
        let test = |extra: &[&str]| run(cargo(&[&["test"], &wgpu[..], extra, &["--lib"]].concat()));
        test(&["--no-default-features"])?;
        test(&["--no-default-features", "--features", "wgpu30"])?;
        test(&["--no-default-features", "--features", "wgpu31"])?;
        test(&["--all-features"])?;
    }
    eprintln!("Feature matrix checks passed.");
    Ok(())
}

/// Crate names and manifests that a release tag must contain.
const CRATES: &[(&str, &str)] = &[
    ("wgpu-video-core", "crates/core/Cargo.toml"),
    ("wgpu-video-native", "crates/native/Cargo.toml"),
    ("wgpu-video", "crates/player/Cargo.toml"),
    ("wgpu-video-wgpu", "crates/wgpu/Cargo.toml"),
];

/// Run cargo-semver-checks against crates.io or the newest `v*.*.*` tag. Before
/// the first release there is no baseline and this succeeds with a notice,
/// unless `strict` is set.
pub fn semver(strict: bool) -> Result<()> {
    let tag = read(cmd(
        "git",
        ["tag", "-l", "v[0-9]*.[0-9]*.[0-9]*", "--sort=-v:refname"],
    ))?
    .lines()
    .next()
    .map(str::to_owned);
    let mut summary = vec!["### Semver checks".to_owned()];
    let (mut checked, mut skipped) = (0, 0);
    for &(pkg, manifest) in CRATES {
        let baseline = if published(pkg)? {
            summary.push(format!("- `{pkg}`: checking against crates.io baseline"));
            Some(vec![])
        } else if let Some(tag) = tag.as_deref().filter(|t| tag_has(t, manifest)) {
            summary.push(format!(
                "- `{pkg}`: not yet on crates.io; checking against git tag `{tag}`"
            ));
            Some(vec!["--baseline-rev".to_owned(), tag.to_owned()])
        } else {
            summary.push(format!(
                "- `{pkg}`: skipped (no crates.io release and no git release tag containing `{manifest}`)"
            ));
            None
        };
        eprintln!("{}", summary.last().unwrap());
        let Some(extra) = baseline else {
            skipped += 1;
            continue;
        };
        // wgpu-video-wgpu has no default features: check each additive feature and their union.
        let feature_sets: &[&[&str]] = if pkg == "wgpu-video-wgpu" {
            &[
                &["--only-explicit-features", "--features", "wgpu30"],
                &["--only-explicit-features", "--features", "wgpu31"],
                &["--all-features"],
            ]
        } else {
            &[&["--all-features"]]
        };
        for features in feature_sets {
            let mut c = cargo(&["semver-checks", "check-release", "--package", pkg]);
            c.args(*features).args(&extra);
            run(c)?;
        }
        checked += 1;
    }
    if let Ok(path) = std::env::var("GITHUB_STEP_SUMMARY") {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)?;
        writeln!(f, "{}", summary.join("\n"))?;
    }
    if checked == 0 {
        if strict {
            bail!("no semver baselines found and --strict-baseline was given");
        }
        eprintln!("No semver baselines exist yet ({skipped} crates skipped); nothing to compare.");
    } else {
        eprintln!("Semver checks completed: {checked} checked, {skipped} skipped.");
    }
    Ok(())
}

/// Ask the crates.io sparse index whether `name` has been published.
fn published(name: &str) -> Result<bool> {
    // All four names share the same sparse-index prefix.
    let url = format!("https://index.crates.io/wg/pu/{name}");
    let mut c = cmd(
        "curl",
        [
            "-sS",
            "--retry",
            "3",
            "--connect-timeout",
            "5",
            "--max-time",
            "15",
        ],
    );
    c.args([
        "-o",
        if cfg!(windows) { "NUL" } else { "/dev/null" },
        "-w",
        "%{http_code}",
        &url,
    ]);
    let code = read(c)?;
    match code.trim() {
        "200" => Ok(true),
        "404" => Ok(false),
        other => bail!("crates.io returned HTTP {other} for {name}"),
    }
}

fn tag_has(tag: &str, manifest: &str) -> bool {
    cmd("git", ["cat-file", "-e", &format!("{tag}:{manifest}")])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Build the C media layer test with AddressSanitizer and UBSan, then run it.
pub fn native_test() -> Result<()> {
    std::fs::create_dir_all("target")?;
    let flags = read(cmd(
        "pkg-config",
        [
            "--cflags",
            "--libs",
            "libavformat",
            "libavcodec",
            "libavutil",
            "libavfilter",
            "libswresample",
            "libswscale",
            "libplacebo",
            "libass",
            "vulkan",
        ],
    ))
    .context("pkg-config could not find the native test dependencies")?;
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    let mut c = cmd(
        cc,
        [
            "-std=c11",
            "-O1",
            "-g",
            "-fsanitize=address,undefined",
            "-fno-sanitize-recover=all",
            "xtask/c/native-test.c",
        ],
    );
    c.args(flags.split_whitespace())
        .args(["-ldl", "-lpthread", "-lm", "-o", "target/native-test"]);
    run(c)?;
    run(cmd("target/native-test", [] as [&str; 0]))
}
