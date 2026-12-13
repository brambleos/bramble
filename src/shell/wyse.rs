//! The Wyse's (x86_64) bring-up after the `ready` line and its session
//! loop. `entry_main` calls [`ready`] instead of halting: the shared
//! post-`ready` initialisation runs in the Pi's order with the Pi-only
//! steps left out, the console session starts, and the loop below runs
//! until a reboot or power-off.
//!
//! The loop mirrors the Pi's in `main.rs` and reuses its shared
//! `polls`, `idle` and `pump` (the Pi-only laps are cfg'd out inside
//! them), so the two boards step their devices in one code path.
//! Nothing here polls a device for completion: every wake source is an
//! interrupt (16550 RX, the USB completion, the timer deadline), the
//! idle wait is one `wfi` against the minimum of the shared wake times,
//! and the USB and network threads do their own work on their own
//! cores. The per-pass cost on core 0 is the same as the Pi's.

use alloc::collections::VecDeque;

use crate::shell::{self, Action, Session, Want};
use crate::{input, println, power, smp, timer, uart};

const BOARD: &str = "Wyse 5070";

/// Enter the text console. Called from `entry_main` after the ready line
/// and `devices::after_ready`; does not return.
pub fn ready(ok: bool, ram_total: u64, t_entry: u64) -> ! {
    let boot = t_entry;
    // The Pi's kernel_main order with its Pi-only steps out: no splash,
    // display, gpu, SD, sound, wifi, bluetooth, kiosk, hat, health,
    // update or window server on this machine. The `initrd::publish`
    // calls are no-ops until the loader wires the boot partition tree
    // in; the built-in accounts still apply.
    crate::random::init();
    crate::process::set_machine(BOARD, ram_total);
    crate::process::init(boot);
    crate::clock::init();
    crate::net::init();
    crate::random::settle();
    crate::ramfs::init(shell::HOSTNAME, BOARD, &shell::command_names());
    crate::initrd::publish();
    crate::initrd::publish_fonts();
    crate::vfs::init();
    // The saved-files mount runs here, before anything that reads or
    // writes it: agent 17's after_ready keeps only the stick mount, the
    // prefs load and the save test, so nothing is initialised twice.
    crate::devices::after_ready();
    shell::link_programs();
    crate::vfs::poll();
    crate::swap::boot();
    shell::restore_packages();
    crate::net::load_config();
    crate::tz::init();
    crate::net::pf::load_config();
    shell::load_names();
    crate::save_log();
    let mut session = Session::new(BOARD, ram_total, boot);
    shell::start_at_boot(BOARD, ram_total, boot);
    if !ok {
        println!("bramble: the self-tests failed; the console is running without them");
    }
    session.start();
    uart::queue_output();
    run(&mut session);
}

/// The console session loop: tick the session and the services, feed
/// whatever the serial line or the input queue has to the session, and
/// sleep with a wake deadline until the next wake source fires.
fn run(session: &mut Session) -> ! {
    let mut ahead = VecDeque::new();
    loop {
        smp::count_pass(0);
        let now = timer::now();
        crate::polls(now);
        {
            let _part = smp::section(smp::LAP_SESSION);
            let _session = crate::console::session_output();
            session.tick(now);
        }
        {
            let _part = smp::section(smp::LAP_SERVICES);
            shell::step_services();
        }
        {
            let _part = smp::section(smp::LAP_SHARE);
            shell::step_share_jobs(&mut |until| {
                crate::pump(&mut ahead, Some(until), Want::Quiet);
            });
        }
        let _console = smp::section(smp::LAP_CONSOLE);
        let mut action = shell::take_action();
        if action.is_none() && input::take_power_key() {
            println!("input: power key; shutting down");
            action = Some(Action::PowerOff);
        }
        match action {
            Some(Action::Reboot) => power::reboot(),
            Some(Action::PowerOff) => power::poweroff(),
            _ => {}
        }
        while let Some(b) = ahead.pop_front().or_else(uart::read_byte).or_else(input::read_byte) {
            let mut tick = |until: Option<u64>, want: Want| crate::pump(&mut ahead, until, want);
            let _session = crate::console::session_output();
            match session.feed(b, timer::now(), &mut tick) {
                Action::None => {}
                Action::Reboot => power::reboot(),
                Action::PowerOff => power::poweroff(),
            }
        }
        crate::power::watchdog_pet(crate::WATCHDOG_SECONDS);
        uart::drain();
        // `net::next_wake` is a plain `u64`; the shared `idle` folds it
        // in with the rest of the wake sources.
        let mut wake = now.saturating_add(timer::us_to_ticks(1_000_000));
        for t in [session.next_deadline(), shell::service_wake()].into_iter().flatten() {
            wake = wake.min(t);
        }
        drop(_console);
        let _idle = smp::section(smp::LAP_IDLE);
        crate::idle(now, wake);
    }
}
