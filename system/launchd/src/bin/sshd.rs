use std::fs;
use std::io::ErrorKind;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::time::{Duration, Instant};

use launchd::{client, sys};

const LABEL: &str = "com.bramble.sshd";
const TARGET: &str = "system/com.bramble.sshd";
const PLIST: &str = "/System/Library/LaunchDaemons/com.bramble.sshd.plist";
const DROPBEAR: &str = "/Applications/dropbear.app";
const KEYS: &str = "/root/.dropbear";
const PORT_FILE: &str = "/root/.dropbear/port";
const ADDR_FILE: &str = "/root/.dropbear/addr";
const PIDFILE: &str = "/root/.dropbear/dropbear.pid";
const RANDOM_MARK: &str = "/root/.dropbear/random";
const RANDOM_GENERATOR: &str = "2";
const FAILED: &str = "/var/run/com.bramble.sshd.error";
const WAIT: Duration = Duration::from_secs(5);
const LISTEN_WAIT: Duration = Duration::from_secs(30);

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |k: usize| args.get(k).map(String::as_str);
    let code = match arg(0) {
        Some("-D") => daemon(),
        None | Some("status") => status(),
        Some("start") => start(arg(1), false),
        Some("stop") => stop(),
        Some("enable") => start(arg(1), true),
        Some("disable") => disable(),
        Some("set") => set(arg(1), arg(2)),
        Some(other) => {
            println!("sshd: unknown action '{other}'; use start [PORT], stop, status, enable [PORT], disable or set on|off [PORT]");
            2
        }
    };
    std::process::exit(code);
}

fn saved_port() -> u16 {
    fs::read_to_string(PORT_FILE).ok().and_then(|t| t.trim().parse().ok()).filter(|&p| p > 0).unwrap_or(22)
}

fn running() -> Result<Option<i32>, String> {
    let r = client::request(&[String::from("print"), String::from(TARGET)])?;
    if r.status != 0 {
        return Ok(None);
    }
    let pid = r.text.lines().find_map(|l| l.trim().strip_prefix("pid = ")?.parse().ok());
    Ok(pid)
}

fn loaded() -> bool {
    client::request(&[String::from("print"), String::from(TARGET)]).is_ok_and(|r| r.status == 0)
}

fn note(on: bool, why: &str) {
    let _ = fs::write(FAILED, format!("{}\t{why}\n", if on { "on" } else { "off" }));
}

fn failed(on: bool, why: &str) -> i32 {
    println!("sshd: {why}");
    note(on, why);
    1
}

fn succeeded() {
    let _ = fs::remove_file(FAILED);
}

fn taken(port: u16) -> bool {
    matches!(TcpListener::bind(("0.0.0.0", port)), Err(e) if e.kind() == ErrorKind::AddrInUse)
}

fn ask(args: &[&str]) -> Result<(), String> {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let r = client::request(&args)?;
    if r.status == 0 { Ok(()) } else { Err(r.text.trim().to_string()) }
}

fn status() -> i32 {
    match running() {
        Ok(Some(pid)) => {
            println!("sshd is running (port {}, pid {pid})", saved_port());
            0
        }
        Ok(None) => {
            println!("sshd is not running; start it with sshd start");
            3
        }
        Err(e) => {
            println!("sshd: {e}");
            1
        }
    }
}

fn root(what: &str) -> bool {
    if unsafe { sys::getuid() } != 0 {
        println!("sshd: only root can {what}");
        return false;
    }
    true
}

fn parse_port(text: Option<&str>) -> Option<u16> {
    match text.map(str::parse::<u16>) {
        None => Some(22),
        Some(Ok(p)) if p > 0 => Some(p),
        _ => {
            println!("sshd: the port must be a number from 1 to 65535");
            None
        }
    }
}

fn keys_folder() -> bool {
    if fs::metadata(KEYS).is_err() && fs::create_dir_all(KEYS).is_err() {
        return false;
    }
    fs::set_permissions(KEYS, fs::Permissions::from_mode(0o700)).is_ok()
}

fn save_port(port: u16) -> Result<(), String> {
    if !keys_folder() {
        return Err(format!("cannot create {KEYS}"));
    }
    fs::write(PORT_FILE, format!("{port}\n")).and_then(|_| fs::set_permissions(PORT_FILE, fs::Permissions::from_mode(0o600))).map_err(|_| format!("cannot write {PORT_FILE}"))?;
    // The word of where the listener stands, where the name-teller can read it: the shell
    // stands on the wire, never on the box's own address alone.
    fs::write(ADDR_FILE, "0.0.0.0\n").and_then(|()| fs::set_permissions(ADDR_FILE, fs::Permissions::from_mode(0o600))).map_err(|_| format!("cannot write {ADDR_FILE}"))
}

