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
const OPTIONS_FILE: &str = "/root/.vnc/options";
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

/// The two viewer options, read at each login by the server.
fn options() -> (bool, bool) {
    let text = read(OPTIONS_FILE).unwrap_or_default();
    let mut view = false;
    let mut ssh = false;
    for l in text.lines() {
        match l.trim() {
            "view-only" => view = true,
            "ssh-only" => ssh = true,
            _ => {}
        }
    }
    (view, ssh)
}

fn has_password() -> bool {
    read(PASSWORD_FILE).is_some_and(|t| !t.trim().is_empty())
}

pub fn state(me: &Account) -> String {
    let _ = me;
    let port = saved_port();
    let busy = super::service::helper_running(NAME);
    let on = enabled();
    let up = running(port);
    let (view_only, ssh_only) = options();
    let viewers = crate::winserver::vnc::viewers();
    let addr = address().map_or_else(String::new, |ip| {
        // What a viewer types: a Mac's Screen Sharing takes the vnc:// form,
        // a plain viewer the address and port.
        #[cfg(feature = "wyse")]
        { command(port, &ip) }
        #[cfg(not(feature = "wyse"))]
        { format!("{ip}:{port}") }
    });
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
    format!("on\t{}\nbusy\t{}\nport\t{port}\nblocked\t{}\nlevel\t{level}\nstatus\t{}\npassword\t{}\nview-only\t{}\nssh-only\t{}\nviewers\t{viewers}\naddress\t{addr}\n", u8::from(wanted), u8::from(busy), u8::from(blocked), status.replace(['\t', '\n'], " "), u8::from(has_password()), u8::from(view_only), u8::from(ssh_only))
}

pub fn set(rest: &str, info: &Info) -> String {
    let words: Vec<&str> = rest.split_whitespace().collect();
    if words.first() == Some(&"option") {
        return option(info, &words);
    }
    if words.as_slice() == ["disconnect"] {
        return disconnect(info);
    }
    let (on, port) = match words.as_slice() {
        ["set", s @ ("on" | "off")] => (*s == "on", None),
        ["set", s @ ("on" | "off"), port] => (*s == "on", Some(*port)),
        _ => return "error\tusage: vnc set on|off [PORT], option view-only|ssh-only on|off, disconnect".to_string(),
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
    if on && !has_password() {
        return "error\tSet a password first: choose Password… in Screen Sharing, or run vncpasswd.".to_string();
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

/// The two viewer options, written by the daemon where only root can read
// them; the server reads the file at each login. `ssh-only` moves the
// listener to the loopback, so the daemon is restarted for it.
fn option(info: &Info, words: &[&str]) -> String {
    let (name, what) = match words {
        [_, name @ ("view-only" | "ssh-only"), what @ ("on" | "off")] => (*name, *what),
        _ => return "error\tusage: vnc option view-only|ssh-only on|off".to_string(),
    };
    if super::service::helper_running(NAME) {
        return "error\tScreen Sharing is still changing. Try again in a moment.".to_string();
    }
    let args = [NAME, "option", name, what].map(String::from);
    crate::println!("screen sharing: {name} {what}");
    match super::service::helper(*info, HELPER, NAME, &args) {
        Ok(()) => "pending".to_string(),
        Err(e) => format!("error\tScreen Sharing could not be changed: {e}."),
    }
}

/// Every connected viewer loses its picture at once.
fn disconnect(info: &Info) -> String {
    let args = [NAME, "disconnect"].map(String::from);
    match super::service::helper(*info, HELPER, NAME, &args) {
        Ok(()) => "pending".to_string(),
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
