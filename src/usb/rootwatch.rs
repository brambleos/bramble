use alloc::format;
use alloc::string::String;

pub const CCS: u32 = 1 << 0;
pub const OCA: u32 = 1 << 3;
pub const PR: u32 = 1 << 4;
pub const PP: u32 = 1 << 9;
pub const OCC: u32 = 1 << 20;
pub const CEC: u32 = 1 << 23;
const PLS_U0: u32 = 0;
const PLS_RX_DETECT: u32 = 5;
const PLS_INACTIVE: u32 = 6;
const PLS_COMPLIANCE: u32 = 10;
const WARM_FIRST_US: u64 = 1_000_000;
const WARM_MOST_US: u64 = 64_000_000;
pub const LINK_STATES: [&str; 16] = ["U0", "U1", "U2", "U3", "disabled", "RxDetect", "inactive", "polling", "recovery", "hot reset", "compliance", "test", "12", "13", "14", "resume"];

pub fn link(sc: u32) -> &'static str {
    LINK_STATES[((sc >> 5) & 0xF) as usize]
}

pub fn state(sc: u32) -> String {
    format!("{}, portsc {sc:08x}", link(sc))
}

pub fn dropped(sc: u32) -> &'static str {
    match (sc >> 5) & 0xF {
        4 | PLS_RX_DETECT => "nothing answers on the port (unplugged or switched off)",
        PLS_INACTIVE | PLS_COMPLIANCE => "the SuperSpeed link failed",
        _ => "the link went down",
    }
}

pub fn warm_delay_us(tries: u32) -> u64 {
    (WARM_FIRST_US << tries.saturating_sub(1).min(6)).min(WARM_MOST_US)
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Notes {
    pub warm: Option<(u32, u64)>,
    pub over_current: Option<bool>,
    pub repowered: bool,
    pub link_error: bool,
}

impl Notes {
    pub fn any(&self) -> bool {
        self.warm.is_some() || self.over_current.is_some() || self.repowered || self.link_error
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Port {
    warm_tries: u32,
    warm_next_us: u64,
    powered_off: bool,
}

pub enum Action {
    None,
    WarmReset,
    PowerOn,
}

impl Port {
    pub fn step(&mut self, sc: u32, usb3: bool, now_us: u64) -> (Notes, Action) {
        let mut notes = Notes { link_error: sc & CEC != 0, ..Notes::default() };
        if sc & OCC != 0 {
            notes.over_current = Some(sc & OCA != 0);
        }
        if sc & OCA != 0 {
            self.powered_off |= sc & PP == 0;
            return (notes, Action::None);
        }
        if self.powered_off && sc & PP == 0 {
            self.powered_off = false;
            notes.repowered = true;
            return (notes, Action::PowerOn);
        }
        self.powered_off = false;
        let pls = (sc >> 5) & 0xF;
        if usb3 && sc & CCS == 0 && sc & PR == 0 && matches!(pls, PLS_INACTIVE | PLS_COMPLIANCE) {
            if now_us < self.warm_next_us {
                return (notes, Action::None);
            }
            self.warm_tries += 1;
            let delay = warm_delay_us(self.warm_tries);
            self.warm_next_us = now_us + delay;
            notes.warm = Some((self.warm_tries, delay));
            return (notes, Action::WarmReset);
        }
        let settled = sc & CCS != 0 && pls == PLS_U0;
        let quiet = pls == PLS_RX_DETECT && self.warm_tries > 0 && now_us >= self.warm_next_us + WARM_MOST_US;
        if settled || quiet {
            self.warm_tries = 0;
            self.warm_next_us = 0;
        }
        (notes, Action::None)
    }
}
