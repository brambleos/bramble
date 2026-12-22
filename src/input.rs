use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

use bramble_draw::keymap::{self, Layout, PLAIN, SHIFTED};

use crate::sync::SpinLock;
use crate::{console, timer};

const QUEUE_LEN: usize = 256;
static REPEAT_DELAY_US: AtomicU64 = AtomicU64::new(500_000);
static REPEAT_RATE_US: AtomicU64 = AtomicU64::new(33_000);
static MODS: AtomicU8 = AtomicU8::new(0);

/// The Cmd (GUI) keys have all been let go: `set_modifiers` went from a state
/// with at least one of them down to one with neither. A release of a key makes
/// no byte of its own - the queue only ever grows when a key is pressed - so a
/// reader that only saw bytes would never know the Cmd key went up. This is
/// that knowledge, delivered as its own record with the same counting as the
/// keys around it, and it is the one that lets a desktop tell a quick
/// Cmd+Tab (the release comes in before anything has to open) from a held
/// one (the release has not come, so something may still).
#[derive(Clone, Copy, Debug)]
pub struct ModsReleased {
    /// The key queue's count at the transition: the pushed count, the same
    /// number the shortcuts carry, so the two sort together in the relay.
    pub seq: u64,
    /// The modifier byte afterwards, with neither GUI bit set.
    pub mods: u8,
}

static RELEASES: SpinLock<alloc::vec::Vec<ModsReleased>> = SpinLock::new(alloc::vec::Vec::new());
const RELEASE_ROOM: usize = 8;
pub const KEY_UP: u8 = 0x80;
pub const KEY_DOWN: u8 = 0x81;
pub const KEY_RIGHT: u8 = 0x82;
pub const KEY_LEFT: u8 = 0x83;
pub const KEY_NEXT_TAB: u8 = 0x84;
pub const KEY_PREV_TAB: u8 = 0x85;
pub const KEY_SHIFT_DELETE: u8 = 0x86;
pub const KEY_ALT_DELETE: u8 = 0x87;
pub const KEY_HIDE_OTHERS: u8 = 0x88;
pub const KEY_LOCK: u8 = 0x89;
pub const KEY_PREV_APP: u8 = 0x8A;
pub const KEY_SHOT_SCREEN: u8 = 0x8B;
const SHOT_CLIP: u8 = 3;
pub const KEY_MENUBAR: u8 = 0x91;
pub const KEY_FORCE_QUIT: u8 = 0x92;

const MOD_CTRL: u8 = 0x01 | 0x10;
const MOD_SHIFT: u8 = 0x02 | 0x20;
const MOD_ALT: u8 = 0x04 | 0x40;
const MOD_GUI: u8 = 0x08 | 0x80;
const MOD_RIGHT_ALT: u8 = 0x40;
const EVENTS: usize = 64;

static DESKTOP: AtomicBool = AtomicBool::new(false);
// Pointer events handed to the desktop or the console, since boot; the
// `usb` command reports it, so a monitor-driven mouse_move has a number
// to move.
static MOUSE_EVENTS: AtomicU64 = AtomicU64::new(0);
static PENDING: AtomicU64 = AtomicU64::new(0);
// Set with PENDING but consumed only by present(): it measures the key to
// the present that actually showed it, not to whichever of the other two
// consumers (frame, idle) ran first. One extra compare-and-swap per key.
static PENDING_PRESENT: AtomicU64 = AtomicU64::new(0);
static LAST: AtomicU64 = AtomicU64::new(0);

fn arrived(now: u64) {
    LAST.store(now.max(1), Ordering::Relaxed);
    let _ = PENDING.compare_exchange(0, now.max(1), Ordering::Relaxed, Ordering::Relaxed);
    let _ = PENDING_PRESENT.compare_exchange(0, now.max(1), Ordering::Relaxed, Ordering::Relaxed);
}

pub fn last_activity() -> Option<u64> {
    match LAST.load(Ordering::Relaxed) {
        0 => None,
        t => Some(t),
    }
}

pub fn take_pending() -> Option<u64> {
    match PENDING.swap(0, Ordering::Relaxed) {
        0 => None,
        t => Some(t),
    }
}

pub fn take_present() -> Option<u64> {
    match PENDING_PRESENT.swap(0, Ordering::Relaxed) {
        0 => None,
        t => Some(t),
    }
}
static LAYOUT: AtomicU8 = AtomicU8::new(0);

pub fn set_layout(layout: Layout) {
    LAYOUT.store(layout.index() as u8, Ordering::Relaxed);
}

pub fn layout() -> Layout {
    Layout::from_index(LAYOUT.load(Ordering::Relaxed) as usize)
}

