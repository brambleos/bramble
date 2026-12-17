use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::framebuffer::Framebuffer;
use crate::sync::SpinLock;
use crate::uart;
use alloc::vec::Vec;

const MAX_COLS: usize = 240;
const MAX_ROWS: usize = 135;
/// Longest a change waits for its pixels: one frame at 60 Hz. Text lands in
/// the grid at once and the framebuffer gets the row at the next flush, at
/// most this late. A scrolled line makes every row dirty, so the whole saving
/// is the number of lines one interval covers: a burst of ten lines printed
/// between two flushes costs one redraw of the final state instead of ten.
const FRAME_US: u64 = 16_000;
/// One dirty bit per text row.
const ROW_WORDS: usize = MAX_ROWS.div_ceil(64);
const GLYPH: u32 = 8;
const FOREGROUND: u32 = 0x00D0_D0D0;
const BACKGROUND: u32 = 0x0010_1010;

const ARROW: [&[u8; 12]; 19] = [
    b"B...........",
    b"BB..........",
    b"BFB.........",
    b"BFFB........",
    b"BFFFB.......",
    b"BFFFFB......",
    b"BFFFFFB.....",
    b"BFFFFFFB....",
    b"BFFFFFFFB...",
    b"BFFFFFFFFB..",
    b"BFFFFFFFFFB.",
    b"BFFFFFFBBBBB",
    b"BFFFBFFB....",
    b"BFFBBFFB....",
    b"BFB..BFFB...",
    b"BB...BFFB...",
    b"B.....BFFB..",
    b"......BFFB..",
    b".......BB...",
];
const ARROW_W: u32 = 12;
const POINTER_SCALE_MAX: u32 = 2;
const SAVED: usize = (ARROW_W * ARROW.len() as u32 * POINTER_SCALE_MAX * POINTER_SCALE_MAX) as usize;
const POINTER_BORDER: u32 = 0x0000_0000;
const POINTER_FILL: u32 = 0x00FF_FFFF;
const POINTER_PRESSED: u32 = 0x00F0_B030;

struct Pointer {
    enabled: bool,
    shown: bool,
    x: i32,
    y: i32,
    buttons: u8,
    saved: [u32; SAVED],
}

struct Screen {
    active: bool,
    held: bool,
    drawing: bool,
    fb: Framebuffer,
    scale: u32,
    cols: usize,
    rows: usize,
    col: usize,
    row: usize,
    grid: [u8; MAX_COLS * MAX_ROWS],
    /// What each cell's pixels show; 0 (never in the grid) where unknown.
    drawn: [u8; MAX_COLS * MAX_ROWS],
    pointer: Pointer,
    /// Text rows whose pixels do not match the grid yet.
    dirty: [u64; ROW_WORDS],
    /// Tick the pending redraw becomes due; valid while `armed`.
    due: u64,
    armed: bool,
    /// Set while `drawing` is off instead of the dirty bits: the grid moved and
    /// nothing was drawn, so the next full flush repaints the whole screen.
    stale: bool,
    /// A `boot:` mark in progress: it draws even while `drawing` is off, and it
    /// queues only its own row rather than paying for the suppressed log.
    noting: bool,
    /// The pointer wanted to be drawn over pixels that are not final yet.
    pointer_pending: bool,
}

impl Screen {
    const fn new() -> Self {
        Self {
            active: false,
            held: false,
            drawing: true,
            fb: Framebuffer::EMPTY,
            scale: 0,
            cols: 0,
            rows: 0,
            col: 0,
            row: 0,
            grid: [0; MAX_COLS * MAX_ROWS],
            drawn: [0; MAX_COLS * MAX_ROWS],
            pointer: Pointer { enabled: false, shown: false, x: 0, y: 0, buttons: 0, saved: [0; SAVED] },
            dirty: [0; ROW_WORDS],
            due: 0,
            armed: false,
            stale: false,
            noting: false,
            pointer_pending: false,
        }
    }

    /// Queue a row for the next redraw, and start the frame interval if one is
    /// not already running. `timer::deadline_us` answers with `now` before the
    /// timer is calibrated, which is what the earliest marks want: drawn at
    /// once, because the deadline has already passed.
    fn queue(&mut self, row: usize) {
        self.dirty[row >> 6] |= 1 << (row & 63);
        if !self.armed {
            self.armed = true;
            self.due = crate::timer::deadline_us(FRAME_US);
        }
    }

    fn queued(&self, row: usize) -> bool {
        self.dirty[row >> 6] >> (row & 63) & 1 != 0
    }

    fn dirty_any(&self) -> bool {
        self.dirty.iter().any(|&w| w != 0)
    }

    fn queue_all(&mut self) {
        for row in 0..self.rows {
            self.queue(row);
        }
    }

