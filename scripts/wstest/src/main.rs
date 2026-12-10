use std::collections::HashMap;
use std::time::{Duration, Instant};

use bramble_gui::sys::{syscall, syscall6};
use bramble_gui::window::{Event, Key, Window};

const WS_HELLO: u64 = 1050;
const WS_DISPLAY: u64 = 1051;
const WS_CURSOR: u64 = 1052;
const WS_INPUT: u64 = 1053;
const WS_LOGIN: u64 = 1054;
const WS_RELAY: u64 = 1055;
const SYS_FUTEX: u64 = 98;

const EPERM: i64 = -1;
const ESRCH: i64 = -3;
const EAGAIN: i64 = -11;
const EACCES: i64 = -13;
const EINVAL: i64 = -22;
const ERANGE: i64 = -34;
const ENODEV: i64 = -19;

const M_PROC: u32 = 1;
const M_EXIT: u32 = 2;
const M_OPEN: u32 = 3;
const M_CLOSE: u32 = 4;
const M_TITLE: u32 = 5;
const M_SURFACE: u32 = 9;
const M_SWAP: u32 = 10;
const M_MENUS: u32 = 11;
const M_RESET: u32 = 16;

const SHARED_PIXEL: u32 = 0xFF10_2030;
const PRESENT_PIXEL: u32 = 0xFF40_5060;
const APP: &str = "/System/Applications/wsapp.app";

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("probe") => probe(),
        Some("app") => app(),
        _ if args.first().is_some_and(|a| a.contains("wsapp")) => app(),
        _ => serve(),
    }
}

fn probe() {
    let mut info = [0u8; 256];
    let calls = [
        ("hello", WS_HELLO, [0, info.as_mut_ptr() as u64, 256, 0, 0, 0]),
        ("log", WS_HELLO, [1, b"x".as_ptr() as u64, 1, 0, 0, 0]),
        ("power", WS_HELLO, [2, 2, 0, 0, 0, 0]),
        ("buffer", WS_DISPLAY, [0, 64, 64, info.as_mut_ptr() as u64, 0, 0]),
        ("planes", WS_DISPLAY, [3, info.as_ptr() as u64, 1, 0, 0, 0]),
        ("cursor", WS_CURSOR, [1, 0, 0, 0, 0, 0]),
        ("input", WS_INPUT, [0, info.as_mut_ptr() as u64, 256, 0, 0, 0]),
        ("accounts", WS_LOGIN, [0, info.as_mut_ptr() as u64, 256, 0, 0, 0]),
        ("password", WS_LOGIN, [1, b"root".as_ptr() as u64, 4, b"root".as_ptr() as u64, 4, 0]),
        ("relay", WS_RELAY, [0, info.as_mut_ptr() as u64, 256, 0, 0, 0]),
        ("launch", WS_RELAY, [2, APP.as_ptr() as u64, APP.len() as u64, 0, 0, 0]),
    ];
    let mut refused = 0;
    for (name, n, a) in calls {
        let r = syscall6(n, a[0], a[1], a[2], a[3], a[4], a[5]);
        if r == EPERM {
            refused += 1;
        } else {
            println!("{name} was allowed ({r})");
        }
    }
    println!("refused {refused} of {} window server calls", calls.len());
    std::process::exit(if refused == calls.len() { 0 } else { 1 });
}

