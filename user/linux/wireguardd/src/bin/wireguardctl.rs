// wireguardctl: the hands of the WireGuard app. The app draws and asks; this
// program does what only a root may do, one short command at a time, and
// writes the plain text file (/var/run/wireguard/ui) the app reads to stay fresh.
//
// Commands, all of them idempotent:
//   status                       describe every tunnel, print and update the file
//   up NAME                      start the tunnel now (the daemon answers the socket)
//   down NAME                    stop it
//   boot NAME on|off             start it at every boot, or not
//   apply NAME                   reread the configuration file into a running tunnel
//   delete NAME                  stop it, take the configuration and the job away
//   export NAME PATH UID         copy a configuration out for the app to edit
//   import PATH NAME [boot]      take an edited or downloaded file into /etc/wireguard
//   new NAME ADDRESS ENDPOINT PUBKEY ALLOWED [KEEPALIVE]
//                                a fresh tunnel with keys generated right here
//
// Keys pass through files this program itself chmods 600 and never through an
// argument, a log line or the process table.

use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use boringtun::x25519::StaticSecret;
use rand_core::{OsRng, RngCore};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

const CONF_DIR: &str = "/etc/wireguard";
const SOCK_DIR: &str = "/var/run/wireguard";
const DAEMONS: &str = "/Library/LaunchDaemons";
const UI_FILE: &str = "/var/run/wireguard/ui";
const JOB_PREFIX: &str = "com.wireguard";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("status") => cmd_status(),
        Some("up") => job(args.get(1).map(|s| s.as_str()).unwrap_or(""), true),
        Some("down") => job(args.get(1).map(|s| s.as_str()).unwrap_or(""), false),
        Some("boot") => cmd_boot(&args),
        Some("apply") => cmd_apply(args.get(1).map(|s| s.as_str()).unwrap_or("")),
        Some("delete") => cmd_delete(&args),
        Some("export") => cmd_export(&args),
        Some("import") => cmd_import(&args),
        Some("new") => cmd_new(&args),
        _ => {
            eprintln!("usage: wireguardctl status|up NAME|down NAME|boot NAME on|off|apply NAME|delete NAME|export NAME PATH UID|import PATH NAME [boot]|new NAME ADDRESS ENDPOINT PUBKEY ALLOWED [KEEPALIVE]");
            2
        }
    };
    if code != 0 {
        eprintln!("wireguardctl: the command did not go through");
    }
    std::process::exit(code);
}

fn fail(why: &str) -> i32 {
    eprintln!("wireguardctl: {why}");
    1
}

/// A tunnel is up when its status socket answers. `up` starts it through the Quick
/// wrapper and leaves the next boot as it was, as the switch in the window does. `down` asks the
/// daemon itself, which puts the resolver and the routes back on the way out;
/// it says nothing about whether to connect at the next boot.
fn job(name: &str, on: bool) -> i32 {
    if !tunnel_name(name) {
        return fail("a tunnel is wg0, wg1, ... or a name of letters, digits, ., _ and - up to 15");
    }
    let conf = format!("{CONF_DIR}/{name}.conf");
    if on {
        if !Path::new(&conf).exists() {
            return fail(&format!("{conf} is not there to start"));
        }
        if socket_live(name).is_some() {
            if let Err(why) = push_conf(name, &conf) {
                return fail(&why);
            }
            return cmd_status();
        }
        // On now is not on at boot: that is `boot NAME on`, and only that.
        if let Err(code) = spawn_quick(&["up", name]) {
            return code;
        }
        wait_socket(name, 8);
    } else {
        if socket_live(name).is_some() && let Err(code) = spawn_quick(&["down", name]) {
            return code;
        }
    }
    cmd_status()
}

