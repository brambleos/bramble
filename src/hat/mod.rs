pub mod ili9486;
pub mod spi;
pub mod xpt2046;

use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use self::ili9486::{Rect, Word};
use self::spi::Regs;
use self::xpt2046::Cal;
use crate::mmio::Mmio;
use crate::sync::{Owned, SpinLock};
use crate::syscall::{EAGAIN, EFAULT, EINVAL, EIO, EPERM};

pub const ENODEV: i64 = -19;
use crate::{println, timer, vfs};

pub const NR: u64 = 1060;
pub const OP_INFO: u64 = 0;
pub const OP_PRESENT: u64 = 1;
pub const OP_TOUCH: u64 = 2;
const FILE: &str = "hat.txt";
pub const MHZ_DEFAULT: u32 = 16;
const MHZ_MAX: u32 = 64;
const TOUCH_HZ: u32 = 1_000_000;
const BUDGET_PX: u32 = 8_192;
const ROW_MAX: usize = ili9486::WIDTH as usize;
pub const TOUCH_DOWN: i64 = 1;
pub const TOUCH_MOVE: i64 = 2;
pub const TOUCH_UP: i64 = 3;

impl Regs for Mmio {
    fn read(&self, off: usize) -> u32 {
        Mmio::read(self, off)
    }

    fn write(&self, off: usize, value: u32) {
        Mmio::write(self, off, value)
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Settings {
    pub on: bool,
    pub mhz: u32,
    pub mode: u8,
    pub cal: Cal,
}

const DEFAULTS: Settings = Settings { on: false, mhz: MHZ_DEFAULT, mode: ili9486::MODE_DEFAULT, cal: xpt2046::CAL_DEFAULT };

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Off,
    ResetLow,
    ResetWait,
    SleepOut,
    Ready,
    Failed,
}

struct Driver {
    bus: Option<platform::Bus>,
    phase: Phase,
    until: u64,
    down: bool,
    last: (i32, i32),
    mode: u8,
}

static SETTINGS: SpinLock<Settings> = SpinLock::new(DEFAULTS);
static ON: AtomicBool = AtomicBool::new(false);
static READY: AtomicBool = AtomicBool::new(false);
static DRIVER: Owned<Driver> = Owned::new(Driver { bus: None, phase: Phase::Off, until: 0, down: false, last: (0, 0), mode: ili9486::MODE_DEFAULT });
static FAILURE: SpinLock<String> = SpinLock::new(String::new());
static FRAMES: AtomicU64 = AtomicU64::new(0);
static PIXELS: AtomicU64 = AtomicU64::new(0);
static PUSH_TICKS: AtomicU64 = AtomicU64::new(0);
static TOUCHES: AtomicU64 = AtomicU64::new(0);
static LAST_RAW: AtomicU64 = AtomicU64::new(0);

pub fn last_raw() -> (u16, u16) {
    let v = LAST_RAW.load(Ordering::Relaxed);
    ((v >> 16) as u16, v as u16)
}

fn on(b: bool) -> &'static str {
    if b { "on" } else { "off" }
}

pub fn to_text(s: &Settings) -> String {
    let c = &s.cal;
    format!(
        "# Bramble 3.5-inch screen on the GPIO pins. Bramble rewrites this file when the settings change.\nscreen = {}\nspeed = {}\norientation = {}\ncolour order = {}\ninvert = {}\ntouch = {} {} {} {} {}\nend\n",
        on(s.on),
        s.mhz,
        s.mode & ili9486::MODE_ORIENT,
        if s.mode & ili9486::MODE_BGR != 0 { "bgr" } else { "rgb" },
        on(s.mode & ili9486::MODE_INVERT != 0),
        c.x0,
        c.x1,
        c.y0,
        c.y1,
        if c.swap { "swap" } else { "straight" }
    )
}

