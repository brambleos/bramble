pub trait Regs {
    fn read(&self, off: usize) -> u32;
    fn write(&self, off: usize, value: u32);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dev {
    Lcd,
    Touch,
}

#[cfg(any(feature = "pi3", feature = "pi4", feature = "pi5", not(target_os = "none")))]
pub const SPINS: u32 = 2_000_000;

#[cfg(any(feature = "pi5", not(target_os = "none")))]
pub mod dw {
    pub const CTRLR0: usize = 0x00;
    pub const SSIENR: usize = 0x08;
    pub const SER: usize = 0x10;
    pub const BAUDR: usize = 0x14;
    pub const TXFLR: usize = 0x20;
    pub const RXFLR: usize = 0x24;
    pub const SR: usize = 0x28;
    pub const IMR: usize = 0x2C;
    pub const DMACR: usize = 0x4C;
    pub const IDR: usize = 0x58;
    pub const VERSION: usize = 0x5C;
    pub const DR: usize = 0x60;
    pub const SR_BUSY: u32 = 1 << 0;
    pub const SR_TFNF: u32 = 1 << 1;
    pub const SR_TFE: u32 = 1 << 2;
    pub const SR_RFNE: u32 = 1 << 3;
    pub const TMOD_TR: u32 = 0 << 8;
    pub const TMOD_TO: u32 = 1 << 8;
    pub const FIFO: u32 = 16;

    pub fn ctrlr0(bits: u32, tmod: u32) -> u32 {
        let dfs = bits - 1;
        tmod | (dfs << 16) | (dfs & 0xF)
    }

    pub fn baud(clk_hz: u32, hz: u32) -> u32 {
        let d = clk_hz.div_ceil(hz.max(1)).max(2);
        (d + (d & 1)).min(0xFFFE)
    }
}

#[cfg(any(feature = "pi3", feature = "pi4", not(target_os = "none")))]
pub mod bcm {
    pub const CS: usize = 0x00;
    pub const FIFO: usize = 0x04;
    pub const CLK: usize = 0x08;
    pub const CS_CLEAR: u32 = 3 << 4;
    pub const CS_TA: u32 = 1 << 7;
    pub const CS_DONE: u32 = 1 << 16;
    pub const CS_RXD: u32 = 1 << 17;
    pub const CS_TXD: u32 = 1 << 18;

    pub fn cdiv(core_hz: u32, hz: u32) -> u32 {
        let d = core_hz.div_ceil(hz.max(1)).max(2);
        (d + (d & 1)).min(0xFFFE)
    }
}

#[cfg(any(feature = "pi5", not(target_os = "none")))]
pub struct DwSsi<R: Regs> {
    pub r: R,
    pub clk_hz: u32,
    pub lcd_div: u32,
    pub touch_div: u32,
    pub mode: Option<Dev>,
}

#[cfg(any(feature = "pi5", not(target_os = "none")))]
impl<R: Regs> DwSsi<R> {
    pub fn new(r: R, clk_hz: u32, lcd_hz: u32, touch_hz: u32) -> Self {
        DwSsi { r, clk_hz, lcd_div: dw::baud(clk_hz, lcd_hz), touch_div: dw::baud(clk_hz, touch_hz), mode: None }
    }

    pub fn reset(&mut self) -> u32 {
        self.r.write(dw::SSIENR, 0);
        self.r.write(dw::IMR, 0);
        self.r.write(dw::DMACR, 0);
        self.r.write(dw::SER, 0);
        self.mode = None;
        self.r.read(dw::VERSION)
    }

    pub fn select(&mut self, dev: Dev) {
        if self.mode == Some(dev) {
            return;
        }
        self.r.write(dw::SSIENR, 0);
        let (c, d) = match dev {
            Dev::Lcd => (dw::ctrlr0(16, dw::TMOD_TO), self.lcd_div),
            Dev::Touch => (dw::ctrlr0(8, dw::TMOD_TR), self.touch_div),
        };
        self.r.write(dw::CTRLR0, c);
        self.r.write(dw::BAUDR, d);
        self.r.write(dw::SER, 1);
        self.r.write(dw::SSIENR, 1);
        self.mode = Some(dev);
    }

    pub fn idle(&self) -> bool {
        for _ in 0..SPINS {
            let sr = self.r.read(dw::SR);
            if sr & dw::SR_TFE != 0 && sr & dw::SR_BUSY == 0 {
                return true;
            }
        }
        false
    }

    pub fn send16(&mut self, words: impl Iterator<Item = u16>) -> bool {
        self.fill(words) && self.idle()
    }

    pub fn fill(&mut self, words: impl Iterator<Item = u16>) -> bool {
        self.select(Dev::Lcd);
        let mut room = 0u32;
        for w in words {
            if room == 0 {
                let mut spins = 0;
                loop {
                    room = dw::FIFO.saturating_sub(self.r.read(dw::TXFLR));
                    if room > 0 {
                        break;
                    }
                    spins += 1;
                    if spins > SPINS {
                        return false;
                    }
                }
            }
            self.r.write(dw::DR, w as u32);
            room -= 1;
        }
        true
    }

    pub fn xfer8(&mut self, tx: &[u8], rx: &mut [u8]) -> bool {
        self.select(Dev::Touch);
        while self.r.read(dw::RXFLR) > 0 {
            self.r.read(dw::DR);
        }
        let (mut sent, mut got) = (0, 0);
        let mut spins = 0u32;
        while got < tx.len() {
            if sent < tx.len() && sent - got < dw::FIFO as usize / 2 && self.r.read(dw::SR) & dw::SR_TFNF != 0 {
                self.r.write(dw::DR, tx[sent] as u32);
                sent += 1;
                continue;
            }
            if self.r.read(dw::SR) & dw::SR_RFNE != 0 {
                let v = self.r.read(dw::DR) as u8;
                if let Some(slot) = rx.get_mut(got) {
                    *slot = v;
                }
                got += 1;
                spins = 0;
                continue;
            }
            spins += 1;
            if spins > SPINS {
                return false;
            }
        }
        self.idle()
    }

    pub fn set_lcd_hz(&mut self, hz: u32) -> u32 {
        self.lcd_div = dw::baud(self.clk_hz, hz);
        self.mode = None;
        self.clk_hz / self.lcd_div
    }
}

#[cfg(any(feature = "pi3", feature = "pi4", not(target_os = "none")))]
pub struct Bcm<R: Regs> {
    pub r: R,
    pub core_hz: u32,
    pub lcd_div: u32,
    pub touch_div: u32,
}

#[cfg(any(feature = "pi3", feature = "pi4", not(target_os = "none")))]
impl<R: Regs> Bcm<R> {
    pub fn new(r: R, core_hz: u32, lcd_hz: u32, touch_hz: u32) -> Self {
        Bcm { r, core_hz, lcd_div: bcm::cdiv(core_hz, lcd_hz), touch_div: bcm::cdiv(core_hz, touch_hz) }
    }

    pub fn reset(&mut self) -> u32 {
        self.r.write(bcm::CS, bcm::CS_CLEAR);
        self.r.read(bcm::CS)
    }

    fn begin(&self, dev: Dev) {
        let (cs, div) = match dev {
            Dev::Lcd => (0, self.lcd_div),
            Dev::Touch => (1, self.touch_div),
        };
        self.r.write(bcm::CLK, div);
        self.r.write(bcm::CS, cs | bcm::CS_CLEAR);
        self.r.write(bcm::CS, cs | bcm::CS_TA);
    }

    fn end(&self, ok: bool) -> bool {
        let mut done = ok;
        if ok {
            done = false;
            for _ in 0..SPINS {
                let cs = self.r.read(bcm::CS);
                if cs & bcm::CS_RXD != 0 {
                    self.r.read(bcm::FIFO);
                    continue;
                }
                if cs & bcm::CS_DONE != 0 {
                    done = true;
                    break;
                }
            }
        }
        self.r.write(bcm::CS, bcm::CS_CLEAR);
        done
    }

    pub fn send16(&mut self, words: impl Iterator<Item = u16>) -> bool {
        self.start_lcd();
        let ok = self.fill(words);
        self.end(ok)
    }

    pub fn start_lcd(&mut self) {
        self.begin(Dev::Lcd);
    }

    pub fn finish(&mut self) -> bool {
        self.end(true)
    }

    pub fn fill(&mut self, words: impl Iterator<Item = u16>) -> bool {
        for w in words {
            for b in [(w >> 8) as u8, w as u8] {
                let mut spins = 0u32;
                loop {
                    let cs = self.r.read(bcm::CS);
                    if cs & bcm::CS_RXD != 0 {
                        self.r.read(bcm::FIFO);
                    }
                    if cs & bcm::CS_TXD != 0 {
                        break;
                    }
                    spins += 1;
                    if spins > SPINS {
                        return false;
                    }
                }
                self.r.write(bcm::FIFO, b as u32);
            }
        }
        true
    }

    pub fn xfer8(&mut self, tx: &[u8], rx: &mut [u8]) -> bool {
        self.begin(Dev::Touch);
        let (mut sent, mut got) = (0, 0);
        let mut spins = 0u32;
        while got < tx.len() {
            let cs = self.r.read(bcm::CS);
            if sent < tx.len() && sent - got < 32 && cs & bcm::CS_TXD != 0 {
                self.r.write(bcm::FIFO, tx[sent] as u32);
                sent += 1;
                continue;
            }
            if cs & bcm::CS_RXD != 0 {
                let v = self.r.read(bcm::FIFO) as u8;
                if let Some(slot) = rx.get_mut(got) {
                    *slot = v;
                }
                got += 1;
                spins = 0;
                continue;
            }
            spins += 1;
            if spins > SPINS {
                return self.end(false);
            }
        }
        self.end(true)
    }

    pub fn set_lcd_hz(&mut self, hz: u32) -> u32 {
        self.lcd_div = bcm::cdiv(self.core_hz, hz);
        self.core_hz / self.lcd_div
    }
}