fn wait_socket(name: &str, tries: u32) -> bool {
    for _ in 0..tries {
        if socket_live(name).is_some() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    socket_live(name).is_some()
}

fn spawn_quick(args: &[&str]) -> Result<(), i32> {
    // The Quick wrapper knows where its daemon lives and waits for it.
    for candidate in ["/usr/bin/wg-quick", "/Applications/wg-quick.app", "/System/Library/CoreServices/wg-quick.app", "wg-quick"] {
        // The last name is the one the shell would resolve, for a system that put
        // the programs somewhere else than /usr/bin.
        if candidate != "wg-quick" && !Path::new(candidate).exists() {
            continue;
        }
        let status = Command::new(candidate)
            .args(args)
            .status()
            .map_err(|e| {
                eprintln!("wireguardctl: {candidate}: {e}");
                1
            })?;
        if !status.success() {
            return Err(1);
        }
        return Ok(());
    }
    Err(fail("wg-quick is not installed"))
}

fn cmd_boot(args: &[String]) -> i32 {
    let (Some(name), Some(want)) = (args.get(1), args.get(2)) else {
        return fail("usage: wireguardctl boot NAME on|off");
    };
    if !tunnel_name(name) {
        return fail("that is not a tunnel name");
    }
    match want.as_str() {
        "on" => {
            if !Path::new(&format!("{CONF_DIR}/{name}.conf")).exists() {
                return fail("there is no configuration to start at boot");
            }
            // Turning boot on converges the tunnel onto the job: if a hand
            // started it, that hand lets go first.
            if socket_live(name).is_some() {
                let _ = spawn_quick(&["down", name]);
            }
            set_boot(name, true);
            wait_socket(name, 8);
        }
        "off" => {
            // Stop it the clean way first, so the resolver and the routes are
            // put back, then take the job away.
            if socket_live(name).is_some() {
                let _ = spawn_quick(&["down", name]);
            }
            set_boot(name, false)
        }
        _ => return fail("boot wants on or off"),
    }
    cmd_status()
}

/// The boot job: a LaunchDaemon whose program is the daemon itself, reading the
/// same file. Writing and removing it is the whole of the checkbox.
fn set_boot(name: &str, on: bool) {
    let path = format!("{DAEMONS}/{JOB_PREFIX}.{name}.plist");
    if !on {
        let _ = Command::new(launchctl_path()).args(["bootout", &format!("system/{JOB_PREFIX}.{name}")]).status();
        // A package's own copy of the job lives under /usr, out of reach of a
        // file delete. Disabling is the answer that outlives a restart.
        let _ = Command::new(launchctl_path()).args(["disable", &format!("system/{JOB_PREFIX}.{name}")]).status();
        let _ = std::fs::remove_file(&path);
        return;
    }
    let _ = Command::new(launchctl_path()).args(["enable", &format!("system/{JOB_PREFIX}.{name}")]).status();
    let _ = std::fs::create_dir_all("/var/log");
    let plist = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\
         <plist version=\"1.0\"><dict>\
         <key>Label</key><string>{JOB_PREFIX}.{name}</string>\
         <key>ProgramArguments</key><array>\
         <string>{}</string><string>{name}</string>\
         <string>--conf</string><string>{CONF_DIR}/{name}.conf</string>\
         </array>\
         <key>RunAtLoad</key><true/>\
         <key>StandardOutPath</key><string>/var/log/wireguard.{name}.log</string>\
         <key>StandardErrorPath</key><string>/var/log/wireguard.{name}.log</string>\
         </dict></plist>",
        daemon_program()
    );
    if std::fs::write(&path, &plist).is_err() {
        let _ = std::fs::create_dir_all(DAEMONS);
        let _ = std::fs::write(&path, plist);
    }
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644));
    // Load it now if launchd does not have it yet; bootout first makes a reload atomic.
    let _ = Command::new(launchctl_path()).args(["bootout", &format!("system/{JOB_PREFIX}.{name}")]).status();
    match Command::new(launchctl_path()).args(["bootstrap", "system", &path]).status() {
        Ok(code) if code.success() => {}
        Ok(_) => eprintln!("wireguardctl: launchd refused the job for {name}"),
        Err(why) => eprintln!("wireguardctl: could not ask launchd about {name}: {why}"),
    }
}

fn launchctl_path() -> &'static str {
    if Path::new("/System/Library/CoreServices/launchctl.app").exists() {
        "/System/Library/CoreServices/launchctl.app"
    } else {
        "launchctl"
    }
}

fn daemon_program() -> String {
    for candidate in [
        "/usr/bin/wireguardd",
        "/Applications/wireguardd.app",
        "/System/Library/CoreServices/wireguardd.app",
        "wireguardd",
    ] {
        if candidate == "wireguardd" || Path::new(candidate).exists() {
            return candidate.to_string();
        }
    }
    "wireguardd".to_string()
}