fn start(port: Option<&str>, enable: bool) -> i32 {
    if !root(if enable { "change how the SSH server starts" } else { "start the SSH server" }) {
        return 1;
    }
    let Some(port) = parse_port(port) else { return 2 };
    let now = match running() {
        Ok(p) => p,
        Err(e) => return failed(true, &e),
    };
    if !enable && let Some(pid) = now {
        println!("sshd is already running (port {}, pid {pid})", saved_port());
        return 1;
    }
    if fs::metadata(DROPBEAR).is_err() {
        return failed(true, &format!("{DROPBEAR} is not installed"));
    }
    let moved = now.is_some() && port != saved_port();
    if (now.is_none() || moved) && taken(port) {
        return failed(true, &format!("port {port} is already in use by another program"));
    }
    if let Err(e) = save_port(port) {
        return failed(true, &e);
    }
    if enable {
        if let Err(e) = ask(&["enable", TARGET]) {
            return failed(true, &e);
        }
        println!("sshd will start at boot on port {port}");
        if now.is_some() && !moved {
            succeeded();
            return 0;
        }
    }
    let _ = fs::remove_file(PIDFILE);
    let asked = if moved {
        ask(&["kickstart", "-k", TARGET])
    } else if loaded() {
        ask(&["kickstart", TARGET])
    } else {
        ask(&["load", "-F", PLIST])
    };
    if let Err(e) = asked {
        return failed(true, &e);
    }
    let end = Instant::now() + WAIT;
    let mut pid = None;
    while pid.is_none() && Instant::now() < end {
        pid = running().ok().flatten().filter(|&p| Some(p) != now);
        if pid.is_none() {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let Some(mut pid) = pid else {
        return failed(true, &format!("the SSH server did not start; see log show --process {LABEL}"));
    };
    let end = Instant::now() + LISTEN_WAIT;
    while Instant::now() < end {
        if listening(pid) {
            println!("sshd started on port {port}; its log is in /var/log/system.log");
            succeeded();
            return 0;
        }
        std::thread::sleep(Duration::from_millis(50));
        match running() {
            Ok(Some(p)) => pid = p,
            Ok(None) => return failed(true, &format!("the SSH server stopped before it took connections on port {port}; see log show --process {LABEL}")),
            Err(_) => {}
        }
    }
    failed(true, &format!("the SSH server did not take connections on port {port} within {} s; see log show --process {LABEL}", LISTEN_WAIT.as_secs()))
}

fn listening(pid: i32) -> bool {
    fs::read_to_string(PIDFILE).ok().and_then(|t| t.trim().parse::<i32>().ok()) == Some(pid)
}

fn end_server() -> Result<(), String> {
    ask(&["bootout", TARGET])?;
    let end = Instant::now() + WAIT;
    while Instant::now() < end {
        if !loaded() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(String::from("still stopping"))
}

fn stop() -> i32 {
    if !root("stop the SSH server") {
        return 1;
    }
    match running() {
        Ok(Some(_)) => {}
        Ok(None) => {
            println!("sshd is not running");
            if loaded() {
                let _ = ask(&["bootout", TARGET]);
            }
            return 1;
        }
        Err(e) => return failed(false, &e),
    }
    if let Err(e) = end_server() {
        return failed(false, &e);
    }
    println!("sshd stopped");
    succeeded();
    0
}

fn disable() -> i32 {
    if !root("change how the SSH server starts") {
        return 1;
    }
    match ask(&["disable", TARGET]) {
        Ok(()) => {
            println!("sshd will not start at boot");
            succeeded();
            0
        }
        Err(e) => failed(false, &e),
    }
}

fn set(state: Option<&str>, port: Option<&str>) -> i32 {
    let port = port.map_or_else(|| saved_port().to_string(), String::from);
    match state {
        Some("on") => start(Some(&port), true),
        Some("off") => off(&port),
        _ => {
            println!("sshd: use set on|off [PORT]");
            2
        }
    }
}

fn off(port: &str) -> i32 {
    if !root("change how the SSH server starts") {
        return 1;
    }
    let Some(port) = parse_port(Some(port)) else { return 2 };
    if port != saved_port()
        && let Err(e) = save_port(port)
    {
        return failed(false, &e);
    }
    if let Err(e) = ask(&["disable", TARGET]) {
        return failed(false, &e);
    }
    if loaded()
        && let Err(e) = end_server()
    {
        return failed(false, &e);
    }
    println!("sshd is off and will not start at boot");
    succeeded();
    0
}

fn renew_weak_keys() {
    if fs::read_to_string(RANDOM_MARK).is_ok_and(|v| v.trim() == RANDOM_GENERATOR) {
        return;
    }
    let mut gone = Vec::new();
    let mut kept = Vec::new();
    for e in fs::read_dir(KEYS).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("dropbear_") && name.ends_with("_host_key") {
            if fs::remove_file(e.path()).is_ok() { gone.push(name) } else { kept.push(name) }
        }
    }
    if !kept.is_empty() {
        eprintln!("sshd: cannot remove host keys made by the old random generator: {}", kept.join(", "));
        return;
    }
    if fs::write(RANDOM_MARK, format!("{RANDOM_GENERATOR}\n")).and_then(|_| fs::set_permissions(RANDOM_MARK, fs::Permissions::from_mode(0o600))).is_err() {
        eprintln!("sshd: cannot write {RANDOM_MARK}; host keys will be checked again at the next start");
    }
    if !gone.is_empty() {
        eprintln!("sshd: removed host keys made before random generator {RANDOM_GENERATOR} ({}); dropbear makes new ones, so clients will see a new host key", gone.join(", "));
    }
}

fn daemon() -> i32 {
    if fs::metadata(DROPBEAR).is_err() {
        eprintln!("sshd: {DROPBEAR} is not installed; the SSH server stays off");
        note(true, &format!("{DROPBEAR} is not installed"));
        return 0;
    }
    if !keys_folder() {
        eprintln!("sshd: cannot create {KEYS}");
        note(true, &format!("cannot create {KEYS}"));
        return 1;
    }
    renew_weak_keys();
    let port = saved_port();
    if taken(port) {
        let why = format!("port {port} is already in use by another program");
        eprintln!("sshd: {why}");
        note(true, &why);
        return 1;
    }
    let port = port.to_string();
    let e = Command::new(DROPBEAR).arg0("dropbear.app").args(["-F", "-E", "-R", "-p", &port]).exec();
    eprintln!("sshd: cannot run {DROPBEAR}: {e}");
    1
}
