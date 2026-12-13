use crate::task::{FaultPlace, Task};

const SIGBUS: u32 = 7;
const SIGSEGV: u32 = 11;
const SEGV_MAPERR: i32 = 1;
const SEGV_ACCERR: i32 = 2;
const BUS_ADRALN: i32 = 1;
const BUS_ADRERR: i32 = 2;
const SI_KERNEL: i32 = 0x80;

pub(super) fn classify(task: &mut Task, sig: i32) -> (i32, i32) {
    let far = task.regs().far;
    let (sig, code) = match sig as u32 {
        SIGSEGV if task.in_guard(far) => (SIGSEGV, SEGV_MAPERR),
        SIGSEGV => match task.fault_place(far) {
            FaultPlace::Unmapped => (SIGSEGV, SEGV_MAPERR),
            FaultPlace::Denied => (SIGSEGV, SEGV_ACCERR),
            FaultPlace::PastEnd => (SIGBUS, BUS_ADRERR),
        },
        SIGBUS => (SIGBUS, BUS_ADRALN),
        s => (s, SI_KERNEL),
    };
    (sig as i32, code)
}
