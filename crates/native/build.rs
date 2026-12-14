fn main() {
    println!("cargo:rerun-if-changed=src");
    // rustdoc only needs the Rust declarations. The docs.rs builder
    // doesn't provide the platform SDKs used by the native renderer.
    println!("cargo:rerun-if-env-changed=DOCS_RS");
    if std::env::var_os("DOCS_RS").is_some() {
        return;
    }
    let mut build = cc::Build::new();
    build.file("src/media.c").std("c11");
    let mut libs = vec![
        "libavformat",
        "libavcodec",
        "libavutil",
        "libswscale",
        "libswresample",
        "libass",
        "libavfilter",
    ];
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap();
    match os.as_str() {
        "macos" => {
            build.flag("-xobjective-c").flag("-fobjc-arc");
            for framework in [
                "CoreImage",
                "CoreVideo",
                "CoreFoundation",
                "CoreGraphics",
                "Metal",
                "Foundation",
            ] {
                println!("cargo:rustc-link-lib=framework={framework}");
            }
        }
        "windows" => {
            build.define("VIDEO_D3D", None).define("VIDEO_PL", None);
            libs.push("libplacebo");
        }
        _ => {
            println!("cargo:rustc-link-lib=dl");
            libs.extend(["libplacebo", "vulkan"]);
            build.define("VIDEO_VK", None).define("VIDEO_PL", None);
        }
    }
    // MinGW resolves archives from left to right. In a native unit test the
    // shim is a separate archive, so emit its link directive before its imports.
    for lib in &libs {
        let pkg = pkg_config::Config::new()
            .cargo_metadata(false)
            .probe(lib)
            .unwrap_or_else(|e| panic!("need {lib} development files: {e}"));
        build.includes(pkg.include_paths);
    }
    build.compile("video_media");
    for lib in libs {
        pkg_config::probe_library(lib).unwrap_or_else(|e| panic!("cannot link {lib}: {e}"));
    }
    if os == "windows" {
        for lib in ["dxgi", "d3d11", "d3d12", "dxguid"] {
            println!("cargo:rustc-link-lib={lib}");
        }
    }
}
