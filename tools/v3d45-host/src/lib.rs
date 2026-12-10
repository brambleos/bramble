extern crate alloc;

#[path = "../../../src/v3d/heap.rs"]
pub mod heap;
#[path = "../../../src/v3d/v45/drm.rs"]
pub mod drm;
#[path = "../../../src/v3d/v45/hw.rs"]
pub mod hw;
#[path = "../../../src/v3d/switch.rs"]
pub mod switch;

#[cfg(test)]
mod bus;
#[cfg(test)]
mod fake;
#[cfg(test)]
mod hwtests;
#[cfg(test)]
mod tests;