fn app() {
    let mut info = [0u8; 64];
    let r = syscall6(WS_HELLO, 0, info.as_mut_ptr() as u64, 64, 0, 0, 0);
    println!("window server hello from an app: {r}");
    let mut shared = Window::open("Shared", 160, 90).unwrap_or_else(|e| {
        println!("no window ({e})");
        std::process::exit(2);
    });
    let mut copied = Window::open("Copied", 120, 70).unwrap_or_else(|e| {
        println!("no second window ({e})");
        std::process::exit(2);
    });
    copied.set_shared(false);
    let until = Instant::now() + Duration::from_secs(5);
    let mut sized = [false, false];
    while Instant::now() < until && !(sized[0] && sized[1]) {
        if let Some(Event::Resize { .. }) = shared.next(10) {
            sized[0] = true;
        }
        if let Some(Event::Resize { .. }) = copied.next(10) {
            sized[1] = true;
        }
    }
    shared.screen.px.fill(SHARED_PIXEL);
    copied.screen.px.fill(PRESENT_PIXEL);
    println!("presented {} {} at {}x{} and {}x{}", shared.present(), copied.present(), shared.screen.w, shared.screen.h, copied.screen.w, copied.screen.h);
    println!("shared surface in use: {}", shared.shared());
    bramble_gui::window::set_app_menus(&[bramble_gui::window::Menu::new("File", vec![bramble_gui::window::MenuItem::key("Close", 'w')])]);
    let end = Instant::now() + Duration::from_secs(60);
    while Instant::now() < end {
        for win in [&mut shared, &mut copied] {
            while let Some(e) = win.next(5) {
                match e {
                    Event::Key { key: Key::Char(c), .. } => {
                        println!("key {c} in window {}", win.id);
                        win.set_title(&format!("Got {c}"));
                    }
                    Event::Close => {
                        println!("asked to close window {}", win.id);
                        std::process::exit(0);
                    }
                    _ => {}
                }
            }
        }
    }
    println!("never asked to close");
    std::process::exit(3);
}

struct Server {
    bell: u64,
    seen: u32,
    lines: Vec<String>,
    failed: bool,
}