    /// The whole screen again, cell by cell: something else may have drawn.
    fn repaint_all(&mut self) {
        self.drawn.fill(0);
        self.queue_all();
    }

    /// Pixels are owed and the frame interval has passed.
    fn overdue(&self) -> bool {
        self.armed && crate::timer::now() >= self.due
    }

    fn drop_frame(&mut self) {
        self.dirty = [0; ROW_WORDS];
        self.armed = false;
        self.due = 0;
    }

    /// Draw the cells of the queued rows that show something else. Cost: one
    /// byte compare per cell of a dirty row and one `Framebuffer::glyph` per
    /// changed cell. A scroll dirties every row, but most cells then hold what
    /// the line above held (blanks, mostly): those write no pixels.
    fn redraw(&mut self) {
        if !self.dirty_any() && !self.pointer_pending {
            self.drop_frame();
            return;
        }
        if !self.active || !(self.drawing || self.noting) {
            // Nothing to draw at, or drawing is off: keep the queue for the
            // next flush rather than writing to a stale or absent framebuffer.
            return;
        }
        let began = crate::timer::now();
        let (cols, rows) = (self.cols, self.rows);
        let again = self.pointer_pending || self.pointer.shown;
        self.pointer_pending = false;
        self.hide_pointer();
        for row in 0..rows {
            if self.queued(row) {
                for col in 0..cols {
                    let at = row * cols + col;
                    if self.drawn[at] != self.grid[at] {
                        self.drawn[at] = self.grid[at];
                        self.draw(col, row);
                    }
                }
            }
        }
        self.drop_frame();
        if again {
            self.show_pointer();
        }
        REDRAWS.fetch_add(1, Ordering::Relaxed);
        REDRAW_TICKS.fetch_add(crate::timer::now().saturating_sub(began), Ordering::Relaxed);
    }

    /// Draw at once, including the text that queued up while drawing was off.
    /// For a panic, a fault report and the idle loop: nothing that tells
    /// someone where the kernel stopped may sit in a queue.
    fn flush_now(&mut self) {
        let drawing = self.drawing;
        self.drawing = true;
        if self.stale {
            self.stale = false;
            self.repaint_all();
        }
        self.redraw();
        self.drawing = drawing;
    }

    fn pointer_scale(&self) -> u32 {
        self.scale.clamp(1, POINTER_SCALE_MAX)
    }

    fn hide_pointer(&mut self) {
        if !self.pointer.shown {
            return;
        }
        let fb = self.fb;
        let (scale, x, y) = (self.pointer_scale(), self.pointer.x as u32, self.pointer.y as u32);
        let saved = &self.pointer.saved;
        pointer_pixels(&fb, scale, x, y, &mut |px, py, i, cell| {
            if cell != b'.' {
                fb.set_pixel(px, py, saved[i]);
            }
        });
        self.pointer.shown = false;
    }

    fn show_pointer(&mut self) {
        if !self.active || !self.pointer.enabled || self.pointer.shown {
            return;
        }
        if self.dirty_any() {
            // Saving the pixels under the arrow now would save text that is
            // about to be redrawn; wait for the frame instead.
            self.pointer_pending = true;
            return;
        }
        let fb = self.fb;
        let (scale, x, y) = (self.pointer_scale(), self.pointer.x as u32, self.pointer.y as u32);
        let fill = if self.pointer.buttons != 0 { POINTER_PRESSED } else { POINTER_FILL };
        let saved = &mut self.pointer.saved;
        pointer_pixels(&fb, scale, x, y, &mut |px, py, i, cell| {
            if cell != b'.' {
                saved[i] = fb.pixel(px, py);
                fb.set_pixel(px, py, if cell == b'B' { POINTER_BORDER } else { fill });
            }
        });
        self.pointer.shown = true;
    }

    fn move_pointer(&mut self, dx: i32, dy: i32, buttons: u8) {
        if !self.active {
            return;
        }
        self.redraw();
        self.hide_pointer();
        if !self.pointer.enabled {
            self.pointer.enabled = true;
            self.pointer.x = self.fb.width as i32 / 2;
            self.pointer.y = self.fb.height as i32 / 2;
        }
        self.pointer.x = (self.pointer.x + dx).clamp(0, self.fb.width as i32 - 1);
        self.pointer.y = (self.pointer.y + dy).clamp(0, self.fb.height as i32 - 1);
        self.pointer.buttons = buttons;
        self.show_pointer();
    }

    fn attach(&mut self, fb: Framebuffer) {
        self.measure(fb);
        fb.fill(BACKGROUND);
        self.drawn.fill(b' ');
        self.active = self.cols > 0 && self.rows > 0;
        self.held = false;
    }

