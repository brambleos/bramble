#[cfg(feature = "pi3")]
mod bcm2836;
#[cfg(feature = "pi3")]
use bcm2836 as controller;

// The Wyse has no GIC: interrupts arrive as IDT vectors from the local APIC,
// allocated per core, so the Intel backend is the controller there. It stays
// reachable by name as well, because a driver wants the vector constants and
// the table type, not only the six calls below.
#[cfg(feature = "wyse")]
pub mod x86;
#[cfg(feature = "wyse")]
use x86 as controller;

#[cfg(all(not(feature = "pi3"), not(feature = "wyse")))]
mod gic400;
#[cfg(all(not(feature = "pi3"), not(feature = "wyse")))]
use gic400 as controller;

use core::sync::atomic::{AtomicU64, Ordering};

#[cfg(not(feature = "wyse"))]
use crate::uart;
use crate::timer;

/// One interrupt the shared kernel knows by name rather than by number. On a
/// Pi the number is a GIC line; on the Wyse it is an IDT vector, and only the
/// two below are named here - a device driver on Intel allocates its own
/// vector or routes its own legacy line and keeps the cookie, so it needs no
/// variant.
#[derive(Clone, Copy)]
pub enum Source {
    Timer,
    #[cfg(not(feature = "wyse"))]
    Uart,
    Wake,
    #[cfg(feature = "pi3")]
    Bluetooth,
    #[cfg(not(any(feature = "wyse", feature = "virt")))]
    V3d,
    #[cfg(not(any(feature = "wyse", feature = "pi3")))]
    Sd,
    #[cfg(feature = "pi5")]
    Wifi,
    #[cfg(feature = "pi5")]
    Audio,
}

static SPURIOUS: AtomicU64 = AtomicU64::new(0);

pub fn init() {
    controller::init();
}

pub fn init_core(core: usize) {
    controller::init_core(core);
}

pub fn enable(source: Source) {
    controller::enable(source);
}

pub fn wake_main() {
    controller::wake_main();
}

#[cfg(not(feature = "pi3"))]
pub fn disable(source: Source) {
    controller::disable(source);
}

// The Intel allocation and routing calls, named at this level because every
// driver wants them and none of them is board-specific in shape: a device
// asks for a vector or a message and says which core it wants to answer.
#[cfg(feature = "wyse")]
pub use x86::{alloc, free, free_msi, msi, msi_any, pick_core, route_gsi, wake};
#[cfg(feature = "wyse")]
pub use x86::{Handler, Hardware, Lapic, set_hardware};

#[cfg(not(feature = "pi3"))]
pub use controller::{LINES, pending, set_sd_line};
#[cfg(feature = "pi5")]
pub use controller::{route_audio, set_wifi_line};

#[cfg(not(feature = "wyse"))]
pub fn handle() {
    controller::handle(|source| match source {
        Some(Source::Timer) => timer::on_irq(),
        Some(Source::Uart) => uart::on_irq(),
        Some(Source::Wake) => {}
        #[cfg(feature = "pi3")]
        Some(Source::Bluetooth) => crate::bluetooth::on_irq(),
        #[cfg(not(feature = "virt"))]
        Some(Source::V3d) => crate::v3d::on_irq(),
        #[cfg(not(feature = "pi3"))]
        Some(Source::Sd) => crate::sd::on_irq(),
        #[cfg(feature = "pi5")]
        Some(Source::Wifi) => crate::wifi::on_irq(),
        #[cfg(feature = "pi5")]
        Some(Source::Audio) => crate::sound::on_irq(),
        None => {
            SPURIOUS.fetch_add(1, Ordering::Relaxed);
        }
    });
    crate::cpu::sevl();
}

/// The Intel trap path calls this for every vector from 0x20 up, with the
/// vector the IDT gate took. One interrupt per call: the processor already
/// chose which one it was, so unlike the GIC path there is no acknowledge loop
/// and the end of interrupt belongs to this call.
#[cfg(feature = "wyse")]
pub fn handle(vector: usize) {
    controller::handle(vector, |source| match source {
        Some(Source::Timer) => timer::on_irq(),
        // The IPI is the wake: the core leaves its wait when the interrupt
        // returns it, and the slot the sleeper parked on says why.
        Some(Source::Wake) => {}
        None => {
            SPURIOUS.fetch_add(1, Ordering::Relaxed);
        }
    });
    crate::cpu::sevl();
}

#[allow(dead_code)]
pub fn spurious() -> u64 {
    SPURIOUS.load(Ordering::Relaxed)
}
