//! wg — command line for a tunnel, our own, one argument list from the manual page.
//!
//! show, showconf, set, setconf, genkey, pubkey, genpsk. It is a client of the
//! status socket: everything it says was asked from the daemon, and everything it
//! changes goes over the socket, so keys are read from files and never appear in
//! the process arguments. The output shape is the one people know from the manual
//! page, field by field and indent by indent.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;

use base64::Engine as _;
use boringtun::x25519::{PublicKey, StaticSecret};
use rand_core::{OsRng, RngCore};

const SOCK_DIR: &str = "/var/run/wireguard";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("");
    let code = match cmd {
        "show" => show(&args),
        "" | "interfaces" => show_all(),
        "showconf" => showconf(&args),
        "set" => set(&args),
        "setconf" => setconf(&args),
        "genkey" => {
            println!("{}", encode_b64(StaticSecret::random_from_rng(OsRng).as_bytes()));
            0
        }
        "pubkey" => pubkey(),
        "genpsk" => {
            let mut key = [0u8; 32];
            RngCore::fill_bytes(&mut OsRng, &mut key);
            println!("{}", encode_b64(&key));
            0
        }
        "help" | "--help" | "-h" | "-v" | "--version" => usage(),
        other => {
            eprintln!("Unknown command `{other}`");
            usage();
            2
        }
    };
    std::process::exit(code);
}

fn usage() -> i32 {
    println!("Usage: wg [ show [NAME] [INTERFACE|PUBLIC-KEY|CONFIGURATION|ENDPOINTS] ]");
    println!("       wg showconf NAME");
    println!("       wg set NAME [private-key FILE] [peer KEY [endpoint EP] [allowed-ips A,A]");
    println!("                     [persistent-keepalive N] [preshared-key FILE] [remove]] ...");
    println!("       wg setconf NAME FILE");
    println!("       wg genkey | pubkey | genpsk");
    0
}

fn encode_b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn decode_b64(text: &str) -> Option<[u8; 32]> {
    let raw = base64::engine::general_purpose::STANDARD.decode(text.trim()).ok()?;
    raw.as_slice().try_into().ok()
}

fn decode_hex(text: &str) -> Option<[u8; 32]> {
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

fn key_of(text: &str) -> String {
    // A key given in base64 or hex, normalised to the hex the socket wants.
    if text.len() == 64 {
        return text.to_ascii_lowercase();
    }
    match decode_b64(text) {
        Some(bytes) => bytes.iter().map(|b| format!("{b:02x}")).collect(),
        None => {
            eprintln!("Invalid key `{text}`");
            std::process::exit(1);
        }
    }
}

/// Ask the daemon one question, get the whole answer back.
fn exchange(name: &str, request: &str) -> Result<String, String> {
    let path = format!("{SOCK_DIR}/{name}.sock");
    let mut c = UnixStream::connect(&path).map_err(|e| format!("{path}: {e}"))?;
    c.write_all(request.as_bytes()).map_err(|e| e.to_string())?;
    c.shutdown(std::net::Shutdown::Write).ok();
    let mut text = String::new();
    c.read_to_string(&mut text).map_err(|e| e.to_string())?;
    Ok(text)
}

fn ask(name: &str) -> Result<Vec<(String, String)>, String> {
    let text = exchange(name, "get=1\n\n")?;
    let mut rows = Vec::new();
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        match line.split_once('=') {
            Some((k, v)) => rows.push((k.to_string(), v.to_string())),
            None => return Err(format!("malformed answer line {line}")),
        }
    }
    match rows.last() {
        Some((k, v)) if k == "errno" => {
            let code: i32 = v.parse().unwrap_or(1);
            if code != 0 {
                return Err(format!("daemon refused with errno {code}"));
            }
            rows.pop();
        }
        _ => return Err("answer without an errno line".to_string()),
    }
    Ok(rows)
}

fn names() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(dir) = std::fs::read_dir(SOCK_DIR) {
        for entry in dir.flatten() {
            if let Some(n) = entry.file_name().to_str().and_then(|f| f.strip_suffix(".sock")) {
                out.push(n.to_string());
            }
        }
    }
    out.sort();
    out
}

fn show_all() -> i32 {
    let list = names();
    if list.is_empty() {
        println!("(none)");
        return 0;
    }
    for n in list {
        show_one(&n);
    }
    0
}

fn show(args: &[String]) -> i32 {
    let name = args.get(1).map(String::as_str).unwrap_or("");
    if matches!(name, "all" | "") {
        return show_all();
    }
    show_one(name)
}

fn human(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[0])
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

fn ago(secs: u64) -> String {
    if secs < 60 {
        format!("{secs} seconds ago")
    } else if secs < 3600 {
        let m = secs / 60;
        let s = secs % 60;
        format!("{m} minute{}, {s} seconds ago", if m == 1 { "" } else { "s" })
    } else if secs < 86400 {
        let h = secs / 3600;
        let m = secs % 3600 / 60;
        format!("{h} hour{}, {m} minute{} ago", if h == 1 { "" } else { "s" }, if m == 1 { "" } else { "s" })
    } else {
        let d = secs / 86400;
        let h = secs % 86400 / 3600;
        format!("{d} day{}, {h} hour{} ago", if d == 1 { "" } else { "s" }, if h == 1 { "" } else { "s" })
    }
}