pub fn from_text(text: &str) -> Settings {
    let mut s = DEFAULTS;
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim();
        match k.trim() {
            "screen" => s.on = v == "on",
            "speed" => s.mhz = v.parse().unwrap_or(MHZ_DEFAULT).clamp(1, MHZ_MAX),
            "orientation" => s.mode = (s.mode & !ili9486::MODE_ORIENT) | (v.parse::<u8>().unwrap_or(0) & ili9486::MODE_ORIENT),
            "colour order" => s.mode = if v == "rgb" { s.mode & !ili9486::MODE_BGR } else { s.mode | ili9486::MODE_BGR },
            "invert" => s.mode = if v == "on" { s.mode | ili9486::MODE_INVERT } else { s.mode & !ili9486::MODE_INVERT },
            "touch" => {
                let f: alloc::vec::Vec<&str> = v.split_whitespace().collect();
                if f.len() == 5
                    && let (Ok(x0), Ok(x1), Ok(y0), Ok(y1)) = (f[0].parse(), f[1].parse(), f[2].parse(), f[3].parse())
                    && x0 != x1
                    && y0 != y1
                {
                    s.cal = Cal { x0, x1, y0, y1, swap: f[4] == "swap" };
                }
            }
            _ => {}
        }
    }
    s
}

fn complete(data: &[u8]) -> bool {
    core::str::from_utf8(data).is_ok_and(|t| t.lines().any(|l| l.trim() == "end"))
}

pub fn settings() -> Settings {
    *SETTINGS.lock()
}

fn fail(step: &str) {
    let mut f = FAILURE.lock();
    f.clear();
    f.push_str(step);
    println!("hat: {step}");
}

pub fn init() {
    let data = vfs::with(|v| v.load_saved(FILE, complete)).flatten();
    let s = data.map(|d| from_text(core::str::from_utf8(&d).unwrap_or(""))).unwrap_or(DEFAULTS);
    *SETTINGS.lock() = s;
    if !s.on {
        return;
    }
    println!("hat: 3.5-inch screen setting is on ({} MHz asked)", s.mhz);
    let _ = start(&s);
}

fn start(s: &Settings) -> Result<(), String> {
    let Some(mut d) = DRIVER.take() else { return Err(String::from("the screen is busy; try again")) };
    if d.bus.is_none() {
        match platform::setup(s.mhz * 1_000_000, TOUCH_HZ) {
            Ok((bus, line)) => {
                println!("hat: {line}");
                d.bus = Some(bus);
            }
            Err(e) => {
                d.phase = Phase::Failed;
                fail(&format!("not set up: {e}"));
                return Err(String::from(e));
            }
        }
    }
    d.mode = s.mode;
    d.phase = Phase::Off;
    d.down = false;
    READY.store(false, Ordering::Release);
    ON.store(true, Ordering::Release);
    FAILURE.lock().clear();
    Ok(())
}

fn save(s: &Settings) -> Result<(), String> {
    let text = to_text(s);
    match vfs::with(|v| if v.can_save() { v.save(FILE, text.as_bytes()).map(|_| true) } else { Ok(false) }) {
        Some(Ok(true)) => Ok(()),
        Some(Ok(false)) => Err(String::from("no SD card to keep the setting on")),
        Some(Err(e)) => Err(format!("the SD card could not be written ({})", e.text())),
        None => Err(String::from("the card is busy; try again")),
    }
}

pub fn change(f: impl FnOnce(&mut Settings)) -> Result<Settings, String> {
    let mut s = settings();
    let before = s;
    f(&mut s);
    *SETTINGS.lock() = s;
    let saved = save(&s);
    if s.on && (!before.on || s.mode != before.mode || !ON.load(Ordering::Acquire)) {
        start(&s)?;
    }
    if !s.on && before.on {
        ON.store(false, Ordering::Release);
        READY.store(false, Ordering::Release);
        if let Some(mut d) = DRIVER.take() {
            if matches!(d.phase, Phase::Ready)
                && let Some(bus) = d.bus.as_mut()
                && words(bus, &ili9486::window(0, 0, ili9486::WIDTH, ili9486::HEIGHT))
            {
                platform::dc(true);
                let _ = bus.lcd(core::iter::repeat_n(0u16, ili9486::WIDTH as usize * ili9486::HEIGHT as usize));
            }
            d.phase = Phase::Off;
        }
        println!("hat: 3.5-inch screen turned off");
    }
    if s.mhz != before.mhz
        && let Some(mut d) = DRIVER.take()
        && let Some(b) = d.bus.as_mut()
    {
        let got = b.set_lcd_hz(s.mhz * 1_000_000);
        println!("hat: screen clock set to {}.{:02} MHz ({} MHz asked)", got / 1_000_000, got % 1_000_000 / 10_000, s.mhz);
    }
    saved.map(|_| s)
}

