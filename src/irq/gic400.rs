use core::sync::atomic::{AtomicU32, Ordering};

use super::Source;
use crate::{board, mmio::Mmio};

const GICD: Mmio = unsafe { Mmio::new(board::GICD_BASE) };
const GICC: Mmio = unsafe { Mmio::new(board::GICC_BASE) };

const GICD_CTLR: usize = 0x000;
const GICD_TYPER: usize = 0x004;
const GICD_ISENABLER: usize = 0x100;
const GICD_ICENABLER: usize = 0x180;
const GICD_ICPENDR: usize = 0x280;
const GICD_IPRIORITYR: usize = 0x400;
const GICD_ITARGETSR: usize = 0x800;
const GICD_ICFGR: usize = 0xC00;

const GICC_CTLR: usize = 0x000;
const GICC_PMR: usize = 0x004;
const GICC_IAR: usize = 0x00C;
const GICC_EOIR: usize = 0x010;

const TIMER_ID: u32 = 30;
const SPURIOUS_FIRST: u32 = 1020;
const PRIORITY: u32 = 0xA0A0_A0A0;
const TARGET_CPU0: u32 = 0x0101_0101;

static UART_ID: AtomicU32 = AtomicU32::new(u32::MAX);

pub fn init() {
    UART_ID.store(board::uart_irq(), Ordering::Relaxed);
    GICD.write(GICD_CTLR, 0);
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

pub fn init_core(_core: usize) {
    GICD.write(GICD_IPRIORITYR + (TIMER_ID as usize & !3), PRIORITY);
    GICD.write(GICD_ISENABLER, 1 << TIMER_ID);
    GICC.write(GICC_PMR, 0xF0);
    GICC.write(GICC_CTLR, 1);
}

pub fn enable(source: Source) {
    let id = match source {
        Source::Timer => TIMER_ID,
        Source::Uart => UART_ID.load(Ordering::Relaxed),
    } as usize;
    GICD.write(GICD_ISENABLER + (id / 32) * 4, 1 << (id % 32));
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
        } else if id == UART_ID.load(Ordering::Relaxed) {
            Some(Source::Uart)
        } else {
            None
        });
        GICC.write(GICC_EOIR, iar);
    }
}