    fn measure(&mut self, fb: Framebuffer) {
        // Height over 480: 2 at 1080p, 3 at 1440p, 4 at 2160p. The old divisor
        // of 360 gave 3 at 1080p, and a scrolled line then re-rendered 3,600
        // glyphs, one volatile store per screen pixel; at scale 2 the same
        // redraw is a quarter of the writes and a quarter of the boot cost.
        self.scale = (fb.height / 480).clamp(1, 6);
        let cell = GLYPH * self.scale;
        self.cols = ((fb.width / cell) as usize).min(MAX_COLS);
        self.rows = ((fb.height / cell) as usize).min(MAX_ROWS);
        self.fb = fb;
        self.col = 0;
        self.row = 0;
        self.grid.fill(b' ');
        self.drawn.fill(0);
        self.drop_frame();
        self.stale = false;
    }

    fn replay(&mut self, log: &Log) {
        if !self.active {
            return;
        }
        self.drawing = false;
        if log.full {
            log.data[log.head..].iter().for_each(|&b| self.put(b));
        }
        log.data[..log.head].iter().for_each(|&b| self.put(b));
        self.drawing = true;
        self.stale = false;
        self.queue_all();
        self.redraw();
    }

    fn put(&mut self, b: u8) {
        if !self.active {
            return;
        }
        match b {
            b'\n' => self.newline(),
            b'\r' => self.col = 0,
            b'\t' => {
                let stop = ((self.col / 8 + 1) * 8).min(self.cols);
                while self.col < stop {
                    self.set(self.col, self.row, b' ');
                    self.col += 1;
                }
                if self.col == self.cols {
                    self.newline();
                }
            }
            0x08 => {
                if self.col > 0 {
                    self.col -= 1;
                } else if self.row > 0 {
                    self.row -= 1;
                    self.col = self.cols - 1;
                } else {
                    return;
                }
                self.set(self.col, self.row, b' ');
            }
            0x20..0x7f => {
                self.set(self.col, self.row, b);
                self.col += 1;
                if self.col == self.cols {
                    self.newline();
                }
            }
            _ => {}
        }
    }

    fn clear(&mut self) {
        if !self.active {
            return;
        }
        self.grid.fill(b' ');
        self.fb.fill(BACKGROUND);
        self.drawn.fill(b' ');
        self.col = 0;
        self.row = 0;
        self.drop_frame();
        self.stale = false;
    }

    fn set(&mut self, col: usize, row: usize, b: u8) {
        self.grid[row * self.cols + col] = b;
        if self.drawing || self.noting {
            self.queue(row);
        } else {
            self.stale = true;
        }
    }

    fn draw(&self, col: usize, row: usize) {
        let cell = GLYPH * self.scale;
        let b = self.grid[row * self.cols + col];
        self.fb.glyph(col as u32 * cell, row as u32 * cell, b, self.scale, FOREGROUND, BACKGROUND);
    }

    fn newline(&mut self) {
        self.col = 0;
        if self.row + 1 < self.rows {
            self.row += 1;
            return;
        }
        let used = self.cols * self.rows;
        self.grid.copy_within(self.cols..used, 0);
        self.grid[used - self.cols..used].fill(b' ');
        // Every row now shows the line that was one below it, so every row is
        // dirty; the cost of the scroll is paid once, at the next flush,
        // whatever number of lines scrolled into it.
        if self.drawing {
            self.stale = false;
            self.queue_all();
        } else {
            self.stale = true;
            // Quiet, but a mark is being drawn: the screen did not scroll, so
            // only the row the mark landed on needs pixels.
            if self.noting {
                self.queue(self.rows - 1);
            }
        }
    }
}

fn pointer_pixels(fb: &Framebuffer, scale: u32, px: u32, py: u32, f: &mut dyn FnMut(u32, u32, usize, u8)) {
    let mut i = 0;
    for (row, line) in ARROW.iter().enumerate() {
        for sy in 0..scale {
            let y = py + row as u32 * scale + sy;
            for (col, &cell) in line.iter().enumerate() {
                for sx in 0..scale {
                    let x = px + col as u32 * scale + sx;
                    if x < fb.width && y < fb.height {
                        f(x, y, i, cell);
                    }
                    i += 1;
                }
            }
        }
    }
}

struct Writer<'a> {
    screen: Option<&'a mut Screen>,
}

impl Write for Writer<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if let Some(mut log) = LOG.try_lock() {
            log.push(s);
        }
        if !in_session() {
            kmsg_push(s);
        }
        for b in s.bytes() {
            if b == b'\n' {
                uart::putc(b'\r');
            }
            uart::putc(b);
            if let Some(screen) = self.screen.as_deref_mut() {
                screen.put(b);
            }
        }
        Ok(())
    }
}

static SCREEN: SpinLock<Screen> = SpinLock::new(Screen::new());

pub fn attach_screen(fb: Framebuffer) {
    SCREEN.lock().attach(fb);
}