fn text(out: &mut [u8; 8], c: char) -> usize {
    c.encode_utf8(&mut out[..4]).len()
}

#[derive(Clone, Copy, Default)]
pub struct Mouse {
    pub buttons: u8,
    pub mods: u8,
    pub dx: i32,
    pub dy: i32,
    pub wheel: i32,
    pub x: i32,
    pub y: i32,
}

struct Events {
    mouse: [(u64, Mouse); EVENTS],
    mouse_len: usize,
    shortcuts: [(u64, u8, u8); EVENTS],
    shortcut_len: usize,
}

static EVENTS_QUEUE: SpinLock<Events> =
    SpinLock::new(Events { mouse: [(0, Mouse { buttons: 0, mods: 0, dx: 0, dy: 0, wheel: 0, x: 0, y: 0 }); EVENTS], mouse_len: 0, shortcuts: [(0, 0, 0); EVENTS], shortcut_len: 0 });

pub fn desktop_active() -> bool {
    DESKTOP.load(Ordering::Relaxed)
}

pub fn set_desktop(on: bool) {
    DESKTOP.store(on, Ordering::Relaxed);
}

pub fn take_mouse_marked(out: &mut alloc::vec::Vec<(u64, Mouse)>) {
    let mut e = EVENTS_QUEUE.lock();
    out.extend_from_slice(&e.mouse[..e.mouse_len]);
    e.mouse_len = 0;
}

pub fn events_waiting() -> bool {
    let e = EVENTS_QUEUE.lock();
    e.mouse_len > 0 || e.shortcut_len > 0 || RELEASES.lock().len() > 0 || POWER_KEY.load(Ordering::Acquire)
}

pub fn take_shortcuts_marked(out: &mut alloc::vec::Vec<(u64, u8, u8)>) {
    let mut e = EVENTS_QUEUE.lock();
    out.extend_from_slice(&e.shortcuts[..e.shortcut_len]);
    e.shortcut_len = 0;
}

pub fn set_repeat(delay_us: u64, rate_us: u64) {
    REPEAT_DELAY_US.store(delay_us.clamp(100_000, 2_000_000), Ordering::Relaxed);
    REPEAT_RATE_US.store(rate_us.clamp(10_000, 500_000), Ordering::Relaxed);
}

fn note_mods(old: u8, mods: u8) {
    // Only the let-go of the GUI pair is a transition worth delivering: a
    // press of it says nothing the next key will not say with its own
    // modifier byte, and the other pairs are never let go without being seen
    // in a byte that follows.
    if old & MOD_GUI != 0 && mods & MOD_GUI == 0 {
        let seq = STATE.lock().pushed;
        let mut rel = RELEASES.lock();
        if rel.len() >= RELEASE_ROOM {
            rel.remove(0);
        }
        rel.push(ModsReleased { seq, mods });
    }
}

pub fn set_modifiers(mods: u8) {
    let old = MODS.swap(mods, Ordering::Relaxed);
    note_mods(old, mods);
}

pub fn modifiers() -> u8 {
    MODS.load(Ordering::Relaxed)
}

/// Every ModsReleased that is still undelivered, in the order they happened.
pub fn take_releases_marked(out: &mut alloc::vec::Vec<(u64, u8)>) {
    let mut rel = RELEASES.lock();
    for r in rel.drain(..) {
        out.push((r.seq, r.mods));
    }
}

fn shortcut(usage: u8, mods: u8) -> Option<u8> {
    let shift = mods & MOD_SHIFT != 0;
    let gui = mods & MOD_GUI != 0;
    let ctrl_shift = mods & MOD_CTRL != 0 && shift;
    if mods & MOD_CTRL != 0 && !gui && usage == 0x2B {
        return Some(if shift { KEY_PREV_TAB } else { KEY_NEXT_TAB });
    }
    // F2's usage is 0x3B (F1..F4 run 0x3A..0x3D); Escape is 0x29 (usage 0x04
    // + index 37 in the keymap table). Ctrl+F2 focuses the menu bar and
    // Cmd-Option-Escape opens Force Quit; both are desktop-only.
    if mods & MOD_CTRL != 0 && !gui && usage == 0x3B {
        return Some(KEY_MENUBAR);
    }
    // Cmd-Option-Escape: at least one Cmd and at least one Option, and the
    // MOD_* constants each OR in the left+right variants, so test presence
    // rather than equality.
    if mods & MOD_GUI != 0 && mods & MOD_ALT != 0 && usage == 0x29 {
        return Some(KEY_FORCE_QUIT);
    }
    if !gui && !ctrl_shift {
        return None;
    }
    let c = match usage {
        0x04..=0x38 => PLAIN[(usage - 0x04) as usize],
        0x57 => b'=',
        0x56 => b'-',
        0x52 if gui => KEY_UP,
        0x51 if gui => KEY_DOWN,
        0x4F if gui => KEY_RIGHT,
        0x50 if gui => KEY_LEFT,
        _ => return None,
    };
    Some(match c {
        b'[' if gui && shift => b'{',
        b']' if gui && shift => b'}',
        0x7F if gui && shift => KEY_SHIFT_DELETE,
        0x7F if gui && mods & MOD_ALT != 0 => KEY_ALT_DELETE,
        b'h' if gui && mods & MOD_ALT != 0 => KEY_HIDE_OTHERS,
        b'q' if gui && mods & MOD_CTRL != 0 => KEY_LOCK,
        b'\t' if gui && shift => KEY_PREV_APP,
        b'3'..=b'5' if gui && shift => KEY_SHOT_SCREEN + (c - b'3') + if mods & MOD_CTRL != 0 { SHOT_CLIP } else { 0 },
        _ if gui && shift && c.is_ascii_lowercase() => c.to_ascii_uppercase(),
        _ => c,
    })
}

