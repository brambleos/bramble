#![cfg_attr(not(test), no_std)]
#![cfg_attr(not(test), allow(unused_extern_crates))]

extern crate alloc;

#[cfg(not(test))]
extern crate std;

pub mod font;
pub mod fs;
pub mod image;
pub mod keys;
pub mod screen;
pub mod sound;
pub mod sudo;
pub mod sys;
pub mod term;
mod tone;
pub mod ui;
pub mod window;

pub use font::{Face, rgb};
pub use image::{Format, Image, decode, probe};
pub use keys::{Key, Keys};
pub use screen::Screen;
pub use window::{Event, Window};
