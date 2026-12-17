use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;

#[cfg(feature = "pi3")]
mod board {
    use alloc::vec::Vec;
    use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

    use crate::board::{GPIO_BASE, PERIPHERAL_BASE};
    use crate::mmio::Mmio;
    use crate::{cpu, irq, mailbox};

    pub const CHIP: &str = "BCM43438";
    pub const PATCH: &str = "BCM43430A1.hcd";
    pub const PORT: &str = "the mini UART (GPIO 30-33)";
    pub const FIFO: usize = 8;
    pub const IRQ: bool = true;

    const AUX: usize = PERIPHERAL_BASE + 0x21_5000;
    const ENABLES: usize = 0x04;
    const IO: usize = 0x40;
    const IER: usize = 0x44;
    const IIR: usize = 0x48;
    const LCR: usize = 0x4C;
    const MCR: usize = 0x50;
    const LSR: usize = 0x54;
    const CNTL: usize = 0x60;
    const BAUD: usize = 0x68;
    const LSR_DATA: u32 = 1 << 0;
    const LSR_ROOM: u32 = 1 << 5;
    const LSR_IDLE: u32 = 1 << 6;
    const CNTL_ON: u32 = 0b0011;
    const CNTL_RTS: u32 = 1 << 2;
    const CNTL_CTS: u32 = 1 << 3;
    const IER_RX: u32 = 0b1101;
    const CLOCK_CORE: u32 = 4;
    const DEFAULT_CORE: u32 = 250_000_000;
    const RATE: u32 = 115_200;
    #[cfg(not(feature = "qemu"))]
    const BT_ON: u32 = 128;
    #[cfg(not(feature = "qemu"))]
    const TAG_SET_GPIO_STATE: u32 = 0x0003_8041;
    #[cfg(not(feature = "qemu"))]
    const TAG_GET_GPIO_STATE: u32 = 0x0003_0041;
    #[cfg(not(feature = "qemu"))]
    const TAG_GET_GPIO_CONFIG: u32 = 0x0003_0043;
    #[cfg(not(feature = "qemu"))]
    const TAG_SET_GPIO_CONFIG: u32 = 0x0003_8043;

    const RX_LEN: usize = 4096;
    static RX: [AtomicU8; RX_LEN] = [const { AtomicU8::new(0) }; RX_LEN];
    static RX_HEAD: AtomicUsize = AtomicUsize::new(0);
    static RX_TAIL: AtomicUsize = AtomicUsize::new(0);
    static LOST: AtomicUsize = AtomicUsize::new(0);

    fn aux() -> Mmio {
        unsafe { Mmio::new(AUX) }
    }

    #[cfg(not(feature = "qemu"))]
    fn status(tag: u32, values: &[u32], words: usize) -> Option<[u32; 6]> {
        let mut request = mailbox::Request::new();
        let at = request.tag(tag, values, words);
        request.send().ok()?;
        #[cfg(feature = "pi3")]
        if request.answered(at).is_none() {
            request = mailbox::Request::new();
            request.tag(tag, values, words);
            request.send_uncached().ok()?;
        }
        let mut out = [0; 6];
        for (i, v) in out.iter_mut().enumerate().take(words) {
            *v = request.value(at, i)?;
        }
        Some(out)
    }

