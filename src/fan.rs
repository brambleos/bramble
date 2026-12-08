use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::mmio::Mmio;
use crate::{mailbox, pcie, println, timer};

const CLOCKS: Mmio = unsafe { Mmio::new(0x1F_0001_8000) };
const PWM: Mmio = unsafe { Mmio::new(0x1F_0009_C000) };
const GPIO: Mmio = unsafe { Mmio::new(0x1F_000D_8000) };
const PADS: Mmio = unsafe { Mmio::new(0x1F_000F_8004) };

const CLK_CTRL: usize = 0x84;
const CLK_DIV_INT: usize = 0x88;
const CLK_DIV_FRAC: usize = 0x8C;
const CLK_ENABLE: u32 = 1 << 11;
const CLK_AUXSRC: u32 = 0x1F << 5;
const CLK_FROM_XOSC: u32 = 2 << 5;

const CHANNEL: usize = 3;
const PWM_GLOBAL: usize = 0x00;
const PWM_CTRL: usize = 0x14 + CHANNEL * 16;
const PWM_RANGE: usize = 0x18 + CHANNEL * 16;
const PWM_DUTY: usize = 0x20 + CHANNEL * 16;
const PWM_MODE: u32 = (1 << 8) | 1;
const PWM_INVERT: u32 = 1 << 3;
const PWM_UPDATE: u32 = 1 << 31;
const PERIOD: u32 = 2078;

const PIN: usize = 45 - 34;
const GPIO_CTRL: usize = PIN * 8 + 4;
const PAD: usize = PIN * 4;
const FUNCSEL: u32 = 0x1F;
const FUNC_PWM1: u32 = 0;
const PAD_OUT_DISABLE: u32 = 1 << 7;

const LEVELS: [u32; 5] = [0, 75, 125, 175, 250];
const TRIPS: [u32; 4] = [50_000, 60_000, 67_500, 75_000];
const HYSTERESIS: u32 = 5_000;
const UNKNOWN: usize = 2;
const CHECK_US: u64 = 2_000_000;

static READY: AtomicBool = AtomicBool::new(false);
static LEVEL: AtomicUsize = AtomicUsize::new(UNKNOWN);
static TEMP: AtomicU32 = AtomicU32::new(0);
static NEXT: AtomicU64 = AtomicU64::new(0);

fn choose(temp: u32, current: usize) -> usize {
    let level = TRIPS.iter().filter(|&&t| temp >= t).count();
    if level < current && temp + HYSTERESIS >= TRIPS[current - 1] { current } else { level }
}

fn set(level: usize) {
    PWM.write(PWM_DUTY, PERIOD * LEVELS[level] / 255);
    PWM.write(PWM_GLOBAL, PWM.read(PWM_GLOBAL) | PWM_UPDATE);
    LEVEL.store(level, Ordering::Relaxed);
}

pub fn init() {
    if !pcie::rp1_up() {
        println!("fan: RP1 not reachable, fan left at full speed");
        return;
    }
    let temp = mailbox::temperature();
    let level = temp.map_or(UNKNOWN, |t| choose(t, 0));
    let ctrl = CLOCKS.read(CLK_CTRL) & !(CLK_ENABLE | CLK_AUXSRC);
    CLOCKS.write(CLK_CTRL, ctrl);
    CLOCKS.write(CLK_DIV_INT, 1);
    CLOCKS.write(CLK_DIV_FRAC, 0);
    CLOCKS.write(CLK_CTRL, ctrl | CLK_FROM_XOSC);
    CLOCKS.write(CLK_CTRL, ctrl | CLK_FROM_XOSC | CLK_ENABLE);
    PWM.write(PWM_CTRL, PWM_MODE | PWM_INVERT);
    PWM.write(PWM_RANGE, PERIOD);
    PWM.write(PWM_GLOBAL, PWM.read(PWM_GLOBAL) | 1 << CHANNEL);
    set(level);
    PADS.write(PAD, PADS.read(PAD) & !PAD_OUT_DISABLE);
    GPIO.write(GPIO_CTRL, (GPIO.read(GPIO_CTRL) & !FUNCSEL) | FUNC_PWM1);
    READY.store(true, Ordering::Relaxed);
    NEXT.store(timer::now() + timer::us_to_ticks(CHECK_US), Ordering::Relaxed);
    match temp {
        Some(t) => {
            TEMP.store(t, Ordering::Relaxed);
            println!("fan: CPU at {}.{} C, fan speed {level} of 4", t / 1000, t % 1000 / 100);
        }
        None => println!("fan: CPU temperature unknown, fan speed {level} of 4"),
    }
}

pub fn poll(now: u64) {
    if !READY.load(Ordering::Relaxed) || now < NEXT.load(Ordering::Relaxed) {
        return;
    }
    NEXT.store(now + timer::us_to_ticks(CHECK_US), Ordering::Relaxed);
    let current = LEVEL.load(Ordering::Relaxed);
    let level = match mailbox::temperature() {
        Some(t) => {
            TEMP.store(t, Ordering::Relaxed);
            choose(t, current)
        }
        None => UNKNOWN.max(current),
    };
    if level != current {
        set(level);
    }
}

pub fn status() -> Option<(Option<u32>, usize)> {
    let t = TEMP.load(Ordering::Relaxed);
    READY.load(Ordering::Relaxed).then(|| ((t > 0).then_some(t), LEVEL.load(Ordering::Relaxed)))
}

pub fn next_wake() -> u64 {
    if READY.load(Ordering::Relaxed) { NEXT.load(Ordering::Relaxed) } else { u64::MAX }
}