const KEY_CAPS_LOCK: u8 = 0x39;
const KEY_NUM_LOCK: u8 = 0x53;
const KEY_MUTE: u8 = 0x7F;
const KEY_VOLUME_UP: u8 = 0x80;
const KEY_VOLUME_DOWN: u8 = 0x81;
const KEY_POWER: u8 = 0x66;

static POWER_KEY: AtomicBool = AtomicBool::new(false);

/// The machine's own power button, which is not a key on any keyboard.
#[cfg(feature = "wyse")]
pub fn press_power_key() {
    POWER_KEY.store(true, Ordering::Release);
}

pub fn take_power_key() -> bool {
    POWER_KEY.swap(false, Ordering::AcqRel)
}

const KEYPAD: &[u8; 16] = b"/*-+\r1234567890.";

struct State {
    /// Each byte with the modifiers its key was pressed with: by the time the
    /// desktop reads it, a quick hand has let go of them.
    queue: [(u8, u8); QUEUE_LEN],
    head: usize,
    tail: usize,
    pushed: u64,
    taken: u64,
    caps: bool,
    num: bool,
    repeat: Option<(u8, u8)>,
    repeat_at: u64,
}

static STATE: SpinLock<State> = SpinLock::new(State {
    queue: [(0, 0); QUEUE_LEN],
    head: 0,
    tail: 0,
    pushed: 0,
    taken: 0,
    caps: false,
    num: true,
    repeat: None,
    repeat_at: 0,
});

impl State {
    fn push(&mut self, bytes: &[u8], mods: u8) {
        let free = (self.tail + QUEUE_LEN - self.head - 1) % QUEUE_LEN;
        if bytes.len() > free {
            return;
        }
        for &b in bytes {
            self.queue[self.head] = (b, mods);
            self.head = (self.head + 1) % QUEUE_LEN;
        }
        self.pushed += bytes.len() as u64;
    }

    fn emit(&mut self, usage: u8, mods: u8) {
        let mut out = [0u8; 8];
        let n = translate(usage, mods, self.caps, self.num, &mut out);
        if n > 0 {
            self.push(&out[..n], mods);
        }
    }
}

fn sequence(out: &mut [u8; 8], s: &[u8]) -> usize {
    out[..s.len()].copy_from_slice(s);
    s.len()
}

fn modified(out: &mut [u8; 8], s: &[u8], m: u8) -> usize {
    let last = s[s.len() - 1];
    let body: &[u8] = if last == b'~' { &s[2..s.len() - 1] } else { b"1" };
    let end = 2 + body.len() + 3;
    if end > out.len() {
        return sequence(out, s);
    }
    out[0] = 0x1B;
    out[1] = b'[';
    out[2..2 + body.len()].copy_from_slice(body);
    out[end - 3] = b';';
    out[end - 2] = b'0' + m;
    out[end - 1] = last;
    end
}