fn word(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

#[derive(Debug, Clone)]
struct Message {
    kind: u32,
    words: Vec<u32>,
    texts: Vec<String>,
}

fn parse(kind: u32, body: &[u8]) -> Message {
    let fixed = match kind {
        M_PROC => 3,
        M_EXIT => 2,
        M_OPEN => 13,
        M_CLOSE => 1,
        M_TITLE => 1,
        M_SURFACE => 7,
        M_SWAP => 9,
        M_MENUS => 1,
        _ => 0,
    };
    let fixed = fixed.min(body.len() / 4);
    let words: Vec<u32> = (0..fixed).map(|i| word(body, i * 4)).collect();
    let mut texts = Vec::new();
    let mut at = fixed * 4;
    while at + 4 <= body.len() {
        let n = word(body, at) as usize;
        at += 4;
        if at + n > body.len() {
            break;
        }
        texts.push(String::from_utf8_lossy(&body[at..at + n]).into_owned());
        at += n;
    }
    Message { kind, words, texts }
}

impl Server {
    fn log(&mut self, text: &str) {
        let line = format!("wstest: {text}");
        syscall6(WS_HELLO, 1, line.as_ptr() as u64, line.len() as u64, 0, 0, 0);
        self.lines.push(line);
    }

    fn expect(&mut self, what: &str, ok: bool) {
        if ok {
            self.log(&format!("ok: {what}"));
        } else {
            self.log(&format!("FAILED: {what}"));
            self.failed = true;
        }
    }

    fn wait(&mut self, ms: u64) {
        let seq = unsafe { (self.bell as *const u32).read_volatile() };
        if seq != self.seen {
            self.seen = seq;
            return;
        }
        let ts = [(ms / 1000) as i64, ((ms % 1000) * 1_000_000) as i64];
        syscall6(SYS_FUTEX, self.bell, 0, seq as u64, ts.as_ptr() as u64, 0, 0);
        self.seen = unsafe { (self.bell as *const u32).read_volatile() };
    }

    fn take(&mut self) -> Vec<Message> {
        let mut buf = vec![0u8; 256 << 10];
        let n = syscall6(WS_RELAY, 0, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0);
        if n < 0 {
            self.log(&format!("taking messages failed ({n})"));
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut at = 0;
        while at + 8 <= n as usize {
            let (kind, len) = (word(&buf, at), word(&buf, at + 4) as usize);
            out.push(parse(kind, &buf[at + 8..at + 8 + len]));
            at += 8 + len;
        }
        out
    }

    fn until(&mut self, seconds: u64, all: &mut Vec<Message>, done: impl Fn(&[Message]) -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(seconds);
        while Instant::now() < end {
            all.extend(self.take());
            if done(all) {
                return true;
            }
            self.wait(200);
        }
        false
    }
}

fn login(name: &str, password: &str) -> i64 {
    syscall6(WS_LOGIN, 1, name.as_ptr() as u64, name.len() as u64, password.as_ptr() as u64, password.len() as u64, 0)
}

fn text_call(n: u64, op: u64) -> (i64, String) {
    let mut buf = vec![0u8; 4096];
    let r = syscall6(n, op, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0);
    let len = r.clamp(0, 4096) as usize;
    (r, String::from_utf8_lossy(&buf[..len]).into_owned())
}

fn serve() {
    let mut info = vec![0u8; 1024];
    let bell = syscall6(WS_HELLO, 0, info.as_mut_ptr() as u64, info.len() as u64, 0, 0, 0);
    if bell < 0 {
        println!("wstest: hello failed ({bell})");
        std::process::exit(1);
    }
    let mut s = Server { bell: bell as u64, seen: 0, lines: Vec::new(), failed: false };
    let info = String::from_utf8_lossy(&info).trim_end_matches('\0').replace('\n', " ");
    s.log(&format!("serving with {info}"));
    let again = syscall6(WS_HELLO, 0, 0, 0, 0, 0, 0);
    s.expect("a second hello from the server keeps the same doorbell", again == bell);

    let (n, accounts) = text_call(WS_LOGIN, 0);
    s.expect("the login screen gets the account names", n > 0 && accounts.lines().any(|l| l.starts_with("root\t0\t")));
    s.expect("the account list has no password hashes", !accounts.contains('$'));
    let (n, user) = text_call(WS_LOGIN, 3);
    s.expect("nobody is logged in at first", n == 0 && user.is_empty());
    let launched = syscall6(WS_RELAY, 2, APP.as_ptr() as u64, APP.len() as u64, 0, 0, 0);
    s.expect("apps cannot start before someone logs in", launched == EINVAL);
    let r = login("root", "wrong password");
    s.expect(&format!("a wrong password is refused ({r})"), r == EACCES);
    let r = login("root", "root");
    s.expect(&format!("the right password right after a wrong one waits ({r})"), r == EAGAIN);
    let wait = syscall6(WS_LOGIN, 4, 0, 0, 0, 0, 0);
    s.expect(&format!("the kernel says how long to wait ({wait} us)"), wait > 1_000_000 && wait <= 2_000_000);
    std::thread::sleep(Duration::from_micros(wait as u64 + 50_000));
    let r = login("nobody-here", "root");
    s.expect(&format!("an unknown account is refused like a wrong password ({r})"), r == EACCES);
    let wait = syscall6(WS_LOGIN, 4, 0, 0, 0, 0, 0);
    std::thread::sleep(Duration::from_micros(wait as u64 + 50_000));
    let r = login("root", "root");
    s.expect(&format!("root logs in ({r})"), r == 0);
    let (_, user) = text_call(WS_LOGIN, 3);
    s.expect("the kernel knows who is logged in", user.starts_with("root\t0\t0\t"));
    let r = login("root", "root");
    s.expect("a second login while one is on is refused", r == -16);

    let area = (0u64 << 32) | 24;
    let size = (1280u64 << 32) | 640;
    let r = syscall6(WS_RELAY, 12, 1.0f32.to_bits() as u64, area, size, 0, 0);
    s.expect("the server tells the kernel where windows may go", r == 0);
    let r = syscall6(WS_RELAY, 12, 9.0f32.to_bits() as u64, area, size, 0, 0);
    s.expect("a silly scale is refused", r == EINVAL);

    let mut all = Vec::new();
    s.until(2, &mut all, |m| m.iter().any(|m| m.kind == M_RESET));
    let proc = syscall6(WS_RELAY, 2, APP.as_ptr() as u64, APP.len() as u64, 0, 0, 0);
    s.expect(&format!("the server starts an app ({proc})"), proc > 0);
    let proc = proc.max(0) as u32;
    let ready = s.until(20, &mut all, |m| m.iter().filter(|m| m.kind == M_OPEN).count() >= 2 && m.iter().filter(|m| m.kind == M_SWAP).count() >= 2);
    s.expect("the app's two windows and their pictures reached the server", ready);
    let started = all.iter().find(|m| m.kind == M_PROC && m.words.first() == Some(&proc)).cloned();
    s.expect("the server heard the app start", started.as_ref().is_some_and(|m| m.texts.iter().any(|t| t == APP)));
    let opens: Vec<Message> = all.iter().filter(|m| m.kind == M_OPEN).cloned().collect();
    for o in &opens {
        let (w, h, fw, fh) = (o.words[3], o.words[4], o.words[5] as i32, o.words[6] as i32);
        s.log(&format!("window {} of process {} wants {w}x{h}, frame {fw}x{fh}, title {:?}", o.words[0], o.words[1], o.texts.get(1)));
        s.expect("windows belong to the app that opened them", o.words[1] == proc);
    }
    let mut fronts: HashMap<u32, (u32, u32, u32, u32)> = HashMap::new();
    let mut surfaces: HashMap<(u32, u32), (u32, u32, u32, u32, u32)> = HashMap::new();
    for m in &all {
        if m.kind == M_SURFACE {
            surfaces.insert((m.words[0], m.words[1]), (m.words[2], m.words[3], m.words[4], m.words[5], m.words[6]));
        }
        if m.kind == M_SWAP {
            fronts.insert(m.words[0], (m.words[1], m.words[2], m.words[3], m.words[4]));
        }
    }
    let mut pixels = Vec::new();
    for o in &opens {
        let window = o.words[0];
        let Some(&(surface, index, w, h)) = fronts.get(&window) else {
            s.expect(&format!("window {window} has a picture"), false);
            continue;
        };
        let Some(&(_, _, stride, bytes, _)) = surfaces.get(&(window, surface)) else {
            s.expect(&format!("window {window} told the server about its surface"), false);
            continue;
        };
        let at = syscall6(WS_RELAY, 9, window as u64, surface as u64, 0, 0, 0);
        s.expect(&format!("the server maps window {window}'s surface {surface} ({at:#x})"), at > 0);
        if at <= 0 {
            continue;
        }
        let px = |x: u32, y: u32| unsafe { ((at as u64 + index as u64 * bytes as u64 + (y as u64 * stride as u64 + x as u64) * 4) as *const u32).read_volatile() };
        pixels.push((window, px(0, 0), px(w - 1, h - 1)));
    }
    s.log(&format!("pixels {pixels:x?}"));
    s.expect("the shared surface shows what the app drew", pixels.iter().any(|p| p.1 == SHARED_PIXEL && p.2 == SHARED_PIXEL));
    s.expect("the copied picture shows what the app drew", pixels.iter().any(|p| p.1 == PRESENT_PIXEL && p.2 == PRESENT_PIXEL));
    let menus = s.until(10, &mut all, |m| m.iter().any(|m| m.kind == M_MENUS && m.texts.first().is_some_and(|t| t.contains("Close"))));
    s.expect("the app's menus reached the server", menus);
    let r = syscall6(WS_RELAY, 9, 999, 1, 0, 0, 0);
    s.expect("mapping a window that does not exist fails", r == EINVAL);

    let first = opens.first().map_or(0, |o| o.words[0]);
    let key: [u32; 8] = [7, first, 0, 0, 0, 0, 'q' as u32, 0];
    let r = syscall6(WS_RELAY, 1, proc as u64, key.as_ptr() as u64, 0, 0, 0);
    s.expect("a key goes to the app", r == 0);
    let wrong: [u32; 8] = [7, 999, 0, 0, 0, 0, 'z' as u32, 0];
    let r = syscall6(WS_RELAY, 1, proc as u64, wrong.as_ptr() as u64, 0, 0, 0);
    s.expect("an event for another app's window is refused", r == EINVAL);
    let nowhere: [u32; 8] = [7, 0, 0, 0, 0, 0, 'q' as u32, 0];
    let r = syscall6(WS_RELAY, 1, 999, nowhere.as_ptr() as u64, 0, 0, 0);
    s.expect("an event for a process that is not there is refused", r == ESRCH);
    let titled = s.until(10, &mut all, |m| m.iter().any(|m| m.kind == M_TITLE && m.texts.first().map(String::as_str) == Some("Got q")));
    s.expect("the app changed its title after the key", titled);

    let text = "copied text";
    syscall6(WS_RELAY, 10, text.as_ptr() as u64, text.len() as u64, 0, 0, 0);
    let (n, clip) = text_call(WS_RELAY, 11);
    s.expect("the clipboard lives in the kernel", n == text.len() as i64 && clip == text);

    let r = syscall6(WS_RELAY, 8, first as u64, (40u64 << 32) | 60, (200u64 << 32) | 120, 0, 0);
    s.expect("the server leaves a position for each window", r == 0);

    let mut small = [0u8; 64];
    let r = syscall6(WS_INPUT, 0, small.as_mut_ptr() as u64, 64, 0, 0, 0);
    s.expect("input needs room for a whole burst", r == ERANGE);
    let mut room = vec![0u8; 16 << 10];
    let r = syscall6(WS_INPUT, 0, room.as_mut_ptr() as u64, room.len() as u64, 0, 0, 0);
    s.expect(&format!("the input stream opens ({r} events)"), r >= 0);

    let mut id = 0u32;
    let buf = syscall6(WS_DISPLAY, 0, 64, 48, &mut id as *mut u32 as u64, 0, 0);
    s.expect(&format!("a display buffer is made ({buf:#x}, id {id})"), buf > 0 && id > 0);
    if buf > 0 {
        unsafe { (buf as *mut u32).add(64 * 48 - 1).write_volatile(0xFFAB_CDEF) };
    }
    let entry: [u32; 8] = [id, 0, 0, 0, 64, 48, 0, 0];
    let r = syscall6(WS_DISPLAY, 3, entry.as_ptr() as u64, 1, 0, 0, 0);
    s.expect(&format!("planes need a display engine ({r})"), r == ENODEV);
    let rect: [i32; 4] = [0, 0, 64, 48];
    let r = syscall6(WS_DISPLAY, 2, id as u64, rect.as_ptr() as u64, 1, 0, 0);
    s.expect(&format!("flushing needs a screen ({r})"), r == ENODEV);
    let r = syscall6(WS_DISPLAY, 2, id as u64 + 100, rect.as_ptr() as u64, 1, 0, 0);
    s.expect(&format!("flushing a buffer the server does not own is refused ({r})"), r == ENODEV || r == EPERM);
    let r = syscall6(WS_DISPLAY, 1, id as u64, 0, 0, 0, 0);
    s.expect("the buffer is freed", r == 0);
    let r = syscall6(WS_DISPLAY, 1, id as u64, 0, 0, 0, 0);
    s.expect("a freed buffer cannot be freed again", r == EINVAL);
    let r = syscall6(WS_CURSOR, 1, 1, 0, 0, 0, 0);
    s.expect(&format!("the cursor needs a screen ({r})"), r == ENODEV);

    let r = syscall6(WS_RELAY, 6, proc as u64, 0, 0, 0, 0);
    s.expect("the server asks the app to quit", r == 0);
    let gone = s.until(10, &mut all, |m| m.iter().any(|m| m.kind == M_EXIT && m.words.first() == Some(&proc)));
    s.expect("the app closed its windows and ended", gone);
    let status = all.iter().find(|m| m.kind == M_EXIT).map(|m| m.words[1] as i32);
    s.expect(&format!("it ended on its own ({status:?})"), status == Some(0));
    let closes = all.iter().filter(|m| m.kind == M_CLOSE).count();
    s.expect(&format!("both windows went away ({closes})"), closes == 2);

    let r = syscall6(WS_LOGIN, 2, 0, 0, 0, 0, 0);
    s.expect("logging out", r == 0);
    let (n, _) = text_call(WS_LOGIN, 3);
    s.expect("nobody is logged in after logging out", n == 0);
    let r = syscall(WS_HELLO, 9, 0, 0, 0);
    s.expect("unknown calls are refused", r == EINVAL);
    let child = std::process::Command::new("/System/Library/CoreServices/windowserver.app").arg("probe").output();
    let refused = child.as_ref().is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains("refused 11 of 11"));
    s.expect(&format!("a copy of the server started by the server is refused every call ({:?})", child.map(|o| o.status.code())), refused);
    let failed = s.failed;
    s.log(if failed { "some checks failed" } else { "all checks passed" });
    std::process::exit(i32::from(failed));
}
