use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const TARGET: &str = "aarch64-unknown-linux-musl";

const STACK: &str = "1M";

const USAGE: &str = "usage: bramble-app new rust|c NAME | bramble-app build [--release] [--target aarch64-unknown-linux-musl|x86_64-unknown-linux-musl] | bramble-app port | bramble-app env [--target aarch64-unknown-linux-musl|x86_64-unknown-linux-musl]";

const RUST_MISSING: &str = "Rust is not installed. Install it from https://rustup.rs, then run:\n  rustup target add aarch64-unknown-linux-musl";

const RUST_FLAGS: &str = r#"target.aarch64-unknown-linux-musl.rustflags=["-C","relocation-model=pie","-C","linker=rust-lld","-C","link-self-contained=yes","-C","link-arg=-pie","-C","link-arg=--no-dynamic-linker","-C","link-arg=-z","-C","link-arg=max-page-size=4096"]"#;

/// The compiler wrappers carry the zig target, so they are written for the target being built and
/// one folder cannot hold two arches' wrappers at once.
fn wrappers_for(zig_target: &str) -> [(&'static str, String); 4] {
    let cc = format!("#!/bin/sh\nlink=-pie\npic=-fPIE\nfor a in \"$@\"; do case \"$a\" in -c|-S|-E) link= ;; -shared) link= pic=-fPIC ;; esac; done\nexec zig cc -target {zig_target} $pic $link \"$@\"\n");
    let cxx = format!("#!/bin/sh\nlink=-pie\npic=-fPIE\nfor a in \"$@\"; do case \"$a\" in -c|-S|-E) link= ;; -shared) link= pic=-fPIC ;; esac; done\nexec zig c++ -target {zig_target} $pic $link \"$@\"\n");
    [
        ("cc", cc),
        ("c++", cxx),
        ("ar", String::from("#!/bin/sh\nexec zig ar \"$@\"\n")),
        ("ranlib", String::from("#!/bin/sh\nexec zig ranlib \"$@\"\n")),
    ]
}

const ZIG_MISSING: &str = "zig is not installed. Install it from https://ziglang.org/download and put it on your PATH";

fn fail(message: impl AsRef<str>) -> ExitCode {
    eprintln!("bramble-app: {}", message.as_ref());
    ExitCode::FAILURE
}

/// The CARGO environment variable names the cargo to run, matching what
/// cargo itself sets for the processes it launches.
fn cargo_command() -> Command {
    Command::new(env::var_os("CARGO").unwrap_or_else(|| std::ffi::OsString::from("cargo")))
}

fn template(kind: &str) -> Option<&'static str> {
    match kind {
        "rust" => Some("rust-template"),
        "c" => Some("c-template"),
        _ => None,
    }
}

fn sdk_dir() -> Option<PathBuf> {
    if let Ok(dir) = env::var("BRAMBLE_SDK") {
        return Some(PathBuf::from(dir));
    }
    let exe = env::current_exe().ok()?;
    let mut at = exe.parent()?.to_path_buf();
    for _ in 0..6 {
        let candidate = at.join("sdk");
        if candidate.join("rust-template").is_dir() {
            return Some(candidate);
        }
        at = at.parent()?.to_path_buf();
    }
    None
}

fn copy_template(from: &Path, to: &Path, name: &str) -> Result<(), String> {
    if to.exists() {
        return Err(format!("{} already exists", to.display()));
    }
    let mut stack = vec![(from.to_path_buf(), to.to_path_buf())];
    while let Some((src, dst)) = stack.pop() {
        fs::create_dir_all(&dst).map_err(|e| format!("cannot create {}: {e}", dst.display()))?;
        let entries = fs::read_dir(&src).map_err(|e| format!("cannot read {}: {e}", src.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("cannot read {}: {e}", src.display()))?;
            let path = entry.path();
            let target = dst.join(entry.file_name());
            if path.is_dir() {
                stack.push((path, target));
            } else {
                let text = fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
                let replaced = text.replace("{{name}}", name);
                fs::write(&target, replaced).map_err(|e| format!("cannot write {}: {e}", target.display()))?;
            }
        }
    }
    Ok(())
}