    #[cfg(not(feature = "qemu"))]
    pub fn power(on: bool) -> Result<(), &'static str> {
        let polarity = status(TAG_GET_GPIO_CONFIG, &[BT_ON], 5).filter(|c| c[0] == 0).map_or(0, |c| c[2]);
        let made = matches!(status(TAG_SET_GPIO_CONFIG, &[BT_ON, 1, polarity, 0, 0, on as u32], 6), Some(r) if r[0] == 0);
        let set = matches!(status(TAG_SET_GPIO_STATE, &[BT_ON, on as u32], 2), Some(r) if r[0] == 0);
        if set || status(TAG_GET_GPIO_STATE, &[BT_ON], 2).is_some_and(|s| s[0] == 0 && (s[1] != 0) == on) {
            return Ok(());
        }
        Err(if made { "the firmware would not switch BT_ON (expander GPIO 0)" } else { "the firmware would not make BT_ON (expander GPIO 0) an output" })
    }

    #[cfg(feature = "qemu")]
    pub fn power(_on: bool) -> Result<(), &'static str> {
        Ok(())
    }

    fn route_pins() {
        let gpio = unsafe { Mmio::new(GPIO_BASE) };
        const ALT5: u32 = 0b010;
        let mut sel = gpio.read(0x0C);
        for pin in 30..=33 {
            sel = (sel & !(7 << ((pin - 30) * 3))) | ALT5 << ((pin - 30) * 3);
        }
        gpio.write(0x0C, sel);
        for (pull, clk, bits) in [(2, 0x98, 1 << 30), (0, 0x98, 1 << 31), (0, 0x9C, 1 << 0), (2, 0x9C, 1 << 1)] {
            gpio.write(0x94, pull);
            crate::timer::delay_us(5);
            gpio.write(clk, bits);
            crate::timer::delay_us(5);
            gpio.write(0x94, 0);
            gpio.write(clk, 0);
        }
    }

    pub fn setup(flow: bool) -> &'static str {
        route_pins();
        let u = aux();
        u.write(ENABLES, u.read(ENABLES) | 1);
        u.write(CNTL, 0);
        u.write(IER, 0);
        u.write(LCR, 3);
        u.write(MCR, 0);
        u.write(IIR, 0xC6);
        let clock = mailbox::clock_rate(CLOCK_CORE).filter(|&c| c > 0).unwrap_or(DEFAULT_CORE);
        u.write(BAUD, (clock + 4 * RATE) / (8 * RATE) - 1);
        u.write(CNTL, CNTL_ON | if flow { CNTL_RTS | CNTL_CTS } else { CNTL_RTS });
        u.write(IER, IER_RX);
        irq::enable(irq::Source::Bluetooth);
        if flow { "RTS/CTS flow control" } else { "RTS flow control only" }
    }

    pub fn on_irq() {
        let u = aux();
        while u.read(LSR) & LSR_DATA != 0 {
            let b = u.read(IO) as u8;
            let head = RX_HEAD.load(Ordering::Relaxed);
            let next = (head + 1) % RX_LEN;
            if next == RX_TAIL.load(Ordering::Acquire) {
                LOST.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            RX[head].store(b, Ordering::Relaxed);
            RX_HEAD.store(next, Ordering::Release);
        }
    }

    pub fn has_input() -> bool {
        RX_TAIL.load(Ordering::Relaxed) != RX_HEAD.load(Ordering::Acquire)
    }

    pub fn read(out: &mut Vec<u8>) -> usize {
        let daif = cpu::irq_save();
        on_irq();
        cpu::irq_restore(daif);
        let mut tail = RX_TAIL.load(Ordering::Relaxed);
        while tail != RX_HEAD.load(Ordering::Acquire) {
            out.push(RX[tail].load(Ordering::Relaxed));
            tail = (tail + 1) % RX_LEN;
        }
        RX_TAIL.store(tail, Ordering::Release);
        LOST.swap(0, Ordering::Relaxed)
    }

    pub fn room() -> usize {
        let lsr = aux().read(LSR);
        if lsr & LSR_IDLE != 0 {
            FIFO
        } else if lsr & LSR_ROOM != 0 {
            1
        } else {
            0
        }
    }

    pub fn put(b: u8) {
        aux().write(IO, b as u32);
    }

    pub fn reachable() -> bool {
        true
    }

    pub fn fits() -> Result<(), &'static str> {
        match mailbox::board_revision().map(|r| r >> 4 & 0xff) {
            Some(0x0d | 0x0e) => Err("no Bluetooth driver for the Pi 3B+ and 3A+ yet"),
            _ => Ok(()),
        }
    }
}

