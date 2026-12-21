//! wg-quick — one tunnel named by its file, up, down, or saved.
//!
//! The grammar is the one from the manual page: `up NAME`, `down NAME`,
//! `save NAME`, with the configuration in `/etc/wireguard/NAME.conf`. The shape
//! differs from Linux below the words: there is no kernel module to configure, so
//! up starts `wireguardd` with the interface settings the file names and pushes
//! the keys to it over the status socket, and down asks the daemon to leave. DNS
//! and routes live with the daemon, which means they come back exactly as they
//! were the moment the daemon is gone, crash included.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};

use base64::Engine as _;

const CONF_DIR: &str = "/etc/wireguard";
const SOCK_DIR: &str = "/var/run/wireguard";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let verb = args.first().map(String::as_str).unwrap_or("");
    let code = match verb {
        "up" => up(&args),
        "down" => down(&args),
        "save" => save(&args),
        "version" | "--version" => {
            println!("wireguard-tools-like wg-quick for BrambleOS");
            0
        }
        _ => {
            eprintln!("Error: `%{verb}` is not a subcommand of wg-quick.");
            eprintln!("Usage: wg-quick [up|down|save] NAME");
            2
        }
    };
    std::process::exit(code);
}

fn name_of(args: &[String]) -> Result<String, i32> {
    let mut name = None;
    let mut i = 1;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-f" || a == "--conf" {
            name = args.get(i + 1).cloned();
            i += 2;
            continue;
        }
        if !a.starts_with('-') && i == 1 {
            name = Some(a.to_string());
        }
        i += 1;
    }
    name.ok_or(2)
}

struct Conf {
    private_key: String,
    addresses: Vec<String>,
    dns: Vec<String>,
    listen_port: Option<u16>,
    mtu: Option<u16>,
    fwmark: Option<String>,
    peers: Vec<PeerConf>,
}

struct PeerConf {
    public_key: String,
    preshared_key: Option<String>,
    endpoint: Option<String>,
    allowed: Vec<String>,
    keepalive: Option<u16>,
}

fn read_conf(path: &str) -> Result<Conf, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{path}: {e}"))?;
    use std::os::unix::fs::PermissionsExt;
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o177 != 0 {
        return Err(format!("{path}: permissions {mode:04o} — a configuration with keys must not be readable or writable by anyone else (chmod 600)"));
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let mut c = Conf {
        private_key: String::new(),
        addresses: Vec::new(),
        dns: Vec::new(),
        listen_port: None,
        mtu: None,
        fwmark: None,
        peers: Vec::new(),
    };
    let mut section = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(s) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = format!("[{s}]");
            if section == "[Peer]" {
                c.peers.push(PeerConf {
                    public_key: String::new(),
                    preshared_key: None,
                    endpoint: None,
                    allowed: Vec::new(),
                    keepalive: None,
                });
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let (key, value) = (key.trim(), value.trim());
        match (section.as_str(), key) {
            ("[Interface]", "PrivateKey") => c.private_key = value.to_string(),
            ("[Interface]", "Address") => c.addresses.extend(value.split(',').map(|v| v.trim().to_string())),
            ("[Interface]", "DNS") => c.dns.extend(value.split(',').map(|v| v.trim().to_string())),
            ("[Interface]", "ListenPort") => c.listen_port = value.parse().ok(),
            ("[Interface]", "MTU") => c.mtu = value.parse().ok(),
            ("[Interface]", "FwMark") => c.fwmark = Some(value.to_string()),
            ("[Peer]", "PublicKey") => {
                if let Some(p) = c.peers.last_mut() {
                    p.public_key = value.to_string();
                }
            }
            ("[Peer]", "PresharedKey") => {
                if let Some(p) = c.peers.last_mut() {
                    p.preshared_key = Some(value.to_string());
                }
            }
            ("[Peer]", "Endpoint") => {
                if let Some(p) = c.peers.last_mut() {
                    p.endpoint = Some(value.to_string());
                }
            }
            ("[Peer]", "AllowedIPs") => {
                if let Some(p) = c.peers.last_mut() {
                    p.allowed.extend(value.split(',').map(|v| v.trim().to_string()));
                }
            }
            ("[Peer]", "PersistentKeepalive") => {
                if let Some(p) = c.peers.last_mut() {
                    p.keepalive = value.parse().ok();
                }
            }
            _ => {}
        }
    }
    if c.private_key.is_empty() {
        return Err(format!("{path}: no PrivateKey"));
    }
    if c.peers.iter().any(|p| p.public_key.is_empty()) {
        return Err(format!("{path}: a [Peer] without a PublicKey"));
    }
    Ok(c)
}