fn words(bus: &mut platform::Bus, list: &[Word]) -> bool {
    let mut i = 0;
    while i < list.len() {
        let dc = list[i].dc();
        let n = list[i..].iter().take_while(|w| w.dc() == dc).count();
        platform::dc(dc);
        if !bus.lcd(list[i..i + n].iter().map(|w| w.bits())) {
            return false;
        }
        i += n;
    }
    true
}

fn advance(d: &mut Driver, now: u64) -> Result<bool, &'static str> {
    let Some(bus) = d.bus.as_mut() else { return Err("no SPI bus") };
    loop {
        match d.phase {
            Phase::Ready => return Ok(true),
            Phase::Failed => return Err("the panel did not answer"),
            _ if now < d.until => return Ok(false),
            Phase::Off => {
                platform::reset(false);
                d.until = now + timer::us_to_ticks(ili9486::RESET_LOW_US);
                d.phase = Phase::ResetLow;
            }
            Phase::ResetLow => {
                platform::reset(true);
                d.until = now + timer::us_to_ticks(ili9486::RESET_WAIT_US);
                d.phase = Phase::ResetWait;
            }
            Phase::ResetWait => {
                if !words(bus, &[ili9486::cmd(ili9486::SLPOUT)]) {
                    d.phase = Phase::Failed;
                    fail("panel step sleep out: SPI timed out");
                    return Err("SPI timed out");
                }
                d.until = now + timer::us_to_ticks(ili9486::SLEEP_OUT_US);
                d.phase = Phase::SleepOut;
            }
            Phase::SleepOut => {
                let mut list = [ili9486::cmd(ili9486::DISPON); 47];
                list[..40].copy_from_slice(&ili9486::tone());
                list[40..46].copy_from_slice(&ili9486::setup(d.mode));
                if !words(bus, &list) {
                    d.phase = Phase::Failed;
                    fail("panel step setup: SPI timed out");
                    return Err("SPI timed out");
                }
                d.phase = Phase::Ready;
                READY.store(true, Ordering::Release);
                println!("hat: panel ready, 480 x 320 landscape, memory access {:#04x}, 16-bit colour, display on", ili9486::madctl(d.mode));
                return Ok(true);
            }
        }
    }
}

pub fn push(r: Rect, fetch: &mut dyn FnMut(u16, &mut [u32]) -> bool) -> Result<u16, i64> {
    if !ON.load(Ordering::Acquire) {
        return Err(ENODEV);
    }
    let Some(mut d) = DRIVER.take() else { return Err(EAGAIN) };
    match advance(&mut d, timer::now()) {
        Ok(true) => {}
        Ok(false) => return Err(EAGAIN),
        Err(_) => return Err(EIO),
    }
    let Some(bus) = d.bus.as_mut() else { return Err(EIO) };
    let rows = ili9486::rows_within(r.w, BUDGET_PX).min(r.h);
    let began = timer::now();
    if !words(bus, &ili9486::window(r.x, r.y, r.w, rows)) {
        fail("pixel window: SPI timed out");
        return Err(EIO);
    }
    platform::dc(true);
    let mut row = [0u32; ROW_MAX];
    let line = &mut row[..r.w as usize];
    let mut ok = true;
    let mut fault = false;
    let mut rows_sent = 0u16;
    bus.begin_stream();
    for y in 0..rows {
        if !fetch(y, line) {
            fault = true;
            break;
        }
        if !bus.stream(line.iter().map(|&p| ili9486::rgb565(p))) {
            ok = false;
            break;
        }
        rows_sent += 1;
    }
    if !bus.end_stream() {
        ok = false;
    }
    PUSH_TICKS.fetch_add(timer::now() - began, Ordering::Relaxed);
    PIXELS.fetch_add(rows_sent as u64 * r.w as u64, Ordering::Relaxed);
    FRAMES.fetch_add(1, Ordering::Relaxed);
    if !ok {
        fail("pixels: SPI timed out");
        return Err(EIO);
    }
    if fault && rows_sent == 0 {
        return Err(EFAULT);
    }
    Ok(rows_sent.max(1))
}

