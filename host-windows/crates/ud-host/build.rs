//! Compiles the C FFmpeg wrapper and copies FFmpeg's DLLs next to the exe.

use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=FFMPEG_DIR");
    println!("cargo:rerun-if-changed=csrc/ud_ffmpeg.c");
    println!("cargo:rerun-if-changed=ud-host.rc");
    println!("cargo:rerun-if-changed=../../../assets/icon/usb-display.ico");

    // Icon + version info (needs rc.exe from the Windows SDK; skipped with a warning if absent).
    let ver: Vec<String> = env::var("CARGO_PKG_VERSION").unwrap().split('.').map(str::to_owned).collect();
    let macros = [
        format!("UD_VER={},{},{},0", ver[0], ver[1], ver[2]),
        format!("UD_VER_STR=\"{}\"", env::var("CARGO_PKG_VERSION").unwrap()),
    ];
    match embed_resource::compile("ud-host.rc", &macros).manifest_optional() {
        Ok(()) => {}
        Err(e) => panic!("ud-host.rc: {e}"),
    }

    let dir = PathBuf::from(env::var("FFMPEG_DIR").unwrap_or_else(|_| {
        panic!("FFMPEG_DIR is not set. Run host-windows/scripts/setup-deps.ps1 or point FFMPEG_DIR to an FFmpeg 7+ shared build.")
    }));
    let include = dir.join("include");
    let lib = dir.join("lib");
    if !include.join("libavcodec").join("avcodec.h").exists() || !lib.join("avcodec.lib").exists() {
        panic!(
            "FFmpeg dev files not found in {} (need include/ and lib/avcodec.lib). Run host-windows/scripts/setup-deps.ps1.",
            dir.display()
        );
    }

    cc::Build::new()
        .file("csrc/ud_ffmpeg.c")
        .include(&include)
        .warnings(true)
        .compile("ud_ffmpeg");

    println!("cargo:rustc-link-search=native={}", lib.display());
    println!("cargo:rustc-link-lib=dylib=avcodec");
    println!("cargo:rustc-link-lib=dylib=avutil");

    // target/<profile>/ â€” so `cargo run` finds avcodec-*.dll etc.
    // OUT_DIR is target/<profile>/build/<pkg>[-hash|/hash]/out depending on the cargo version.
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let profile_dir = out_dir
        .ancestors()
        .find(|p| p.file_name().is_some_and(|n| n == "build"))
        .and_then(|b| b.parent());
    if let Some(profile_dir) = profile_dir {
        if let Ok(entries) = fs::read_dir(dir.join("bin")) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dll")) {
                    let dst = profile_dir.join(entry.file_name());
                    let stale = match (fs::metadata(&path), fs::metadata(&dst)) {
                        (Ok(s), Ok(d)) => s.len() != d.len(),
                        _ => true,
                    };
                    if stale {
                        let _ = fs::copy(&path, &dst);
                    }
                }
            }
        }
    }
}
