//! The seam between the shell and the subsystems this machine does not
//! have yet.
//!
//! The wyse build compiles the whole shell, but this machine has not had
//! some of the subsystems the shell talks to: no Wi-Fi chip, no Bluetooth
//! controller, no window server, no 3.5-inch hat, no 3D GPU, no display
//! engine, no health sensors. Each function here is one such subsystem:
//! on the Pi it forwards to the real one (a one-line call, inlined, zero
//! cost) and on wyse it answers that the feature is not available yet.
//! The not-yet knowledge lives in one place; call sites stay identical
//! on both boards.

#[cfg(feature = "wyse")]
use alloc::format;
use alloc::string::String;

// Only the Wyse answers "not yet"; on the Pi the subsystems these
// commands reach for are the real ones.
#[cfg(feature = "wyse")]
pub const NOT_YET: &str = "not available on this machine yet";

/// One not-yet line for a /proc or /sys file owned by a missing subsystem.
#[cfg(feature = "wyse")]
pub fn proc_line() -> String {
    format!("{NOT_YET}\n")
}

/// The wake counters `crate::wifi::wakes` reports: [wakes, checks, polls].
#[cfg(not(feature = "wyse"))]
pub fn wifi_wakes() -> [u64; 3] {
    crate::wifi::wakes()
}
/// No Wi-Fi here yet, so the counters stay zero.
#[cfg(feature = "wyse")]
pub fn wifi_wakes() -> [u64; 3] {
    [0, 0, 0]
}

/// The frame-count line `crate::winserver::stats::speed_line` contributes
/// to /proc/bramble/speed.
#[cfg(not(feature = "wyse"))]
pub fn speed_line() -> String {
    crate::winserver::stats::speed_line()
}
/// No window server here, so no frames to count.
#[cfg(feature = "wyse")]
pub fn speed_line() -> String {
    String::new()
}

/// Whether a process was granted the window-server role. On the Pi the
/// window server calls the real check itself, so the stub only exists
/// on the Wyse, where the role cannot be granted at all.
#[cfg(feature = "wyse")]
pub fn server_granted(_by_system: bool, _path: &str, _uid: u32) -> bool {
    false
}

/// Whether the desktop owns the pointer and the keyboard.
#[cfg(not(feature = "wyse"))]
pub fn desktop_active() -> bool {
    crate::input::desktop_active()
}
/// No desktop here, so the shell keeps the input.
#[cfg(feature = "wyse")]
pub fn desktop_active() -> bool {
    false
}

/// The keyboard layout in force, as the input layer sees it.
#[cfg(not(feature = "wyse"))]
pub fn layout() -> &'static str {
    crate::input::layout().id()
}
#[cfg(feature = "wyse")]
pub fn layout() -> &'static str {
    "us"
}

/// The text of /proc/bramble/gpu3d.
#[cfg(not(feature = "wyse"))]
pub fn v3d_text() -> String {
    crate::v3d::proc_text()
}
#[cfg(feature = "wyse")]
pub fn v3d_text() -> String {
    proc_line()
}

/// The SoC temperature in thousandths of a degree, if a sensor reports one.
#[cfg(not(feature = "wyse"))]
pub fn temperature() -> Option<u32> {
    crate::health::temperature()
}
/// No health sensor here yet.
#[cfg(feature = "wyse")]
pub fn temperature() -> Option<u32> {
    None
}

/// The text of /proc/bramble/sysinfo.
#[cfg(not(feature = "wyse"))]
pub fn sysinfo_text() -> String {
    crate::winserver::sysinfo::proc_text()
}
#[cfg(feature = "wyse")]
pub fn sysinfo_text() -> String {
    proc_line()
}

/// The text of /proc/bramble/report.
#[cfg(not(feature = "wyse"))]
pub fn report_text() -> String {
    crate::winserver::sysinfo::report_text()
}
#[cfg(feature = "wyse")]
pub fn report_text() -> String {
    proc_line()
}

/// The framebuffer size, or (0, 0) when there is none.
#[cfg(not(feature = "wyse"))]
pub fn framebuffer() -> (u32, u32) {
    crate::gpu::framebuffer().map_or((0, 0), |f| (f.width, f.height))
}
/// No display engine here yet.
#[cfg(feature = "wyse")]
pub fn framebuffer() -> (u32, u32) {
    (0, 0)
}
