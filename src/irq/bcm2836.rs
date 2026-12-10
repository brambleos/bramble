use super::Source;
use crate::{board, mmio::Mmio};

const LOCAL: Mmio = unsafe { Mmio::new(board::LOCAL_BASE) };
const CORE0_TIMER_CONTROL: usize = 0x40;
const CORE0_MAILBOX_CONTROL: usize = 0x50;
const CORE0_IRQ_SOURCE: usize = 0x60;
const CORE0_MAILBOX0_SET: usize = 0x80;
const CORE0_MAILBOX0_CLEAR: usize = 0xC0;
const SOURCE_CNTPNS: u32 = 1 << 1;
const SOURCE_MAILBOX0: u32 = 1 << 4;
const SOURCE_GPU: u32 = 1 << 8;

const LEGACY: Mmio = unsafe { Mmio::new(board::PERIPHERAL_BASE + 0xB200) };
const PENDING_1: usize = 0x04;
const PENDING_2: usize = 0x08;
const ENABLE_1: usize = 0x10;
const ENABLE_2: usize = 0x14;
const DISABLE_1: usize = 0x1C;
const DISABLE_2: usize = 0x20;
const DISABLE_BASIC: usize = 0x24;
const UART0_BIT: u32 = 1 << (57 - 32);
const AUX_BIT: u32 = 1 << 29;
const V3D_BIT: u32 = 1 << 10;

pub fn init() {
    LEGACY.write(DISABLE_1, u32::MAX);
    LEGACY.write(DISABLE_2, u32::MAX);
    LEGACY.write(DISABLE_BASIC, u32::MAX);
    LOCAL.write(CORE0_TIMER_CONTROL, 0);
}

pub fn init_core(core: usize) {
    LOCAL.write(CORE0_TIMER_CONTROL + 4 * core, SOURCE_CNTPNS);
}

pub fn enable(source: Source) {
    match source {
        Source::Timer => LOCAL.write(CORE0_TIMER_CONTROL, LOCAL.read(CORE0_TIMER_CONTROL) | SOURCE_CNTPNS),
        Source::Uart => LEGACY.write(ENABLE_2, UART0_BIT),
        Source::Wake => LOCAL.write(CORE0_MAILBOX_CONTROL, 1),
        Source::Bluetooth => LEGACY.write(ENABLE_1, AUX_BIT),
        Source::V3d => LEGACY.write(ENABLE_1, V3D_BIT),
    }
}

pub fn wake_main() {
    LOCAL.write(CORE0_MAILBOX0_SET, 1);
}

pub fn handle(mut dispatch: impl FnMut(Option<Source>)) {
    let pending = LOCAL.read(CORE0_IRQ_SOURCE);
    let mut handled = false;
    if pending & SOURCE_MAILBOX0 != 0 {
        LOCAL.write(CORE0_MAILBOX0_CLEAR, u32::MAX);
        dispatch(Some(Source::Wake));
        handled = true;
    }
    if pending & SOURCE_CNTPNS != 0 {
        dispatch(Some(Source::Timer));
        handled = true;
    }
    if pending & SOURCE_GPU != 0 && LEGACY.read(PENDING_2) & UART0_BIT != 0 {
        dispatch(Some(Source::Uart));
        handled = true;
    }
    if pending & SOURCE_GPU != 0 && LEGACY.read(PENDING_1) & AUX_BIT != 0 {
        dispatch(Some(Source::Bluetooth));
        handled = true;
    }
    if pending & SOURCE_GPU != 0 && LEGACY.read(PENDING_1) & V3D_BIT != 0 {
        dispatch(Some(Source::V3d));
        handled = true;
    }
    if !handled {
        dispatch(None);
    }
}
