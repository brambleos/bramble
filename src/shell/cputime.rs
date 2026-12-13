use crate::syscall::{EFAULT, EINVAL, TIMESPEC};
use crate::task::Task;
use crate::timer;

const CLOCK_PROCESS_CPUTIME_ID: i32 = 2;
const CLOCK_THREAD_CPUTIME_ID: i32 = 3;
const PERTHREAD: i32 = 4;
const NANOS: u64 = 1_000_000_000;

#[derive(Clone, Copy)]
pub(super) enum Which {
    Process(u32),
    Thread(u32),
}

pub(super) fn decode(id: u64) -> Option<Which> {
    let id = id as u32 as i32;
    match id {
        CLOCK_PROCESS_CPUTIME_ID => Some(Which::Process(0)),
        CLOCK_THREAD_CPUTIME_ID => Some(Which::Thread(0)),
        n if n < 0 && n & 3 != 3 => {
            let pid = !(n >> 3) as u32;
            Some(if n & PERTHREAD != 0 { Which::Thread(pid) } else { Which::Process(pid) })
        }
        _ => None,
    }
}

fn spec(ns: u64) -> [u8; TIMESPEC as usize] {
    let mut out = [0; TIMESPEC as usize];
    out[..8].copy_from_slice(&(ns / NANOS).to_le_bytes());
    out[8..].copy_from_slice(&(ns % NANOS).to_le_bytes());
    out
}

pub(super) fn answer(task: &mut Task, res: bool, ticks: Option<u64>, at: u64) -> i64 {
    let Some(ticks) = ticks else { return EINVAL };
    let ns = if res { NANOS.div_ceil(timer::freq().max(1)).max(1) } else { (ticks as u128 * NANOS as u128 / timer::freq().max(1) as u128) as u64 };
    if at == 0 && res {
        return 0;
    }
    if task.write(at, &spec(ns)) { 0 } else { EFAULT }
}