fn resolve(text: &str) -> Option<String> {
    if let Ok(sa) = text.parse::<std::net::SocketAddr>() {
        return Some(sa.to_string());
    }
    let (host, port) = text.rsplit_once(':')?;
    let port: u16 = port.parse().ok()?;
    let host = host.strip_prefix('[').unwrap_or(host).strip_suffix(']').unwrap_or(host);
    let sa = std::net::ToSocketAddrs::to_socket_addrs(&(host.to_string(), port)).ok()?.next()?;
    Some(sa.to_string())
}

fn hex_of_b64(text: &str) -> Option<String> {
    let raw = base64::engine::general_purpose::STANDARD.decode(text.trim()).ok()?;
    let bytes: &[u8] = &raw;
    if bytes.len() != 32 {
        return None;
    }
    Some(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// The daemon binary: the file wg-quick was packed beside, else PATH.
fn daemon_program() -> String {
    if let Ok(p) = std::env::var("WIREGUARD_PROGRAM") {
        return p;
    }
    if let Ok(exe) = std::env::current_exe() {
        for up in [1, 2, 3] {
            let mut dir = exe.clone();
            for _ in 0..up {
                if !dir.pop() {
                    break;
                }
            }
            for cand in [dir.join("wireguardd.app"), dir.join("wireguardd")] {
                if cand.exists() {
                    return cand.to_string_lossy().to_string();
                }
            }
        }
    }
    String::from("wireguardd")
}

fn up(args: &[String]) -> i32 {
    let name = match name_of(args) {
        Ok(n) => n,
        Err(code) => return code,
    };
    let path = match args.iter().position(|a| a == "-f" || a == "--conf").and_then(|i| args.get(i + 1)) {
        Some(p) => p.clone(),
        None => format!("{CONF_DIR}/{name}.conf"),
    };
    let conf = match read_conf(&path) {
        Ok(c) => c,
        Err(why) => {
            eprintln!("# wg-quick - wg-quick up: {why}");
            return 1;
        }
    };
    // Endpoints resolve while the machine still has its old resolver.
    let mut endpoints = Vec::new();
    for p in &conf.peers {
        match p.endpoint.as_deref().map(resolve) {
            Some(Some(sa)) => endpoints.push(Some(sa)),
            Some(None) => {
                eprintln!("# wg-quick - wg-quick up: cannot resolve endpoint {}", p.endpoint.clone().unwrap_or_default());
                return 1;
            }
            None => endpoints.push(None),
        }
    }
    let sock = format!("{SOCK_DIR}/{name}.sock");
    if Path::new(&sock).exists() {
        // The file alone proves nothing: a daemon killed outright leaves its
        // socket behind. Only a socket that answers means a tunnel is up.
        if exchange(&sock, "get=1\n\n").is_ok() {
            eprintln!("# wg-quick - wg-quick up: {name}: already up");
            return 1;
        }
        eprintln!("# wg-quick - wg-quick up: {name}: clearing the socket of a dead daemon");
        let _ = std::fs::remove_file(&sock);
    }
    let mut cmd = Command::new(daemon_program());
    cmd.arg(&name)
        .env("WIREGUARD_CHILD", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    if let Some(m) = conf.mtu {
        cmd.args(["--mtu", &m.to_string()]);
    }
    if !conf.addresses.is_empty() {
        cmd.args(["--address", &conf.addresses.join(",")]);
    }
    if !conf.dns.is_empty() {
        cmd.args(["--dns", &conf.dns.join(",")]);
    }
    if let Some(p) = conf.listen_port {
        cmd.args(["--listen-port", &p.to_string()]);
    }
    let mut routes = Vec::new();
    for p in &conf.peers {
        for a in &p.allowed {
            routes.push(a.clone());
        }
    }
    if !routes.is_empty() {
        // A full tunnel keeps its own encrypted packets on the physical interface
        // by itself: the daemon reads the gateway and routes the endpoint around.
        cmd.args(["--route", &routes.join(",")]);
    }
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(why) => {
            eprintln!("# wg-quick - wg-quick up: cannot start {}: {why}", daemon_program());
            return 1;
        }
    };
    let pid = child.id();
    std::mem::forget(child);
    // Wait for the socket, then hand the keys over. Never in an argument.
    let mut rows = None;
    for _ in 0..100 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        match exchange(&sock, "get=1\n\n") {
            Ok(text) => {
                rows = Some(text);
                break;
            }
            Err(_) => {
                if !Path::new(&sock).exists() && pid_gone(pid) {
                    eprintln!("# wg-quick - wg-quick up: the daemon died while coming up");
                    return 1;
                }
            }
        }
    }
    if rows.is_none() {
        eprintln!("# wg-quick - wg-quick up: {name}: the daemon did not open its socket");
        return 1;
    }
    let mut req = String::from("set=1\n");
    match hex_of_b64(&conf.private_key) {
        Some(hex) => req += &format!("private_key={hex}\n"),
        None => {
            eprintln!("# wg-quick - wg-quick up: the configuration has no valid PrivateKey");
            return 1;
        }
    }
    req += &format!("listen_port={}\n", conf.listen_port.unwrap_or(0));
    req += "replace_peers=true\n";
    for (i, p) in conf.peers.iter().enumerate() {
        let Some(hex) = key_hex(&p.public_key) else {
            eprintln!("# wg-quick - wg-quick up: invalid PublicKey");
            return 1;
        };
        req += &format!("public_key={hex}\n");
        if let Some(ps) = &p.preshared_key
            && let Some(hex) = key_hex(ps)
        {
            req += &format!("preshared_key={hex}\n");
        }
        if let Some(sa) = endpoints[i].clone() {
            req += &format!("endpoint={sa}\n");
        }
        if let Some(ka) = p.keepalive {
            req += &format!("persistent_keepalive_interval={ka}\n");
        }
        for a in &p.allowed {
            req += &format!("allowed_ip={a}\n");
        }
        req += "\n";
    }
    req = req.trim_end().to_string() + "\n\n";
    match exchange(&sock, &req) {
        Ok(text) if text.contains("errno=0") => {}
        Ok(text) => {
            eprintln!("# wg-quick - wg-quick up: daemon refused the configuration: {}", text.trim());
            return 1;
        }
        Err(why) => {
            eprintln!("# wg-quick - wg-quick up: {why}");
            return 1;
        }
    }
    println!("# wg-quick - wg-quick up: done");
    0
}

fn key_hex(text: &str) -> Option<String> {
    if text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(text.to_ascii_lowercase());
    }
    hex_of_b64(text)
}