fn translate(usage: u8, mods: u8, caps: bool, num: bool, out: &mut [u8; 8]) -> usize {
    let shift = mods & MOD_SHIFT != 0;
    let ctrl = mods & MOD_CTRL != 0;
    let alt = mods & MOD_ALT != 0;
    let mut byte = match usage {
        0x04..=0x38 => {
            let i = (usage - 0x04) as usize;
            let letter = usage <= 0x1D;
            if shift ^ (caps && letter) { SHIFTED[i] } else { PLAIN[i] }
        }
        0x64 => {
            if shift {
                b'|'
            } else {
                b'\\'
            }
        }
        0x54..=0x58 => KEYPAD[(usage - 0x54) as usize],
        0x59..=0x63 if num => KEYPAD[(usage - 0x54) as usize],
        _ => {
            let s: &[u8] = match usage {
                0x3A => b"\x1bOP",
                0x3B => b"\x1bOQ",
                0x3C => b"\x1bOR",
                0x3D => b"\x1bOS",
                0x3E => b"\x1b[15~",
                0x3F => b"\x1b[17~",
                0x40 => b"\x1b[18~",
                0x41 => b"\x1b[19~",
                0x42 => b"\x1b[20~",
                0x43 => b"\x1b[21~",
                0x44 => b"\x1b[23~",
                0x45 => b"\x1b[24~",
                0x49 | 0x62 => b"\x1b[2~",
                0x4A | 0x5F => b"\x1b[H",
                0x4B | 0x61 => b"\x1b[5~",
                0x4C | 0x63 => b"\x1b[3~",
                0x4D | 0x59 => b"\x1b[F",
                0x4E | 0x5B => b"\x1b[6~",
                0x4F | 0x5E => b"\x1b[C",
                0x50 | 0x5C => b"\x1b[D",
                0x51 | 0x5A => b"\x1b[B",
                0x52 | 0x60 => b"\x1b[A",
                _ => b"",
            };
            let m = 1 + shift as u8 + 2 * alt as u8 + 4 * ctrl as u8;
            if m > 1 && s.len() >= 3 {
                return modified(out, s, m);
            }
            return sequence(out, s);
        }
    };
    if usage == 0x2B && shift && !ctrl && !alt {
        return sequence(out, b"\x1b[Z");
    }
    let layout = layout();
    let option = !ctrl && if layout.both_alts() { alt } else { mods & MOD_RIGHT_ALT != 0 };
    if option && let Some(c) = keymap::option(layout, usage, shift ^ (caps && keymap::letter(usage))) {
        return text(out, c);
    }
    if let Some(c) = keymap::base(layout, usage, shift) {
        if c.is_ascii() {
            byte = c as u8;
        } else if !ctrl {
            return text(out, c);
        }
    }
    if alt && !ctrl && byte.is_ascii_graphic() {
        out[0] = 0x1B;
        out[1] = byte;
        return 2;
    }
    if ctrl {
        byte = match byte {
            b'a'..=b'z' | b'A'..=b'Z' => byte & 0x1F,
            b'[' | b'{' => 0x1B,
            b'\\' | b'|' => 0x1C,
            b']' | b'}' => 0x1D,
            b' ' | b'2' | b'@' => 0x00,
            _ => byte,
        };
    }
    out[0] = byte;
    1
}

pub fn key(usage: u8, pressed: bool, mods: u8, now: u64) {
    // The pending marker measures desktop responsiveness, so only a key for
    // the desktop sets it (the mouse path already does this); a key typed at
    // the console must not ride into the desktop's first frame. One atomic
    // load per key press.
    if pressed && DESKTOP.load(Ordering::Acquire) {
        arrived(now);
    }
    // Esc and Cmd+V show the boot messages while the boot picture is up.
    if pressed && crate::splash::wants_key(usage, mods) {
        return;
    }
    let mut s = STATE.lock();
    if !pressed {
        if s.repeat.is_some_and(|(u, _)| u == usage) {
            s.repeat = None;
        }
        return;
    }
    match usage {
        KEY_CAPS_LOCK => s.caps = !s.caps,
        KEY_NUM_LOCK => s.num = !s.num,
        KEY_MUTE | KEY_VOLUME_UP | KEY_VOLUME_DOWN | KEY_POWER => {
            drop(s);
            media(usage);
        }
        _ => {
            if DESKTOP.load(Ordering::Relaxed)
                && let Some(c) = shortcut(usage, mods)
            {
                let at = s.pushed;
                drop(s);
                let mut e = EVENTS_QUEUE.lock();
                if e.shortcut_len < EVENTS {
                    let n = e.shortcut_len;
                    e.shortcuts[n] = (at, c, mods);
                    e.shortcut_len += 1;
                }
                return;
            }
            s.emit(usage, mods);
            s.repeat = Some((usage, mods));
            s.repeat_at = now + timer::us_to_ticks(REPEAT_DELAY_US.load(Ordering::Relaxed));
        }
    }
}