/// Attach the screen at kernel entry, writing from `row` down and without
/// clearing it, so the boot loader's lines above stay readable. A real
/// machine's first start showed only the loader's lines because everything
/// before the late `attach_screen` went to the serial port alone; from here
/// on progress marks and fault reports are drawn as well. The clear is
/// skipped on purpose: before the kernel's own page tables the framebuffer
/// is mapped however the firmware left it, possibly uncached, and a full
/// 1080p fill there costs tens of milliseconds.
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub fn attach_screen_at(fb: Framebuffer, row: usize) {
    let mut s = SCREEN.lock();
    s.measure(fb);
    s.active = s.cols > 0 && s.rows > 0;
    s.held = false;
    s.row = row.min(s.rows.saturating_sub(1));
}

/// One line on the screen only - not the serial port, not the logs. For boot
/// progress marks: a line on the 16550 costs about 3.5 ms at 115200 baud,
/// one on the screen well under a millisecond, and the marks only matter to
/// someone looking at a machine that stopped. Heap-free, so it works before
/// the allocator has any memory. While the boot picture holds the screen the
/// line waits in the log, which a start that stops puts on the screen.
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub fn screen_note(args: fmt::Arguments) {
    struct Note<'a>(&'a mut Screen);
    impl Write for Note<'_> {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            s.bytes().for_each(|b| self.0.put(b));
            Ok(())
        }
    }
    struct Later<'a>(&'a mut Log);
    impl Write for Later<'_> {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            self.0.push(s);
            Ok(())
        }
    }
    let Some(mut s) = SCREEN.try_lock() else { return };
    if s.held
        && let Some(mut log) = LOG.try_lock()
    {
        let _ = Later(&mut log).write_fmt(format_args!("{args}\n"));
    }
    if s.active {
        s.noting = true;
        {
            let mut note = Note(&mut s);
            let _ = note.write_fmt(args);
            let _ = note.write_str("\n");
        }
        // Straight to the framebuffer: these marks are the whole reason the
        // screen is attached at entry, and a machine that stopped here prints
        // nothing more to flush them. Drawn while `noting` still stands, so a
        // screen whose log drawing is switched off still paints the mark; the
        // mark does not pay for the suppressed rows.
        s.redraw();
        s.noting = false;
    }
}

pub fn hold_screen(fb: Framebuffer) {
    let mut screen = SCREEN.lock();
    screen.measure(fb);
    fb.fill(0);
    screen.held = screen.cols > 0 && screen.rows > 0;
}

pub fn screen_size() -> Option<(usize, usize)> {
    if let Some(slot) = sink_slot() {
        let v = TERM_SIZE[slot].load(Ordering::Relaxed);
        return (v != 0).then_some(((v >> 16) as usize, (v & 0xFFFF) as usize));
    }
    let screen = SCREEN.lock();
    (screen.active || screen.held).then_some((screen.cols, screen.rows))
}

/// The framebuffer the screen draws into, or the empty one before any screen
/// is attached.  Read-only; `igd` uses it to compare the firmware's picture
/// memory against the plane the display engine scans.
#[cfg(feature = "wyse")]
pub fn framebuffer() -> Framebuffer {
    SCREEN.lock().fb
}

pub const TERMINALS: usize = 32;
pub const DESKTOP_TERMINALS: usize = 16;
static CLAIMED: AtomicU32 = AtomicU32::new(0);
static DESK_CLAIMED: AtomicU32 = AtomicU32::new(0);
const SINK_SCREEN: usize = 0;
const SINK_LOG: usize = 1;
const SINK_CAPTURE: usize = usize::MAX;
const SINK_DMESG: usize = usize::MAX - 1;
const CAPTURE_MAX: usize = 4 << 20;
const TERM_OUT_MAX: usize = 4 << 20;
const LOG_LEN: usize = 64 << 10;

static SINK: AtomicUsize = AtomicUsize::new(SINK_SCREEN);
static TERM_SIZE: [AtomicU32; TERMINALS] = [const { AtomicU32::new(0) }; TERMINALS];
static TERM_OUT: SpinLock<[Vec<u8>; TERMINALS]> = SpinLock::new([const { Vec::new() }; TERMINALS]);
static CAPTURE: SpinLock<Vec<u8>> = SpinLock::new(Vec::new());
static LOG: SpinLock<Log> = SpinLock::new(Log { data: [0; LOG_LEN], head: 0, full: false, total: 0 });

struct Log {
    data: [u8; LOG_LEN],
    head: usize,
    full: bool,
    total: u64,
}

impl Log {
    fn push(&mut self, s: &str) {
        self.total += s.len() as u64;
        for &b in s.as_bytes() {
            self.data[self.head] = b;
            self.head = (self.head + 1) % LOG_LEN;
            self.full |= self.head == 0;
        }
    }
}

