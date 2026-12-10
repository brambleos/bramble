use alloc::vec;
use alloc::vec::Vec;

use super::bcmdma::{self, BLOCK_BYTES};
use super::pwmfmt::{self, Shaper};
use crate::board::{GPIO_BASE, PERIPHERAL_BASE};
use crate::mailbox::{self, Request};
use crate::mmio::Mmio;
use crate::sync::SpinLock;
use crate::{dma, println, timer};

const PWM_BASE: usize = PERIPHERAL_BASE + 0x20_C000;
const CM_BASE: usize = PERIPHERAL_BASE + 0x10_1000;
const DMA_BASE: usize = PERIPHERAL_BASE + 0x7000;
const DMA_ENABLE: usize = 0xFF0;
const BUS_IO: u32 = 0x7E00_0000;
const BUS_ALIAS: u32 = 0xC000_0000;

const CTL: usize = 0x00;
const STA: usize = 0x04;
const DMAC: usize = 0x08;
const RNG1: usize = 0x10;
const RNG2: usize = 0x20;
const FIF1: usize = 0x18;
const CTL_PWEN1: u32 = 1 << 0;
const CTL_USEF1: u32 = 1 << 5;
const CTL_CLRF1: u32 = 1 << 6;
const CTL_PWEN2: u32 = 1 << 8;
const CTL_USEF2: u32 = 1 << 13;
const STA_EMPT1: u32 = 1 << 1;
const STA_ERRORS: u32 = 0x1FC;
const DMAC_ENAB: u32 = 1 << 31;

const CM_PWMCTL: usize = 0xA0;
const CM_PWMDIV: usize = 0xA4;
const CM_PASSWORD: u32 = 0x5A << 24;
const CM_ENAB: u32 = 1 << 4;
const CM_BUSY: u32 = 1 << 7;
const CM_SRC_PLLD: u32 = 6;
const CM_DIVI: u32 = pwmfmt::PLLD_DIVISOR;

const GPFSEL4: usize = 0x10;
const ALT0: u32 = 0b100;

const CHANNEL: usize = 10;
const CS: usize = 0x00;
const CONBLK_AD: usize = 0x04;
const DEBUG: usize = 0x20;
const CS_ACTIVE: u32 = 1 << 0;
const CS_END: u32 = 1 << 1;
const CS_INT: u32 = 1 << 2;
const CS_ERROR: u32 = 1 << 8;
const CS_PRIORITY: u32 = 8 << 16;
const CS_PANIC: u32 = 15 << 20;
const CS_WAIT_WRITES: u32 = 1 << 28;
const CS_ABORT: u32 = 1 << 30;
const CS_RESET: u32 = 1 << 31;

const TAG_SET_CLOCK_RATE: u32 = 0x0003_8002;
const CLOCK_PWM: u32 = 10;
const RATE: u32 = 48_000;
const BLOCKS: usize = 8;
const BLOCK_FRAMES: usize = 384;
const IDLE_STOP_US: u64 = 3_000_000;
const FIRST_IS_LEFT: bool = false;

#[derive(Clone, Copy, PartialEq)]
enum Fill {
    Up,
    Down,
    Floor,
    Mix,
}

struct Jack {
    shaper: Shaper,
    blocks: usize,
    buffers: usize,
    words: usize,
    filled: usize,
    running: bool,
    stop_at: Option<u64>,
    output: u32,
    idle_since: Option<u64>,
    pcm: Vec<i16>,
    errors: u32,
}

static JACK: SpinLock<Option<Jack>> = SpinLock::new(None);

fn pwm() -> Mmio {
    unsafe { Mmio::new(PWM_BASE) }
}

fn dmac() -> Mmio {
    unsafe { Mmio::new(DMA_BASE + 0x100 * CHANNEL) }
}

fn bus(addr: usize) -> u32 {
    addr as u32 | BUS_ALIAS
}

