pub const SIZE: usize = 16;

const RX_OWNED: u32 = 1 << 0;
const RX_WRAP: u32 = 1 << 1;
const RX_SOF: u32 = 1 << 14;
const RX_EOF: u32 = 1 << 15;
const RX_LEN: u32 = 0x1FFF;

const TX_USED: u32 = 1 << 31;
const TX_WRAP: u32 = 1 << 30;
const TX_RETRY_LIMIT: u32 = 1 << 29;
const TX_AXI_ERROR: u32 = 1 << 27;
const TX_LATE_COLLISION: u32 = 1 << 26;
const TX_CSUM_ERROR: u32 = 7 << 20;
const TX_LAST: u32 = 1 << 15;
const TX_LEN: u32 = 0x3FFF;

const MAN_CLAUSE22: u32 = 1 << 30;
const MAN_READ: u32 = 2 << 28;
const MAN_WRITE: u32 = 1 << 28;
const MAN_MUST: u32 = 2 << 16;

const CFG_SPEED100: u32 = 1 << 0;
const CFG_FULL_DUPLEX: u32 = 1 << 1;
const CFG_GIGABIT: u32 = 1 << 10;
const CFG_IGNORE_IPG_RX_ER: u32 = 1 << 30;
pub const CFG_SPEED_BITS: u32 = CFG_SPEED100 | CFG_FULL_DUPLEX | CFG_GIGABIT | CFG_IGNORE_IPG_RX_ER;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Rx {
    Empty,
    Frame(usize),
    Broken,
}

pub fn rx_word0(bus: u64, last: bool) -> u32 {
    (bus as u32 & !3) | if last { RX_WRAP } else { 0 }
}

pub fn rx_state(word0: u32, word1: u32) -> Rx {
    if word0 & RX_OWNED == 0 {
        return Rx::Empty;
    }
    if word1 & (RX_SOF | RX_EOF) != RX_SOF | RX_EOF {
        return Rx::Broken;
    }
    Rx::Frame((word1 & RX_LEN) as usize)
}

pub fn tx_idle(last: bool) -> u32 {
    TX_USED | if last { TX_WRAP } else { 0 }
}

pub fn tx_ready(len: usize, last: bool) -> u32 {
    (len as u32 & TX_LEN) | TX_LAST | if last { TX_WRAP } else { 0 }
}

pub fn tx_done(word1: u32) -> Option<bool> {
    (word1 & TX_USED != 0).then_some(word1 & (TX_RETRY_LIMIT | TX_AXI_ERROR | TX_LATE_COLLISION | TX_CSUM_ERROR) == 0)
}

pub fn mdio(phy: u8, reg: u8, write: Option<u16>) -> u32 {
    let op = if write.is_some() { MAN_WRITE } else { MAN_READ };
    MAN_CLAUSE22 | op | ((phy as u32) & 31) << 23 | ((reg as u32) & 31) << 18 | MAN_MUST | write.unwrap_or(0) as u32
}

pub fn speed_bits(mbps: u16, full: bool) -> u32 {
    let speed = match mbps {
        1000 => CFG_GIGABIT,
        100 => CFG_SPEED100,
        _ => 0,
    };
    speed | if full { CFG_FULL_DUPLEX } else { CFG_IGNORE_IPG_RX_ER }
}

pub fn bus_width_bits(dcfg1: u32) -> Option<u32> {
    match (dcfg1 >> 25) & 7 {
        1 => Some(0),
        2 => Some(1),
        4 => Some(2),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Ring {
    size: usize,
    head: usize,
    tail: usize,
    busy: usize,
}

impl Ring {
    pub const fn new(size: usize) -> Self {
        Self { size, head: 0, tail: 0, busy: 0 }
    }

    pub fn size(&self) -> usize {
        self.size
    }

    pub fn busy(&self) -> usize {
        self.busy
    }

    pub fn free(&self) -> usize {
        self.size.saturating_sub(1 + self.busy)
    }

    pub fn claim(&mut self) -> Option<usize> {
        if self.free() == 0 {
            return None;
        }
        let at = self.head;
        self.head = self.step(at);
        self.busy += 1;
        Some(at)
    }

    pub fn oldest(&self) -> Option<usize> {
        (self.busy > 0).then_some(self.tail)
    }

    pub fn retire(&mut self) {
        if self.busy > 0 {
            self.tail = self.step(self.tail);
            self.busy -= 1;
        }
    }

    pub fn step(&self, at: usize) -> usize {
        if at + 1 >= self.size { 0 } else { at + 1 }
    }

    pub fn reset(&mut self) {
        self.head = 0;
        self.tail = 0;
        self.busy = 0;
    }
}