fn cmd_apply(name: &str) -> i32 {
    let conf = format!("{CONF_DIR}/{name}.conf");
    if socket_live(name).is_some() {
        if let Err(why) = push_conf(name, &conf) {
            return fail(&why);
        }
    } else if let Err(why) = spawn_quick(&["up", name]) {
        let _ = why;
        return 1;
    }
    cmd_status()
}

/// Send a configuration file over the status socket. Keys go into the socket,
/// which only root may reach, and into nothing else.
fn push_conf(name: &str, path: &str) -> Result<(), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let request = conf_to_request(&text).map_err(|why| format!("{path}: {why}"))?;
    let answer = exchange(name, &request).map_err(|why| format!("{name}: {why}"))?;
    if answer.contains("errno=") && !answer.contains("errno=0") {
        return Err(format!("{name}: the daemon refused the configuration"));
    }
    Ok(())
}

/// A `.conf` file as the socket's `set=1` body: keys as hex, one line per fact.
fn conf_to_request(text: &str) -> Result<String, String> {
    let mut out = String::from("set=1\n");
    let mut section = "";
    let mut have_key = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(s) = line.strip_prefix('[').and_then(|t| t.strip_suffix(']')) {
            section = s;
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(format!("expected Name = value, found {line}"));
        };
        let (key, value) = (key.trim(), value.trim());
        match (section, key) {
            ("Interface", "PrivateKey") => {
                out += &format!("private_key={}\n", key_hex(value).ok_or("the private key is not a key")?);
                have_key = true;
            }
            ("Interface", "ListenPort") => out += &format!("listen_port={}\n", value),
            ("Interface", "Fwmark") => out += &format!("fwmark={}\n", value),
            ("Peer", "PublicKey") => out += &format!("public_key={}\n", key_hex(value).ok_or("the public key is not a key")?),
            ("Peer", "PresharedKey") => out += &format!("preshared_key={}\n", key_hex(value).ok_or("the preshared key is not a key")?),
            ("Peer", "Endpoint") => out += &format!("endpoint={value}\n"),
            ("Peer", "PersistentKeepalive") => out += &format!("persistent_keepalive_interval={}\n", value),
            ("Peer", "AllowedIPs") => {
                for prefix in value.split(',') {
                    out += &format!("allowed_ip={}\n", prefix.trim());
                }
            }
            _ => {}
        }
    }
    if !have_key {
        return Err("no PrivateKey".to_string());
    }
    out += "\n";
    Ok(out)
}

fn key_hex(text: &str) -> Option<String> {
    let raw = B64.decode(text.trim()).ok()?;
    if raw.len() != 32 {
        return None;
    }
    Some(raw.iter().map(|b| format!("{b:02x}")).collect())
}

