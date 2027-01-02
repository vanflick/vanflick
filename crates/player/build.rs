// Build script: compiles the Objective-C presenter (AppKit window + AVSampleBufferDisplayLayer) and exposes the
// names in brand.toml to the code as compile-time constants, so the visible name lives in one file.
use std::path::Path;

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let brand = std::fs::read_to_string(root.join("brand.toml")).expect("brand.toml at the repository root");
    for key in ["display_name", "command", "bundle_id", "config_dir"] {
        let value = brand
            .lines()
            .map(str::trim)
            .filter(|l| !l.starts_with('#'))
            .find_map(|l| {
                let (k, v) = l.split_once('=')?;
                (k.trim() == key).then(|| v.trim().trim_matches('"').to_string())
            })
            .unwrap_or_else(|| panic!("brand.toml has no {key}"));
        println!("cargo:rustc-env=BRAND_{}={}", key.to_uppercase(), value);
    }
    println!("cargo:rerun-if-changed=../../brand.toml");
    for f in ["presenter.m", "presenter.h", "bar.m", "library.m", "grid.m", "grid.h"] {
        println!("cargo:rerun-if-changed=src/{f}");
    }
    println!("cargo:rerun-if-changed=src/keychain.m");
    println!("cargo:rerun-if-changed=src/proxy.m");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let mut b = cc::Build::new();
        b.file("src/presenter.m")
            .file("src/bar.m")
            .file("src/library.m")
            .file("src/grid.m")
            .file("src/keychain.m")
            .file("src/proxy.m")
            .flag("-fobjc-arc")
            .flag("-Wno-unused-parameter");
        // Keep build-machine paths out of the binary (the artifact PII screen checks this).
        if let Ok(home) = std::env::var("HOME") {
            b.flag(format!("-ffile-prefix-map={home}=~"));
        }
        b.compile("presenter");
        for fw in [
            "Cocoa",
            "AVFoundation",
            "CoreMedia",
            "CoreVideo",
            "QuartzCore",
            "VideoToolbox",
            "IOKit",
            "CoreAudio",
            "Security",
            "CFNetwork",
        ] {
            println!("cargo:rustc-link-lib=framework={fw}");
        }
    }
}