fn sample(d: &mut Driver) -> Option<(u16, u16)> {
    let bus = d.bus.as_mut()?;
    let mut xs = [0u16; xpt2046::SAMPLES];
    let mut ys = [0u16; xpt2046::SAMPLES];
    let cmds = [xpt2046::Z1, xpt2046::X, xpt2046::Y, xpt2046::X, xpt2046::Y, xpt2046::X, xpt2046::Y, xpt2046::X, xpt2046::Y, xpt2046::X, xpt2046::Y, xpt2046::X, xpt2046::Y, xpt2046::X, xpt2046::Y];
    let mut tx = [0u8; 2 * 15 + 1];
    let mut rx = [0u8; 2 * 15 + 1];
    let n = xpt2046::frame(&cmds, &mut tx);
    if !bus.touch(&tx[..n], &mut rx[..n]) {
        return None;
    }
    let mut vals = [0u16; 15];
    xpt2046::answers(&rx, 15, &mut vals);
    if vals[0] < xpt2046::PRESSURE_MIN {
        return None;
    }
    for i in 0..xpt2046::SAMPLES {
        xs[i] = vals[1 + 2 * i];
        ys[i] = vals[2 + 2 * i];
    }
    let p = (xpt2046::settle(&mut xs)?, xpt2046::settle(&mut ys)?);
    LAST_RAW.store((p.0 as u64) << 16 | p.1 as u64, Ordering::Relaxed);
    Some(p)
}

static PEN_SEEN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn touch_event(d: &mut Driver, cal: &Cal) -> i64 {
    let pressed = platform::pen_down();
    let hit = if pressed { sample(d) } else { None };
    if pressed && !PEN_SEEN.swap(true, Ordering::Relaxed) {
        match hit {
            Some((x, y)) => println!("hat: first touch, raw {x} {y}, screen {:?}", cal.map(x, y, ili9486::WIDTH as i32, ili9486::HEIGHT as i32)),
            None => println!("hat: first touch, but the touch controller gave no usable reading"),
        }
    }
    let pack = |kind: i64, (x, y): (i32, i32)| kind << 32 | (x as i64) << 16 | y as i64;
    match (hit, d.down) {
        (Some((rx, ry)), was) => {
            let p = cal.map(rx, ry, ili9486::WIDTH as i32, ili9486::HEIGHT as i32);
            d.down = true;
            if was && p == d.last {
                return 0;
            }
            d.last = p;
            TOUCHES.fetch_add(u64::from(!was), Ordering::Relaxed);
            pack(if was { TOUCH_MOVE } else { TOUCH_DOWN }, p)
        }
        (None, true) if !pressed => {
            d.down = false;
            pack(TOUCH_UP, d.last)
        }
        _ => 0,
    }
}

pub fn touch() -> i64 {
    if !ON.load(Ordering::Acquire) {
        return ENODEV;
    }
    let cal = settings().cal;
    let Some(mut d) = DRIVER.take() else { return EAGAIN };
    touch_event(&mut d, &cal)
}

pub fn raw_touch() -> Result<Option<(u16, u16)>, String> {
    if !ON.load(Ordering::Acquire) {
        return Err(String::from("the 3.5-inch screen is off; turn it on with ctl hat on"));
    }
    let Some(mut d) = DRIVER.take() else { return Ok(None) };
    if !platform::pen_down() {
        return Ok(None);
    }
    Ok(sample(&mut d))
}

fn info() -> i64 {
    if !ON.load(Ordering::Acquire) {
        return ENODEV;
    }
    i64::from(READY.load(Ordering::Acquire)) | (ili9486::WIDTH as i64) << 16 | (ili9486::HEIGHT as i64) << 32
}

