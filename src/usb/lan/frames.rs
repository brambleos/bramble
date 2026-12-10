#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Chip {
    Lan95,
    Lan78,
}

const LAN95_FILTER_FAIL: u32 = 1 << 30;
const LAN95_ERROR: u32 = 1 << 15;
const LAN95_FCS: usize = 4;
const LAN95_FIRST: u32 = 1 << 13;
const LAN95_LAST: u32 = 1 << 12;
const LAN95_LEN: u32 = 0x7FF;

const LAN78_ERROR: u32 = 1 << 22;
const LAN78_INSERT_FCS: u32 = 1 << 22;
const LAN78_LEN: u32 = 0x3FFF;

pub const TX_HEADER: usize = 8;
pub const FRAME_MIN: usize = 14;
pub const FRAME_MAX: usize = 1514;

impl Chip {
    pub fn rx_header(self) -> usize {
        match self {
            Chip::Lan95 => 4,
            Chip::Lan78 => 10,
        }
    }

    fn rx_trailer(self) -> usize {
        match self {
            Chip::Lan95 => LAN95_FCS,
            Chip::Lan78 => 0,
        }
    }

    fn rx_status(self, word: u32) -> (usize, bool) {
        match self {
            Chip::Lan95 => (((word >> 16) & 0x3FFF) as usize, word & (LAN95_ERROR | LAN95_FILTER_FAIL) != 0),
            Chip::Lan78 => ((word & LAN78_LEN) as usize, word & LAN78_ERROR != 0),
        }
    }

    pub fn tx_words(self, len: usize) -> (u32, u32) {
        let len = len as u32;
        match self {
            Chip::Lan95 => (LAN95_FIRST | LAN95_LAST | (len & LAN95_LEN), len & LAN95_LEN),
            Chip::Lan78 => (LAN78_INSERT_FCS | (len & LAN78_LEN), 0),
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Unpacked {
    pub good: u32,
    pub bad: u32,
    pub torn: bool,
}

pub fn unpack(chip: Chip, buf: &[u8], mut each: impl FnMut(&[u8])) -> Unpacked {
    let mut out = Unpacked::default();
    let mut at = 0;
    let head = chip.rx_header();
    while at + head <= buf.len() {
        let word = u32::from_le_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]]);
        let (len, error) = chip.rx_status(word);
        let start = at + head;
        if len == 0 || start + len > buf.len() {
            out.torn = true;
            break;
        }
        let keep = len.saturating_sub(chip.rx_trailer());
        if error || keep < FRAME_MIN {
            out.bad += 1;
        } else {
            each(&buf[start..start + keep]);
            out.good += 1;
        }
        at = (start + len).next_multiple_of(4);
    }
    out
}

pub fn pack(chip: Chip, out: &mut [u8], at: usize, frame: &[u8]) -> Option<usize> {
    if frame.is_empty() || frame.len() > FRAME_MAX || !at.is_multiple_of(4) {
        return None;
    }
    let end = at + TX_HEADER + frame.len();
    let next = end.next_multiple_of(4);
    if next > out.len() {
        return None;
    }
    let (a, b) = chip.tx_words(frame.len());
    out[at..at + 4].copy_from_slice(&a.to_le_bytes());
    out[at + 4..at + 8].copy_from_slice(&b.to_le_bytes());
    out[at + TX_HEADER..end].copy_from_slice(frame);
    out[end..next].fill(0);
    Some(next)
}

pub fn burst_units(speed_packet: usize, room: usize) -> u32 {
    (room / speed_packet.max(1)).min(255) as u32
}
