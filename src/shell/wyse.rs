//! The Wyse's (x86_64) bring-up after the `ready` line and its session
//! loop. `entry_main` calls [`ready`] instead of halting: the shared
//! post-`ready` initialisation runs in the Pi's order with the Pi-only
//! steps left out, the console session starts, and the loop below runs
//! until a reboot or power-off.
//!
//! The loop mirrors the Pi's in `main.rs` and reuses its shared
//! `polls`, `idle` and `pump` (the Pi-only laps are cfg'd out inside
//! them), so the two boards step their devices in one code path. The
//! update engine runs here too: `update::boot` reads the slot record the
//! loader kept, and the shared `polls` lap commits a healthy trial 20 s
//! after it starts.
//! Nothing here polls a device for completion: every wake source is an
//! interrupt (16550 RX, the USB completion, the timer deadline), the
//! idle wait is one `wfi` against the minimum of the shared wake times,
//! and the USB and network threads do their own work on their own
//! cores. The per-pass cost on core 0 is the same as the Pi's.

use alloc::collections::VecDeque;

use crate::shell::{self, Action, Session, Want};
use crate::{input, println, power, smp, splash, timer, uart, winserver};

const BOARD: &str = "Wyse 5070";

/// Enter the text console. Called from `entry_main` after the ready line
/// and `devices::after_ready`; does not return.
pub fn ready(ok: bool, ram_total: u64, t_entry: u64) -> ! {
    let boot = t_entry;
    // The Pi's kernel_main order with its Pi-only steps out: no display, gpu,
    // SD, wifi, bluetooth, kiosk, hat or health on this machine. The mixer is
    // built here, because the OSS device files and the sound calls need it; it
    // has no output to stand up at boot, only the one the HD Audio driver
    // registers later. The `initrd::publish` calls are no-ops until the loader
    // wires the boot partition tree in; the built-in accounts still apply.
    crate::random::init();
    crate::process::set_machine(BOARD, ram_total);
    crate::process::init(boot);
    crate::clock::init();
    // plan 3.3, and in this order on purpose: after the wall clock has its first
    // value from the RTC, so the offset published into the data page is the one
    // programs will read, and before any task exists, so every address space gets
    // the pages. This is the x86 mirror of `kernel_main`, which is why it is here
    // too: without it the image is built, embedded, validated, and never mapped.
    let _ = crate::vdso::init();
    crate::net::init();
    crate::random::settle();
    crate::ramfs::init(shell::HOSTNAME, BOARD, &shell::command_names());
    crate::initrd::publish();
    crate::initrd::publish_fonts();
    crate::vfs::init();
    crate::sound::init();
    // The saved-files mount runs here, before anything that reads or
    // writes it: agent 17's after_ready keeps only the stick mount, the
    // prefs load and the save test, so nothing is initialised twice.
    crate::devices::after_ready();
    // The salt the install confirmations are drawn with, before any disk can be
    // offered as a target.
    crate::install::boot();
    crate::update::boot();
    shell::link_programs();
    crate::vfs::poll();
    crate::swap::boot();
    splash::step(splash::Step::Files);
    shell::restore_packages();
    splash::step(splash::Step::Services);
    crate::net::load_config();
    crate::tz::init();
    crate::net::pf::load_config();
    shell::load_names();
    crate::save_log();
    let mut session = Session::new(BOARD, ram_total, boot);
    shell::start_at_boot(BOARD, ram_total, boot);
    splash::step(splash::Step::Launchd);
    winserver::init(shell::Info { board: BOARD, ram_bytes: ram_total, boot });
    if !winserver::installed() {
        splash::reveal("no window server is installed");
    }
    if !ok {
        println!("bramble: the self-tests failed; the console is running without them");
    }
    session.start();
    uart::queue_output();
    run(&mut session);
}

/// Like the Pi's `main.rs::keyboard`: while the desktop owns the input
/// queue the console gets nothing, so the window server's WS_INPUT sees
/// the keystrokes.
fn keyboard() -> Option<u8> {
    if winserver::owns_input() {
        return None;
    }
    input::read_byte()
}

/// The console session loop: tick the session and the services, feed
/// whatever the serial line or the input queue has to the session, and
/// sleep with a wake deadline until the next wake source fires.
fn run(session: &mut Session) -> ! {
    let mut ahead = VecDeque::new();
    smp::pass_start();
    loop {
        smp::count_pass(0);
        let now = timer::now();
        smp::note_pass();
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
            let _part = smp::section(smp::LAP_WINSERVER);
            winserver::poll(now);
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
            Some(Action::Reboot) => {
                winserver::save_prefs();
                power::reboot()
            }
            Some(Action::PowerOff) => {
                winserver::save_prefs();
                power::poweroff()
            }
            _ => {}
        }
        while let Some(b) = ahead.pop_front().or_else(uart::read_byte).or_else(keyboard) {
            let mut tick = |until: Option<u64>, want: Want| crate::pump(&mut ahead, until, want);
            let _session = crate::console::session_output();
            match session.feed(b, timer::now(), &mut tick) {
                Action::None => {}
                Action::Reboot => power::reboot(),
                Action::PowerOff => power::poweroff(),
            }
        }
        crate::power::watchdog_pet(crate::WATCHDOG_SECONDS);
        // No `uart::drain()` here: the transmitter-empty interrupt sends the
        // output ring. `idle` stays awake while typed input waits, through
        // `uart::has_input`.
        // `net::next_wake` is a plain `u64`; the shared `idle` folds it
        // in with the rest of the wake sources.
        let mut wake = now.saturating_add(timer::us_to_ticks(1_000_000));
        for t in [session.next_deadline(), shell::service_wake(), winserver::next_wake()].into_iter().flatten() {
            wake = wake.min(t);
        }
        drop(_console);
        let _idle = smp::section(smp::LAP_IDLE);
        crate::idle(now, wake);
    }
}
