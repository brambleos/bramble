#![allow(dead_code)]
extern crate alloc;

pub mod timer {
    pub fn us_to_ticks(v: u64) -> u64 {
        v
    }

    pub fn ticks_to_us(v: u64) -> u64 {
        v
    }
}

pub mod net;

#[cfg(test)]
#[cfg(test)]
mod mc_cost;
#[cfg(test)]
mod mc_tests;
#[cfg(test)]
mod mc_wire;
#[cfg(test)]
mod ports;
#[cfg(test)]
mod tests;
