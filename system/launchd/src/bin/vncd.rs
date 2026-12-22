// vncd -- the Bramble screen-sharing server.
//
// It speaks RFB, the protocol of VNC (RFC 6143; src/rfb.rs has all of it), on TCP port 5900. The
// picture comes from the kernel's window server: vncd is started by launchd, gets a right of its
// own at exec, and attaches to a page that says what each finished frame is made of and where it
// changed. The pixels are read out of the desktop's own buffers, mapped read-only.
//
// One thread watches that page and gives every viewer the places where the desktop has drawn.
// Every viewer has two threads: one hears it and hands keys and pointer straight to the kernel,
// the other one sends it a picture when it has asked for one and there is something new.
//
// A viewer whose options carry `view-only` does not hand anything back: its keys,
// pointer and clipboard are dropped, while the picture and the desktop's clipboard still
// go out to it.
// With no viewer all of them sleep and the kernel writes no frames into the page.

#[path = "../rfb.rs"]
mod rfb;

use std::collections::HashMap;
use std::fs;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, Shutdown, TcpListener, TcpStream};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::sync::atomic::{AtomicUsize, Ordering, fence};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use bramble_draw::keymap::{self as km, LAYOUTS, Layout, PLAIN, SHIFTED};
use cipher::{Array, BlockCipherEncrypt, KeyInit};
use des::Des;
use launchd::{client, sys};
use rfb::{Msg, Rect};

// ---------------------------------------------------------------------------
// Service control, the same door sshd uses: the shell starts this binary with
// an action, it talks to launchd over the control socket, and the daemon
// itself is what launchd runs with -D.
//
const LABEL: &str = "com.bramble.vncd";
const TARGET: &str = "system/com.bramble.vncd";
const PLIST: &str = "/System/Library/LaunchDaemons/com.bramble.vncd.plist";
const DIR: &str = "/root/.vnc";
const PORT_FILE: &str = "/root/.vnc/port";
const ADDR_FILE: &str = "/root/.vnc/addr";
const FAILED: &str = "/var/run/com.bramble.vncd.error";
const DEFAULT_PORT: u16 = 5900;
const WAIT: Duration = Duration::from_secs(5);
const LISTEN_WAIT: Duration = Duration::from_secs(30);
const PASSWD_FILE: &str = "/root/.vnc/passwd";
/// The viewer options, one name per line: `view-only`, `ssh-only`.
const OPTIONS_FILE: &str = "/root/.vnc/options";
/// The daemon's own door for commands that need a word with it mid-run.
const CTL_SOCKET: &str = "/var/run/com.bramble.vncd.ctl";

const MAX_UNAUTH: usize = 8;
const MAX_VIEWERS: usize = 8;
/// For a connection to say its first word, and for the few messages after the password.
const LOGIN_TIME: Duration = Duration::from_secs(10);
/// For the password: most viewers ask for it only now, and somebody has to type it.
const TYPE_TIME: Duration = Duration::from_secs(90);
const MAX_AUTH_FAILS: u32 = 5;
/// An encoding number that only the Mac's Screen Sharing asks for (seen on the wire).
const APPLE: i32 = 1011;
const LOCKOUT: Duration = Duration::from_secs(60);
/// At most 30 pictures a second.
const FRAME: Duration = Duration::from_millis(33);
/// How often a viewer with nothing to see looks at the clipboard and the pointer's shape.
const IDLE: Duration = Duration::from_secs(1);

fn saved_port() -> u16 {
    fs::read_to_string(PORT_FILE)
        .ok()
        .and_then(|t| t.trim().parse().ok())
        .filter(|&p| p > 0)
        .unwrap_or(DEFAULT_PORT)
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
    eprintln!("vncd: {why}");
    note(on, why);
    1
}

fn succeeded() {
    let _ = fs::remove_file(FAILED);
}

fn ask(args: &[&str]) -> Result<(), String> {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let r = client::request(&args)?;
    if r.status == 0 {
        Ok(())
    } else {
        Err(r.text.trim().to_string())
    }
}

fn root(what: &str) -> bool {
    if unsafe { sys::getuid() } != 0 {
        eprintln!("vncd: only root can {what}");
        return false;
    }
    true
}

fn parse_port(text: Option<&str>) -> Option<u16> {
    match text.map(str::parse::<u16>) {
        None => Some(DEFAULT_PORT),
        Some(Ok(p)) if p > 0 => Some(p),
        _ => {
            eprintln!("vncd: the port must be a number from 1 to 65535");
            None
        }
    }
}

fn taken(port: u16) -> bool {
    matches!(TcpListener::bind(("0.0.0.0", port)), Err(e) if e.kind() == ErrorKind::AddrInUse)
}