fn pid_gone(_pid: u32) -> bool {
    false
}

fn exchange(sock: &str, request: &str) -> Result<String, String> {
    let mut c = UnixStream::connect(sock).map_err(|e| format!("{sock}: {e}"))?;
    c.write_all(request.as_bytes()).map_err(|e| e.to_string())?;
    c.shutdown(std::net::Shutdown::Write).ok();
    let mut text = String::new();
    c.read_to_string(&mut text).map_err(|e| e.to_string())?;
    Ok(text)
}

fn down(args: &[String]) -> i32 {
    let name = match name_of(args) {
        Ok(n) => n,
        Err(code) => return code,
    };
    let sock = format!("{SOCK_DIR}/{name}.sock");
    if !Path::new(&sock).exists() {
        eprintln!("# wg-quick - wg-quick down: interface `{name}` is not up");
        return 1;
    }
    let text = exchange(&sock, "get=1\n\n").unwrap_or_default();
    let _ = text;
    if let Ok(mut c) = UnixStream::connect(&sock) {
        let _ = c.write_all(b"down=1\n\n");
        let mut junk = [0u8; 64];
        let _ = c.read(&mut junk);
    }
    // The interface and with it routes and DNS go with the process; make sure it
    // is gone and no stale socket file stands where it was.
    for _ in 0..30 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        let alive = exchange(&sock, "get=1\n\n").is_ok();
        if !alive {
            break;
        }
    }
    if Path::new(&sock).exists() {
        let _ = std::fs::remove_file(&sock);
    }
    println!("# wg-quick - wg-quick down: done");
    0
}

