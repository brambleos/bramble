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

use alloc::format;
use alloc::string::String;

/// The volume this machine keeps its settings on refused a write, with the
/// reason the file layer gave. A pair of functions rather than one sentence
/// with the noun filled in, so the Pi's message stays the bytes it always
/// printed and only the Wyse's line is new.
#[cfg(not(feature = "wyse"))]
pub fn write_refused(why: &str) -> String {
    format!("the SD card could not be written ({}), so nothing was changed", why)
}

/// [`write_refused`] for a machine whose store sits on its own disk.
#[cfg(feature = "wyse")]
pub fn write_refused(why: &str) -> String {
    format!("the disk could not be written ({}), so nothing was changed", why)
}

// What is missing, per subsystem, in the words an operator reads: which
// piece of hardware or which driver is absent, so the answer says what to
// go and get. They live here for the same reason the stubs do: one place,
// so a command and a settings pane cannot describe the same gap twice.
/// The DC500 board carries no Wi-Fi, and the driver this tree has speaks to
/// the Raspberry Pi's on-board Cypress chips over the Pi's SDIO host.
#[cfg(feature = "wyse")]
pub const NO_WIFI: &str = "this machine has no Wi-Fi chip";
/// No controller: the Wyse's Bluetooth would sit on the same UART/USB
/// interface the Pi's module does, and nothing here is attached to one.
#[cfg(feature = "wyse")]
pub const NO_BLUETOOTH: &str = "this machine has no Bluetooth controller";
/// The Adafruit 3.5-inch Pi screen, on the Pi's GPIO pins.
#[cfg(feature = "wyse")]
pub const NO_HAT: &str = "this machine has no 3.5-inch screen on GPIO pins";
/// Resolution on this machine is the video mode UEFI booted with; there is
/// no VideoCore property mailbox to ask for another one.
#[cfg(feature = "wyse")]
pub const NO_DISPLAY: &str = "this machine's screen size comes from the video mode its firmware started, which cannot be changed while it runs";
/// The update engine needs a board name to plan slots for, and none is
/// defined for this machine yet.
#[cfg(feature = "wyse")]
pub const NO_UPDATE: &str = "no update slots are defined for this machine yet";
/// The Pi's V3D. The Wyse's i915 engine is a different device and has no
/// driver in this kernel yet.
#[cfg(feature = "wyse")]
pub const NO_GPU3D: &str = "this machine has no 3D GPU driver yet";
/// The HDMI audio register window the Pi's `ctl hdmi` prints is a set of
/// VideoCore mailbox tags; x86 has no mailbox and no such window.
#[cfg(feature = "wyse")]
pub const NO_HDMI: &str = "the HDMI audio registers are the Pi firmware's, and this machine has no firmware mailbox to read them from";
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
pub fn speed_line() -> String {
    crate::winserver::stats::speed_line()
}

/// Whether a process was granted the window-server role. On the Pi the
/// window server calls the real check itself, so the stub only exists
/// on the Wyse, where the role cannot be granted at all.
#[cfg(feature = "wyse")]
pub fn server_granted(_by_system: bool, _path: &str, _uid: u32) -> bool {
    false
}

/// Whether the desktop owns the pointer and the keyboard.
pub fn desktop_active() -> bool {
    crate::input::desktop_active()
}

/// The keyboard layout in force, as the input layer sees it.
pub fn layout() -> &'static str {
    crate::input::layout().id()
}

/// The text of /proc/bramble/gpu3d.
#[cfg(not(feature = "wyse"))]
pub fn v3d_text() -> String {
    crate::v3d::proc_text()
}
#[cfg(feature = "wyse")]
pub fn v3d_text() -> String {
    format!("{NO_GPU3D}\n")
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
pub fn sysinfo_text() -> String {
    crate::winserver::sysinfo::proc_text()
}

/// The text of /proc/bramble/report.
pub fn report_text() -> String {
    crate::winserver::sysinfo::report_text()
}

/// The framebuffer size, or (0, 0) when there is none.
pub fn framebuffer() -> (u32, u32) {
    crate::gpu::framebuffer().map_or((0, 0), |f| (f.width, f.height))
}