#[cfg(feature = "pi5")]
mod board {
    use alloc::vec::Vec;

    use crate::mmio::Mmio;

    pub const CHIP: &str = "CYW43455";
    pub const PATCH: &str = "BCM4345C0.hcd";
    pub const PORT: &str = "the BCM2712 Bluetooth UART (uarta, GPIO 24-27)";
    pub const FIFO: usize = 16;
    pub const IRQ: bool = false;

    const UART: usize = 0x10_7D50_C000;
    const PINCTRL: usize = 0x10_7D50_4100;
    const GIO: usize = 0x10_7D50_8500;
    const BT_ON: u32 = 29;
    const THR: usize = 0x00;
    const DLL: usize = 0x00;
    const DLM: usize = 0x04;
    const IER: usize = 0x04;
    const FCR: usize = 0x08;
    const LCR: usize = 0x0C;
    const MCR: usize = 0x10;
    const LSR: usize = 0x14;
    const LSR_DATA: u32 = 1 << 0;
    const LSR_OVERRUN: u32 = 1 << 1;
    const LSR_EMPTY: u32 = 1 << 5;
    const LCR_DLAB: u32 = 1 << 7;
    const MCR_RTS: u32 = 1 << 1;
    const MCR_AFE: u32 = 1 << 5;
    const RATE: u32 = 115_200;
    const CLOCKS: [u32; 10] = [96_000_000, 81_000_000, 9_216_000, 48_000_000, 54_000_000, 108_000_000, 64_000_000, 27_000_000, 24_000_000, 50_000_000];
    const PINS: [([u32; 5], [u32; 5], u32); 4] = [([3, 0, 3, 9, 1], [2, 0, 4, 5, 6], 0), ([3, 1, 4, 9, 2], [2, 1, 4, 5, 7], 2), ([3, 2, 4, 9, 3], [2, 2, 4, 5, 8], 0), ([3, 3, 4, 9, 4], [2, 3, 4, 5, 9], 2)];
    const BT_ON_PIN: ([u32; 5], [u32; 5]) = ([3, 5, 0, 9, 6], [2, 5, 0, 5, 11]);

    fn uart() -> Mmio {
        unsafe { Mmio::new(UART) }
    }

    fn field(base: usize, reg: u32, shift: u32, width: u32, value: u32) {
        let m = unsafe { Mmio::new(base) };
        let mask = ((1 << width) - 1) << shift;
        let off = reg as usize * 4;
        m.write(off, (m.read(off) & !mask) | (value << shift & mask));
    }

    fn pin(regs: [u32; 5], pull: u32) {
        let [mux, mux_bit, fsel, pull_reg, pull_bit] = regs;
        field(PINCTRL, mux, mux_bit * 4, 4, fsel);
        field(PINCTRL, pull_reg, pull_bit * 2, 2, pull);
    }