fn rect_arg(a: u64) -> Option<Rect> {
    let f = |s: u32| ((a >> s) & 0xFFFF) as i64;
    let r = ili9486::clip(f(0), f(16), f(32), f(48))?;
    (r.x as i64 == f(0) && r.y as i64 == f(16)).then_some(r)
}

pub fn fast(euid: u32, [op, a1, a2, a3]: [u64; 4]) -> i64 {
    if euid != 0 {
        return EPERM;
    }
    match op {
        OP_INFO => info(),
        OP_TOUCH => touch(),
        OP_PRESENT => {
            let Some(r) = rect_arg(a1) else { return EINVAL };
            let stride = a3.max(r.w as u64);
            let mut fetch = |y: u16, out: &mut [u32]| {
                let at = a2.wrapping_add(y as u64 * stride * 4);
                let bytes = unsafe { core::slice::from_raw_parts_mut(out.as_mut_ptr() as *mut u8, out.len() * 4) };
                crate::exception::copy_from_user(at, bytes)
            };
            match push(r, &mut fetch) {
                Ok(n) => n as i64,
                Err(e) => e,
            }
        }
        _ => EINVAL,
    }
}

pub fn core0(euid: u32, [op, ..]: [u64; 4]) -> i64 {
    if euid != 0 {
        return EPERM;
    }
    match op {
        OP_INFO => info(),
        OP_TOUCH => 0,
        OP_PRESENT => EAGAIN,
        _ => EINVAL,
    }
}

pub fn status_text() -> String {
    let s = settings();
    let failure = FAILURE.lock().clone();
    let state = if !s.on {
        String::from("off")
    } else if !failure.is_empty() {
        format!("on, failed: {failure}")
    } else if READY.load(Ordering::Acquire) {
        String::from("on, panel ready")
    } else {
        String::from("on, panel starts with the first picture")
    };
    let pixels = PIXELS.load(Ordering::Relaxed);
    let us = timer::ticks_to_us(PUSH_TICKS.load(Ordering::Relaxed));
    let rate = (pixels * 1_000_000).checked_div(us).unwrap_or(0);
    format!(
        "3.5-inch screen: {state}\nBoard support: {}\nScreen clock: {} MHz asked\nOrientation: {}, colour order {}, inversion {}\nTouch calibration: x {}..{}, y {}..{}, axes {}\nUpdates sent: {}, {} pixels, {} pixels a second while sending\nTouches: {}\n",
        platform::NAME,
        s.mhz,
        s.mode & ili9486::MODE_ORIENT,
        if s.mode & ili9486::MODE_BGR != 0 { "BGR" } else { "RGB" },
        on(s.mode & ili9486::MODE_INVERT != 0),
        s.cal.x0,
        s.cal.x1,
        s.cal.y0,
        s.cal.y1,
        if s.cal.swap { "swapped" } else { "straight" },
        FRAMES.load(Ordering::Relaxed),
        pixels,
        rate,
        TOUCHES.load(Ordering::Relaxed)
    )
}

pub fn ctl_text() -> String {
    let s = settings();
    let failure = FAILURE.lock().clone();
    format!("on\t{}\nready\t{}\nfailure\t{}\nsupported\t{}\n", u8::from(s.on), u8::from(READY.load(Ordering::Acquire)), failure.replace(['\n', '\t'], " "), u8::from(platform::SUPPORTED))
}

