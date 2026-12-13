#![allow(dead_code)]

mod exception {
    pub fn probe_faults(_addr: u64, _write: bool) -> bool {
        false
    }
}

#[path = "../../../src/dtb.rs"]
mod dtb;

#[cfg(test)]
mod tests;