fn show_one(name: &str) -> i32 {
    let rows = match ask(name) {
        Ok(r) => r,
        Err(why) => {
            eprintln!("Did not recognize interface name `{name}`");
            eprintln!("{why}");
            return 1;
        }
    };
    let mut public = String::new();
    let mut port = String::new();
    let mut peers: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for (k, v) in rows {
        match k.as_str() {
            "own_public_key" => public = v,
            "listen_port" => port = v,
            "public_key" => peers.push((v, Vec::new())),
            _ => {
                if let Some(peer) = peers.last_mut() {
                    peer.1.push((k, v));
                }
            }
        }
    }
    println!("interface: {name}");
    println!("  public key: {public}");
    println!("  private key: (hidden)");
    println!("  listening port: {port}");
    for (key, fields) in peers {
        println!();
        println!("peer: {key}");
        let mut allowed: Vec<String> = Vec::new();
        let mut endpoint = "";
        let mut hs: Option<u64> = None;
        let mut rx = 0u64;
        let mut tx = 0u64;
        let mut ka: Option<u64> = None;
        let mut psk = false;
        for (k, v) in &fields {
            match k.as_str() {
                "allowed_ip" => allowed.push(v.clone()),
                "endpoint" => endpoint = v,
                "last_handshake_time_sec" => hs = v.parse().ok(),
                "rx_bytes" => rx = v.parse().unwrap_or(0),
                "tx_bytes" => tx = v.parse().unwrap_or(0),
                "persistent_keepalive_interval" => ka = v.parse().ok(),
                "preshared_key" => psk = decode_hex(v).is_some_and(|b| b != [0; 32]),
                _ => {}
            }
        }
        if !endpoint.is_empty() {
            println!("  endpoint: {endpoint}");
        }
        if !allowed.is_empty() {
            println!("  allowed ips: {}", allowed.join(", "));
        }
        println!(
            "  latest handshake: {}",
            match hs {
                Some(s) => ago(s),
                None => "never".to_string(),
            }
        );
        println!("  transfer: {} received, {} sent", human(rx), human(tx));
        if let Some(s) = ka {
            println!("  persistent keepalive: every {s} seconds");
        }
        if psk {
            println!("  preshared key: (present)");
        }
    }
    0
}

fn showconf(args: &[String]) -> i32 {
    let Some(name) = args.get(1) else {
        eprintln!("Missing interface argument");
        return 1;
    };
    let rows = match ask(name) {
        Ok(r) => r,
        Err(why) => {
            eprintln!("{why}");
            return 1;
        }
    };
    let mut private = String::new();
    let mut port = String::new();
    let mut peers: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for (k, v) in rows {
        match k.as_str() {
            "private_key" => private = v,
            "listen_port" => port = v,
            "public_key" => peers.push((v, Vec::new())),
            _ => {
                if let Some(peer) = peers.last_mut() {
                    peer.1.push((k, v));
                }
            }
        }
    }
    println!("[Interface]");
    if let Some(bytes) = decode_hex(&private) {
        println!("PrivateKey = {}", encode_b64(&bytes));
    }
    if !port.is_empty() && port != "0" {
        println!("ListenPort = {port}");
    }
    for (key, fields) in peers {
        println!();
        println!("[Peer]");
        println!("PublicKey = {key}");
        let mut allowed: Vec<String> = Vec::new();
        for (k, v) in &fields {
            match k.as_str() {
                "endpoint" => println!("Endpoint = {v}"),
                "preshared_key" => {
                    if let Some(bytes) = decode_hex(v) {
                        if bytes != [0; 32] {
                            println!("PresharedKey = {}", encode_b64(&bytes));
                        }
                    }
                }
                "persistent_keepalive_interval" => println!("PersistentKeepalive = {v}"),
                "allowed_ip" => allowed.push(v.clone()),
                _ => {}
            }
        }
        if !allowed.is_empty() {
            println!("AllowedIPs = {}", allowed.join(", "));
        }
    }
    0
}