pub fn detect() -> Result<String, String> {
    let s = settings();
    if !ON.load(Ordering::Acquire) {
        start(&s)?;
    }
    let Some(mut d) = DRIVER.take() else { return Err(String::from("the screen is busy; try again")) };
    let Some(bus) = d.bus.as_mut() else { return Err(String::from("no SPI bus")) };
    let cmds = [xpt2046::TEMP0 | xpt2046::REF_ON | xpt2046::ADC_ON, xpt2046::TEMP0 | xpt2046::REF_ON | xpt2046::ADC_ON, xpt2046::TEMP0 | xpt2046::REF_ON | xpt2046::ADC_ON, xpt2046::TEMP0 | xpt2046::REF_ON | xpt2046::ADC_ON, xpt2046::VBAT | xpt2046::REF_ON | xpt2046::ADC_ON, xpt2046::Y];
    let mut tx = [0u8; 13];
    let mut rx = [0u8; 13];
    let n = xpt2046::frame(&cmds, &mut tx);
    let ok = bus.touch(&tx[..n], &mut rx[..n]);
    let mut v = [0u16; 6];
    xpt2046::answers(&rx, 6, &mut v);
    let plausible = ok && xpt2046::temperature_plausible(&v[1..4]);
    let line = format!(
        "touch controller check: transfer {}, temperature readings {} {} {} ({} mV), battery input {} mV: {}",
        if ok { "done" } else { "timed out" },
        v[1],
        v[2],
        v[3],
        xpt2046::millivolts(v[2], 2500),
        xpt2046::millivolts(v[4], 2500) * 4,
        if plausible { "an XPT2046 answered" } else { "no plausible answer, so probably no touch controller on CE1" }
    );
    println!("hat: {line}");
    if !s.on {
        ON.store(false, Ordering::Release);
    }
    Ok(line)
}

#[cfg(feature = "pi5")]
mod platform {
    use super::spi::{Dev, DwSsi};
    use crate::mmio::Mmio;
    use alloc::format;
    use alloc::string::String;

    pub const NAME: &str = "Raspberry Pi 5: RP1 SPI0 (DW SSI), chip selects on GPIO 8 and 7 driven as RIO outputs";
    pub const SUPPORTED: bool = true;
    const SPI0: Mmio = unsafe { Mmio::new(0x1F_0005_0000) };
    const IO: Mmio = unsafe { Mmio::new(0x1F_000D_0000) };
    const RIO: Mmio = unsafe { Mmio::new(0x1F_000E_0000) };
    const PADS: Mmio = unsafe { Mmio::new(0x1F_000F_0000) };
    const RIO_OUT: usize = 0x00;
    const RIO_OE: usize = 0x04;
    const RIO_IN: usize = 0x08;
    const SET: usize = 0x2000;
    const CLR: usize = 0x3000;
    const FUNC_SPI0: u32 = 0;
    const FUNC_RIO: u32 = 5;
    const PAD_IE: u32 = 1 << 6;
    const PAD_OD: u32 = 1 << 7;
    const PAD_PUE: u32 = 1 << 3;
    const PAD_PDE: u32 = 1 << 2;
    const CLK_SYS: u32 = 200_000_000;
    const CE1: u32 = 7;
    const CE0: u32 = 8;
    const MISO: u32 = 9;
    const MOSI: u32 = 10;
    const SCLK: u32 = 11;
    const PEN: u32 = 17;
    const DC: u32 = 24;
    const RST: u32 = 25;

    pub struct Bus(DwSsi<Mmio>);

    fn func(pin: u32, f: u32, pad: u32) {
        let at = pin as usize * 8 + 4;
        IO.write(at, (IO.read(at) & !0x1F) | f);
        let p = 4 + pin as usize * 4;
        PADS.write(p, (PADS.read(p) & !(PAD_OD | PAD_PUE | PAD_PDE)) | PAD_IE | pad);
    }

    fn out(pin: u32, high: bool) {
        RIO.write(if high { SET } else { CLR } + RIO_OUT, 1 << pin);
    }

