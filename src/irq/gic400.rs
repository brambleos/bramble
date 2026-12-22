use core::sync::atomic::{AtomicU32, Ordering};

use super::Source;
use crate::{board, mmio::Mmio};

const GICD: Mmio = unsafe { Mmio::new(board::GICD_BASE) };
const GICC: Mmio = unsafe { Mmio::new(board::GICC_BASE) };

const GICD_CTLR: usize = 0x000;
const GICD_TYPER: usize = 0x004;
const GICD_ISENABLER: usize = 0x100;
const GICD_ICENABLER: usize = 0x180;
const GICD_ISPENDR: usize = 0x200;
const GICD_ICPENDR: usize = 0x280;
const GICD_IPRIORITYR: usize = 0x400;
const GICD_ITARGETSR: usize = 0x800;
const GICD_ICFGR: usize = 0xC00;
const GICD_SGIR: usize = 0xF00;

const GICC_CTLR: usize = 0x000;
const GICC_PMR: usize = 0x004;
const GICC_IAR: usize = 0x00C;
const GICC_EOIR: usize = 0x010;

const TIMER_ID: u32 = 30;
const WAKE_ID: u32 = 1;
const SPURIOUS_FIRST: u32 = 1020;
const PRIORITY: u32 = 0xA0A0_A0A0;
const TARGET_CPU0: u32 = 0x0101_0101;

static UART_ID: AtomicU32 = AtomicU32::new(u32::MAX);
static MAIN_TARGET: AtomicU32 = AtomicU32::new(1);
static SD_ID: AtomicU32 = AtomicU32::new(u32::MAX);
#[cfg(feature = "pi5")]
static WIFI_ID: AtomicU32 = AtomicU32::new(u32::MAX);
#[cfg(feature = "pi5")]
static AUDIO_ID: AtomicU32 = AtomicU32::new(u32::MAX);
static OWN: [AtomicU32; crate::smp::MAX_CORES] = [const { AtomicU32::new(0) }; crate::smp::MAX_CORES];
pub const LINES: usize = 1024;
#[cfg(feature = "pi4")]
const V3D_IDS: [u32; 1] = [32 + 74];
#[cfg(feature = "pi5")]
const V3D_IDS: [u32; 2] = [32 + 250, 32 + 249];

pub fn init() {
    UART_ID.store(board::uart_irq(), Ordering::Relaxed);
    GICD.write(GICD_CTLR, 0);
    let own = GICD.read(GICD_ITARGETSR) & 0xff;
    MAIN_TARGET.store(if own == 0 { 1 } else { own }, Ordering::Relaxed);
    let lines = ((GICD.read(GICD_TYPER) & 0x1f) as usize + 1) * 32;
    for i in (0..lines).step_by(32) {
        GICD.write(GICD_ICENABLER + i / 8, u32::MAX);
        GICD.write(GICD_ICPENDR + i / 8, u32::MAX);
    }
    for i in (0..lines).step_by(4) {
        GICD.write(GICD_IPRIORITYR + i, PRIORITY);
    }
    for i in (32..lines).step_by(4) {
        GICD.write(GICD_ITARGETSR + i, TARGET_CPU0);
    }
    for i in (32..lines).step_by(16) {
        GICD.write(GICD_ICFGR + i / 4, 0);
    }
    GICD.write(GICD_CTLR, 1);
    GICC.write(GICC_PMR, 0xF0);
    GICC.write(GICC_CTLR, 1);
}

pub fn init_core(core: usize) {
    if let Some(own) = OWN.get(core) {
        own.store(GICD.read(GICD_ITARGETSR) & 0xff, Ordering::Relaxed);
    }
    GICD.write(GICD_IPRIORITYR + (TIMER_ID as usize & !3), PRIORITY);
    GICD.write(GICD_ISENABLER, 1 << TIMER_ID);
    GICC.write(GICC_PMR, 0xF0);
    GICC.write(GICC_CTLR, 1);
}

pub fn enable(source: Source) {
    let id = match source {
        Source::Timer => TIMER_ID,
        Source::Uart => UART_ID.load(Ordering::Relaxed),
        Source::Wake => WAKE_ID,
        Source::Sd => SD_ID.load(Ordering::Relaxed),
        #[cfg(feature = "pi5")]
        Source::Wifi => WIFI_ID.load(Ordering::Relaxed),
        #[cfg(feature = "pi5")]
        Source::Audio => AUDIO_ID.load(Ordering::Relaxed),
        #[cfg(not(feature = "virt"))]
        Source::V3d => {
            for id in V3D_IDS {
                GICD.write(GICD_ISENABLER + (id as usize / 32) * 4, 1 << (id % 32));
            }
            return;
        }
    } as usize;
    if id < 1020 {
        GICD.write(GICD_ISENABLER + (id / 32) * 4, 1 << (id % 32));
    }
}

