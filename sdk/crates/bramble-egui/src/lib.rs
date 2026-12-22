//! Runs egui programs on Bramble.
//!
//! `raster` draws egui's triangles into a pixel buffer on the processor, `damage` finds what
//! changed since the last frame, `view` is one window with its input and its picture, `hub`
//! waits for events and wakes, and `dialog` holds the file and message dialogs. The patched
//! eframe in sdk/ports/artcraft is built on these; nothing in here knows eframe.

pub mod damage;
pub mod dialog;
pub mod hub;
pub mod pool;
pub mod raster;
pub mod span;
pub mod view;

pub use bramble_gui;
pub use hub::{Hub, Next, wake};
pub use view::{Keys, View};