fn new_app(kind: &str, name: &str) -> Result<(), String> {
    let Some(template) = template(kind) else {
        return Err(format!("unknown template '{kind}', use rust or c"));
    };
    if !name.starts_with(|c: char| c.is_ascii_alphabetic()) || name.len() > 64 || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err(format!("'{name}' is not a valid app name (a letter, then letters, digits, - and _, at most 64)"));
    }
    let Some(sdk) = sdk_dir() else {
        return Err(String::from("cannot find the SDK templates; set BRAMBLE_SDK to the sdk folder"));
    };
    let from = sdk.join(template);
    if !from.is_dir() {
        return Err(format!("the {template} folder is missing from {}", sdk.display()));
    }
    let to = env::current_dir().map_err(|e| format!("cannot find the current folder: {e}"))?.join(name);
    copy_template(&from, &to, name)?;
    println!("created {} from the {kind} template", to.display());
    println!("next: cd {} && bramble-app build", name);
    Ok(())
}

fn setting(text: &str, key: &str) -> Option<String> {
    for line in text.lines().map(str::trim) {
        let Some((k, v)) = line.split_once('=') else { continue };
        if k.trim() == key {
            return Some(v.trim().trim_matches('"').to_string());
        }
    }
    None
}

fn permission_list(value: &str) -> Vec<String> {
    let inner = value.trim().trim_start_matches('[').trim_end_matches(']');
    inner.split(',').map(|p| p.trim().trim_matches('"').trim().to_string()).filter(|p| !p.is_empty()).collect()
}

fn run(command: &mut Command, what: &str, hint: &str) -> Result<(), String> {
    let status = command.status().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            String::from(hint)
        } else {
            format!("cannot run {what}: {e}")
        }
    })?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{what} failed with {status}"))
    }
}

fn target_of(value: &str) -> Result<(&'static str, &'static str), String> {
    match value {
        "aarch64-unknown-linux-musl" => Ok(("aarch64-unknown-linux-musl", "aarch64-linux-musl")),
        "x86_64-unknown-linux-musl" => Ok(("x86_64-unknown-linux-musl", "x86_64-linux-musl")),
        other => Err(format!("--target must be aarch64-unknown-linux-musl or x86_64-unknown-linux-musl, got {other}")),
    }
}

fn build(args: &[String]) -> Result<(), String> {
    let release = args.iter().any(|a| a == "--release");
    let (mut rust_target, mut zig_target) = (TARGET, "aarch64-linux-musl");
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--target" {
            let t = it.next().ok_or("--target needs a value")?;
            (rust_target, zig_target) = target_of(t)?;
        }
    }
    let dir = env::current_dir().map_err(|e| format!("cannot find the current folder: {e}"))?;
    let manifest = dir.join("Bramble.toml");
    let text = fs::read_to_string(&manifest).map_err(|_| String::from("there is no Bramble.toml in this folder"))?;
    let name = setting(&text, "name").ok_or("Bramble.toml needs a name")?;
    let profile = if release { "release" } else { "debug" };
    let elf = if dir.join("Cargo.toml").is_file() {
        let mut command = cargo_command();
        command.args(["build", "--target", rust_target]).current_dir(&dir).env("CARGO_TARGET_DIR", dir.join("target")).env_remove("RUSTFLAGS").env_remove("CARGO_ENCODED_RUSTFLAGS");
        if release {
            command.arg("--release");
        }
        run(&mut command, "cargo build", RUST_MISSING)?;
        dir.join("target").join(rust_target).join(profile).join(&name)
    } else if dir.join("main.c").is_file() {
        let mut command = Command::new("zig");
        command.args(["cc", "-target", zig_target, "-fPIE", "-pie"]).arg(if release { "-O2" } else { "-O0" });
        command.args(["main.c", "-o"]).arg(&name).current_dir(&dir);
        run(&mut command, "zig cc", ZIG_MISSING)?;
        dir.join(&name)
    } else {
        return Err(String::from("this folder has neither a Cargo.toml nor a main.c"));
    };
    pack_app(&dir, &text, &elf)
}

