use std::env;
use std::path::PathBuf;
use std::process::Command;

const LIBS: [&str; 7] = ["avformat", "avcodec", "swscale", "swresample", "avutil", "dav1d", "z"];

fn run(command: &mut Command, what: &str) {
    let ok = command.status().map(|s| s.success()).unwrap_or(false);
    assert!(ok, "{what} failed; Player needs zig on the PATH to build its media glue");
}

fn main() {
    let dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"));
    let arch = env::var("CARGO_CFG_TARGET_ARCH").expect("cargo sets CARGO_CFG_TARGET_ARCH");
    let (triple, tune, libs) = match arch.as_str() {
        "x86_64" => ("x86_64-linux-musl", Some("-mcpu=goldmont_plus"), "../../../build/x86_64/libs/root/usr"),
        _ => ("aarch64-linux-musl", None, "../../../build/libs/root/usr"),
    };
    let usr = env::var_os("BRAMBLE_MEDIA").map_or_else(|| dir.join(libs), PathBuf::from);
    let lib = usr.join("lib");
    let missing: Vec<&str> = LIBS.iter().copied().filter(|l| !lib.join(format!("lib{l}.a")).is_file()).collect();
    assert!(missing.is_empty(), "Player links ffmpeg, dav1d and zlib, but {} has no {}; run make player-libs, or set BRAMBLE_MEDIA to a usr folder that has them", lib.display(), missing.join(", "));
    let out = PathBuf::from(env::var("OUT_DIR").expect("cargo sets OUT_DIR"));
    let obj = out.join("media.o");
    let archive = out.join("libplayermedia.a");
    run(Command::new("zig").args(["cc", "-target", triple]).args(tune).args(["-O2", "-fPIE", "-Wall", "-c"]).arg(dir.join("src/media.c")).arg("-I").arg(usr.join("include")).arg("-o").arg(&obj), "zig cc");
    let _ = std::fs::remove_file(&archive);
    run(Command::new("zig").arg("ar").arg("rcs").arg(&archive).arg(&obj), "zig ar");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-search=native={}", lib.display());
    println!("cargo:rustc-link-lib=static=playermedia");
    for l in LIBS {
        println!("cargo:rustc-link-lib=static={l}");
    }
    println!("cargo:rerun-if-changed=src/media.c");
    println!("cargo:rerun-if-env-changed=BRAMBLE_MEDIA");
    for l in LIBS {
        println!("cargo:rerun-if-changed={}", lib.join(format!("lib{l}.a")).display());
    }
}
