#[cfg(feature = "pi3")]
mod bcm2836;
#[cfg(feature = "pi3")]
use bcm2836 as controller;

#[cfg(not(feature = "pi3"))]
mod gic400;
#[cfg(not(feature = "pi3"))]
use gic400 as controller;

use core::sync::atomic::{AtomicU64, Ordering};

use crate::{timer, uart};

#[derive(Clone, Copy)]
pub enum Source {
    Timer,
    Uart,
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

pub fn handle() {
    controller::handle(|source| match source {
        Some(Source::Timer) => timer::on_irq(),
        Some(Source::Uart) => uart::on_irq(),
        None => {
            SPURIOUS.fetch_add(1, Ordering::Relaxed);
        }
    });
}

#[allow(dead_code)]
pub fn spurious() -> u64 {
    SPURIOUS.load(Ordering::Relaxed)
}