pub fn disable(source: Source) {
    match source {
        #[cfg(not(feature = "virt"))]
        Source::V3d => {
            for id in V3D_IDS {
                GICD.write(GICD_ICENABLER + (id as usize / 32) * 4, 1 << (id % 32));
            }
        }
        Source::Sd => {
            let id = SD_ID.load(Ordering::Relaxed) as usize;
            if id < 1020 {
                GICD.write(GICD_ICENABLER + (id / 32) * 4, 1 << (id % 32));
            }
        }
        #[cfg(feature = "pi5")]
        Source::Wifi => {
            let id = WIFI_ID.load(Ordering::Relaxed) as usize;
            if id < 1020 {
                GICD.write(GICD_ICENABLER + (id / 32) * 4, 1 << (id % 32));
            }
        }
        #[cfg(feature = "pi5")]
        Source::Audio => {
            let id = AUDIO_ID.load(Ordering::Relaxed) as usize;
            if id < 1020 {
                GICD.write(GICD_ICENABLER + (id / 32) * 4, 1 << (id % 32));
            }
        }
        _ => {}
    }
}

pub fn set_sd_line(id: u32) {
    SD_ID.store(id, Ordering::Relaxed);
}

#[cfg(feature = "pi5")]
#[allow(dead_code)]
pub fn set_wifi_line(id: u32) {
    WIFI_ID.store(id, Ordering::Relaxed);
}

#[cfg(feature = "pi5")]
pub fn route_audio(id: u32, core: usize) -> Option<u32> {
    if !(32..1020).contains(&id) {
        return None;
    }
    let own = OWN.get(core).map_or(0, |o| o.load(Ordering::Relaxed));
    let target = if core == 0 || own == 0 { MAIN_TARGET.load(Ordering::Relaxed) } else { own } & 0xff;
    let word = GICD_ITARGETSR + (id as usize & !3);
    let shift = 8 * (id % 4);
    GICD.write(word, (GICD.read(word) & !(0xff << shift)) | target << shift);
    let cfg = GICD_ICFGR + (id as usize / 16) * 4;
    GICD.write(cfg, GICD.read(cfg) & !(2 << (2 * (id % 16))));
    AUDIO_ID.store(id, Ordering::Relaxed);
    Some(target)
}

pub fn pending(out: &mut [u32; LINES / 32]) {
    let lines = (((GICD.read(GICD_TYPER) & 0x1f) as usize + 1) * 32).min(LINES);
    for (i, w) in out.iter_mut().enumerate() {
        *w = if i == 0 || i * 32 >= lines { 0 } else { GICD.read(GICD_ISPENDR + i * 4) };
    }
}

pub fn wake_main() {
    GICD.write(GICD_SGIR, (MAIN_TARGET.load(Ordering::Relaxed) << 16) | WAKE_ID);
}

pub fn handle(mut dispatch: impl FnMut(Option<Source>)) {
    loop {
        let iar = GICC.read(GICC_IAR);
        let id = iar & 0x3ff;
        if id >= SPURIOUS_FIRST {
            break;
        }
        dispatch(if id == TIMER_ID {
            Some(Source::Timer)
        } else if id == WAKE_ID {
            Some(Source::Wake)
        } else if id == UART_ID.load(Ordering::Relaxed) {
            Some(Source::Uart)
        } else {
            other(id)
        });
        GICC.write(GICC_EOIR, iar);
    }
}

#[cfg(not(feature = "virt"))]
fn other(id: u32) -> Option<Source> {
    if id == SD_ID.load(Ordering::Relaxed) {
        return Some(Source::Sd);
    }
    #[cfg(feature = "pi5")]
    if id == WIFI_ID.load(Ordering::Relaxed) {
        return Some(Source::Wifi);
    }
    #[cfg(feature = "pi5")]
    if id == AUDIO_ID.load(Ordering::Relaxed) {
        return Some(Source::Audio);
    }
    V3D_IDS.contains(&id).then_some(Source::V3d)
}

#[cfg(feature = "virt")]
fn other(id: u32) -> Option<Source> {
    (id == SD_ID.load(Ordering::Relaxed)).then_some(Source::Sd)
}