    pub fn setup(lcd_hz: u32, touch_hz: u32) -> Result<(Bus, String), &'static str> {
        if !crate::pcie::rp1_up() {
            return Err("RP1 is not reachable over PCIe");
        }
        for pin in [CE1, CE0, DC, RST] {
            out(pin, true);
            RIO.write(SET + RIO_OE, 1 << pin);
            func(pin, FUNC_RIO, 0);
        }
        RIO.write(CLR + RIO_OE, 1 << PEN);
        func(PEN, FUNC_RIO, PAD_PUE);
        for pin in [MISO, MOSI, SCLK] {
            func(pin, FUNC_SPI0, 0);
        }
        let mut b = DwSsi::new(SPI0, CLK_SYS, lcd_hz, touch_hz);
        let version = b.reset();
        b.select(Dev::Lcd);
        let ctrl = SPI0.read(super::spi::dw::CTRLR0);
        b.select(Dev::Touch);
        let lcd = CLK_SYS / b.lcd_div;
        let touch = CLK_SYS / b.touch_div;
        let line = format!(
            "RP1 SPI0 (DW SSI version {version:#010x}, id {:#010x}) set up: GPIO 9 10 11 as SPI0, GPIO 8 (screen select), 7 (touch select), 24 (data/command) and 25 (reset) as outputs, GPIO 17 (pen) as input with pull-up; screen {}.{:02} MHz (divider {}), touch {} kHz (divider {}), 16-bit frames read back {ctrl:#010x}, PENIRQ {}",
            SPI0.read(super::spi::dw::IDR),
            lcd / 1_000_000,
            lcd % 1_000_000 / 10_000,
            b.lcd_div,
            touch / 1000,
            b.touch_div,
            if pen_down() { "low (pressed or not wired)" } else { "high" }
        );
        Ok((Bus(b), line))
    }

    impl Bus {
        pub fn lcd(&mut self, words: impl Iterator<Item = u16>) -> bool {
            out(CE0, false);
            let ok = self.0.send16(words);
            out(CE0, true);
            ok
        }

        pub fn begin_stream(&mut self) {
            out(CE0, false);
        }

        pub fn stream(&mut self, words: impl Iterator<Item = u16>) -> bool {
            self.0.fill(words)
        }

        pub fn end_stream(&mut self) -> bool {
            let ok = self.0.idle();
            out(CE0, true);
            ok
        }

        pub fn touch(&mut self, tx: &[u8], rx: &mut [u8]) -> bool {
            out(CE1, false);
            let ok = self.0.xfer8(tx, rx);
            out(CE1, true);
            ok
        }

        pub fn set_lcd_hz(&mut self, hz: u32) -> u32 {
            self.0.set_lcd_hz(hz)
        }
    }

    pub fn dc(high: bool) {
        out(DC, high);
    }

    pub fn reset(high: bool) {
        out(RST, high);
    }

    pub fn pen_down() -> bool {
        RIO.read(RIO_IN) & (1 << PEN) == 0
    }
}

#[cfg(any(feature = "pi3", feature = "pi4"))]
mod platform {
    use super::spi::Bcm;
    use crate::board::{GPIO_BASE, PERIPHERAL_BASE};
    use crate::mmio::Mmio;
    use alloc::format;
    use alloc::string::String;

    #[cfg(feature = "pi3")]
    pub const NAME: &str = "Raspberry Pi 3: BCM2835 SPI0 with hardware chip selects CE0 and CE1";
    #[cfg(feature = "pi4")]
    pub const NAME: &str = "Raspberry Pi 4: BCM2835 SPI0 with hardware chip selects CE0 and CE1";
    pub const SUPPORTED: bool = true;
    const SPI0: Mmio = unsafe { Mmio::new(PERIPHERAL_BASE + 0x20_4000) };
    const GPIO: Mmio = unsafe { Mmio::new(GPIO_BASE) };
    const GPSET0: usize = 0x1C;
    const GPCLR0: usize = 0x28;
    const GPLEV0: usize = 0x34;
    const ALT0: u32 = 0b100;
    const OUTPUT: u32 = 0b001;
    const INPUT: u32 = 0b000;
    const PEN: u32 = 17;
    const DC: u32 = 24;
    const RST: u32 = 25;

    pub struct Bus(Bcm<Mmio>);

    fn func(pin: u32, f: u32) {
        let at = (pin / 10) as usize * 4;
        let shift = (pin % 10) * 3;
        GPIO.write(at, (GPIO.read(at) & !(7 << shift)) | f << shift);
    }

    fn out(pin: u32, high: bool) {
        GPIO.write(if high { GPSET0 } else { GPCLR0 }, 1 << pin);
    }