fn socket_live(name: &str) -> Option<String> {
    let path = format!("{SOCK_DIR}/{name}.sock");
    // A daemon a moment past its startup answers; one busy configuring is
    // worth a second ask, since this one question draws the whole map.
    let mut last = String::new();
    for _ in 0..3 {
        match exchange(&path, "get=1\n\n") {
            Ok(text) => {
                LAST_SOCK_ERR.with(|e| *e.borrow_mut() = String::new());
                return Some(text);
            }
            Err(why) => {
                last = why;
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        }
    }
    LAST_SOCK_ERR.with(|e| *e.borrow_mut() = format!("{path}: {last}"));
    None
}

thread_local! {
    static LAST_SOCK_ERR: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

fn exchange(path: &str, request: &str) -> Result<String, String> {
    let mut s = UnixStream::connect(path).map_err(|e| format!("{path}: {e}"))?;
    let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    s.write_all(request.as_bytes()).map_err(|e| format!("{path}: {e}"))?;
    let mut answer = String::new();
    let mut buf = [0u8; 8192];
    loop {
        match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => answer.push_str(&String::from_utf8_lossy(&buf[..n])),
            Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => break,
            Err(e) => return Err(format!("{path}: {e}")),
        }
    }
    Ok(answer)
}

fn cmd_delete(args: &[String]) -> i32 {
    let Some(name) = args.get(1) else {
        return fail("usage: wireguardctl delete NAME");
    };
    if !tunnel_name(name) {
        return fail("that is not a tunnel name");
    }
    if socket_live(name).is_some() {
        let _ = spawn_quick(&["down", name]);
    }
    set_boot(name, false);
    let _ = std::fs::remove_file(format!("{CONF_DIR}/{name}.conf"));
    cmd_status()
}

/// Copy a configuration to a place the app can read, owned by the account the
/// app runs as. The file keeps 0600 so only that account and root may see it.
fn cmd_export(args: &[String]) -> i32 {
    let (Some(name), Some(path), Some(uid)) = (args.get(1), args.get(2), args.get(3)) else {
        return fail("usage: wireguardctl export NAME PATH UID");
    };
    let Ok(uid) = uid.parse::<u32>() else {
        return fail("the owner must be a user id");
    };
    let conf = format!("{CONF_DIR}/{name}.conf");
    if std::fs::read_to_string(&conf).is_err() {
        return fail(&format!("{conf} is not there"));
    }
    let text = std::fs::read_to_string(&conf).unwrap();
    if write_private(path, &text).is_err() {
        return fail(&format!("{path} could not be written"));
    }
    let _ = std::os::unix::fs::chown(path, Some(uid), Some(0));
    0
}

fn cmd_import(args: &[String]) -> i32 {
    let (Some(path), Some(name)) = (args.get(1), args.get(2)) else {
        return fail("usage: wireguardctl import PATH NAME [boot]");
    };
    if !tunnel_name(name) {
        return fail("that is not a tunnel name");
    }
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => return fail(&format!("{path}: {e}")),
    };
    if conf_to_request(&text).is_err() {
        return fail("that file is not a usable WireGuard configuration");
    }
    if std::fs::create_dir_all(CONF_DIR).is_err() && !Path::new(CONF_DIR).exists() {
        return fail("there is no place to keep configurations");
    }
    let conf = format!("{CONF_DIR}/{name}.conf");
    if write_private(&conf, &text).is_err() {
        return fail(&format!("{conf} could not be written"));
    }
    // The window's own working copy has done its job; a file the user keeps stays theirs.
    if path.contains("/.wireguard/") && path.ends_with(".edit.conf") {
        let _ = std::fs::remove_file(path);
    }
    if args.get(3).map(String::as_str) == Some("boot") {
        set_boot(name, true);
    }
    cmd_status()
}

fn cmd_new(args: &[String]) -> i32 {
    let (Some(name), Some(address), Some(endpoint), Some(pubkey), Some(allowed)) =
        (args.get(1), args.get(2), args.get(3), args.get(4), args.get(5))
    else {
        return fail("usage: wireguardctl new NAME ADDRESS ENDPOINT PUBKEY ALLOWED [KEEPALIVE]");
    };
    if !tunnel_name(name) {
        return fail("that is not a tunnel name");
    }
    if B64.decode(pubkey).map(|k| k.len() != 32).unwrap_or(true) {
        return fail("the peer's public key is not a key");
    }
    let secret = StaticSecret::from(rand_bytes());
    let public = B64.encode(boringtun::x25519::PublicKey::from(&secret).as_bytes());
    let keepalive = args.get(6).map(String::as_str).unwrap_or("25");
    let conf = format!(
        "[Interface]\nPrivateKey = {}\nAddress = {address}\nDNS = 8.8.8.8, 8.8.4.4\nMTU = 1420\n\n[Peer]\nPublicKey = {pubkey}\nEndpoint = {endpoint}\nAllowedIPs = {allowed}\nPersistentKeepalive = {keepalive}\n",
        B64.encode(secret.as_bytes())
    );
    if std::fs::create_dir_all(CONF_DIR).is_err() && !Path::new(CONF_DIR).exists() {
        return fail("there is no place to keep configurations");
    }
    let path = format!("{CONF_DIR}/{name}.conf");
    if write_private(&path, &conf).is_err() {
        return fail(&format!("{path} could not be written"));
    }
    println!("public\t{public}");
    cmd_status()
}

fn rand_bytes() -> [u8; 32] {
    let mut b = [0u8; 32];
    RngCore::fill_bytes(&mut OsRng, &mut b);
    b
}