fn firmware_clock(hz: u32) -> Option<u32> {
    let mut r = Request::new();
    let at = r.tag(TAG_SET_CLOCK_RATE, &[CLOCK_PWM, hz, 0], 2);
    r.send().ok()?;
    r.value(at, 1).filter(|&v| v != 0)?;
    mailbox::clock_rate(CLOCK_PWM)
}

fn manager_clock() -> u32 {
    let cm = unsafe { Mmio::new(CM_BASE) };
    cm.write(CM_PWMCTL, CM_PASSWORD | (cm.read(CM_PWMCTL) & !CM_ENAB & 0xFF_FFFF));
    let deadline = timer::deadline_us(10_000);
    while cm.read(CM_PWMCTL) & CM_BUSY != 0 && timer::now() < deadline {}
    cm.write(CM_PWMDIV, CM_PASSWORD | CM_DIVI << 12);
    cm.write(CM_PWMCTL, CM_PASSWORD | CM_SRC_PLLD);
    cm.write(CM_PWMCTL, CM_PASSWORD | CM_SRC_PLLD | CM_ENAB);
    let deadline = timer::deadline_us(10_000);
    while cm.read(CM_PWMCTL) & CM_BUSY == 0 && timer::now() < deadline {}
    pwmfmt::PLLD_HZ / CM_DIVI
}

pub fn init() {
    let sta = pwm().read(STA);
    if sta & STA_EMPT1 == 0 {
        println!("sound: no PWM block answers (status {sta:#x}), so no headphone jack; QEMU does not model it");
        return;
    }
    let target = pwmfmt::PLLD_HZ / CM_DIVI;
    let (clock, how) = match firmware_clock(target) {
        Some(hz) if hz >= 20_000_000 => (hz, "set by the firmware"),
        _ => (manager_clock(), "PLLD / 5 through the clock manager"),
    };
    let plan = pwmfmt::plan(clock, RATE, pwmfmt::OVERSAMPLE);
    let shaper = Shaper::new(plan.range, plan.oversample);
    let words = BLOCK_FRAMES * shaper.words_per_frame();
    let bytes = words * 4;
    let (Some(blocks), Some(buffers)) = (dma::alloc(BLOCKS * BLOCK_BYTES as usize, 256), dma::alloc(BLOCKS * bytes, 64)) else {
        println!("sound: no DMA memory for the headphone jack");
        return;
    };
    let gpio = unsafe { Mmio::new(GPIO_BASE) };
    let sel = gpio.read(GPFSEL4) & !0x3F;
    gpio.write(GPFSEL4, sel | ALT0 | ALT0 << 3);
    let p = pwm();
    p.write(CTL, 0);
    timer::delay_us(10);
    p.write(STA, STA_ERRORS);
    p.write(RNG1, plan.range);
    p.write(RNG2, plan.range);
    p.write(DMAC, DMAC_ENAB | 7 << 8 | 7);
    println!(
        "sound: headphone jack on GPIO 40/41, PWM clock {} MHz ({how}), range {} ({:.1} bits) at {}x {} Hz, noise shaped",
        clock / 1_000_000,
        plan.range,
        pwmfmt::bits(plan.range),
        plan.oversample,
        plan.actual as u32
    );
    let output = super::register("headphones", "Headphones", RATE);
    *JACK.lock() = Some(Jack { shaper, blocks, buffers, words, filled: 0, running: false, stop_at: None, output, idle_since: None, pcm: vec![0; 2 * BLOCK_FRAMES], errors: 0 });
}