pub fn log_line(s: &str) {
    if let Some(mut log) = LOG.try_lock() {
        log.push(s);
        log.push("\n");
    }
    kmsg_push(s);
    kmsg_push("\n");
}

const KMSG_LEN: usize = 64 << 10;
const CORES: usize = 8;

static KMSG: SpinLock<Kmsg> = SpinLock::new(Kmsg { data: [0; KMSG_LEN], head: 0, full: false, lines: 0, start: true });
static ORIGIN: AtomicU64 = AtomicU64::new(0);
static SESSION: [AtomicBool; CORES] = [const { AtomicBool::new(false) }; CORES];

struct Kmsg {
    data: [u8; KMSG_LEN],
    head: usize,
    full: bool,
    lines: u64,
    start: bool,
}

impl Kmsg {
    fn byte(&mut self, b: u8) {
        self.data[self.head] = b;
        self.head = (self.head + 1) % KMSG_LEN;
        self.full |= self.head == 0;
    }

    fn push(&mut self, s: &str) {
        for &b in s.as_bytes() {
            if b == b'\r' || (self.start && b == b'\n') {
                continue;
            }
            if self.start {
                self.start = false;
                let mut stamp = Stamp([0; 24], 0);
                let us = kernel_uptime_us();
                let _ = write!(stamp, "[{:5}.{:06}] ", us / 1_000_000, us % 1_000_000);
                for &c in &stamp.0[..stamp.1] {
                    self.byte(c);
                }
            }
            self.byte(b);
            if b == b'\n' {
                self.lines += 1;
                self.start = true;
            }
        }
    }

    fn text(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(KMSG_LEN);
        if self.full {
            let tail = &self.data[self.head..];
            let cut = tail.iter().position(|&b| b == b'\n').map_or(tail.len(), |i| i + 1);
            out.extend_from_slice(&tail[cut..]);
        }
        out.extend_from_slice(&self.data[..self.head]);
        out
    }
}

struct Stamp([u8; 24], usize);

impl Write for Stamp {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for &b in s.as_bytes() {
            if self.1 < self.0.len() {
                self.0[self.1] = b;
                self.1 += 1;
            }
        }
        Ok(())
    }
}

fn origin() -> u64 {
    let now = crate::timer::now();
    match ORIGIN.compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed) {
        Ok(_) => now,
        Err(o) => o,
    }
}

fn kmsg_push(s: &str) {
    if let Some(mut k) = KMSG.try_lock() {
        k.push(s);
    }
}

fn in_session() -> bool {
    SESSION[crate::smp::core_id() % CORES].load(Ordering::Relaxed)
}

pub struct Context(usize, bool);

impl Drop for Context {
    fn drop(&mut self) {
        SESSION[self.0].store(self.1, Ordering::Relaxed);
    }
}

fn context(session: bool) -> Context {
    let core = crate::smp::core_id() % CORES;
    Context(core, SESSION[core].swap(session, Ordering::Relaxed))
}

pub fn session_output() -> Context {
    context(true)
}

pub fn kernel_output() -> Context {
    context(false)
}

pub fn kernel_uptime_us() -> u64 {
    crate::timer::ticks_to_us(crate::timer::now().saturating_sub(origin()))
}

pub fn kernel_text() -> Vec<u8> {
    KMSG.lock().text()
}

pub fn kernel_lines() -> (u64, Vec<u8>) {
    let k = KMSG.lock();
    let text = k.text();
    let done = text.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let complete = &text[..done];
    let count = complete.iter().filter(|&&b| b == b'\n').count() as u64;
    (k.lines.saturating_sub(count), complete.to_vec())
}

pub fn log_ends_line() -> bool {
    LOG.try_lock().is_none_or(|log| log.total == 0 || log.data[(log.head + LOG_LEN - 1) % LOG_LEN] == b'\n')
}

pub fn log_total() -> u64 {
    LOG.lock().total
}

pub fn log_text() -> alloc::vec::Vec<u8> {
    let log = LOG.lock();
    let mut out = alloc::vec::Vec::with_capacity(LOG_LEN);
    if log.full {
        out.extend_from_slice(&log.data[log.head..]);
    }
    out.extend_from_slice(&log.data[..log.head]);
    out
}

pub fn ansi() -> bool {
    SINK.load(Ordering::Relaxed) == SINK_CAPTURE || sink_slot().is_some()
}

fn sink_slot() -> Option<usize> {
    let sink = SINK.load(Ordering::Relaxed);
    (2..2 + TERMINALS).contains(&sink).then(|| sink - 2)
}

pub fn to_terminal(slot: usize) -> usize {
    SINK.swap(slot + 2, Ordering::Relaxed)
}

pub fn to_log() -> usize {
    SINK.swap(SINK_LOG, Ordering::Relaxed)
}

