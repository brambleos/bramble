use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub use bramble_gui::sys::syscall6;

pub const WS_HELLO: u64 = 1050;
pub const WS_DISPLAY: u64 = 1051;
pub const WS_CURSOR: u64 = 1052;
pub const WS_INPUT: u64 = 1053;
pub const WS_LOGIN: u64 = 1054;
pub const WS_RELAY: u64 = 1055;
pub const WS_PICTURE: u64 = 1056;
#[cfg(target_arch = "aarch64")]
const SYS_FUTEX: u64 = 98;
#[cfg(target_arch = "x86_64")]
const SYS_FUTEX: u64 = 202;
#[cfg(target_arch = "aarch64")]
const SYS_MUNMAP: u64 = 215;
#[cfg(target_arch = "x86_64")]
const SYS_MUNMAP: u64 = 11;

pub const H_HELLO: u64 = 0;
pub const H_LOG: u64 = 1;
pub const H_POWER: u64 = 2;
pub const H_PREFS: u64 = 3;
pub const H_SET_PREFS: u64 = 4;
pub const H_STATUS: u64 = 5;
pub const H_DO: u64 = 6;
pub const H_FRAME: u64 = 7;
pub const H_REPORT: u64 = 8;
pub const H_PRESENT: u64 = 9;
pub const H_VNC: u64 = 10;

pub const D_BUFFER: u64 = 0;
pub const D_FREE: u64 = 1;
pub const D_FLUSH: u64 = 2;
pub const D_PLANES: u64 = 3;
pub const D_ENGINE: u64 = 4;
pub const D_REASON: u64 = 5;
pub const D_SIM_CHECK: u64 = 6;
pub const D_LIVE: u64 = 7;

pub const C_IMAGE: u64 = 0;
pub const C_SHOW: u64 = 1;
pub const C_GAIN: u64 = 3;

pub const L_ACCOUNTS: u64 = 0;
pub const L_CHECK: u64 = 1;
pub const L_LOGOUT: u64 = 2;
pub const L_USER: u64 = 3;
pub const L_WAIT: u64 = 4;
pub const L_KIOSK: u64 = 5;
pub const L_AUTO: u64 = 6;
pub const L_ESCAPE: u64 = 7;
pub const L_UNLOCK: u64 = 8;

pub const R_TAKE: u64 = 0;
pub const R_EVENT: u64 = 1;
pub const R_LAUNCH: u64 = 2;
pub const R_OPEN_FILE: u64 = 3;
pub const R_DROP: u64 = 4;
pub const R_DRAG_DONE: u64 = 5;
pub const R_QUIT: u64 = 6;
pub const R_CLOSE: u64 = 7;
pub const R_HINT: u64 = 8;
pub const R_MAP: u64 = 9;
pub const R_GEOMETRY: u64 = 12;

pub const P_ASK: u64 = 0;
pub const P_TAKE: u64 = 1;
pub const P_BUSY: u64 = 3;

pub const EAGAIN: i64 = -11;
pub const EBUSY: i64 = -16;

static BELL: AtomicU64 = AtomicU64::new(0);
static SEEN: AtomicU64 = AtomicU64::new(0);
static QEMU: AtomicBool = AtomicBool::new(false);
static SIM: AtomicBool = AtomicBool::new(false);
static SPLASH: AtomicBool = AtomicBool::new(false);

pub struct Info {
    pub values: BTreeMap<String, String>,
}

impl Info {
    pub fn get(&self, key: &str) -> &str {
        self.values.get(key).map_or("", String::as_str)
    }

    pub fn num(&self, key: &str) -> u64 {
        self.get(key).parse().unwrap_or(0)
    }
}

pub fn call(n: u64, a: [u64; 6]) -> i64 {
    syscall6(n, a[0], a[1], a[2], a[3], a[4], a[5])
}