    #[cfg(feature = "pi4")]
    fn pull_up(pin: u32) {
        let at = 0xE4 + (pin / 16) as usize * 4;
        let shift = (pin % 16) * 2;
        GPIO.write(at, (GPIO.read(at) & !(3 << shift)) | 1 << shift);
    }

    #[cfg(feature = "pi3")]
    fn pull_up(pin: u32) {
        GPIO.write(0x94, 2);
        crate::timer::delay_us(2);
        GPIO.write(0x98, 1 << pin);
        crate::timer::delay_us(2);
        GPIO.write(0x94, 0);
        GPIO.write(0x98, 0);
    }

    pub fn setup(lcd_hz: u32, touch_hz: u32) -> Result<(Bus, String), &'static str> {
        let core = crate::mailbox::clock_rate(crate::mailbox::CLOCK_CORE).filter(|&c| c > 0).ok_or("the firmware did not give the core clock")?;
        out(DC, true);
        out(RST, true);
        for pin in [DC, RST] {
            func(pin, OUTPUT);
        }
        func(PEN, INPUT);
        pull_up(PEN);
        for pin in 7..=11 {
            func(pin, ALT0);
        }
        let mut b = Bcm::new(SPI0, core, lcd_hz, touch_hz);
        let cs = b.reset();
        let lcd = core / b.lcd_div;
        let touch = core / b.touch_div;
        let line = format!(
            "BCM2835 SPI0 set up: GPIO 7 to 11 as SPI0 (CE1, CE0, MISO, MOSI, SCLK), 24 (data/command) and 25 (reset) as outputs, 17 (pen) as input with pull-up; core clock {} MHz, screen {}.{:02} MHz (divider {}), touch {} kHz (divider {}), CS reads {cs:#010x}, PENIRQ {}",
            core / 1_000_000,
            lcd / 1_000_000,
            lcd % 1_000_000 / 10_000,
            b.lcd_div,
            touch / 1000,
            b.touch_div,
            if pen_down() { "low (pressed or not wired)" } else { "high" }
        );
        Ok((Bus(b), line))
    }

    impl Bus {
        pub fn lcd(&mut self, words: impl Iterator<Item = u16>) -> bool {
            self.0.send16(words)
        }

        pub fn begin_stream(&mut self) {
            self.0.start_lcd();
        }

        pub fn stream(&mut self, words: impl Iterator<Item = u16>) -> bool {
            self.0.fill(words)
        }

        pub fn end_stream(&mut self) -> bool {
            self.0.finish()
        }

        pub fn touch(&mut self, tx: &[u8], rx: &mut [u8]) -> bool {
            self.0.xfer8(tx, rx)
        }

        pub fn set_lcd_hz(&mut self, hz: u32) -> u32 {
            self.0.set_lcd_hz(hz)
        }
    }

    pub fn dc(high: bool) {
        out(DC, high);
    }

    pub fn reset(high: bool) {
        out(RST, high);
    }

    pub fn pen_down() -> bool {
        GPIO.read(GPLEV0) & (1 << PEN) == 0
    }
}

#[cfg(feature = "virt")]
mod platform {
    use alloc::string::String;

    pub const NAME: &str = "none: this board has no GPIO header";
    pub const SUPPORTED: bool = false;

    pub struct Bus;

    pub fn setup(_lcd_hz: u32, _touch_hz: u32) -> Result<(Bus, String), &'static str> {
        Err("this board has no GPIO header")
    }

    impl Bus {
        pub fn lcd(&mut self, _words: impl Iterator<Item = u16>) -> bool {
            false
        }

        pub fn begin_stream(&mut self) {}

        pub fn stream(&mut self, _words: impl Iterator<Item = u16>) -> bool {
            false
        }

        pub fn end_stream(&mut self) -> bool {
            false
        }

        pub fn touch(&mut self, _tx: &[u8], _rx: &mut [u8]) -> bool {
            false
        }

        pub fn set_lcd_hz(&mut self, hz: u32) -> u32 {
            hz
        }
    }

    pub fn dc(_high: bool) {}

    pub fn reset(_high: bool) {}

    pub fn pen_down() -> bool {
        false
    }
}