pub fn to_dmesg() -> usize {
    SINK.swap(SINK_DMESG, Ordering::Relaxed)
}

struct Dmesg;

impl Write for Dmesg {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if let Some(mut log) = LOG.try_lock() {
            log.push(s);
        }
        if !in_session() {
            kmsg_push(s);
        }
        Ok(())
    }
}

pub fn capturing() -> bool {
    SINK.load(Ordering::Relaxed) == SINK_CAPTURE
}

pub fn sink() -> usize {
    SINK.load(Ordering::Relaxed)
}

pub fn swap_sink(next: usize) -> usize {
    SINK.swap(next, Ordering::Relaxed)
}

pub fn capture() -> usize {
    CAPTURE.lock().clear();
    SINK.swap(SINK_CAPTURE, Ordering::Relaxed)
}

pub fn end_capture(previous: usize) -> Vec<u8> {
    SINK.store(previous, Ordering::Relaxed);
    core::mem::take(&mut *CAPTURE.lock())
}

pub fn restore_sink(previous: usize) {
    SINK.store(previous, Ordering::Relaxed);
}

pub fn set_terminal_size(slot: usize, cols: usize, rows: usize) {
    TERM_SIZE[slot].store(((cols as u32) << 16) | rows as u32, Ordering::Relaxed);
}

pub fn claim_terminal() -> Option<usize> {
    let mut now = CLAIMED.load(Ordering::Relaxed);
    loop {
        let free = (0..TERMINALS - DESKTOP_TERMINALS).find(|i| now & (1 << i) == 0)?;
        match CLAIMED.compare_exchange(now, now | (1 << free), Ordering::AcqRel, Ordering::Relaxed) {
            Ok(_) => {
                let slot = DESKTOP_TERMINALS + free;
                discard_output(slot);
                set_terminal_size(slot, 80, 24);
                return Some(slot);
            }
            Err(seen) => now = seen,
        }
    }
}

pub fn claim_desktop_terminal() -> Option<usize> {
    let mut now = DESK_CLAIMED.load(Ordering::Relaxed);
    loop {
        let free = (0..DESKTOP_TERMINALS).find(|i| now & (1 << i) == 0)?;
        match DESK_CLAIMED.compare_exchange(now, now | (1 << free), Ordering::AcqRel, Ordering::Relaxed) {
            Ok(_) => {
                discard_output(free);
                set_terminal_size(free, 80, 24);
                return Some(free);
            }
            Err(seen) => now = seen,
        }
    }
}

pub fn release_terminal(slot: usize) {
    if slot < DESKTOP_TERMINALS {
        discard_output(slot);
        DESK_CLAIMED.fetch_and(!(1 << slot), Ordering::AcqRel);
    }
    if (DESKTOP_TERMINALS..TERMINALS).contains(&slot) {
        discard_output(slot);
        CLAIMED.fetch_and(!(1 << (slot - DESKTOP_TERMINALS)), Ordering::AcqRel);
    }
}

pub fn take_output(slot: usize) -> Option<alloc::vec::Vec<u8>> {
    let mut outs = TERM_OUT.lock();
    (!outs[slot].is_empty()).then(|| core::mem::take(&mut outs[slot]))
}

pub fn output_len(slot: usize) -> usize {
    TERM_OUT.lock()[slot].len()
}

pub fn discard_output(slot: usize) {
    TERM_OUT.lock()[slot] = alloc::vec::Vec::new();
}

pub fn restore_screen() {
    show_log();
    SINK.store(SINK_SCREEN, Ordering::Relaxed);
}

pub fn show_log() {
    if let Some(mut screen) = SCREEN.try_lock()
        && !screen.active
        && screen.fb.base != 0
    {
        let fb = screen.fb;
        screen.attach(fb);
        if let Some(log) = LOG.try_lock() {
            screen.replay(&log);
        }
        screen.show_pointer();
    }
}

pub fn detach_screen() {
    let mut screen = SCREEN.lock();
    screen.hide_pointer();
    screen.active = false;
    screen.held = false;
    screen.drop_frame();
    screen.stale = false;
    SINK.store(SINK_LOG, Ordering::Relaxed);
}

struct Capture;

impl Write for Capture {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        keep_capture(s.as_bytes());
        Ok(())
    }
}

fn keep_capture(data: &[u8]) {
    let mut out = CAPTURE.lock();
    if out.len() + data.len() <= CAPTURE_MAX {
        out.extend_from_slice(data);
    }
}

struct TermWriter(usize);

impl Write for TermWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        put_terminal(self.0, s.as_bytes());
        Ok(())
    }
}