pub fn hello() -> Result<Info, i64> {
    let mut buf = vec![0u8; 4096];
    let r = call(WS_HELLO, [H_HELLO, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0]);
    if r < 0 {
        return Err(r);
    }
    BELL.store(r as u64, Ordering::Release);
    SEEN.store(ring_seq(), Ordering::Release);
    let text = String::from_utf8_lossy(&buf).trim_end_matches('\0').to_string();
    let values = text.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect();
    let info = Info { values };
    QEMU.store(info.get("qemu") == "1", Ordering::Relaxed);
    SIM.store(info.get("sim") == "1", Ordering::Relaxed);
    SPLASH.store(info.get("splash") == "1", Ordering::Relaxed);
    Ok(info)
}

pub fn qemu() -> bool {
    QEMU.load(Ordering::Relaxed)
}

pub fn sim() -> bool {
    SIM.load(Ordering::Relaxed)
}

pub fn splash() -> bool {
    SPLASH.load(Ordering::Relaxed)
}

fn ring_seq() -> u64 {
    let at = BELL.load(Ordering::Acquire);
    if at == 0 {
        return 0;
    }
    unsafe { (at as *const u32).read_volatile() as u64 }
}


pub fn wait_until(deadline_us: u64) {
    let at = BELL.load(Ordering::Acquire);
    let seq = ring_seq();
    if at == 0 {
        return;
    }
    if seq != SEEN.swap(seq, Ordering::AcqRel) {
        return;
    }
    let now = crate::timer::now();
    if deadline_us <= now {
        return;
    }
    let us = (deadline_us - now).min(1_000_000);
    let ts = [(us / 1_000_000) as i64, ((us % 1_000_000) * 1000) as i64];
    syscall6(SYS_FUTEX, at, 0, seq, ts.as_ptr() as u64, 0, 0);
}

pub fn ring() {
    let at = BELL.load(Ordering::Acquire);
    if at != 0 {
        syscall6(SYS_FUTEX, at, 1, i32::MAX as u64, 0, 0, 0);
    }
}

pub fn log(text: &str) {
    call(WS_HELLO, [H_LOG, text.as_ptr() as u64, text.len() as u64, 0, 0, 0]);
}

pub fn text(n: u64, op: u64, extra: [u64; 3]) -> Option<String> {
    let mut buf = vec![0u8; 16 << 10];
    loop {
        let r = call(n, [op, buf.as_mut_ptr() as u64, buf.len() as u64, extra[0], extra[1], extra[2]]);
        if r < 0 {
            return None;
        }
        if r as usize > buf.len() {
            buf.resize(r as usize, 0);
            continue;
        }
        buf.truncate(r as usize);
        return Some(String::from_utf8_lossy(&buf).into_owned());
    }
}

pub fn send_text(n: u64, op: u64, text: &str) -> i64 {
    call(n, [op, text.as_ptr() as u64, text.len() as u64, 0, 0, 0])
}

pub fn unmap(at: u64, len: u64) {
    syscall6(SYS_MUNMAP, at, len, 0, 0, 0, 0);
}

pub fn power(reboot: bool) {
    call(WS_HELLO, [H_POWER, if reboot { 1 } else { 2 }, 0, 0, 0, 0]);
}

pub fn frame_done(us: u64, drawn: bool) {
    call(WS_HELLO, [H_FRAME, us, u64::from(drawn), 0, 0, 0]);
}

pub fn status() -> String {
    text(WS_HELLO, H_STATUS, [0; 3]).unwrap_or_default()
}

pub fn act(verb: &str) -> Result<(), String> {
    let mut out = vec![0u8; 1024];
    let r = call(WS_HELLO, [H_DO, verb.as_ptr() as u64, verb.len() as u64, out.as_mut_ptr() as u64, out.len() as u64, 0]);
    if r >= 0 {
        return Ok(());
    }
    let msg = String::from_utf8_lossy(&out).trim_end_matches('\0').to_string();
    Err(if msg.is_empty() { format!("error {r}") } else { msg })
}

pub fn report() -> String {
    text(WS_HELLO, H_REPORT, [0; 3]).unwrap_or_default()
}

pub fn words(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}
