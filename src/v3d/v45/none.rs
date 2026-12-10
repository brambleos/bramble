use alloc::string::String;
use alloc::vec::Vec;

use crate::task::Task;

const ENODEV: i64 = -19;

pub fn active() -> bool {
    false
}

#[cfg(feature = "virt")]
pub fn probe(_ram_end: u64) {
    super::PROBE.lock().reason = "the virt board has no GPU";
}

pub fn memory() -> Option<(u64, u64)> {
    None
}

#[cfg(feature = "virt")]
pub fn init(_dtb: u64) {
    crate::println!("v3d: no GPU ({}), OpenGL draws with softpipe", super::PROBE.lock().reason);
}

pub fn proc_text() -> Option<String> {
    None
}

pub fn open() -> Option<u32> {
    None
}

pub fn close(_client: u32) {}

pub fn map(_client: u32, _offset: u64, _len: u64) -> Result<(Vec<u64>, u64, u32), i64> {
    Err(ENODEV)
}

pub fn unref(_id: u32) {}

pub fn ioctl(_client: u32, _task: &mut Task, _retry: &mut Option<u64>, _request: u64, _arg: u64) -> Option<i64> {
    Some(ENODEV)
}