/// A media key. The Wyse build has no mixer yet (its own Stage 2 step brings
/// the HDA driver), so the sound keys are reported and dropped; the power key
/// is the one that needs nothing above this file.
pub fn media(usage: u8) {
    match usage {
        #[cfg(not(feature = "wyse"))]
        KEY_MUTE => {
            let muted = !crate::sound::settings().muted;
            crate::sound::set_muted(muted);
            crate::println!("input: mute key, sound {}", if muted { "muted" } else { "on" });
        }
        #[cfg(not(feature = "wyse"))]
        KEY_VOLUME_UP | KEY_VOLUME_DOWN => {
            let v = crate::sound::nudge(usage == KEY_VOLUME_UP);
            crate::println!("input: volume key, volume {}%", (v * 100.0 + 0.5) as u32);
        }
        #[cfg(feature = "wyse")]
        KEY_MUTE | KEY_VOLUME_UP | KEY_VOLUME_DOWN => {
            crate::println!("input: media key {usage:#02x}, no sound driver yet");
        }
        KEY_POWER => {
            POWER_KEY.store(true, Ordering::Release);
            crate::println!("input: power key");
        }
        _ => {}
    }
}

pub fn release_all() {
    STATE.lock().repeat = None;
}

pub fn tick(now: u64) {
    let mut s = STATE.lock();
    if let Some((usage, mods)) = s.repeat
        && now >= s.repeat_at
    {
        s.emit(usage, mods);
        let rate = timer::us_to_ticks(REPEAT_RATE_US.load(Ordering::Relaxed));
        s.repeat_at = if now - s.repeat_at > rate { now + rate } else { s.repeat_at + rate };
    }
}

pub fn next_deadline() -> Option<u64> {
    let s = STATE.lock();
    s.repeat.map(|_| s.repeat_at)
}

pub fn leds() -> u8 {
    let s = STATE.lock();
    s.num as u8 | (s.caps as u8) << 1
}

pub fn has_input() -> bool {
    let s = STATE.lock();
    s.head != s.tail
}

pub fn read_byte() -> Option<u8> {
    read_byte_marked().map(|(_, b, _)| b)
}

pub fn read_byte_marked() -> Option<(u64, u8, u8)> {
    let mut s = STATE.lock();
    if s.head == s.tail {
        return None;
    }
    let (b, mods) = s.queue[s.tail];
    s.tail = (s.tail + 1) % QUEUE_LEN;
    s.taken += 1;
    Some((s.taken - 1, b, mods))
}

#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub fn mouse_events() -> u64 {
    MOUSE_EVENTS.load(Ordering::Relaxed)
}

/// The pointer of a Screen Sharing viewer, which says where it is and not how
/// far it went. The desktop gets an event like a mouse's, only without the
/// acceleration.
pub fn vnc_mouse(buttons: u8, x: i32, y: i32, wheel: i32) {
    let (x0, y0) = crate::cursor::moved(0, 0);
    crate::cursor::warp(x, y);
    let (x, y) = crate::cursor::moved(0, 0);
    if DESKTOP.load(Ordering::Relaxed) {
        arrived(timer::now());
        queue_mouse(Mouse { buttons, mods: modifiers(), dx: x - x0, dy: y - y0, wheel, x, y });
    }
}

/// One event for the desktop; moves and turns of the wheel add up in the last
/// one while the buttons and modifiers stay as they are.
fn queue_mouse(m: Mouse) {
    let at = STATE.lock().pushed;
    let mut e = EVENTS_QUEUE.lock();
    let n = e.mouse_len;
    if n > 0 && e.mouse[n - 1].0 == at && (e.mouse[n - 1].1.buttons, e.mouse[n - 1].1.mods) == (m.buttons, m.mods) {
        let last = &mut e.mouse[n - 1].1;
        last.dx += m.dx;
        last.dy += m.dy;
        last.wheel += m.wheel;
        (last.x, last.y) = (m.x, m.y);
    } else if n < EVENTS {
        e.mouse[n] = (at, m);
        e.mouse_len += 1;
    }
}

pub fn mouse(buttons: u8, dx: i32, dy: i32, wheel: i32) {
    MOUSE_EVENTS.fetch_add(1, Ordering::Relaxed);
    // The kernel draws the pointer on every board: `cursor::moved` moves it on
    // the screen here and now, without waiting for the window server, and its
    // answer is the position the desktop is told.
    if DESKTOP.load(Ordering::Relaxed) {
        arrived(timer::now());
        let (x, y) = crate::cursor::moved(dx, dy);
        queue_mouse(Mouse { buttons, mods: modifiers(), dx, dy, wheel, x, y });
        return;
    }
    console::move_pointer(dx, dy, buttons);
    #[cfg(feature = "qemu-exit")]
    crate::println!("mouse {dx} {dy} buttons {buttons} wheel {wheel}");
    let _ = wheel;
}
