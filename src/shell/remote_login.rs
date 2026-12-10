use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::commands::Info;
use crate::accounts::Account;
use crate::sync::SpinLock;
use crate::{net, process, vfs};

const HELPER: &str = "/System/Library/CoreServices/sshd.app";
const NAME: &str = "sshd";
const LABEL: &str = "com.bramble.sshd";
const OVERRIDES: &str = "/root/Library/Preferences/com.bramble.launchd/disabled.plist";
const FAILED: &str = "/var/run/com.bramble.sshd.error";

static TURNING: SpinLock<bool> = SpinLock::new(false);

fn read(path: &str) -> Option<String> {
    let data = vfs::with(|v| v.resolve(vfs::ROOT, path).and_then(|id| v.read(id)).ok()).flatten()?;
    String::from_utf8(data).ok()
}

fn enabled() -> bool {
    let Some(text) = read(OVERRIDES) else { return false };
    let key = format!("<key>{LABEL}</key>");
    text.find(&key).is_some_and(|at| text[at + key.len()..].trim_start().starts_with("<false/>"))
}

fn running(port: u16) -> bool {
    net::tcp_listening(port) && process::list().iter().any(|p| p.uid == 0 && !p.zombie && p.name.starts_with("dropbear"))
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

fn command(me: &Account, port: u16, ip: &str) -> String {
    if port == 22 { format!("ssh {}@{ip}", me.name) } else { format!("ssh -p {port} {}@{ip}", me.name) }
}

pub fn state(me: &Account) -> String {
    let port = net::pf::sshd_port();
    let busy = super::service::helper_running(NAME);
    let on = enabled();
    let up = running(port);
    let wanted = if busy { *TURNING.lock() } else { on || up };
    let (level, status) = match failure() {
        _ if busy => ("busy", String::from(if wanted { "Turning Remote Login on…" } else { "Turning Remote Login off…" })),
        Some((false, why)) if on || up => ("error", format!("Remote Login could not be turned off: {why}")),
        Some((true, why)) if !up => ("error", format!("Remote Login could not start: {why}")),
        _ if up => match address() {
            Some(ip) if on => ("on", format!("Remote Login on: {}", command(me, port, &ip))),
            Some(ip) => ("on", format!("Remote Login on until the next restart: {}", command(me, port, &ip))),
            None => ("on", format!("Remote Login on, port {port}, but this computer has no network address yet.")),
        },
        _ if on => ("error", format!("Remote Login is on, but the SSH server is not running; see log show --process {LABEL}.")),
        _ => ("off", String::from("Remote Login is off.")),
    };
    let blocked = wanted && net::pf::blocks_tcp_in(port);
    format!("on\t{}\nbusy\t{}\nport\t{port}\nblocked\t{}\nlevel\t{level}\nstatus\t{}\n", u8::from(wanted), u8::from(busy), u8::from(blocked), status.replace(['\t', '\n'], " "))
}

pub fn set(rest: &str, info: &Info) -> String {
    let words: Vec<&str> = rest.split_whitespace().collect();
    let (on, port) = match words.as_slice() {
        ["set", s @ ("on" | "off"), port] => (*s == "on", *port),
        _ => return "error\tusage: sshd set on|off PORT".to_string(),
    };
    let Some(port) = port.parse::<u16>().ok().filter(|p| *p > 0) else {
        return "error\tThe port must be a number from 1 to 65535.".to_string();
    };
    if super::service::helper_running(NAME) {
        return "error\tRemote Login is still changing. Try again in a moment.".to_string();
    }
    let current = net::pf::sshd_port();
    if on && net::tcp_listening(port) && !(port == current && running(port)) {
        return format!("error\tPort {port} is already in use by another program. Choose another port.");
    }
    let args = [NAME, "set", if on { "on" } else { "off" }, &port.to_string()].map(String::from);
    *TURNING.lock() = on;
    match super::service::helper(*info, HELPER, NAME, &args) {
        Ok(()) => {
            crate::println!("remote login: switching {} (port {port})", if on { "on" } else { "off" });
            "pending".to_string()
        }
        Err(e) => format!("error\tRemote Login could not be changed: {e}."),
    }
}