/// One line per tunnel, tab-separated, so the app can read it without a parser.
fn cmd_status() -> i32 {
    let mut out = format!("stamp\t{}\n", epoch());
    let mut names: Vec<String> = Vec::new();
    if let Ok(dir) = std::fs::read_dir(CONF_DIR) {
        for entry in dir.flatten() {
            if let Some(n) = entry.file_name().to_str().and_then(|f| f.strip_suffix(".conf")) {
                names.push(n.to_string());
            }
        }
    }
    names.sort();
    for name in names {
        let conf = format!("{CONF_DIR}/{name}.conf");
        let conf_text = std::fs::read_to_string(&conf).unwrap_or_default();
        let perm = std::fs::metadata(&conf).map(|m| m.permissions().mode() & 0o777).unwrap_or(0o777);
        let answer = socket_live(&name);
        let running = answer.is_some();
        let boot = Path::new(&format!("{DAEMONS}/{JOB_PREFIX}.{name}.plist")).exists();
        let mut fields = format!("tunnel\t{name}\trunning\t{}\tboot\t{}\tconfig\t{}", u8::from(running), u8::from(boot), if perm & 0o177 == 0 { "ok" } else { "open" });
        // The file knows the address and the peer even while the daemon does
        // not, and the socket's answers come after so they win.
        fields += &offline_fields(&conf_text);
        if let Some(text) = &answer {
            fields += &live_fields(text);
        } else {
            fields += &LAST_SOCK_ERR.with(|e| format!("\tsockerr\t{}", e.borrow()));
        }
        out += &fields;
        out += "\n";
    }
    // The run directory belongs to the system, not to whoever remembered to
    // make it: the status has somewhere to go on a machine that has never had
    // a tunnel, or the app shows a tunnel that is up as absent.
    if let Some(dir) = std::path::Path::new(UI_FILE).parent() {
        std::fs::create_dir_all(dir).ok();
    }
    if let Err(e) = write_atomic(UI_FILE, &out) {
        // The table on stdout is the answer; the file is a copy for the app.
        // A machine that cannot take the file -- no run directory and no way
        // to make one -- is told so in the same line, and still gets its
        // status, in the same exit code.
        println!("no status file ({UI_FILE}: {e})");
    }
    print!("{out}");
    0
}

/// What the socket says, narrowed to the facts the app shows. Later keys win,
/// so this comes after what the file already knew.
fn live_fields(answer: &str) -> String {
    let mut out = String::new();
    let mut device = true;
    let mut allowed = 0usize;
    for line in answer.lines() {
        let Some((key, value)) = line.split_once('=') else { continue };
        match (device, key) {
            (true, "listen_port") => out += &format!("\tlisten\t{value}"),
            (false, "allowed_ip") => allowed += 1,
            (false, "endpoint") => out += &format!("\tendpoint\t{value}"),
            (false, "latest_handshake") | (false, "last_handshake_time_sec") => {
                // This daemon counts the socket's seconds from the handshake,
                // not from the epoch, and so does this parser.
                let ago = value.parse::<i64>().unwrap_or(-1);
                out += &format!("\thandshake\t{ago}");
            }
            (false, "tx_bytes") => out += &format!("\ttx\t{value}"),
            (false, "rx_bytes") => out += &format!("\trx\t{value}"),
            _ => {}
        }
        if device && key == "public_key" {
            device = false;
        }
    }
    out += &format!("\tallowed\t{allowed}");
    out
}

/// What the file knows, for a row whether or not the tunnel runs.
fn offline_fields(conf_text: &str) -> String {
    let mut out = String::new();
    for line in conf_text.lines() {
        let Some((key, value)) = line.trim().split_once('=') else { continue };
        match key.trim() {
            "Address" => out += &format!("\taddress\t{}", value.trim().split(',').next().unwrap_or("").trim()),
            "Endpoint" => out += &format!("\tendpoint\t{}", value.trim()),
            "ListenPort" => out += &format!("\tlisten\t{}", value.trim()),
            "AllowedIPs" => out += &format!("\tallowed\t{}", value.split(',').filter(|p| !p.trim().is_empty()).count()),
            _ => {}
        }
    }
    out += "\thandshake\t-1";
    out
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

fn write_atomic(path: &str, text: &str) -> std::io::Result<()> {
    let temp = format!("{path}.new");
    std::fs::write(&temp, text)?;
    let _ = std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o644));
    std::fs::rename(&temp, path)
}

fn epoch() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// The names the kernel accepts for a tunnel.
fn tunnel_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 15
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}
