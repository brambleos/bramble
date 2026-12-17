use crate::syscall::{EFAULT, EINVAL, ENOMEM, EPERM};
use crate::task::Task;

const STACK_T: u64 = 24;
const SS_ONSTACK: u32 = 1;
const SS_DISABLE: u32 = 2;
const SS_AUTODISARM: u32 = 1 << 31;
// The smallest signal stack a program may name, as its C library gives it. The
// arm64 signal frame carries 4 KiB of room for registers to come.
#[cfg(target_arch = "aarch64")]
const MINSIGSTKSZ: u64 = 5120;
#[cfg(target_arch = "x86_64")]
const MINSIGSTKSZ: u64 = 2048;
const SA_ONSTACK: u64 = 0x0800_0000;

#[derive(Clone, Copy, Default)]
pub(super) struct Alt {
    sp: u64,
    size: u64,
    autodisarm: bool,
}

impl Alt {
    fn on(&self, sp: u64) -> bool {
        self.size != 0 && sp > self.sp && sp - self.sp <= self.size
    }

    fn record(&self, sp: u64) -> [u8; STACK_T as usize] {
        let mut b = [0; STACK_T as usize];
        let flags = if self.size == 0 {
            SS_DISABLE
        } else if self.on(sp) {
            SS_ONSTACK
        } else {
            0
        } | if self.autodisarm { SS_AUTODISARM } else { 0 };
        b[..8].copy_from_slice(&self.sp.to_le_bytes());
        b[8..12].copy_from_slice(&flags.to_le_bytes());
        b[16..24].copy_from_slice(&self.size.to_le_bytes());
        b
    }

    fn parse(b: &[u8]) -> Result<Alt, i64> {
        let sp = u64::from_le_bytes(b[..8].try_into().unwrap());
        let flags = u32::from_le_bytes(b[8..12].try_into().unwrap());
        let size = u64::from_le_bytes(b[16..24].try_into().unwrap());
        if flags & !(SS_ONSTACK | SS_DISABLE | SS_AUTODISARM) != 0 {
            return Err(EINVAL);
        }
        if flags & SS_DISABLE != 0 {
            return Ok(Alt::default());
        }
        if size < MINSIGSTKSZ {
            return Err(ENOMEM);
        }
        Ok(Alt { sp, size, autodisarm: flags & SS_AUTODISARM != 0 })
    }

    pub(super) fn call(&mut self, task: &mut Task, new: u64, old: u64) -> i64 {
        let sp = task.regs().sp;
        let before = self.record(sp);
        if new != 0 {
            let Some(b) = task.read(new, STACK_T) else { return EFAULT };
            if self.on(sp) {
                return EPERM;
            }
            match Alt::parse(&b) {
                Ok(a) => *self = a,
                Err(e) => return e,
            }
        }
        if old != 0 && !task.write(old, &before) {
            return EFAULT;
        }
        0
    }

    pub(super) fn frame_top(&mut self, flags: u64, sp: u64) -> (u64, [u8; STACK_T as usize]) {
        let saved = self.record(sp);
        if flags & SA_ONSTACK == 0 || self.size == 0 || self.on(sp) {
            return (sp, saved);
        }
        let top = self.sp + self.size;
        if self.autodisarm {
            *self = Alt::default();
        }
        (top, saved)
    }

    pub(super) fn restore(&mut self, saved: &[u8], sp: u64) {
        if self.on(sp) {
            return;
        }
        if let Ok(a) = Alt::parse(saved) {
            *self = a;
        }
    }
}