/// The two options as they stand on disk; a missing file is neither on.
pub fn options() -> (bool, bool) {
    let text = fs::read_to_string(OPTIONS_FILE).unwrap_or_default();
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

fn write_options(view: bool, ssh: bool) -> Result<(), String> {
    if fs::create_dir_all(DIR).is_err() || fs::set_permissions(DIR, fs::Permissions::from_mode(0o700)).is_err() {
        return Err(format!("cannot create {DIR}"));
    }
    let mut text = String::new();
    if view {
        text += "view-only\n";
    }
    if ssh {
        text += "ssh-only\n";
    }
    fs::write(OPTIONS_FILE, text)
        .and_then(|()| fs::set_permissions(OPTIONS_FILE, fs::Permissions::from_mode(0o600)))
        .map_err(|_| format!("cannot write {OPTIONS_FILE}"))
}

/// The server is up on `port`, or what is wrong.
fn wait_up(port: u16) -> Result<i32, String> {
    let mut pid = running().ok().flatten();
    let end = Instant::now() + LISTEN_WAIT;
    while Instant::now() < end {
        if probe(port) {
            return Ok(pid.unwrap_or(0));
        }
        match running().ok().flatten() {
            Some(p) => pid = Some(p),
            None if pid.is_some() => {
                return Err(String::from("the screen-sharing server stopped before it took connections"))
            }
            None => {}
        }
        thread::sleep(Duration::from_millis(50));
    }
    Err(format!("the screen-sharing server did not take connections on port {port} within {} s", LISTEN_WAIT.as_secs()))
}

/// The two viewer options. `view-only` counts from the next login; `ssh-only`
/// moves the listener, so a running server is restarted for it.
fn set_option(name: &str, on: bool) -> i32 {
    if !root("change a Screen Sharing option") {
        return 1;
    }
    let (view, ssh) = options();
    let (view, ssh) = match name {
        "view-only" => (on, ssh),
        "ssh-only" => (view, on),
        _ => unreachable!(),
    };
    if let Err(e) = write_options(view, ssh) {
        return failed(true, &e);
    }
    if name == "ssh-only" && loaded() {
        if let Err(e) = ask(&["kickstart", "-k", TARGET]) {
            return failed(true, &e);
        }
        if let Err(e) = wait_up(saved_port()) {
            return failed(true, &format!("{e}; see log show --process {LABEL}"));
        }
        eprintln!("vncd: {name} {on}; the server now listens on 127.0.0.1 only");
        succeeded();
        return 0;
    }
    eprintln!("vncd: {name} {on}");
    succeeded();
    0
}

fn disconnect() -> i32 {
    use std::os::unix::net::UnixStream;
    let mut s = match UnixStream::connect(CTL_SOCKET) {
        Ok(s) => s,
        Err(_) => {
            eprintln!("vncd: Screen Sharing is not running");
            return 1;
        }
    };
    let _ = s.set_read_timeout(Some(WAIT));
    if s.write_all(b"disconnect\n").is_err() {
        eprintln!("vncd: the screen-sharing server did not answer");
        return 1;
    }
    let mut b = [0u8; 256];
    let n = s.read(&mut b).unwrap_or(0);
    let what = String::from_utf8_lossy(&b[..n]).trim().to_string();
    if let Some(e) = what.strip_prefix("error") {
        if !e.trim().is_empty() {
            eprintln!("vncd: {}", e.trim());
        }
        return 1;
    }
    if let Some(n) = what.strip_prefix("ok").map(|n| n.trim_start_matches('\t').trim()).filter(|n| !n.is_empty()) {
        eprintln!("vncd: {n} viewer{} disconnected", if n == "1" { "" } else { "s" });
    }
    0
}

/// A connect that the daemon's listener will accept. The version line that
/// comes back is read and thrown away; the daemon's viewer thread sees the
/// close and gives up quietly.
fn probe(port: u16) -> bool {
    let mut t = match TcpStream::connect(("127.0.0.1", port)) {
        Ok(t) => t,
        Err(_) => return false,
    };
    let _ = t.set_read_timeout(Some(Duration::from_millis(500)));
    let mut b = [0u8; 1];
    t.read(&mut b).ok().is_some_and(|n| n > 0)
}

fn save_port(port: u16) -> Result<(), String> {
    if fs::create_dir_all(DIR).is_err() || fs::set_permissions(DIR, fs::Permissions::from_mode(0o700)).is_err() {
        return Err(format!("cannot create {DIR}"));
    }
    fs::write(PORT_FILE, format!("{port}\n"))
        .and_then(|()| fs::set_permissions(PORT_FILE, fs::Permissions::from_mode(0o600)))
        .map_err(|_| format!("cannot write {PORT_FILE}"))
}

fn end_server() -> Result<(), String> {
    ask(&["bootout", TARGET])?;
    let end = Instant::now() + WAIT;
    while Instant::now() < end {
        if !loaded() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }
    Err(String::from("still stopping"))
}

fn start(port: Option<&str>, enable: bool) -> i32 {
    if !root(if enable { "change how Screen Sharing starts" } else { "start Screen Sharing" }) {
        return 1;
    }
    let Some(port) = parse_port(port) else {
        return 2;
    };
    let now = match running() {
        Ok(p) => p,
        Err(e) => return failed(true, &e),
    };
    if !enable && let Some(pid) = now {
        eprintln!("vncd: Screen Sharing is already running (port {}, pid {pid})", saved_port());
        return 1;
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
        eprintln!("vncd: Screen Sharing will start at boot on port {port}");
        if now.is_some() && !moved {
            succeeded();
            return 0;
        }
    }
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
            thread::sleep(Duration::from_millis(50));
        }
    }
    let Some(pid) = pid else {
        return failed(true, &format!("the screen-sharing server did not start; see log show --process {LABEL}"));
    };
    match wait_up(port) {
        Ok(_) => {
            eprintln!("vncd: Screen Sharing on port {port} (pid {pid})");
            succeeded();
            0
        }
        Err(e) => failed(true, &format!("{e}; see log show --process {LABEL}")),
    }
}

