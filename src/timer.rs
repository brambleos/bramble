use core::sync::atomic::{AtomicU64, Ordering};

use crate::cpu::{self, set_sysreg, sysreg};

static PERIOD: AtomicU64 = AtomicU64::new(0);
static TICKS: AtomicU64 = AtomicU64::new(0);

const CTL_ENABLE: u64 = 1;

pub fn freq() -> u64 {
    sysreg!(cntfrq_el0)
}

#[inline(always)]
pub fn now() -> u64 {
    cpu::isb();
    sysreg!(cntpct_el0)
}

pub fn us_to_ticks(us: u64) -> u64 {
    (us as u128 * freq() as u128 / 1_000_000).min(u64::MAX as u128) as u64
}

pub fn ticks_to_us(ticks: u64) -> u64 {
    (ticks as u128 * 1_000_000 / freq().max(1) as u128) as u64
}

pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

pub fn start_periodic(hz: u64) {
    let period = freq() / hz;
    PERIOD.store(period, Ordering::Relaxed);
    unsafe {
        set_sysreg!(cntp_cval_el0, now() + period);
        set_sysreg!(cntp_ctl_el0, CTL_ENABLE);
    }
}

pub fn deadline_us(us: u64) -> u64 {
    now().saturating_add(us_to_ticks(us))
}

pub fn delay_us(us: u64) {
    let end = deadline_us(us);
    while now() < end {
        core::hint::spin_loop();
    }
}

pub fn delay_ms(ms: u64) {
    delay_us(ms * 1000);
}

pub fn wake_at(deadline: u64) {
    PERIOD.store(0, Ordering::Relaxed);
    unsafe {
        set_sysreg!(cntp_cval_el0, deadline);
        set_sysreg!(cntp_ctl_el0, CTL_ENABLE);
    }
}

pub fn stop() {
    PERIOD.store(0, Ordering::Relaxed);
    unsafe { set_sysreg!(cntp_ctl_el0, 0) };
}

pub fn on_irq() {
    TICKS.fetch_add(1, Ordering::Relaxed);
    let period = PERIOD.load(Ordering::Relaxed);
    if period == 0 {
        unsafe { set_sysreg!(cntp_ctl_el0, 0) };
        cpu::sevl();
        return;
    }
    let t = now();
    let mut next = sysreg!(cntp_cval_el0) + period;
    if next <= t {
        next = t + period;
    }
    unsafe { set_sysreg!(cntp_cval_el0, next) };
}

static IDLE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub fn add_idle(ticks: u64) {
    IDLE.fetch_add(ticks, core::sync::atomic::Ordering::Relaxed);
}

pub fn idle_ticks() -> u64 {
    IDLE.load(core::sync::atomic::Ordering::Relaxed)
}