    pub fn fits() -> Result<(), &'static str> {
        Ok(())
    }

    pub fn reachable() -> bool {
        [UART, PINCTRL, GIO].iter().all(|&a| !crate::exception::probe_faults(a as u64, false))
    }

    pub fn power(on: bool) -> Result<(), &'static str> {
        let d0 = crate::board::bcm2712_d0();
        pin(if d0 { BT_ON_PIN.1 } else { BT_ON_PIN.0 }, 0);
        let gio = unsafe { Mmio::new(GIO) };
        gio.write(0x08, gio.read(0x08) & !(1 << BT_ON));
        let data = gio.read(0x04) & !(1 << BT_ON);
        gio.write(0x04, data | (on as u32) << BT_ON);
        Ok(())
    }

    fn divisor() -> u32 {
        let u = uart();
        let lcr = u.read(LCR);
        u.write(LCR, lcr | LCR_DLAB);
        let d = (u.read(DLL) & 0xFF) | (u.read(DLM) & 0xFF) << 8;
        u.write(LCR, lcr & !LCR_DLAB);
        d
    }

    pub fn setup(attempt: usize) -> Option<u32> {
        let found = divisor();
        let clock = match attempt {
            0 if found != 0 => None,
            n => Some(*CLOCKS.get(n - (found != 0) as usize)?),
        };
        let d0 = crate::board::bcm2712_d0();
        for (c0, d0_regs, pull) in PINS {
            pin(if d0 { d0_regs } else { c0 }, pull);
        }
        let u = uart();
        u.write(IER, 0);
        let div = clock.map_or(found, |c| (c + 8 * RATE) / (16 * RATE)).max(1);
        u.write(LCR, LCR_DLAB | 3);
        u.write(DLL, div & 0xFF);
        u.write(DLM, div >> 8 & 0xFF);
        u.write(LCR, 3);
        u.write(FCR, 0x07);
        u.write(MCR, MCR_RTS | MCR_AFE);
        while u.read(LSR) & LSR_DATA != 0 {
            let _ = u.read(THR);
        }
        Some(clock.unwrap_or(0))
    }

    pub fn has_input() -> bool {
        uart().read(LSR) & LSR_DATA != 0
    }

    pub fn read(out: &mut Vec<u8>) -> usize {
        let u = uart();
        let mut lost = 0;
        loop {
            let lsr = u.read(LSR);
            if lsr & LSR_OVERRUN != 0 {
                lost += 1;
            }
            if lsr & LSR_DATA == 0 {
                return lost;
            }
            out.push(u.read(THR) as u8);
        }
    }

    pub fn room() -> usize {
        if uart().read(LSR) & LSR_EMPTY != 0 { FIFO } else { 0 }
    }

    pub fn put(b: u8) {
        uart().write(THR, b as u32);
    }
}

pub use board::{CHIP, PATCH, PORT};

pub const SETTLE_US: u64 = 150_000;

#[cfg(feature = "pi3")]
pub use board::on_irq;

pub fn has_input() -> bool {
    board::has_input()
}

pub struct Port {
    tx: VecDeque<u8>,
    attempt: usize,
    pub lost: usize,
}

pub fn open() -> Result<Port, &'static str> {
    board::fits()?;
    if !board::reachable() {
        return Err("the Bluetooth UART registers do not answer");
    }
    let _ = board::power(false);
    crate::timer::delay_ms(10);
    board::power(true)?;
    let mut port = Port { tx: VecDeque::new(), attempt: 0, lost: 0 };
    port.configure().ok_or("the Bluetooth UART could not be set up")?;
    Ok(port)
}

impl Port {
    #[cfg(feature = "pi3")]
    fn configure(&mut self) -> Option<String> {
        Some(String::from(board::setup(self.attempt == 0)))
    }

    #[cfg(feature = "pi5")]
    fn configure(&mut self) -> Option<String> {
        match board::setup(self.attempt)? {
            0 => Some(String::from("the divisor the firmware left")),
            hz => Some(alloc::format!("a {hz} Hz UART clock")),
        }
    }

    pub fn retry(&mut self) -> Option<String> {
        if board::IRQ && self.attempt > 0 {
            return None;
        }
        self.attempt += 1;
        self.tx.clear();
        let mut junk = Vec::new();
        board::read(&mut junk);
        self.configure()
    }

    pub fn write(&mut self, data: &[u8]) {
        self.tx.extend(data);
        self.pump();
    }

    pub fn pump(&mut self) {
        while !self.tx.is_empty() {
            let room = board::room();
            if room == 0 {
                return;
            }
            for _ in 0..room {
                let Some(b) = self.tx.pop_front() else { return };
                board::put(b);
            }
        }
    }

    pub fn busy(&self) -> bool {
        !self.tx.is_empty()
    }

    pub fn read(&mut self, out: &mut Vec<u8>) {
        self.lost += board::read(out);
    }

    pub fn polled(&self) -> bool {
        !board::IRQ
    }
}