/// `wg set NAME private-key FILE peer KEY ...` — the grammar of the manual page,
/// translated into one socket request. Keys come from files, never argv.
fn set(args: &[String]) -> i32 {
    if args.len() < 2 {
        eprintln!("Missing interface argument");
        return 1;
    }
    let name = &args[1];
    let mut req = String::from("set=1\n");
    let mut i = 2;
    let mut in_peer = false;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "private-key" if i + 1 < args.len() => {
                let text = read_key_file(&args[i + 1]);
                req += &format!("private_key={}\n", hex_of_b64(&text));
                i += 2;
            }
            "listen-port" if i + 1 < args.len() => {
                req += &format!("listen_port={}\n", args[i + 1]);
                i += 2;
            }
            "fwmark" if i + 1 < args.len() => {
                req += &format!("fwmark={}\n", args[i + 1]);
                i += 2;
            }
            "replace-peers" if in_peer => {
                req += "replacement=true\n";
                i += 1;
            }
            "replace-peers" => {
                req += "replace_peers=true\n";
                i += 1;
            }
            "peer" if i + 1 < args.len() => {
                if in_peer {
                    req += "\n";
                }
                req += &format!("public_key={}\n", key_of(&args[i + 1]));
                in_peer = true;
                i += 2;
            }
            "endpoint" if in_peer && i + 1 < args.len() => {
                match resolve(&args[i + 1]) {
                    Some(sa) => req += &format!("endpoint={sa}\n"),
                    None => {
                        eprintln!("Unable to resolve endpoint `{}`", args[i + 1]);
                        return 1;
                    }
                }
                i += 2;
            }
            "allowed-ips" if in_peer && i + 1 < args.len() => {
                for part in args[i + 1].split(',') {
                    req += &format!("allowed_ip={}\n", part.trim());
                }
                i += 2;
            }
            "persistent-keepalive" if in_peer && i + 1 < args.len() => {
                req += &format!("persistent_keepalive_interval={}\n", args[i + 1]);
                i += 2;
            }
            "preshared-key" if in_peer && i + 1 < args.len() => {
                let text = read_key_file(&args[i + 1]);
                req += &format!("preshared_key={}\n", hex_of_b64(&text));
                i += 2;
            }
            "remove" if in_peer => {
                req += "remove=1\n";
                i += 1;
            }
            other => {
                eprintln!("Unknown option `{other}`");
                return 1;
            }
        }
    }
    req += "\n";
    match exchange(name, &req) {
        Ok(text) => {
            let code = text.lines().find_map(|l| l.strip_prefix("errno=")).and_then(|v| v.parse::<i32>().ok()).unwrap_or(1);
            if code != 0 {
                eprintln!("Daemon refused configuration: errno {code}");
                return 1;
            }
            0
        }
        Err(why) => {
            eprintln!("{why}");
            1
        }
    }
}

fn read_key_file(path: &str) -> String {
    match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(why) => {
            eprintln!("Unable to read `{path}`: {why}");
            std::process::exit(1);
        }
    }
}

fn hex_of_b64(text: &str) -> String {
    match decode_b64(text.trim()) {
        Some(bytes) => bytes.iter().map(|b| format!("{b:02x}")).collect(),
        None => {
            eprintln!("Not a key");
            std::process::exit(1);
        }
    }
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

fn setconf(args: &[String]) -> i32 {
    if args.len() < 3 {
        eprintln!("Missing interface or configuration file argument");
        return 1;
    }
    let name = &args[1];
    let text = match std::fs::read_to_string(&args[2]) {
        Ok(t) => t,
        Err(why) => {
            eprintln!("{}: {why}", args[2]);
            return 1;
        }
    };
    let mut req = String::from("set=1\n");
    let mut section = "";
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('[') {
            if line.starts_with("[Peer]") && !section.is_empty() {
                req += "\n";
            }
            section = line;
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let (key, value) = (key.trim(), value.trim());
        match (section, key) {
            ("[Interface]", "PrivateKey") => req += &format!("private_key={}\n", hex_of_b64(value)),
            ("[Interface]", "ListenPort") => req += &format!("listen_port={value}\n"),
            ("[Interface]", "FwMark") => req += &format!("fwmark={value}\n"),
            ("[Peer]", "PublicKey") => req += &format!("public_key={}\n", key_of(value)),
            ("[Peer]", "PresharedKey") => req += &format!("preshared_key={}\n", hex_of_b64(value)),
            ("[Peer]", "Endpoint") => match resolve(value) {
                Some(sa) => req += &format!("endpoint={sa}\n"),
                None => {
                    eprintln!("Unable to resolve endpoint `{value}`");
                    return 1;
                }
            },
            ("[Peer]", "PersistentKeepalive") => req += &format!("persistent_keepalive_interval={value}\n"),
            ("[Peer]", "AllowedIPs") => {
                for part in value.split(',') {
                    req += &format!("allowed_ip={}\n", part.trim());
                }
            }
            _ => {}
        }
    }
    req += "\n";
    match exchange(name, &req) {
        Ok(text) => {
            let code = text.lines().find_map(|l| l.strip_prefix("errno=")).and_then(|v| v.parse::<i32>().ok()).unwrap_or(1);
            if code != 0 {
                eprintln!("Daemon refused configuration: errno {code}");
                return 1;
            }
            0
        }
        Err(why) => {
            eprintln!("{why}");
            1
        }
    }
}

fn pubkey() -> i32 {
    let mut text = String::new();
    if std::io::stdin().read_to_string(&mut text).is_err() {
        eprintln!("No key on standard input");
        return 1;
    }
    match decode_b64(&text) {
        Some(bytes) => {
            let secret = StaticSecret::from(bytes);
            println!("{}", encode_b64(PublicKey::from(&secret).as_bytes()));
            0
        }
        None => {
            eprintln!("Invalid private key");
            1
        }
    }
}