fn put_terminal(slot: usize, data: &[u8]) {
    let mut outs = TERM_OUT.lock();
    let out = &mut outs[slot];
    if out.len() + data.len() <= TERM_OUT_MAX {
        out.extend_from_slice(data);
    }
    #[cfg(feature = "qemu")]
    for &b in data.iter().filter(|_| slot < DESKTOP_TERMINALS) {
        if b == b'\n' {
            uart::putc(b'\r');
        }
        uart::putc(b);
    }
}

pub fn mirror(bytes: &[u8]) {
    #[cfg(feature = "qemu")]
    {
        let screen = SINK.load(Ordering::Relaxed) == SINK_SCREEN;
        let mut line = LINE.try_lock();
        if let Some(l) = line.as_deref_mut()
            && !l.held.is_empty()
            && (!l.open || crate::timer::now() >= l.until)
        {
            release(l, screen);
        }
        for &b in bytes {
            if b == b'\n' {
                uart::putc(b'\r');
            }
            uart::putc(b);
        }
        if let Some(l) = line.as_deref_mut()
            && let Some(&b) = bytes.last()
        {
            l.open = b != b'\n';
            if !l.open && !l.held.is_empty() {
                release(l, screen);
            }
        }
    }
    #[cfg(not(feature = "qemu"))]
    let _ = bytes;
}

const HOLD_US: u64 = 250_000;
const HELD_MAX: usize = 16 << 10;

struct Line {
    open: bool,
    held: alloc::string::String,
    until: u64,
}

static LINE: SpinLock<Line> = SpinLock::new(Line { open: false, held: alloc::string::String::new(), until: 0 });
static POLLING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub struct Polling(bool);

impl Drop for Polling {
    fn drop(&mut self) {
        POLLING.store(self.0, Ordering::Relaxed);
    }
}

pub fn polling() -> Polling {
    Polling(POLLING.swap(true, Ordering::Relaxed))
}

struct Track<'a, 'b>(&'a mut Writer<'b>, Option<u8>);

impl Write for Track<'_, '_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if let Some(&b) = s.as_bytes().last() {
            self.1 = Some(b);
        }
        self.0.write_str(s)
    }
}

struct Held<'a>(&'a mut alloc::string::String);

impl Write for Held<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0.try_reserve(s.len()).map_err(|_| fmt::Error)?;
        self.0.push_str(s);
        Ok(())
    }
}

static PRINTS: AtomicU64 = AtomicU64::new(0);
static PRINT_TICKS: AtomicU64 = AtomicU64::new(0);
static REDRAWS: AtomicU64 = AtomicU64::new(0);
static REDRAW_TICKS: AtomicU64 = AtomicU64::new(0);

/// Prints to the screen and the microseconds they took, and the redraws among
/// them (and from the idle loop) with theirs.
pub fn costs() -> [u64; 4] {
    let us = |t: &AtomicU64| crate::timer::ticks_to_us(t.load(Ordering::Relaxed));
    [PRINTS.load(Ordering::Relaxed), us(&PRINT_TICKS), REDRAWS.load(Ordering::Relaxed), us(&REDRAW_TICKS)]
}

fn out(screen: bool, write: &mut dyn FnMut(&mut Writer)) {
    if screen {
        let began = crate::timer::now();
        let mut s = SCREEN.lock();
        s.hide_pointer();
        write(&mut Writer { screen: Some(&mut s) });
        if s.overdue() {
            s.redraw();
        }
        s.show_pointer();
        drop(s);
        PRINTS.fetch_add(1, Ordering::Relaxed);
        PRINT_TICKS.fetch_add(crate::timer::now().saturating_sub(began), Ordering::Relaxed);
    } else {
        write(&mut Writer { screen: None });
    }
}

fn release(line: &mut Line, screen: bool) {
    let _kernel = kernel_output();
    let text = core::mem::take(&mut line.held);
    let fresh = core::mem::replace(&mut line.open, false);
    out(screen, &mut |w| {
        let _ = w.write_str(if fresh { "\n" } else { "" });
        let _ = w.write_str(&text);
    });
}

fn stream(screen: bool, args: fmt::Arguments) {
    let kernel = POLLING.load(Ordering::Relaxed) || crate::smp::core_id() != 0;
    let Some(mut line) = LINE.try_lock() else {
        out(screen, &mut |w| {
            let _ = w.write_fmt(args);
        });
        return;
    };
    if !line.held.is_empty() && (!line.open || crate::timer::now() >= line.until) {
        release(&mut line, screen);
    }
    if kernel && line.open {
        if line.held.is_empty() {
            line.until = crate::timer::deadline_us(HOLD_US);
        }
        let before = line.held.len();
        if Held(&mut line.held).write_fmt(args).is_ok() && line.held.len() <= HELD_MAX {
            return;
        }
        line.held.truncate(before);
        release(&mut line, screen);
    }
    let mut last = None;
    out(screen, &mut |w| {
        let mut t = Track(w, None);
        let _ = t.write_fmt(args);
        last = t.1;
    });
    if let Some(b) = last {
        line.open = !kernel && b != b'\n';
    }
    if !line.open && !line.held.is_empty() {
        release(&mut line, screen);
    }
}

