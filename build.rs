use std::{env, fs, path::Path};

fn main() {
    let dir = env::var("CARGO_MANIFEST_DIR").unwrap();
    if env::var_os("CARGO_FEATURE_WYSE").is_some() {
        // The UEFI loader places every PT_LOAD at its p_paddr and jumps to
        // e_entry at physical 0x0100_0000; the script hard-codes the base.
        println!("cargo:rustc-link-arg=-T{dir}/link-wyse.ld");
        println!("cargo:rerun-if-changed=link-wyse.ld");
        println!("cargo:rerun-if-changed=src/arch/x86_64/boot.S");
    } else {
        let base = if env::var_os("CARGO_FEATURE_VIRT").is_some() { "0x40280000" } else { "0x80000" };
        println!("cargo:rustc-link-arg=--defsym=__kernel_base={base}");
        println!("cargo:rustc-link-arg=-T{dir}/link.ld");
        println!("cargo:rerun-if-changed=link.ld");
        println!("cargo:rerun-if-changed=src/arch/aarch64/boot.s");
    }

    // The vDSO page is a build product of `make vdso`, and a clean checkout - or
    // a bare `cargo build`, or `cargo clippy` - does not have it. Point the
    // include at the real file when there is one, and at an empty stand-in in
    // OUT_DIR when there is not, so the crate always compiles and an absent page
    // is a complete answer: the kernel reads the image, sees nothing to map, and
    // lets every program make the system call it made before.
    //
    // The stand-in deliberately lives in OUT_DIR and not at
    // `build/<arch>/vdso.bin`. Writing an empty file there would leave a fresh,
    // empty artifact that `make` would consider newer than its sources, and the
    // next image build would embed nothing without a word of complaint.
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let real = Path::new(&dir).join("build").join(&arch).join("vdso.bin");
    println!("cargo:rerun-if-changed={}", real.display());
    let out = env::var("OUT_DIR").unwrap();
    let image = if real.as_path().exists() && real.metadata().is_ok_and(|m| m.len() > 0) {
        real
    } else {
        let placeholder = Path::new(&out).join("vdso-empty.bin");
        let _ = fs::write(&placeholder, b"");
        placeholder
    };
    println!("cargo:rustc-env=VDSO_IMAGE={}", image.display());

    println!("cargo:rerun-if-changed=accounts");
    println!("cargo:rerun-if-changed=scripts/default-accounts");
    let own = Path::new(&dir).join("accounts");
    let source = if env::var_os("CARGO_FEATURE_QEMU").is_none() && own.exists() { "accounts" } else { "scripts/default-accounts" };
    let text = fs::read_to_string(Path::new(&dir).join(source)).unwrap_or_default();
    let default = fs::read_to_string(Path::new(&dir).join("scripts/default-accounts")).unwrap_or_default();
    for (n, line) in text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty() && !l.trim().starts_with('#')) {
        let fields: Vec<&str> = line.trim().split(':').collect();
        let valid = fields.len() == 7
            && !fields[0].is_empty()
            && fields[1].starts_with("$6$")
            && fields[2].parse::<u32>().is_ok()
            && fields[3].parse::<u32>().is_ok();
        if !valid {
            panic!("{source} line {}: expected name:$6$hash:uid:gid:comment:home:shell", n + 1);
        }
    }
    let epoch = env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or_else(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()));
    println!("cargo:rustc-env=BRAMBLE_BUILD_EPOCH={epoch}");
    let out = env::var("OUT_DIR").unwrap();
    fs::write(Path::new(&out).join("accounts"), text).unwrap();
    fs::write(Path::new(&out).join("default-accounts"), default).unwrap();
}