fn stop() -> i32 {
    if !root("stop Screen Sharing") {
        return 1;
    }
    match running() {
        Ok(Some(_)) => {}
        Ok(None) => {
            eprintln!("vncd: Screen Sharing is not running");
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
    eprintln!("vncd: Screen Sharing stopped");
    succeeded();
    0
}

fn disable() -> i32 {
    if !root("change how Screen Sharing starts") {
        return 1;
    }
    if let Err(e) = ask(&["disable", TARGET]) {
        return failed(false, &e);
    }
    eprintln!("vncd: Screen Sharing will not start at boot");
    succeeded();
    0
}

fn set(state: Option<&str>, port: Option<&str>) -> i32 {
    let port = port.map_or_else(|| saved_port().to_string(), String::from);
    match state {
        Some("on") => start(Some(&port), true),
        Some("off") => off(&port),
        _ => {
            eprintln!("vncd: use set on|off [PORT]");
            2
        }
    }
}

fn off(port: &str) -> i32 {
    if !root("change how Screen Sharing starts") {
        return 1;
    }
    let Some(port) = parse_port(Some(port)) else {
        return 2;
    };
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
    eprintln!("vncd: Screen Sharing is off and will not start at boot");
    succeeded();
    0
}

fn status() -> i32 {
    match running() {
        Ok(Some(pid)) => {
            eprintln!("vncd: Screen Sharing is running (port {}, pid {pid})", saved_port());
            0
        }
        Ok(None) => {
            eprintln!("vncd: Screen Sharing is not running; start it with vncd start");
            3
        }
        Err(e) => {
            eprintln!("vncd: {e}");
            1
        }
    }
}

// ---------------------------------------------------------------------------
// The kernel's two calls that Rust's library has no name for.
// ---------------------------------------------------------------------------

#[cfg(target_arch = "x86_64")]
const SYS_FUTEX: i64 = 202;
#[cfg(target_arch = "aarch64")]
const SYS_FUTEX: i64 = 98;

const WS_VNC: i64 = 1057;
const I_ATTACH: u64 = 0;
const I_MAP: u64 = 2;
const I_UNMAP: u64 = 3;
const I_KEY: u64 = 4;
const I_POINTER: u64 = 5;
const I_MODS: u64 = 6;
const I_CURSOR: u64 = 7;
const I_CLIP_GET: u64 = 8;
const I_CLIP_SET: u64 = 9;
const I_VIEWERS: u64 = 10;
const I_INFO: u64 = 11;
const I_NUDGE: u64 = 12;

fn vnc_op(n: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> i64 {
    unsafe { sys::syscall(WS_VNC, n, a1, a2, a3, a4, a5) }
}

#[repr(C)]
struct Timespec {
    sec: i64,
    nsec: i64,
}

/// Sleep until the slot page's first word is no longer `expected`, at most `ms` milliseconds
/// (FUTEX_WAIT: the time is a length, not a moment).
fn futex_wait(word: u64, expected: u32, ms: i64) {
    let ts = Timespec { sec: ms / 1000, nsec: ms % 1000 * 1_000_000 };
    unsafe { sys::syscall(SYS_FUTEX, word, 0u64, u64::from(expected), &raw const ts, 0u64, 0u64) };
}

// ---------------------------------------------------------------------------
// The slot page, as src/winserver/vnc.rs writes it (its constants say what is where).
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Slot(u64);

#[derive(Clone, Copy)]
struct Plane {
    id: u32,
    stamp: u64,
    /// Where in the buffer its first pixel is, in bytes.
    start: u32,
    area: Rect,
    opacity: u32,
    opaque: bool,
}

struct Frame {
    seq: u32,
    w: i32,
    h: i32,
    full: bool,
    /// From the bottom up.
    planes: Vec<Plane>,
    rects: Vec<Rect>,
    /// The pointer's own block on the page: its place and its pixels.
    cursor: Option<(i32, i32, i32, i32, *const u32)>,
}

impl Slot {
    fn u32(self, at: u64) -> u32 {
        unsafe { core::ptr::read_volatile((self.0 + at) as *const u32) }
    }

    fn u64(self, at: u64) -> u64 {
        u64::from(self.u32(at)) | u64::from(self.u32(at + 4)) << 32
    }

    fn rect(self, at: u64) -> Rect {
        let i = |k| self.u32(at + k) as i32;
        (i(0), i(4), i(8), i(12))
    }

    /// The newest frame, or nothing yet. The kernel writes GEN before it touches the page and
    /// SEQ after, so a page whose two numbers agree with the one read first is all of one frame.
    fn read(self) -> Option<Frame> {
        for _ in 0..100 {
            let seq = self.u32(0);
            fence(Ordering::Acquire);
            let (w, h) = (self.u32(8) as i32, self.u32(12) as i32);
            let f = Frame {
                seq,
                w,
                h,
                full: self.u32(16) != 0,
                planes: (0..u64::from(self.u32(20).min(16)))
                    .map(|i| 32 + i * 36)
                    .map(|at| {
                        let look = self.u32(at + 32);
                        Plane {
                            id: self.u32(at),
                            stamp: self.u64(at + 4),
                            start: self.u32(at + 12),
                            area: self.rect(at + 16),
                            opacity: look & 255,
                            opaque: look & 256 != 0,
                        }
                    })
                    .collect(),
                rects: (0..u64::from(self.u32(24).min(24))).map(|i| self.rect(608 + i * 16)).collect(),
                cursor: (self.u32(1024) != 0).then(|| {
                    let (x, y, w, h) = (self.u32(1028) as i32, self.u32(1032) as i32, self.u32(1036) as i32, self.u32(1040) as i32);
                    (x, y, w, h, (self.0 + 1056) as *const u32)
                }),
            };
            fence(Ordering::Acquire);
            if self.u32(4) == seq && self.u32(0) == seq {
                return (seq != 0 && w > 0 && h > 0).then_some(f);
            }
            thread::yield_now();
        }
        None
    }
}

// ---------------------------------------------------------------------------
// The desktop's own buffers, mapped to read.
// ---------------------------------------------------------------------------

struct Buf {
    at: u64,
    stamp: u64,
    stride: u64,
    len: u64,
}

#[derive(Default)]
struct Buffers(HashMap<u32, Buf>);

impl Buffers {
    /// Map this buffer unless it is mapped already. The stamp tells a buffer that was made anew
    /// under an old number.
    fn map(&mut self, id: u32, stamp: u64) -> bool {
        if self.0.get(&id).is_some_and(|b| b.stamp == stamp) {
            return true;
        }
        self.drop(id);
        let mut a = [0u8; 32];
        if vnc_op(I_MAP, u64::from(id), a.as_mut_ptr() as u64, 0, 0, 0) != 0 {
            return false;
        }
        let word = |i: usize| u32::from_le_bytes([a[i], a[i + 1], a[i + 2], a[i + 3]]);
        let long = |i: usize| u64::from(word(i)) | u64::from(word(i + 4)) << 32;
        let stride = u64::from(word(12));
        self.0.insert(id, Buf { at: long(0), stamp: long(16), stride, len: stride * u64::from(word(28)) });
        long(16) == stamp
    }

    fn drop(&mut self, id: u32) {
        if let Some(b) = self.0.remove(&id) {
            let _ = vnc_op(I_UNMAP, b.at, b.len.next_multiple_of(4096), 0, 0, 0);
        }
    }

    /// Everything this frame is made of, and nothing the desktop no longer shows.
    fn follow(&mut self, f: &Frame) -> bool {
        let old: Vec<u32> = self.0.keys().copied().filter(|id| f.planes.iter().all(|p| p.id != *id)).collect();
        old.into_iter().for_each(|id| self.drop(id));
        f.planes.iter().all(|p| self.map(p.id, p.stamp))
    }

    /// One row of the screen from `x`, the planes blended as the display engine does it:
    /// 0xAARRGGBB, premultiplied, black where there is nothing.
    fn row(&self, f: &Frame, x: i32, y: i32, out: &mut [u32], with_pointer: bool) {
        out.fill(0);
        for p in &f.planes {
            let (px, py, pw, ph) = p.area;
            let (from, to) = (x.max(px), (x + out.len() as i32).min(px + pw));
            if y < py || y >= py + ph || from >= to {
                continue;
            }
            let Some(src) = self.0[&p.id].pixels(p.start, from - px, y - py, (to - from) as usize) else { continue };
            let out = &mut out[(from - x) as usize..];
            if p.opaque {
                if p.opacity == 255 {
                    // A fixed alpha is the plane's, not the pixel's: the byte is ignored.
                    out.iter_mut().zip(src).for_each(|(d, s)| *d = s | 0xFF00_0000);
                } else {
                    out.iter_mut().zip(src).for_each(|(d, s)| *d = fade(*d, s, p.opacity));
                }
            } else {
                out.iter_mut().zip(src).for_each(|(d, s)| *d = blend(*d, s));
            }
        }
        // The pointer, top of all, out of the page's own block. A viewer with
        // the cursor encoding keeps its own, so the picture leaves it out.
        if with_pointer {
            if let Some((cx, cy, cw, ch, px)) = f.cursor {
                let (from, to) = (x.max(cx), (x + out.len() as i32).min(cx + cw));
                if y >= cy && y < cy + ch && from < to {
                    for (i, d) in out[(from - x) as usize..(to - x) as usize].iter_mut().enumerate() {
                        let src = unsafe { px.add((y - cy) as usize * cw as usize + (from - cx) as usize + i).read_volatile() };
                        *d = blend(*d, src);
                    }
                }
            }
        }
    }
}

impl Buf {
    fn pixels(&self, start: u32, x: i32, y: i32, n: usize) -> Option<impl Iterator<Item = u32>> {
        let from = u64::from(start) + y as u64 * self.stride + x as u64 * 4;
        let at = (self.at + from) as *const u32;
        // The desktop may be drawing here at this moment: each pixel is read once, as it is.
        (from + n as u64 * 4 <= self.len).then(|| (0..n).map(move |i| unsafe { core::ptr::read_volatile(at.add(i)) }))
    }
}

/// The engine's fade: `top` at a fixed `opacity` over `under`, the result opaque.
fn fade(under: u32, top: u32, opacity: u32) -> u32 {
    let ch = |s: u32| {
        let (x, y) = ((top >> s) & 0xFF, (under >> s) & 0xFF);
        ((x * opacity + y * (255 - opacity) + 127) / 255) << s
    };
    0xFF00_0000 | ch(16) | ch(8) | ch(0)
}

/// The engine's premultiplied blend: `src` over `dst`, by the pixel's own alpha.
fn blend(dst: u32, src: u32) -> u32 {
    let a = src >> 24;
    if a == 255 {
        return src;
    }
    if a == 0 {
        return dst;
    }
    let ia = 255 - a;
    let rb = (dst & 0x00FF_00FF) * ia + 0x0080_0080;
    let rb = ((rb + ((rb >> 8) & 0x00FF_00FF)) >> 8) & 0x00FF_00FF;
    let ag = ((dst >> 8) & 0x00FF_00FF) * ia + 0x0080_0080;
    let ag = (ag + ((ag >> 8) & 0x00FF_00FF)) & 0xFF00_FF00;
    src + (rb | ag)
}

// ---------------------------------------------------------------------------
// What one viewer has on its screen.
// ---------------------------------------------------------------------------

const TILE: i32 = 64;

struct Picture {
    w: i32,
    h: i32,
    px: Vec<u32>,
}

impl Picture {
    fn new(w: i32, h: i32) -> Picture {
        Picture { w, h, px: vec![0; w as usize * h as usize] }
    }

    fn clip(&self, (x, y, w, h): Rect) -> Rect {
        let (l, t) = (x.clamp(0, self.w), y.clamp(0, self.h));
        (l, t, x.saturating_add(w).clamp(l, self.w) - l, y.saturating_add(h).clamp(t, self.h) - t)
    }

    /// Bring these areas up to date and say what really is different, in tiles. The desktop
    /// reports more than it changed, and a frame that went by too fast to be seen counts as the
    /// whole screen: looking at the pixels costs less than sending them.
    fn refresh(&mut self, b: &Buffers, f: &Frame, areas: &[Rect], whole: bool, with_pointer: bool) -> Vec<Rect> {
        let mut out: Vec<Rect> = Vec::new();
        let mut row = [0u32; TILE as usize];
        for &a in areas {
            let (x, y, w, h) = self.clip(a);
            for ty in (y / TILE * TILE..y + h).step_by(TILE as usize) {
                let (top, bottom) = (ty.max(y), (ty + TILE).min(y + h));
                let mut open = false;
                for tx in (x / TILE * TILE..x + w).step_by(TILE as usize) {
                    let (left, right) = (tx.max(x), (tx + TILE).min(x + w));
                    let n = (right - left) as usize;
                    let mut changed = whole;
                    for line in top..bottom {
                        b.row(f, left, line, &mut row[..n], with_pointer);
                        let at = line as usize * self.w as usize + left as usize;
                        let have = &mut self.px[at..at + n];
                        if have != &row[..n] {
                            have.copy_from_slice(&row[..n]);
                            changed = true;
                        }
                    }
                    match out.last_mut() {
                        Some(last) if changed && open => last.2 += right - left,
                        _ if changed => out.push((left, top, right - left, bottom - top)),
                        _ => {}
                    }
                    open = changed;
                }
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Keys and pointer. The kernel takes USB usages with the modifier byte of a USB keyboard.
// ---------------------------------------------------------------------------

const M_SHIFT: u8 = 0x22;
const M_ALT: u8 = 0x44;

/// X11's names for the modifier keys (7.5.4). The Windows key and the Mac's Cmd are both Cmd here.
fn modifier(sym: u32) -> Option<u8> {
    Some(match sym {
        0xffe3 => 0x01,
        0xffe1 => 0x02,
        0xffe9 => 0x04,
        0xffe7 | 0xffeb => 0x08,
        0xffe4 => 0x10,
        0xffe2 => 0x20,
        0xffea | 0xfe03 => 0x40,
        0xffe8 | 0xffec => 0x80,
        _ => return None,
    })
}

/// Keys that are not characters, as usages of the USB keyboard page. Caps Lock is not among them:
/// the viewer has already made a capital of the letter it sends.
fn special(sym: u32) -> Option<u8> {
    Some(match sym {
        0xff0d => 0x28,
        0xff1b => 0x29,
        0xff08 => 0x2a,
        0xff09 | 0xfe20 => 0x2b,
        0xffbe..=0xffc9 => 0x3a + (sym - 0xffbe) as u8,
        0xff63 => 0x49,
        0xff50 => 0x4a,
        0xff55 => 0x4b,
        0xffff => 0x4c,
        0xff57 => 0x4d,
        0xff56 => 0x4e,
        0xff53 => 0x4f,
        0xff51 => 0x50,
        0xff54 => 0x51,
        0xff52 => 0x52,
        0xff8d => 0x28,
        _ => return None,
    })
}

/// The character a key symbol stands for. The number pad is sent as what is printed on it, so
/// that it types digits whatever Num Lock says here.
fn character(sym: u32) -> Option<char> {
    match sym {
        0x20..=0x7e | 0xa0..=0xff => char::from_u32(sym),
        0xffaa..=0xffb9 => char::from_u32(sym - 0xff80),
        0xffbd => Some('='),
        0x0100_0000..=0x0110_ffff => char::from_u32(sym - 0x0100_0000),
        _ => LATIN_KEYS.binary_search_by_key(&sym, |e| e.0).ok().and_then(|i| char::from_u32(LATIN_KEYS[i].1)),
    }
}

const LATIN_KEYS: &[(u32, u32)] = &[
    (0x01A1, 0x0104),
    (0x01A3, 0x0141),
    (0x01A9, 0x0160),
    (0x01AB, 0x0164),
    (0x01AC, 0x0179),
    (0x01B1, 0x0105),
    (0x01B3, 0x0142),
    (0x01B9, 0x0161),
    (0x01BB, 0x0165),
    (0x01C0, 0x0154),
    (0x01C3, 0x0102),
    (0x01C5, 0x0139),
    (0x01C6, 0x0106),
    (0x01CA, 0x0118),
    (0x01D0, 0x0110),
    (0x01D1, 0x0143),
    (0x01D2, 0x0147),
    (0x01D5, 0x0150),
    (0x01D8, 0x0158),
    (0x01DB, 0x0170),
    (0x01DE, 0x0162),
    (0x01E0, 0x0155),
    (0x01E3, 0x0103),
    (0x01E6, 0x0107),
    (0x01EA, 0x0119),
    (0x01F0, 0x0111),
    (0x01F1, 0x0144),
    (0x01F2, 0x0148),
    (0x01F5, 0x0151),
    (0x01F8, 0x0159),
    (0x01FB, 0x0171),
    (0x01FE, 0x0163),
    (0x02A1, 0x0126),
    (0x02A6, 0x0124),
    (0x02A9, 0x0130),
    (0x02AC, 0x0134),
    (0x02B1, 0x0127),
    (0x02B6, 0x0125),
    (0x02B9, 0x0131),
    (0x02BC, 0x0135),
    (0x02C6, 0x0108),
    (0x02D5, 0x0120),
    (0x02E6, 0x0109),
    (0x02F5, 0x0121),
    (0x03A2, 0x0138),
    (0x03A3, 0x0156),
    (0x03A5, 0x0128),
    (0x03AA, 0x0112),
    (0x03AB, 0x0122),
    (0x03AC, 0x0166),
    (0x03B3, 0x0157),
    (0x03B5, 0x0129),
    (0x03BA, 0x0113),
    (0x03BB, 0x0123),
    (0x03BC, 0x0167),
    (0x03C0, 0x0100),
    (0x03CC, 0x0116),
    (0x03D1, 0x0145),
    (0x03D3, 0x0136),
    (0x03D9, 0x0172),
    (0x03DD, 0x0168),
    (0x03E0, 0x0101),
    (0x03EC, 0x0117),
    (0x03F1, 0x0146),
    (0x03F3, 0x0137),
    (0x03F9, 0x0173),
    (0x03FD, 0x0169),
    (0x08F6, 0x0192),
    (0x13BC, 0x0152),
    (0x13BD, 0x0153),
    (0x13BE, 0x0178),
];

/// Every character this layout can type, with the key and the modifiers for it, read out of the
/// tables the desktop itself uses. A character on several keys gets the one with fewest modifiers.
fn keymap(layout: Layout) -> HashMap<char, (u8, u8)> {
    let alt = if layout.both_alts() { 0x04 } else { 0x40 };
    let mut t = HashMap::new();
    for (i, usage) in (0x04u8..0x04 + PLAIN.len() as u8).enumerate() {
        for (shift, mods) in [(false, 0u8), (true, 0x02)] {
            let c = km::base(layout, usage, shift).unwrap_or(if shift { SHIFTED[i] } else { PLAIN[i] } as char);
            let deep = km::option(layout, usage, shift).map(|c| (c, mods | alt));
            for (c, m) in [(c, mods)].into_iter().chain(deep) {
                let e = t.entry(c).or_insert((usage, m));
                if m.count_ones() < e.1.count_ones() {
                    *e = (usage, m);
                }
            }
        }
    }
    t
}

struct Hands {
    keys: HashMap<char, (u8, u8)>,
    mods: u8,
    buttons: u8,
    at: (i32, i32),
    /// The viewer is the Mac's Screen Sharing.
    mac: bool,
}

impl Hands {
    fn key(&mut self, down: bool, sym: u32) {
        if let Some(bit) = modifier(sym) {
            self.mods = if down { self.mods | bit } else { self.mods & !bit };
            let _ = vnc_op(I_MODS, u64::from(self.mods), 0, 0, 0, 0);
            return;
        }
        if !down {
            return;
        }
        let (usage, mods) = if let Some(u) = special(sym) {
            (u, self.mods)
        } else {
            let Some(c) = character(sym) else { return };
            let Some(&(u, need)) = self.keys.get(&c) else { return };
            // The symbol is the finished character, so Shift and Option are this layout's, not the
            // viewer's. Option with a plain letter is meant as Option.
            let mut keep = if c.is_ascii_alphanumeric() && need & M_ALT == 0 { self.mods & M_ALT } else { 0 };
            // The Mac's viewer names the key and not the character ("b" for Shift and b), so a held
            // Shift still counts there.
            if self.mac {
                keep |= self.mods & M_SHIFT;
            }
            (u, self.mods & !(M_SHIFT | M_ALT) | need | keep)
        };
        // Down and up at once: a viewer repeats a held key itself, and a key cannot stay down when
        // the line breaks.
        for down in [1, 0] {
            let _ = vnc_op(I_KEY, u64::from(usage), down, u64::from(mods), 0, 0);
        }
    }

    /// RFB numbers the middle button 2 and the right one 3, USB the other way round; the wheel is
    /// buttons 4 and 5, one press a notch.
    fn pointer(&mut self, b: u8, x: i32, y: i32) {
        let new = b & !self.buttons;
        let wheel = i32::from(new & 8 != 0) - i32::from(new & 16 != 0);
        self.buttons = b;
        self.at = (x, y);
        let usb = b & 1 | (b & 2) << 1 | (b & 4) >> 1;
        let _ = vnc_op(I_POINTER, u64::from(usb), x as u64, y as u64, wheel as u32 as u64, 0);
    }
}

/// Nothing stays pressed behind a viewer that has gone.
impl Drop for Hands {
    fn drop(&mut self) {
        if self.mods != 0 {
            let _ = vnc_op(I_MODS, 0, 0, 0, 0, 0);
        }
        if self.buttons != 0 {
            let _ = vnc_op(I_POINTER, 0, self.at.0 as u64, self.at.1 as u64, 0, 0);
        }
    }
}

// ---------------------------------------------------------------------------
// Login.
// ---------------------------------------------------------------------------

/// The old VNC password login (7.2.2): DES with the first 8 characters, the bits of each turned
/// round. It is a login and no encryption.
fn answer(password: &[u8], challenge: &[u8; 16]) -> [u8; 16] {
    let mut key = [0u8; 8];
    for (k, p) in key.iter_mut().zip(password) {
        *k = p.reverse_bits();
    }
    let des = Des::new_from_slice(&key).expect("eight bytes");
    let mut out = *challenge;
    for half in out.chunks_exact_mut(8) {
        let mut b = Array::try_from(&half[..]).expect("eight bytes");
        des.encrypt_block(&mut b);
        half.copy_from_slice(&b);
    }
    out
}

/// Wrong passwords by address (not by port: every connection has another one).
static WRONG: LazyLock<Mutex<HashMap<IpAddr, (u32, Instant)>>> = LazyLock::new(Default::default);

fn locked_out(ip: IpAddr) -> bool {
    let mut w = lock(&WRONG);
    w.retain(|_, (_, at)| at.elapsed() < LOCKOUT);
    w.get(&ip).is_some_and(|(n, _)| *n >= MAX_AUTH_FAILS)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A connection with one time limit for all of its login, however slowly the bytes drip in. The
/// third field is the new limit once the viewer has said something.
struct Timed<'a>(&'a TcpStream, Instant, Option<Duration>);

impl Read for Timed<'_> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let left = self.1.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        self.0.set_read_timeout(Some(left))?;
        let n = self.0.read(b)?;
        if let Some(more) = self.2.take() {
            self.1 = Instant::now() + more;
        }
        Ok(n)
    }
}

impl Write for Timed<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.write(b)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

fn read_password() -> Result<Vec<u8>, String> {
    let meta = fs::metadata(PASSWD_FILE).map_err(|_| "no password is set; set one with `sudo vncpasswd`".to_string())?;
    if meta.uid() != 0 || meta.permissions().mode() & 0o777 != 0o600 {
        return Err(format!("{PASSWD_FILE} must belong to root with mode 0600; set the password again with `sudo vncpasswd`"));
    }
    let data = fs::read(PASSWD_FILE).map_err(|e| e.to_string())?;
    let data = data.strip_prefix(b"vnc:").unwrap_or(&data).trim_ascii_end();
    if data.len() < 8 {
        return Err("the password is shorter than 8 characters; set another one with `sudo vncpasswd`".into());
    }
    Ok(data.to_vec())
}

fn login(s: &TcpStream, ip: IpAddr, busy: bool) -> io::Result<bool> {
    let mut challenge = [0u8; 16];
    fs::File::open("/dev/urandom")?.read_exact(&mut challenge)?;
    // Read at each login: a new password counts from the next viewer on.
    let password = read_password().map_err(io::Error::other)?;
    let refuse = if busy {
        Some("Too many viewers are connected.")
    } else if locked_out(ip) {
        Some("Too many wrong passwords. Wait a minute and try again.")
    } else {
        None
    };
    let mut t = Timed(s, Instant::now() + LOGIN_TIME, Some(TYPE_TIME));
    let right = rfb::login(&mut t, refuse, &challenge, |c, a| {
        answer(&password, c).iter().zip(a).fold(0, |d, (x, y)| d | (x ^ y)) == 0
    })?;
    let mut w = lock(&WRONG);
    if right {
        w.remove(&ip);
    } else if w.len() < 4096 {
        let e = w.entry(ip).or_insert((0, Instant::now()));
        *e = (e.0 + 1, Instant::now());
    }
    Ok(right)
}

// ---------------------------------------------------------------------------
// Viewers.
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Want {
    /// The viewer has asked for a picture and not got one since.
    asked: bool,
    /// It has lost these and wants them in full.
    lost: Vec<Rect>,
    /// Where the desktop has drawn since the last picture.
    drawn: Vec<Rect>,
    all: bool,
    /// The pointer was moved, so its shape may be another one.
    moved: bool,
    /// New formats and encodings, in the order they came.
    set: Vec<Msg>,
    gone: bool,
}

#[derive(Default)]
struct Viewer {
    want: Mutex<Want>,
    wake: Condvar,
    /// A second handle to the line, so `disconnect` can close it.
    stream: Mutex<Option<TcpStream>>,
}

impl Viewer {
    fn tell(&self, f: impl FnOnce(&mut Want)) {
        f(&mut lock(&self.want));
        self.wake.notify_one();
    }
}

static VIEWERS: Mutex<Vec<Arc<Viewer>>> = Mutex::new(Vec::new());
static SOMEBODY: Condvar = Condvar::new();
/// Connections that have not logged in yet.
static NEW: AtomicUsize = AtomicUsize::new(0);

/// Change the list of viewers and tell the kernel how many there are, in one go: two threads that
/// told it in the wrong order would leave it with no viewers while there is one.
fn viewers(change: impl FnOnce(&mut Vec<Arc<Viewer>>)) -> usize {
    let mut all = lock(&VIEWERS);
    change(&mut all);
    let r = vnc_op(I_VIEWERS, all.len() as u64, 0, 0, 0, 0);
    if r < 0 {
        say(&format!("the kernel refused the viewer count {r}"));
    }
    all.len()
}

/// Collect where the desktop draws, for everybody. Asleep while nobody is connected.
fn watch(slot: Slot) {
    let mut seen = 0;
    loop {
        {
            let mut v = lock(&VIEWERS);
            while v.is_empty() {
                v = SOMEBODY.wait(v).unwrap_or_else(|e| e.into_inner());
            }
        }
        futex_wait(slot.0, seen, 1000);
        let Some(f) = slot.read().filter(|f| f.seq != seen) else { continue };
        let all = f.full || f.seq != seen.wrapping_add(1);
        seen = f.seq;
        for v in lock(&VIEWERS).iter() {
            v.tell(|w| {
                if all || w.drawn.len() + f.rects.len() > 64 {
                    w.all = true;
                    w.drawn.clear();
                } else if !w.all {
                    w.drawn.extend(&f.rects);
                }
            });
        }
    }
}

/// The desktop's clipboard, if it is not longer than a viewer should get at once.
fn clipboard() -> Option<String> {
    let mut b = vec![0u8; 256 << 10];
    let n = vnc_op(I_CLIP_GET, b.as_mut_ptr() as u64, b.len() as u64, 0, 0, 0);
    b.truncate(usize::try_from(n).ok().filter(|n| *n <= b.len())?);
    String::from_utf8(b).ok()
}

struct Writer {
    who: IpAddr,
    slot: Slot,
    enc: rfb::Encoder,
    bufs: Buffers,
    pic: Picture,
    /// The number of the pointer's picture the viewer has.
    pointer: Option<u64>,
    clip: Option<String>,
    copied: Instant,
    sent: Instant,
    out: Vec<u8>,
}

impl Writer {
    fn run(&mut self, v: &Viewer, s: &mut TcpStream) -> io::Result<()> {
        // After the pointer moved, the desktop needs a moment to give it another shape.
        let mut moved = false;
        loop {
            let mut w = lock(&v.want);
            let end = Instant::now() + if moved { 2 * FRAME } else { IDLE };
            while !w.gone && !(w.asked && (w.all || w.moved || !w.lost.is_empty() || !w.drawn.is_empty())) {
                let left = end.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                w = v.wake.wait_timeout(w, left).unwrap_or_else(|e| e.into_inner()).0;
            }
            if let Some(wait) = FRAME.checked_sub(self.sent.elapsed()) {
                drop(w);
                thread::sleep(wait);
                w = lock(&v.want);
            }
            if w.gone {
                return Ok(());
            }
            for m in w.set.drain(..) {
                match m {
                    Msg::Format(f) => self.enc.format(f),
                    Msg::Encodings(e) => {
                        self.enc.encodings(&e);
                        eprintln!("vncd: {} gets {}", self.who, self.enc.name());
                    }
                    _ => {}
                }
                self.pointer = None;
            }
            let asked = w.asked;
            moved = core::mem::take(&mut w.moved);
            let (mut lost, mut drawn, mut all) = (Vec::new(), Vec::new(), false);
            if asked {
                (lost, drawn, all) = (core::mem::take(&mut w.lost), core::mem::take(&mut w.drawn), core::mem::take(&mut w.all));
            }
            drop(w);
            self.out.clear();
            if self.copied.elapsed() >= IDLE {
                self.copied = Instant::now();
                self.clipboard();
            }
            if asked {
                let before = self.out.len();
                if !self.picture(lost, drawn, all)? {
                    // No frame yet, or a buffer went away after the page was read: the next frame
                    // has it right, and until then everything is still to be sent.
                    v.tell(|w| w.all = true);
                } else if self.out.len() > before {
                    v.tell(|w| w.asked = false);
                }
            }
            self.sent = Instant::now();
            s.write_all(&self.out)?;
        }
    }

    /// Text for the viewer when somebody has copied something here. Latin-1 is all this message
    /// can carry; other characters become a question mark.
    fn clipboard(&mut self) {
        let now = clipboard();
        if now.is_some() && now != self.clip {
            let text: Vec<u8> = now.iter().flat_map(|t| t.chars()).filter(|c| *c != '\r').map(|c| u8::try_from(c).unwrap_or(b'?')).collect();
            rfb::cut(&text, &mut self.out);
            self.clip = now;
        }
    }

    fn picture(&mut self, lost: Vec<Rect>, drawn: Vec<Rect>, all: bool) -> io::Result<bool> {
        let Some(f) = self.slot.read() else { return Ok(false) };
        if (f.w, f.h) != (self.pic.w, self.pic.h) {
            if !self.enc.resize {
                return Err(io::Error::other("the screen has another size now and this viewer cannot follow"));
            }
            rfb::resized(f.w as u32, f.h as u32, &mut self.out);
            self.pic = Picture::new(f.w, f.h);
            return Ok(false);
        }
        if !self.bufs.follow(&f) {
            return Ok(false);
        }
        let mut rects = self.pic.refresh(&self.bufs, &f, &lost, true, !self.enc.cursor);
        let drawn = if all { vec![(0, 0, f.w, f.h)] } else { drawn };
        rects.extend(self.pic.refresh(&self.bufs, &f, &drawn, false, !self.enc.cursor));
        let pointer = self.shape();
        if !rects.is_empty() || pointer.is_some() {
            self.enc.update(&self.pic.px, self.pic.w as usize, &rects, pointer.as_ref(), &mut self.out);
        }
        Ok(true)
    }

    /// The pointer's picture, when it is another one than the viewer has.
    fn shape(&mut self) -> Option<rfb::Pointer> {
        let mut b = vec![0u32; 6 + 128 * 128];
        if !self.enc.cursor || vnc_op(I_CURSOR, b.as_mut_ptr() as u64, b.len() as u64 * 4, 0, 0, 0) != 0 {
            return None;
        }
        let key = Some(u64::from(b[0]) | u64::from(b[1]) << 32);
        let (w, h, hot) = (b[2] as usize, b[3] as usize, (b[4] as i32, b[5] as i32));
        let n = w.saturating_mul(h);
        if key == self.pointer || n == 0 || n > b.len() - 6 {
            return None;
        }
        self.pointer = key;
        Some(rfb::Pointer { w, h, hot, px: b[6..6 + n].to_vec() })
    }
}

/// Everything a viewer sends, until it goes. With `view_only`, keys, pointer
/// and the viewer's clipboard stay where they came from.
fn hear(v: &Viewer, s: &mut TcpStream, hands: &mut Hands, view_only: bool) -> Result<(), String> {
    let mut reader = rfb::Reader::default();
    let mut buf = [0u8; 4096];
    loop {
        let n = s.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(());
        }
        reader.feed(&buf[..n]);
        while let Some(m) = reader.next()? {
            match m {
                Msg::Update { whole, area } => v.tell(|w| {
                    w.asked = true;
                    if whole && w.lost.len() < 64 {
                        w.lost.push(area);
                    }
                }),
                Msg::Key { down, sym } if !view_only => hands.key(down, sym),
                Msg::Pointer { buttons, x, y } if !view_only => {
                    hands.pointer(buttons, x, y);
                    v.tell(|w| w.moved = true);
                }
                Msg::Cut(t) if !view_only => {
                    let text: String = t.iter().map(|b| char::from(*b)).collect();
                    let _ = vnc_op(I_CLIP_SET, text.as_ptr() as u64, text.len() as u64, 0, 0, 0);
                }
                m => v.tell(|w| {
                    if let Msg::Encodings(list) = &m {
                        hands.mac = list.contains(&APPLE);
                    }
                    if w.set.len() < 64 {
                        w.set.push(m);
                    }
                }),
            }
        }
    }
}

/// The size of the screen, this computer's name and the keyboard layout.
fn info() -> (u32, u32, String, Layout) {
    let mut b = [0u8; 76];
    let _ = vnc_op(I_INFO, b.as_mut_ptr() as u64, b.len() as u64, 0, 0, 0);
    let word = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let name = String::from_utf8_lossy(&b[8..72]).trim_end_matches('\0').to_string();
    (word(0), word(4), name, LAYOUTS.get(word(72) as usize).copied().unwrap_or(Layout::Us))
}

fn serve(mut s: TcpStream, slot: Slot) -> Result<(), String> {
    let text = |e: io::Error| e.to_string();
    let ip = s.peer_addr().map_err(text)?.ip();
    let _ = s.set_nodelay(true);
    s.set_write_timeout(Some(Duration::from_secs(20))).map_err(text)?;
    let waiting = NEW.fetch_add(1, Ordering::SeqCst);
    let busy = waiting >= MAX_UNAUTH || lock(&VIEWERS).len() >= MAX_VIEWERS;
    let right = login(&s, ip, busy);
    NEW.fetch_sub(1, Ordering::SeqCst);
    let right = right.map_err(|e| match e.kind() {
        ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset => "hung up before it had logged in".to_string(),
        ErrorKind::WouldBlock | ErrorKind::TimedOut => "did not log in in time".to_string(),
        _ => e.to_string(),
    })?;
    if !right {
        say(&format!("{ip} gave a wrong password"));
        return Err("a wrong password".into());
    }
    say(&format!("{ip} logged in"));
    let (w, h, name, layout) = info();
    if w == 0 || h == 0 {
        return Err("this computer has no screen".into());
    }
    rfb::init(&mut Timed(&s, Instant::now() + LOGIN_TIME, None), w, h, &name).map_err(text)?;
    s.set_read_timeout(None).map_err(text)?;

    // Read at each login: a viewer coming in after `view-only` is switched on
    // gets no input of its own.
    let (view_only, _) = options();
    let v = Arc::new(Viewer::default());
    lock(&v.want).all = true;
    let count = viewers(|all| all.push(v.clone()));
    SOMEBODY.notify_one();
    say(&format!("{ip} is connected ({count} in all){}", if view_only { " (view only)" } else { "" }));
    // The pointer may have moved while nobody was looking; its block on the
    // page only moves while a viewer is in.
    vnc_op(I_NUDGE, 0, 0, 0, 0, 0);

    let (mut to, writer) = (s.try_clone().map_err(text)?, v.clone());
    // The control thread holds a handle to kill this line on `disconnect`.
    lock(&v.stream).replace(to.try_clone().map_err(text)?);
    let pen = thread::spawn(move || {
        let mut w = Writer {
            who: ip,
            slot,
            enc: rfb::Encoder::new(),
            bufs: Buffers::default(),
            pic: Picture::new(w as i32, h as i32),
            pointer: None,
            clip: clipboard(),
            copied: Instant::now(),
            sent: Instant::now(),
            out: Vec::new(),
        };
        if let Err(e) = w.run(&writer, &mut to) {
            say(&format!("{ip}: the writer gave up: {e}"));
        }
        let all: Vec<u32> = w.bufs.0.keys().copied().collect();
        all.into_iter().for_each(|id| w.bufs.drop(id));
        // The other thread waits in read(): this ends it.
        let _ = to.shutdown(Shutdown::Both);
    });
    let mut hands = Hands { keys: keymap(layout), mods: 0, buttons: 0, at: (0, 0), mac: false };
    let end = hear(&v, &mut s, &mut hands, view_only);
    if let Err(e) = &end {
        say(&format!("{ip} gave up: {e}"));
    }
    drop(hands);
    v.tell(|w| w.gone = true);
    let _ = s.shutdown(Shutdown::Both);
    let _ = pen.join();
    let count = viewers(|all| all.retain(|x| !Arc::ptr_eq(x, &v)));
    say(&format!("{ip} is gone ({count} left)"));
    end
}

fn say(msg: &str) {
    eprintln!("vncd: {msg}");
}

/// The server itself, what launchd runs as -D.
fn daemon(port: Option<&str>, flags: Option<&str>) -> i32 {
    say(&format!("starting (pid {}) as -D", std::process::id()));
    let port = port.and_then(|a| a.strip_prefix("--port=")).and_then(|p| p.parse().ok()).unwrap_or_else(saved_port);
    // The listener stands on the wire, or on the box's own address only: the word of where
    // it stands is written down where the name-teller can read it, so a screen shared for
    // the box alone is never told on the wire.
    // The option "Only through SSH" asks for the same.
    let loopback = matches!(flags, Some(f) if f == "--loopback") || options().1;
    let addr: &str = if loopback { "127.0.0.1" } else { "0.0.0.0" };
    if let Err(e) = read_password() {
        // Trying again cannot help until somebody sets a password, so this is a clean end:
        // launchd would start a failed job again every ten seconds for ever.
        say(&format!("not started: {e}"));
        return 0;
    }
    // The display may not be up yet at start-up; launchd tries again.
    let at = vnc_op(I_ATTACH, 0, 0, 0, 0, 0);
    if at <= 0 {
        say(&format!("the desktop cannot be shared: {}", io::Error::last_os_error()));
        return 1;
    }
    let slot = Slot(at as u64);
    // The page came up empty: ask the pointer for a refresh, so its block
    // holds what the screen is showing before the first viewer wakes.
    vnc_op(I_NUDGE, 0, 0, 0, 0, 0);
    let listener = match TcpListener::bind((addr, port)) {
        Ok(l) => l,
        Err(e) => {
            say(&format!("cannot listen on {addr} port {port}: {e}"));
            return 1;
        }
    };
    let _ = fs::write(ADDR_FILE, format!("{addr}\n")).and_then(|()| fs::set_permissions(ADDR_FILE, fs::Permissions::from_mode(0o600)));
    say(&format!("listening on {addr} port {port}"));
    // The door for the client's mid-run commands: a unix socket only root can
    // reach, one line per command. No bytes are kept here, so nothing of a
    // password ever lands in a log.
    use std::os::unix::net::UnixListener;
    let _ = fs::remove_file(CTL_SOCKET);
    if let Ok(ctl) = UnixListener::bind(CTL_SOCKET) {
        let _ = fs::set_permissions(CTL_SOCKET, fs::Permissions::from_mode(0o600));
        thread::spawn(move || {
            for s in ctl.incoming() {
                let Ok(mut s) = s else { continue };
                let _ = s.set_read_timeout(Some(WAIT));
                let mut b = [0u8; 64];
                let Ok(n) = s.read(&mut b) else { continue };
                let lossy = String::from_utf8_lossy(&b[..n]);
                let what = lossy.trim();
                if what != "disconnect" {
                    let _ = s.write_all(b"error\tunknown command\n");
                    continue;
                }
                let all = lock(&VIEWERS);
                let n = all.len();
                all.iter().for_each(|v| {
                    if let Some(s) = lock(&v.stream).take() {
                        // Both ends: the writer's next write fails and the
                        // reader's read ends, so the viewer's threads give up.
                        let _ = s.shutdown(Shutdown::Both);
                    }
                });
                drop(all);
                let _ = s.write_all(format!("ok\t{n}\n").as_bytes());
            }
        });
    }
    thread::spawn(move || watch(slot));
    for s in listener.incoming() {
        let Ok(s) = s else {
            // Out of descriptors, most likely: give the ones in use time to close.
            thread::sleep(Duration::from_millis(100));
            continue;
        };
        if NEW.load(Ordering::SeqCst) >= 2 * MAX_UNAUTH {
            continue;
        }
        thread::spawn(move || {
            let who = s.peer_addr().map(|a| a.ip().to_string()).unwrap_or_default();
            if let Err(e) = serve(s, slot) {
                eprintln!("vncd: {who}: {e}");
            }
        });
    }
    0
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |k: usize| args.get(k).map(String::as_str);
    let code = match arg(0) {
        None | Some("-D") => daemon(arg(1), arg(2)),
        Some("status") => status(),
        Some("start") => start(arg(1), false),
        Some("stop") => stop(),
        Some("enable") => start(arg(1), true),
        Some("disable") => disable(),
        Some("set") => set(arg(1), arg(2)),
        Some("option") => match (arg(1), arg(2)) {
            (Some("view-only" | "ssh-only"), Some("on" | "off")) => set_option(arg(1).unwrap(), arg(2).unwrap() == "on"),
            _ => {
                eprintln!("vncd: use option view-only|ssh-only on|off");
                2
            }
        },
        Some("disconnect") => disconnect(),
        Some(other) => {
            eprintln!("vncd: unknown action '{other}'; use -D, status, start [PORT], stop, enable [PORT], disable, set on|off [PORT], option view-only|ssh-only on|off or disconnect");
            2
        }
    };
    std::process::exit(code);
}