/// Pending screen pixels and held lines: the idle loop calls this, and gets
/// back the tick it must not sleep past. Drawn here rather than left for the
/// next write, so a screen stops changing once the kernel does.
pub fn settle(now: u64) -> Option<u64> {
    let mut wake = None;
    if let Some(mut s) = SCREEN.try_lock() {
        if s.armed && now >= s.due {
            s.redraw();
        } else if s.armed {
            wake = Some(s.due);
        }
    }
    let mut line = match LINE.try_lock() {
        Some(line) => line,
        None => return wake,
    };
    if line.held.is_empty() {
        return wake;
    }
    if now < line.until {
        return Some(line.until);
    }
    release(&mut line, SINK.load(Ordering::Relaxed) == SINK_SCREEN);
    wake
}

pub fn print(args: fmt::Arguments) {
    match SINK.load(Ordering::Relaxed) {
        SINK_SCREEN => stream(true, args),
        SINK_LOG => stream(false, args),
        SINK_CAPTURE => {
            let _ = Capture.write_fmt(args);
        }
        SINK_DMESG => {
            let _ = Dmesg.write_fmt(args);
        }
        n => {
            let _ = TermWriter((n - 2) % TERMINALS).write_fmt(args);
        }
    }
}

/// What a command wrote, unchanged: a file sent down a pipe or over SSH must
/// arrive as it was. Only the screen and the logs, which show nothing but
/// text, get it as text.
pub fn print_bytes(data: &[u8]) {
    match SINK.load(Ordering::Relaxed) {
        SINK_CAPTURE => keep_capture(data),
        SINK_SCREEN | SINK_LOG | SINK_DMESG => print(format_args!("{}", alloc::string::String::from_utf8_lossy(data))),
        n => put_terminal((n - 2) % TERMINALS, data),
    }
}

pub fn clear() {
    if SINK.load(Ordering::Relaxed) == SINK_DMESG {
        return;
    }
    if SINK.load(Ordering::Relaxed) == SINK_CAPTURE {
        let _ = Capture.write_str("\x1b[H\x1b[2J");
        return;
    }
    if let Some(slot) = sink_slot() {
        let _ = TermWriter(slot % TERMINALS).write_str("\x1b[H\x1b[2J");
        return;
    }
    let mut screen = SCREEN.lock();
    screen.hide_pointer();
    for &b in b"\x1b[H\x1b[2J" {
        uart::putc(b);
    }
    screen.clear();
    screen.show_pointer();
}

pub fn move_pointer(dx: i32, dy: i32, buttons: u8) {
    SCREEN.lock().move_pointer(dx, dy, buttons);
}

#[cfg(feature = "qemu-exit")]
pub fn pointer() -> Option<(i32, i32, u8)> {
    let screen = SCREEN.lock();
    screen.pointer.enabled.then_some((screen.pointer.x, screen.pointer.y, screen.pointer.buttons))
}

/// Draw the pending text now, without waiting for the frame interval. For a
/// trap report, a panic, and the idle loop: nothing that tells someone where
/// the kernel stopped may sit in a queue.
#[allow(dead_code)]
pub fn flush() {
    if let Some(mut screen) = SCREEN.try_lock() {
        screen.flush_now();
    }
}

/// Stop drawing, keep the grid. The log still goes to the serial port and to
/// `kmsg`; the screen catches up in one redraw when drawing comes back on.
/// The `boot:` marks and `print_unlocked` reports ignore this and draw at
/// once, which is the point: a machine that hangs shows its last mark. For
/// the boot log, where the pixels are the cost and nobody reads them until
/// the prompt.
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub fn set_drawing(on: bool) {
    let mut screen = SCREEN.lock();
    if on && !screen.drawing {
        screen.drawing = true;
        screen.drawn.fill(0);
        if screen.stale {
            screen.stale = false;
            screen.queue_all();
        }
        return;
    }
    screen.drawing = on;
}

pub fn print_unlocked(args: fmt::Arguments) {
    uart::sync_output();
    match SCREEN.try_lock() {
        Some(mut screen) => {
            screen.hide_pointer();
            let _ = Writer { screen: Some(&mut screen) }.write_fmt(args);
            screen.flush_now();
            screen.show_pointer();
        }
        None => {
            let _ = Writer { screen: None }.write_fmt(args);
        }
    }
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => { $crate::console::print(format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! println {
    () => { $crate::print!("\n") };
    ($($arg:tt)*) => { $crate::console::print(format_args!("{}\n", format_args!($($arg)*))) };
}