fn pack_app(dir: &Path, text: &str, elf: &Path) -> Result<(), String> {
    let name = setting(text, "name").ok_or("Bramble.toml needs a name")?;
    let version = setting(text, "version").ok_or("Bramble.toml needs a version")?;
    let permissions = setting(text, "permissions").map(|p| permission_list(&p)).unwrap_or_default();
    let title = setting(text, "title");
    let opens = setting(text, "opens").map(|p| permission_list(&p)).unwrap_or_default();
    let single = setting(text, "single").is_some_and(|v| v.trim() == "true") || setting(text, "instances").is_some_and(|v| v.trim() == "one");
    let hidden = setting(text, "launchpad").is_some_and(|v| v.trim() == "false");
    let group = setting(text, "group").filter(|g| !g.is_empty());
    let fixed = setting(text, "removable").is_some_and(|v| v.trim() == "false");
    let icon = setting(text, "icon").map(|i| dir.join(i));
    if !elf.is_file() {
        return Err(format!("the build did not produce {}", elf.display()));
    }
    let Some(packer) = packer() else {
        return Err(String::from("cannot find the pack tool; set BRAMBLE_PACK to its path"));
    };
    let output = dir.join(format!("{name}.app"));
    let mut command = Command::new(packer);
    command.arg(elf).arg(&output).args(["--name", &name, "--version", &version]);
    if !permissions.is_empty() {
        command.args(["--permissions", &permissions.join(",")]);
    }
    if let Some(t) = &title {
        command.args(["--title", t]);
    }
    if !opens.is_empty() {
        command.args(["--opens", &opens.join(",")]);
    }
    if single {
        command.args(["--instances", "one"]);
    }
    if hidden {
        command.args(["--launchpad", "no"]);
    }
    if let Some(g) = &group {
        command.args(["--group", g]);
    }
    if fixed {
        command.args(["--removable", "no"]);
    }
    if let Some(i) = &icon {
        command.arg("--icon").arg(i);
    }
    command.args(["--stack", STACK]);
    run(&mut command, "pack", "cannot run pack; set BRAMBLE_PACK to its path")?;
    println!("built {}", output.display());
    Ok(())
}

fn wrappers(dir: &Path, zig_target: &str) -> Result<PathBuf, String> {
    let bin = dir.join(".bramble").join("bin");
    fs::create_dir_all(&bin).map_err(|e| format!("cannot create {}: {e}", bin.display()))?;
    for (name, script) in wrappers_for(zig_target) {
        let path = bin.join(name);
        fs::write(&path, script).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).map_err(|e| format!("cannot mark {} executable: {e}", path.display()))?;
        }
    }
    Ok(bin)
}

fn tool_env(bin: &Path, rust_target: &str) -> Vec<(String, String)> {
    let path = env::var("PATH").unwrap_or_default();
    let at = |n: &str| bin.join(n).display().to_string();
    let prefixed = rust_target.replace('-', "_");
    vec![
        (String::from("CC"), at("cc")),
        (String::from("CXX"), at("c++")),
        (String::from("AR"), at("ar")),
        (String::from("RANLIB"), at("ranlib")),
        (format!("CC_{prefixed}"), at("cc")),
        (format!("CXX_{prefixed}"), at("c++")),
        (format!("AR_{prefixed}"), at("ar")),
        (String::from("PATH"), format!("{}:{path}", bin.display())),
    ]
}

fn jobs() -> String {
    std::thread::available_parallelism().map_or(1, |n| n.get()).to_string()
}

fn make(dir: &Path, vars: &[(String, String)]) -> Result<(), String> {
    let mut command = Command::new("make");
    command.arg("-j").arg(jobs()).current_dir(dir).envs(vars.iter().cloned());
    for (k, v) in vars.iter().filter(|(k, _)| matches!(k.as_str(), "CC" | "CXX" | "AR" | "RANLIB")) {
        command.arg(format!("{k}={v}"));
    }
    run(&mut command, "make", "make is not installed")
}