fn save(args: &[String]) -> i32 {
    let name = match name_of(args) {
        Ok(n) => n,
        Err(code) => return code,
    };
    let sock = format!("{SOCK_DIR}/{name}.sock");
    let text = match exchange(&sock, "get=1\n\n") {
        Ok(t) => t,
        Err(why) => {
            eprintln!("# wg-quick - wg-quick save: {why}");
            return 1;
        }
    };
    let mut out = String::from("[Interface]\n");
    let mut peers: Vec<String> = Vec::new();
    let mut cur = String::new();
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        match k {
            "private_key" => {
                if let Some(bytes) = hex_bytes(v) {
                    out += &format!("PrivateKey = {}\n", base64::engine::general_purpose::STANDARD.encode(bytes));
                }
            }
            "listen_port" => out += &format!("ListenPort = {v}\n"),
            "public_key" => {
                if !cur.is_empty() {
                    peers.push(std::mem::replace(&mut cur, String::new()));
                }
                cur += "[Peer]\n";
                cur += &format!("PublicKey = {}\n", base64::engine::general_purpose::STANDARD.encode(hex_bytes(v).unwrap_or_default()));
            }
            "preshared_key" => {
                if let Some(bytes) = hex_bytes(v) {
                    if bytes != [0; 32] {
                        cur += &format!("PresharedKey = {}\n", base64::engine::general_purpose::STANDARD.encode(bytes));
                    }
                }
            }
            "endpoint" => cur += &format!("Endpoint = {v}\n"),
            "persistent_keepalive_interval" => cur += &format!("PersistentKeepalive = {v}\n"),
            "allowed_ip" => {
                if !cur.contains("AllowedIPs") {
                    cur += "AllowedIPs = ";
                } else {
                    cur += ", ";
                }
                cur += v;
                cur += "\n";
            }
            _ => {}
        }
    }
    if !cur.is_empty() {
        peers.push(cur);
    }
    for p in peers {
        out += "\n";
        out += &p;
    }
    let path = format!("{CONF_DIR}/{name}.conf");
    std::fs::create_dir_all(CONF_DIR).ok();
    if let Err(why) = write_private(&path, &out) {
        eprintln!("# wg-quick - wg-quick save: {path}: {why}");
        return 1;
    }
    println!("# wg-quick - wg-quick save: {path}");
    0
}

/// Write a file that holds a private key: new, owned by root and closed to others from
/// its first byte, and never through a link somebody left at that name.
fn write_private(path: &str, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let temp = format!("{path}.new");
    let _ = std::fs::remove_file(&temp);
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temp)?.write_all(text.as_bytes())?;
    std::fs::rename(&temp, path)
}

fn hex_bytes(text: &str) -> Option<[u8; 32]> {
    let t = text.trim();
    if t.len() != 64 || !t.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&t[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}