impl Jack {
    fn fill(&mut self, index: usize, how: Fill) {
        let frames = BLOCK_FRAMES;
        let pcm = &mut self.pcm[..2 * frames];
        match how {
            Fill::Mix => {
                super::pull(self.output, RATE, pcm);
            }
            _ => {
                for (i, f) in pcm.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                    let t = i as f32 / frames as f32;
                    let v = match how {
                        Fill::Up => t - 1.0,
                        Fill::Down => -t,
                        _ => -1.0,
                    };
                    let s = (v * 32767.0) as i16;
                    f[0] = s;
                    f[1] = s;
                }
            }
        }
        if !FIRST_IS_LEFT {
            for f in pcm.as_chunks_mut::<2>().0 {
                f.swap(0, 1);
            }
        }
        let mut words = vec![0u32; self.words];
        self.shaper.fill(&self.pcm[..2 * frames], &mut words);
        let at = self.buffers + index * self.words * 4;
        for (k, w) in words.iter().enumerate() {
            dma::write32(at + 4 * k, *w);
        }
        dma::publish();
    }

    fn start(&mut self) {
        for i in 0..BLOCKS {
            self.fill(i, if i == 0 { Fill::Up } else { Fill::Mix });
        }
        let ring = bcmdma::ring(bus(self.blocks), bus(self.buffers), BLOCKS, (self.words * 4) as u32, BUS_IO + 0x20_C000 + FIF1 as u32, bcmdma::DREQ_PWM);
        for (i, b) in ring.iter().enumerate() {
            for (k, w) in b.words().iter().enumerate() {
                dma::write32(self.blocks + i * BLOCK_BYTES as usize + 4 * k, *w);
            }
        }
        dma::publish();
        let enable = unsafe { Mmio::new(DMA_BASE + DMA_ENABLE) };
        enable.write(0, enable.read(0) | 1 << CHANNEL);
        let d = dmac();
        d.write(CS, CS_RESET);
        timer::delay_us(10);
        d.write(CS, CS_END | CS_INT);
        d.write(DEBUG, 7);
        d.write(CONBLK_AD, bus(self.blocks));
        let p = pwm();
        p.write(STA, STA_ERRORS);
        p.write(CTL, CTL_CLRF1);
        p.write(CTL, CTL_PWEN1 | CTL_USEF1 | CTL_PWEN2 | CTL_USEF2);
        d.write(CS, CS_ACTIVE | CS_PRIORITY | CS_PANIC | CS_WAIT_WRITES);
        self.filled = 0;
        self.running = true;
        self.stop_at = None;
        self.idle_since = None;
    }

    fn stop(&mut self) {
        let d = dmac();
        d.write(CS, CS_ABORT);
        timer::delay_us(50);
        d.write(CS, CS_RESET);
        pwm().write(CTL, 0);
        self.running = false;
        self.stop_at = None;
    }

    fn poll(&mut self, now: u64) {
        let d = dmac();
        let cs = d.read(CS);
        if cs & CS_ERROR != 0 {
            self.errors += 1;
            if self.errors == 1 {
                println!("sound: headphone DMA error (CS {cs:#x}, debug {:#x}); restarting", d.read(DEBUG));
            }
            self.stop();
            return;
        }
        if self.stop_at.is_some_and(|t| now >= t) {
            self.stop();
            return;
        }
        let Some(playing) = bcmdma::index_of(d.read(CONBLK_AD), bus(self.blocks), BLOCKS) else { return };
        let idle = self.idle_since.is_some_and(|t| timer::ticks_to_us(now.saturating_sub(t)) > IDLE_STOP_US);
        while self.filled != playing {
            let i = self.filled;
            let how = if self.stop_at.is_some() {
                Fill::Floor
            } else if idle {
                let block_us = BLOCK_FRAMES as u64 * 1_000_000 / RATE as u64;
                self.stop_at = Some(now + timer::us_to_ticks(block_us * (BLOCKS as u64 + 1)));
                Fill::Down
            } else {
                Fill::Mix
            };
            self.fill(i, how);
            self.filled = (i + 1) % BLOCKS;
        }
    }
}

pub fn poll(now: u64) {
    let mut jack = JACK.lock();
    let Some(j) = jack.as_mut() else { return };
    let active = super::is_active(j.output);
    let busy = active && super::busy();
    if !j.running {
        if busy {
            j.start();
        }
        return;
    }
    if busy || !active {
        j.idle_since = if busy { None } else { j.idle_since.or(Some(now)) };
    } else if j.idle_since.is_none() {
        j.idle_since = Some(now);
    }
    j.poll(now);
}

pub fn running() -> bool {
    JACK.lock().as_ref().is_some_and(|j| j.running)
}
