extern crate alloc;

#[path = "../../../src/winserver/check.rs"]
pub mod check;
#[path = "../../../src/cursor.rs"]
pub mod cursor;

// The desktop's own answer to whether a window can be seen, run here because it is
// pure and because once per change is a rule worth testing rather than trusting.
#[path = "../../../system/windowserver/src/desktop/shown.rs"]
pub mod shown;

pub mod framebuffer;
pub mod gfx;
pub mod gpu;
pub mod sync;
pub mod cache;

#[cfg(test)]
mod tests;
