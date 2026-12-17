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

/// Arm this core's timer IRQ at a deadline without touching the tick state.
#[inline]
pub fn arm_deadline(deadline: u64) {
    unsafe {
        set_sysreg!(cntp_cval_el0, deadline);
        set_sysreg!(cntp_ctl_el0, CTL_ENABLE);
    }
}

/// Disable this core's timer IRQ, leaving the tick period as it is.
#[inline]
pub fn disarm() {
    unsafe { set_sysreg!(cntp_ctl_el0, 0) };
}

/// Raw control and comparator of this core's timer, to park the core on a
/// deadline and put the clock state back afterwards. Pair with resume_state.
pub fn suspend_state() -> (u64, u64) {
    (sysreg!(cntp_ctl_el0), sysreg!(cntp_cval_el0))
}

pub fn resume_state(state: (u64, u64)) {
    unsafe {
        set_sysreg!(cntp_cval_el0, state.1);
        set_sysreg!(cntp_ctl_el0, state.0 & 3);
    }
}

const EL0VCTEN: u64 = 1 << 1;
const EVNTEN: u64 = 1 << 2;
const EVENT_HZ: u64 = 20_000;

/// Feed a 20 kHz event stream to cores waiting in wfe and show the counter to
/// EL0 while a core parks with IRQs masked; off restores plain EL0 access.
pub fn event_stream(on: bool) {
    let bits = if on {
        let period = (freq() / EVENT_HZ).max(2);
        let bit = (63 - period.leading_zeros() as u64).saturating_sub(1).min(15);
        EL0VCTEN | EVNTEN | bit << 4
    } else {
        EL0VCTEN
    };
    unsafe { set_sysreg!(cntkctl_el1, bits) };
    cpu::isb();
}

fn irq_seen(on: bool, us: u64) -> bool {
    let end = deadline_us(us);
    loop {
        if cpu::irq_pending() == on {
            return true;
        }
        if now() >= end {
            return false;
        }
        core::hint::spin_loop();
    }
}

/// Prove the physical timer IRQ reaches this core: arm it now, watch the line
/// go pending, clear it and watch the line drop.
pub fn irq_works() -> bool {
    arm_deadline(now());
    let fired = irq_seen(true, 2000);
    disarm();
    fired && irq_seen(false, 2000)
}

pub fn start_periodic(hz: u64) {
    let period = freq() / hz;
    PERIOD.store(period, Ordering::Relaxed);
    arm_deadline(now() + period);
}

/// Whether the periodic beat is running: [`wake_at`] and [`stop`] end it.
pub fn periodic() -> bool {
    PERIOD.load(Ordering::Relaxed) != 0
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
    arm_deadline(deadline);
}

pub fn stop() {
    PERIOD.store(0, Ordering::Relaxed);
    disarm();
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
