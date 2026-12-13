//! The minimal `Regs` frame the `user_regs` layer reads, matching the
//! contract in docs/userspace-x86.md. The kernel's full frame carries more
//! (the fpcr, fpsr, far and the pad words); the layer only touches these.
pub struct Regs {
    pub x: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    pub spsr: u64,
    pub fpcr: u64,
    pub fpsr: u64,
    pub esr: u64,
    pub far: u64,
    pub q: [u128; 32],
}

impl Regs {
    pub fn empty() -> Self {
        Self {
            x: [0; 31],
            sp: 0,
            pc: 0,
            spsr: 0,
            fpcr: 0,
            fpsr: 0,
            esr: 0,
            far: 0,
            q: [0; 32],
        }
    }
}

impl Default for Regs {
    fn default() -> Self {
        Self::empty()
    }
}