fn port() -> Result<(), String> {
    let dir = env::current_dir().map_err(|e| format!("cannot find the current folder: {e}"))?;
    let text = fs::read_to_string(dir.join("Bramble.toml")).map_err(|_| String::from("there is no Bramble.toml in this folder; add one with at least name and version"))?;
    let name = setting(&text, "name").ok_or("Bramble.toml needs a name")?;
    let bin = wrappers(&dir, "aarch64-linux-musl")?;
    let vars = tool_env(&bin, TARGET);
    let (default, how) = if let Some(script) = setting(&text, "build") {
        let mut command = Command::new("sh");
        command.args(["-c", &script]).current_dir(&dir).envs(vars.iter().cloned());
        run(&mut command, "the build command", "sh is not installed")?;
        (dir.join(&name), "its build command")
    } else if dir.join("Cargo.toml").is_file() {
        let mut command = cargo_command();
        command.args(["build", "--release", "--target", TARGET, "--config", RUST_FLAGS]).current_dir(&dir).envs(vars.iter().cloned());
        command.env("CARGO_TARGET_DIR", dir.join("target")).env_remove("RUSTFLAGS").env_remove("CARGO_ENCODED_RUSTFLAGS");
        run(&mut command, "cargo build", RUST_MISSING)?;
        (dir.join("target").join(TARGET).join("release").join(&name), "cargo")
    } else if dir.join("CMakeLists.txt").is_file() {
        let out = dir.join("build-bramble");
        let mut command = Command::new("cmake");
        command.arg("-S").arg(&dir).arg("-B").arg(&out).current_dir(&dir).envs(vars.iter().cloned());
        command.args(["-DCMAKE_SYSTEM_NAME=Linux", "-DCMAKE_SYSTEM_PROCESSOR=aarch64", "-DCMAKE_BUILD_TYPE=Release", "-DCMAKE_POSITION_INDEPENDENT_CODE=ON", "-DBUILD_SHARED_LIBS=OFF"]);
        command.arg(format!("-DCMAKE_C_COMPILER={}", bin.join("cc").display())).arg(format!("-DCMAKE_CXX_COMPILER={}", bin.join("c++").display()));
        command.arg(format!("-DCMAKE_AR={}", bin.join("ar").display())).arg(format!("-DCMAKE_RANLIB={}", bin.join("ranlib").display()));
        run(&mut command, "cmake", "cmake is not installed")?;
        let mut command = Command::new("cmake");
        command.arg("--build").arg(&out).args(["--parallel", &jobs()]).current_dir(&dir).envs(vars.iter().cloned());
        run(&mut command, "cmake --build", "cmake is not installed")?;
        (out.join(&name), "cmake")
    } else if dir.join("configure").is_file() {
        let mut command = Command::new("sh");
        command.args(["./configure", "--host=aarch64-linux-musl", "--disable-shared", "--enable-static"]).current_dir(&dir).envs(vars.iter().cloned());
        run(&mut command, "configure", "sh is not installed")?;
        make(&dir, &vars)?;
        (dir.join(&name), "configure and make")
    } else if ["Makefile", "makefile", "GNUmakefile"].iter().any(|m| dir.join(m).is_file()) {
        make(&dir, &vars)?;
        (dir.join(&name), "make")
    } else {
        return Err(String::from("found no Cargo.toml, CMakeLists.txt, configure or Makefile; set build = \"...\" in Bramble.toml"));
    };
    let elf = setting(&text, "binary").map_or(default, |b| dir.join(b));
    println!("built with {how}");
    pack_app(&dir, &text, &elf)
}

fn print_env(args: &[String]) -> Result<(), String> {
    let (rust_target, zig_target) = match args.iter().position(|a| a == "--target") {
        Some(at) => target_of(args.get(at + 1).map(String::as_str).ok_or("--target needs a value")?)?,
        None => (TARGET, "aarch64-linux-musl"),
    };
    let dir = env::current_dir().map_err(|e| format!("cannot find the current folder: {e}"))?;
    let bin = wrappers(&dir, zig_target)?;
    for (k, v) in tool_env(&bin, rust_target) {
        println!("export {k}='{}'", v.replace('\'', "'\\''"));
    }
    println!("# configure scripts: ./configure --host={zig_target} --disable-shared");
    let flags = RUST_FLAGS.replacen("aarch64-unknown-linux-musl", rust_target, 1);
    println!("# cargo: cargo build --release --target {rust_target} --config '{flags}'");
    Ok(())
}

fn packer() -> Option<PathBuf> {
    if let Ok(path) = env::var("BRAMBLE_PACK") {
        return Some(PathBuf::from(path));
    }
    let exe = env::current_exe().ok()?;
    let next = exe.with_file_name("pack");
    next.is_file().then_some(next)
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("new") => match (args.get(1), args.get(2)) {
            (Some(kind), Some(name)) => new_app(kind, name),
            _ => return fail(USAGE),
        },
        Some("build") => build(&args[1..]),
        Some("port") => port(),
        Some("env") => print_env(&args[1..]),
        _ => return fail(USAGE),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => fail(message),
    }
}

#[cfg(test)]
mod tests {
    use super::{permission_list, setting};

    #[test]
    fn opens_is_read_as_a_list() {
        let text = "opens = [\"png\", \"jpg\"]";
        let value = setting(text, "opens").expect("opens is set");
        assert_eq!(permission_list(&value), vec!["png".to_string(), "jpg".to_string()]);
    }

    #[test]
    fn single_true_is_read() {
        let text = "single = true";
        assert_eq!(setting(text, "single").as_deref(), Some("true"));
    }
}
