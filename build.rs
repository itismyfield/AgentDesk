use std::{fs, path::Path};

fn main() {
    rerun_if_changed_recursively(Path::new("migrations/postgres"));
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let source = "native/macos/sc_capture.m";
        println!("cargo:rerun-if-changed={source}");
        cc::Build::new()
            .file(source)
            .flag("-fobjc-arc")
            .flag("-fblocks")
            .compile("sc_capture");
        println!("cargo:rustc-link-lib=objc");
        for name in [
            "Foundation",
            "ApplicationServices",
            "AppKit",
            "CoreGraphics",
            "CoreVideo",
            "CoreMedia",
            "CoreImage",
            "ImageIO",
            "ScreenCaptureKit",
        ] {
            println!("cargo:rustc-link-lib=framework={name}");
        }
    }
}

fn rerun_if_changed_recursively(path: &Path) {
    println!("cargo:rerun-if-changed={}", path.display());

    let Ok(entries) = fs::read_dir(path) else {
        return;
    };

    for entry in entries.flatten() {
        let child_path = entry.path();
        if child_path.is_dir() {
            rerun_if_changed_recursively(&child_path);
        } else {
            println!("cargo:rerun-if-changed={}", child_path.display());
        }
    }
}
