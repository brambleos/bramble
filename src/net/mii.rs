pub const BMCR: u8 = 0;
pub const BMSR: u8 = 1;
pub const ID1: u8 = 2;
pub const ID2: u8 = 3;
pub const ANAR: u8 = 4;
pub const ANLPAR: u8 = 5;
pub const GCTRL: u8 = 9;
pub const GSTAT: u8 = 10;
pub const ESTAT: u8 = 15;

pub const BMCR_RESET: u16 = 1 << 15;
pub const BMCR_AN_ENABLE: u16 = 1 << 12;
pub const BMCR_AN_RESTART: u16 = 1 << 9;

pub const BMSR_LINK: u16 = 1 << 2;
pub const BMSR_AN_DONE: u16 = 1 << 5;
pub const BMSR_EXTENDED: u16 = 1 << 8;

const BMSR_10_HALF: u16 = 1 << 11;
const BMSR_10_FULL: u16 = 1 << 12;
const BMSR_100_HALF: u16 = 1 << 13;
const BMSR_100_FULL: u16 = 1 << 14;

const SELECTOR_8023: u16 = 0x0001;
const AN_10_HALF: u16 = 1 << 5;
const AN_10_FULL: u16 = 1 << 6;
const AN_100_HALF: u16 = 1 << 7;
const AN_100_FULL: u16 = 1 << 8;

const ESTAT_1000_HALF: u16 = 1 << 12;
const ESTAT_1000_FULL: u16 = 1 << 13;
const GCTRL_1000_HALF: u16 = 1 << 8;
const GCTRL_1000_FULL: u16 = 1 << 9;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Link {
    pub mbps: u16,
    pub full: bool,
}

pub fn id(id1: u16, id2: u16) -> Option<u32> {
    let v = (id1 as u32) << 16 | id2 as u32;
    (v != 0 && v != u32::MAX && id1 != 0xFFFF).then_some(v)
}

pub fn advertise(bmsr: u16, estat: u16) -> (u16, u16) {
    let mut anar = SELECTOR_8023;
    for (have, bit) in [(BMSR_10_HALF, AN_10_HALF), (BMSR_10_FULL, AN_10_FULL), (BMSR_100_HALF, AN_100_HALF), (BMSR_100_FULL, AN_100_FULL)] {
        if bmsr & have != 0 {
            anar |= bit;
        }
    }
    let mut gctrl = 0;
    if bmsr & BMSR_EXTENDED != 0 {
        if estat & ESTAT_1000_FULL != 0 {
            gctrl |= GCTRL_1000_FULL;
        }
        if estat & ESTAT_1000_HALF != 0 {
            gctrl |= GCTRL_1000_HALF;
        }
    }
    (anar, gctrl)
}

pub fn resolve(anar: u16, anlpar: u16, gctrl: u16, gstat: u16) -> Option<Link> {
    let giga = gctrl & (gstat >> 2);
    if giga & GCTRL_1000_FULL != 0 {
        return Some(Link { mbps: 1000, full: true });
    }
    if giga & GCTRL_1000_HALF != 0 {
        return Some(Link { mbps: 1000, full: false });
    }
    let common = anar & anlpar;
    [(AN_100_FULL, 100, true), (AN_100_HALF, 100, false), (AN_10_FULL, 10, true), (AN_10_HALF, 10, false)]
        .iter()
        .find(|(bit, _, _)| common & bit != 0)
        .map(|&(_, mbps, full)| Link { mbps, full })
}

pub fn parallel(anlpar: u16) -> Link {
    Link { mbps: if anlpar & (AN_100_HALF | AN_100_FULL) != 0 { 100 } else { 10 }, full: false }
}
