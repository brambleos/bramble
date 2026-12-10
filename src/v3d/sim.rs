use core::sync::atomic::{AtomicU32, Ordering};

use super::{BFC, CT0EA, CT1EA, INT_FRDONE, INTCTL, RFC};

pub const IDENT: [u32; 3] = [0x0244_3356, 0x0000_2431, 0];

static REGS: [AtomicU32; 0x400] = [const { AtomicU32::new(0) }; 0x400];

#[derive(Clone, Copy)]
pub struct Regs;

impl Regs {
    pub fn read(&self, offset: usize) -> u32 {
        REGS[offset / 4].load(Ordering::Relaxed)
    }

    pub fn write(&self, offset: usize, value: u32) {
        let reg = &REGS[offset / 4];
        match offset {
            INTCTL => {
                reg.fetch_and(!value, Ordering::Relaxed);
            }
            BFC | RFC => {
                if value & 1 != 0 {
                    reg.store(0, Ordering::Relaxed);
                }
            }
            CT0EA => {
                reg.store(value, Ordering::Relaxed);
                REGS[BFC / 4].fetch_add(1, Ordering::Relaxed);
            }
            CT1EA => {
                reg.store(value, Ordering::Relaxed);
                REGS[RFC / 4].fetch_add(1, Ordering::Relaxed);
                REGS[INTCTL / 4].fetch_or(INT_FRDONE, Ordering::Relaxed);
            }
            _ => reg.store(value, Ordering::Relaxed),
        }
    }
}
