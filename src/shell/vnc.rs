use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::commands::Info;
use crate::accounts::Account;
use crate::sync::SpinLock;
use crate::{net, process, vfs};

const HELPER: &str = "/System/Library/CoreServices/vncd.app";
const NAME: &str = "vncd";
const LABEL: &str = "com.bramble.vncd";
const PORT_FILE: &str = "/root/.vnc/port";
const PASSWORD_FILE: &str = "/root/.vnc/passwd";
const FAILED: &str = "/var/run/com.bramble.vncd.error";
const DEFAULT_PORT: u16 = 5900;

static TURNING: SpinLock<bool> = SpinLock::new(false);

fn read(path: &str) -> Option<String> {
    let data = vfs::with(|v| v.resolve(vfs::ROOT, path).and_then(|id| v.read(id)).ok()).flatten()?;
    String::from_utf8(data).ok()
}

fn enabled() -> bool {
    let Some(text) = read("/root/Library/Preferences/com.bramble.launchd/disabled.plist") else {
        return false
    };
    let key = format!("<key>{LABEL}</key>");
    text.find(&key).is_some_and(|at| text[at + key.len()..].trim_start().starts_with("<false/>"))
}

fn saved_port() -> u16 {
    read(PORT_FILE)
        .and_then(|t| t.trim().parse().ok())
        .filter(|&p| p > 0)
        .unwrap_or(DEFAULT_PORT)
}

fn running(port: u16) -> bool {
    net::tcp_listening(port) && process::list().iter().any(|p| p.uid == 0 && !p.zombie && p.name.starts_with(NAME))
}

fn failure() -> Option<(bool, String)> {
    let text = read(FAILED)?;
    let (what, why) = text.trim().split_once('\t')?;
    Some((what == "on", why.to_string()))
}

fn address() -> Option<String> {
    let list = net::interfaces();
    let up = || list.iter().filter(|i| i.up);
    up().find_map(|i| i.addr.map(|(a, _)| net::show(a)))
        .or_else(|| up().flat_map(|i| i.addrs6.iter()).find(|a| a.state.usable() && !net::ipv6::link_local(&a.ip)).map(|a| net::ipv6::show(a.ip)))
}

fn command(port: u16, ip: &str) -> String {
    format!("vnc://{ip}:{port}")
}

pub fn state(me: &Account) -> String {
    let _ = me;
    let port = saved_port();
    let busy = super::service::helper_running(NAME);
    let on = enabled();
    let up = running(port);
    let wanted = if busy { *TURNING.lock() } else { on || up };
    let (level, status) = match failure() {
        _ if busy => ("busy", String::from(if wanted { "Turning Screen Sharing on…" } else { "Turning Screen Sharing off…" })),
        Some((false, why)) if on || up => ("error", format!("Screen Sharing could not be turned off: {why}")),
        Some((true, why)) if !up => ("error", format!("Screen Sharing could not start: {why}")),
        _ if up => match address() {
            Some(ip) if on => ("on", format!("Screen Sharing on: {}", command(port, &ip))),
            Some(ip) => ("on", format!("Screen Sharing on until the next restart: {}", command(port, &ip))),
            None => ("on", format!("Screen Sharing on, port {port}, but this computer has no network address yet.")),
        },
        _ if on => ("error", format!("Screen Sharing is on, but the server is not running; see log show --process {LABEL}.")),
        _ => ("off", String::from("Screen Sharing is off.")),
    };
    let blocked = wanted && net::pf::blocks_tcp_in(port);
    format!("on\t{}\nbusy\t{}\nport\t{port}\nblocked\t{}\nlevel\t{level}\nstatus\t{}\n", u8::from(wanted), u8::from(busy), u8::from(blocked), status.replace(['\t', '\n'], " "))
}

pub fn set(rest: &str, info: &Info) -> String {
    let words: Vec<&str> = rest.split_whitespace().collect();
    let (on, port) = match words.as_slice() {
        ["set", s @ ("on" | "off")] => (*s == "on", None),
        ["set", s @ ("on" | "off"), port] => (*s == "on", Some(*port)),
        _ => return "error\tusage: vnc set on|off [PORT]".to_string(),
    };
    let port = match port {
        Some(p) => match p.parse::<u16>() {
            Ok(p) if p > 0 => p,
            _ => return "error\tThe port must be a number from 1 to 65535.".to_string(),
        },
        None => saved_port(),
    };
    if super::service::helper_running(NAME) {
        return "error\tScreen Sharing is still changing. Try again in a moment.".to_string();
    }
    if on && net::tcp_listening(port) && !running(port) {
        return format!("error\tPort {port} is already in use by another program. Choose another port.");
    }
    let port_s = port.to_string();
    let args = [NAME, "set", if on { "on" } else { "off" }, &port_s].map(String::from);
    *TURNING.lock() = on;
    match super::service::helper(*info, HELPER, NAME, &args) {
        Ok(()) => {
            crate::println!("screen sharing: switching {} (port {port})", if on { "on" } else { "off" });
            "pending".to_string()
        }
        Err(e) => format!("error\tScreen Sharing could not be changed: {e}."),
    }
}

/// Keep a new password where only root can read it; the server reads it at each login. The old
/// VNC login uses the first 8 characters and no more.
pub fn set_password(text: &str) -> Result<(), String> {
    if text.len() < 8 || !text.bytes().all(|b| (0x20..0x7F).contains(&b)) {
        return Err("use at least 8 letters, digits and signs".to_string());
    }
    let mut bytes = b"vnc:".to_vec();
    bytes.extend_from_slice(text.as_bytes());
    let done = vfs::with(|v| {
        let file = match v.resolve(vfs::ROOT, PASSWORD_FILE) {
            Ok(f) => f,
            Err(_) => {
                let dir = match v.resolve(vfs::ROOT, "/root/.vnc") {
                    Ok(d) => d,
                    Err(_) => {
                        let root = v.resolve(vfs::ROOT, "/root").ok()?;
                        v.create(root, ".vnc", true, 0, 0).ok()?
                    }
                };
                v.set_mode(dir, 0o700).ok()?;
                v.create(dir, "passwd", false, 0, 0).ok()?
            }
        };
        v.set_mode(file, 0o600).ok()?;
        v.write(file, &bytes, false).ok()
    });
    super::users::wipe_bytes(bytes);
    done.flatten().ok_or_else(|| format!("{PASSWORD_FILE} could not be written"))
}
