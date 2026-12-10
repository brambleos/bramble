extern crate alloc;

#[path = "../../../src/winserver/check.rs"]
pub mod check;
#[path = "../../../src/cursor.rs"]
pub mod cursor;

pub mod framebuffer;
pub mod gfx;
pub mod gpu;
pub mod sync;
pub mod cache;

#[cfg(test)]
mod tests;
