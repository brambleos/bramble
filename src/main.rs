#![no_std]
#![no_main]
#![cfg_attr(feature = "virt", allow(dead_code))]
// The wyse build is a deliberate subset of the kernel until the matching
// stage 1 steps land; its unwired modules must not spam dead-code warnings.
#![cfg_attr(feature = "wyse", allow(dead_code))]

extern crate alloc;

mod accounts;
mod app;
#[cfg(feature = "wyse")]
mod ahci;
#[cfg(feature = "wyse")]
mod ahci_pci;
mod arch;
mod block;
#[cfg(not(feature = "wyse"))]
mod bluetooth;
#[cfg(not(feature = "wyse"))]
mod board;
mod clock;
mod compat;
mod console;
#[cfg(feature = "wyse")]
mod acpi;
#[cfg(feature = "wyse")]
mod aml;
#[cfg(feature = "wyse")]
mod acpi_s5;
mod cursor;
mod crypt;
#[cfg(not(feature = "wyse"))]
mod display;
mod dma;
#[cfg(not(feature = "wyse"))]
mod dtb;
mod ed25519;
#[cfg(feature = "pi5")]
mod fan;
mod font;
mod framebuffer;
mod gpu;
#[cfg(not(feature = "wyse"))]
mod hat;
mod fs;
mod futex;
mod gfx;
#[cfg(feature = "wyse")]
mod hda;
#[cfg(feature = "wyse")]
mod gpt;
mod health;
mod heap;
#[cfg(feature = "wyse")]
mod igd;
#[cfg(feature = "wyse")]
mod idle_policy;
mod initrd;
#[cfg(feature = "wyse")]
mod install;
mod input;
mod irq;
mod jitnote;
mod kiosk;
#[cfg(not(feature = "wyse"))]
mod mailbox;
mod mmio;
mod net;
mod netfs;
mod notify;
#[cfg(feature = "wyse")]
mod pci;
#[cfg(all(not(feature = "pi3"), not(feature = "wyse")))]
mod pcie;
mod pi;
mod power;
mod prefs;
mod process;
mod random;
mod ramfs;
#[cfg(feature = "wyse")]
mod saved;
mod selftest;
mod sd;
#[cfg(all(any(feature = "pi3", feature = "pi5"), not(feature = "qemu")))]
mod sdio;
mod sha1;
mod sha512;
mod shell;
mod shutdown;
mod smp;
mod sound;
mod splash;
mod swap;
mod sync;
mod syscall;
mod sysusers;
mod task;
#[cfg(target_arch = "x86_64")]
mod thermal;
mod tz;
#[cfg(not(feature = "wyse"))]
mod uart;
#[cfg(feature = "wyse")]
#[path = "arch/x86_64/uart.rs"]
mod uart;
mod update;
mod usb;
mod vdso;
#[cfg(any(feature = "pi3", feature = "pi4"))]
mod vchiq;
#[cfg(not(feature = "wyse"))]
mod v3d;
mod vfs;
#[cfg(not(feature = "wyse"))]
mod wifi;
mod winserver;

// The processor layer re-exports its modules (cpu, cache, mmu, exception,
// timer, fiber, semihost) under their old crate-root names, so the rest of
// the kernel is unaware of the processor.
pub use arch::*;

use alloc::collections::VecDeque;
use core::panic::PanicInfo;

#[cfg(not(feature = "wyse"))]
const WATCHDOG_SECONDS: u32 = 15;
// The Wyse has no BCM2835 watchdog; the arch power facade's pet is a no-op
// and its start answers false, so shared callers that pass this never arm.
#[cfg(feature = "wyse")]
const WATCHDOG_SECONDS: u32 = 15;
const TYPEAHEAD: usize = 256;

#[cfg(not(feature = "wyse"))]
#[unsafe(no_mangle)]
pub extern "C" fn kernel_main(boot_el: u64, dtb: u64) -> ! {
    let start = timer::now();
    exception::init();
    uart::init();
    #[cfg_attr(not(feature = "virt"), allow(unused_mut))]
    let mut info = board::probe();
    #[cfg(feature = "virt")]
    if let Some(m) = initrd::memory(dtb, board::RAM_START, board::RAM_START + board::RAM_MAX).or_else(|| initrd::memory(board::RAM_START, board::RAM_START, board::RAM_START + board::RAM_MAX))
        && let Some(&(_, end)) = m.ram[..m.ram_len].iter().find(|r| r.0 == board::RAM_START)
    {
        info.ram_end = end.clamp(info.ram_end, board::RAM_START + board::RAM_MAX);
    }
    mmu::init(&board::regions(&info));
    board::clear_screen(&info);
    let tree = dtb::init(dtb).or_else(|| if cfg!(feature = "virt") { dtb::init(board::RAM_START) } else { None });
    splash::begin(info.framebuffer);
    gpu::init(info.framebuffer);
    display::init(info.display);
    dma::init();
    random::init();
    let found = initrd::locate(dtb, board::RAM_START, info.ram_end);
    let ram_total = setup_heap(&info, dtb);
    gfx::font::install();
    splash::start();
    process::set_machine(board::name(info.revision), ram_total);
    process::init(start);
    clock::init();
    // plan 3.3: the two pages programs read the clock from. Before any task can
    // be created, so every address space gets them, and after the wall clock has
    // its first value, so the offset it publishes is the one the RTC gave us.
    // A false return is not a failure: the system call still answers, and the
    // boot line says which path the kernel took.
    let _ = vdso::init();

    println!();
    println!(
        "Bramble {} on {} (revision {:#08x}), entered at EL{}",
        env!("CARGO_PKG_VERSION"),
        board::name(info.revision),
        info.revision,
        boot_el
    );
    println!(
        "{} MiB RAM, {} MiB for the system and apps, MMU and caches on, kernel code read-only, {} KiB DMA pool",
        ram_total >> 20,
        heap::usage().1 >> 20,
        dma::POOL_SIZE >> 10
    );
    match tree {
        Some(n) => println!("device tree: {} KiB from the firmware kept for lookups", n.div_ceil(1024)),
        None => println!("device tree: none from the firmware"),
    }
    match (info.framebuffer, console::screen_size()) {
        (Some(fb), Some((cols, rows))) => println!(
            "display {}x{} at {:#x} (firmware address {:#x}, {} bytes a line), console {}x{} characters",
            fb.width, fb.height, fb.base, fb.bus, fb.pitch, cols, rows
        ),
        _ => match info.display_error {
            Some((why, fb)) => println!(
                "no display: {why} ({}x{}, {} bytes a line, {} bytes at firmware address {:#x})",
                fb.width, fb.height, fb.pitch, fb.size, fb.bus
            ),
            None => println!("no display"),
        },
    }
    if let Some(r) = info.display {
        println!("{}", r.line());
    }

    match (found, initrd::range()) {
        (Some(how), Some((start, end))) => {
            let (files, bytes) = initrd::summary();
            println!("initrd: {files} files, {} KiB at {start:#x}-{end:#x} (from the {how})", bytes >> 10)
        }
        _ => println!("initrd: none"),
    }

    irq::init();
    irq::enable(irq::Source::Timer);
    irq::enable(irq::Source::Uart);
    #[cfg(not(feature = "pi3"))]
    v3d::init(dtb);
    cpu::irq_enable();
    smp::start();

    let ok = selftest::run();
    #[cfg(not(feature = "qemu-exit"))]
    if power::watchdog_start(WATCHDOG_SECONDS) {
        println!("watchdog armed: {WATCHDOG_SECONDS} s");
    }
    #[cfg(not(feature = "virt"))]
    mailbox::boost_arm();
    sd::init();
    splash::step(splash::Step::Storage);
    #[cfg(feature = "pi5")]
    net::gem::probe();
    usb::init();
    splash::step(splash::Step::Usb);
    sound::init();
    #[cfg(feature = "pi5")]
    fan::init();
    wifi::init();
    bluetooth::init();
    #[cfg(feature = "pi3")]
    v3d::init(dtb);
    let (keyboards, mice) = usb::input_devices();
    println!("input: {keyboards} keyboard(s), {mice} mouse/mice, serial console");
    net::init();
    random::settle();
    splash::step(splash::Step::Network);
    println!(
        "{} in {} us",
        if ok { "ready" } else { "self-test FAILED" },
        timer::ticks_to_us(timer::now() - start)
    );

    ramfs::init(shell::HOSTNAME, board::name(info.revision), &shell::command_names());
    initrd::publish();
    initrd::publish_fonts();
    vfs::init();
    shell::link_programs();
    vfs::poll();
    swap::boot();
    splash::step(splash::Step::Files);
    shell::restore_packages();
    splash::step(splash::Step::Services);
    health::start();
    update::boot();
    net::load_config();
    tz::init();
    kiosk::init();
    hat::init();
    net::pf::load_config();
    shell::load_names();
    wifi::autojoin();
    bluetooth::load_pairings();
    save_log();
    let mut session = shell::Session::new(board::name(info.revision), ram_total, start);
    shell::start_at_boot(board::name(info.revision), ram_total, start);
    splash::step(splash::Step::Launchd);
    winserver::init(shell::Info { board: board::name(info.revision), ram_bytes: ram_total, boot: start });

    #[cfg(feature = "qemu-exit")]
    {
        let input_ok = (keyboards + mice == 0 && block::list().is_empty()) || input_test(&mut session);
        shut_down(false);
        vfs::sync_all();
        semihost::exit(if ok && input_ok { 0 } else { 1 });
    }

    #[cfg(not(feature = "qemu-exit"))]
    {
        if winserver::installed() {
            println!("windowserver: launchd starts the window server");
        } else if info.framebuffer.is_some() {
            splash::reveal("no window server is installed");
            println!("windowserver: no window server is installed; the text console has the screen");
        }
        session.start();
        uart::queue_output();
        loop {
            match run(&mut session, None) {
                Outcome::Reboot => {
                    shut_down(true);
                    power::reboot()
                }
                Outcome::PowerOff => {
                    shut_down(false);
                    power::poweroff()
                }
                Outcome::TimedOut => {}
            }
        }
    }
}

#[cfg(feature = "qemu-exit")]
#[cfg(not(feature = "wyse"))]
fn input_test(session: &mut shell::Session) -> bool {
    println!("input test: log in, type, move the mouse, then run poweroff");
    session.start();
    // The session window covers the long network checks (a WireGuard rekey alone
    // waits two minutes), so it matches and exceeds the Wyse console's 270 s.
    let outcome = run(session, Some(timer::deadline_us(600_000_000)));
    if let Some((x, y, buttons)) = console::pointer() {
        println!("input test: pointer at {x},{y} buttons {buttons}");
    }
    println!(
        "input test: {}",
        match outcome {
            Outcome::PowerOff => "done",
            Outcome::Reboot => "restarting",
            Outcome::TimedOut => "timed out",
        }
    );
    matches!(outcome, Outcome::PowerOff)
}

#[cfg(not(feature = "wyse"))]
enum Outcome {
    Reboot,
    PowerOff,
    #[cfg_attr(not(feature = "qemu-exit"), allow(dead_code))]
    TimedOut,
}

#[cfg(not(feature = "wyse"))]
fn run(session: &mut shell::Session, deadline: Option<u64>) -> Outcome {
    let mut ahead = VecDeque::new();
    smp::pass_start();
    loop {
        smp::count_pass(0);
        let now = timer::now();
        smp::note_pass();
        polls(now);
        {
            let _part = smp::section(smp::LAP_SESSION);
            let _session = console::session_output();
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
                pump(&mut ahead, Some(until), shell::Want::Quiet);
            });
        }
        let _console = smp::section(smp::LAP_CONSOLE);
        let mut action = shell::take_action();
        if action.is_none() && !winserver::owns_input() && input::take_power_key() {
            println!("input: power key; shutting down");
            action = Some(shell::Action::PowerOff);
        }
        match action {
            Some(shell::Action::Reboot) => return Outcome::Reboot,
            Some(shell::Action::PowerOff) => return Outcome::PowerOff,
            _ => {}
        }
        while let Some(b) = ahead.pop_front().or_else(uart::read_byte).or_else(keyboard) {
            let mut tick = |until: Option<u64>, want: shell::Want| pump(&mut ahead, until, want);
            let _session = console::session_output();
            match session.feed(b, timer::now(), &mut tick) {
                shell::Action::None => {}
                shell::Action::Reboot => return Outcome::Reboot,
                shell::Action::PowerOff => return Outcome::PowerOff,
            }
        }
        power::watchdog_pet(WATCHDOG_SECONDS);
        uart::drain();
        if deadline.is_some_and(|d| now > d) {
            return Outcome::TimedOut;
        }
        let mut wake = now.saturating_add(timer::us_to_ticks(1_000_000));
        let at = timer::now();
        for (i, t) in [session.next_deadline(), deadline, shell::service_wake(), winserver::next_wake()].into_iter().enumerate() {
            if let Some(t) = t {
                if t <= at {
                    shell::speed::due_now(i);
                }
                wake = wake.min(t);
            }
        }
        drop(_console);
        let _idle = smp::section(smp::LAP_IDLE);
        idle(now, wake);
    }
}

// Shared between the boards: the Pi's session loop (above) and the Wyse
// console loop (shell::wyse) both step the devices this way. The laps for
// subsystems the Wyse does not have yet (sound, bluetooth, health) are
// cfg'd out inside, so neither board pays for a poll that cannot fire.
fn polls(now: u64) {
    {
        let _part = smp::section(smp::LAP_USB);
        usb::poll(now);
    }
    #[cfg(not(feature = "wyse"))]
    {
        let _part = smp::section(smp::LAP_SOUND);
        sound::poll(now);
    }
    #[cfg(feature = "wyse")]
    {
        // The mixer's own lap (the null-output accounting, and nothing else on
        // this board) and one step of the HD Audio reset and verb walk.
        let _part = smp::section(smp::LAP_SOUND);
        sound::poll(now);
        // Intel HD Audio: one step of the reset, one look at the verb in flight,
        // and nothing else. The response messages do the rest on another core.
        hda::kern::service(now);
    }
    {
        let _part = smp::section(smp::LAP_INPUT);
        input::tick(now);
    }
    #[cfg(not(feature = "wyse"))]
    {
        let _part = smp::section(smp::LAP_BLUETOOTH);
        bluetooth::poll(now);
    }
    {
        let _part = smp::section(smp::LAP_NET);
        net::poll(now);
    }
    #[cfg(feature = "pi5")]
    {
        let _part = smp::section(smp::LAP_FAN);
        fan::poll(now);
    }
    #[cfg(not(feature = "wyse"))]
    {
        let _part = smp::section(smp::LAP_HEALTH);
        health::poll(now);
    }
    #[cfg(feature = "wyse")]
    {
        // No health monitor on this machine, but the update engine keeps its
        // own lap here: the trial becomes the good set 20 s after a healthy
        // start, and this is the pass that does it. The cost is one atomic
        // load a pass; the wake is the shared 1 s fallback in the loop.
        let _part = smp::section(smp::LAP_HEALTH);
        update::poll(now);
    }
    #[cfg(feature = "wyse")]
    smp::take_release_core0();
    let _part = smp::section(smp::LAP_VFS);
    vfs::poll();
    // After `vfs::poll`, which is where block completions are noticed: the
    // install engine looks for finished requests rather than waiting for one.
    #[cfg(feature = "wyse")]
    install::poll(timer::now());
    shell::drain_notes();
}

// While the desktop owns the input queue the console gets nothing: a command
// running in the console (`pump`) must not take the keys typed into a window.
fn keyboard() -> Option<u8> {
    if winserver::owns_input() {
        return None;
    }
    input::read_byte()
}

// Shared between the boards: the Pi's `run` path and the Wyse's session loop
// (shell/wyse.rs) both end a session this way. It is dead code on a Wyse
// production build, which has no caller for it; the Wyse's `qemu-exit` test
// kernel calls it from its power-off handshake.
#[cfg_attr(feature = "wyse", allow(dead_code))]
fn shut_down(reboot: bool) {
    winserver::save_prefs();
    let mut s = shutdown::Shutdown::new(reboot);
    let mut screen = if s.done() { None } else { winserver::ending(&s) };
    let mut next = timer::now();
    while !s.done() {
        let now = timer::now();
        usb::poll(now);
        net::poll(now);
        vfs::poll();
        shell::drain_notes();
        shell::step_services();
        winserver::poll(now);
        s.step(timer::now());
        if let Some(e) = &mut screen
            && now >= next
        {
            next = now + timer::us_to_ticks(100_000);
            e.update(&s);
        }
        power::watchdog_pet(WATCHDOG_SECONDS);
        idle(now, now.saturating_add(timer::us_to_ticks(10_000)).min(shell::service_wake().unwrap_or(u64::MAX)));
    }
    if let Some(e) = &mut screen {
        e.update(&s);
    }
    health::end();
    uart::sync_output();
}

// Shared between the boards, as polls is. The wake sources that belong to
// subsystems the Wyse does not have yet (sound, bluetooth) are cfg'd out
// inside; the 1 ms floor for the busy devices, the UART drain and the
// sleep itself are the same on both.
/// How many times core 0 has gone to sleep in `idle` and been woken. The
/// counter exists because the wyse report had no way to answer "how often does
/// this machine wake up to do nothing", which is the number a polled 16550 makes
/// expensive: every wake costs the round trip out of `wfi` plus whatever the lap
/// prints, and a periodic report that says nothing is pure cost.
static IDLE_WAKES: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Idle wakes so far, for the speed report. Read-only, and the only consumer.
pub fn idle_wakes() -> u64 {
    IDLE_WAKES.load(core::sync::atomic::Ordering::Relaxed)
}

fn idle(now: u64, until: u64) {
    #[cfg(not(feature = "wyse"))]
    let mut wake = usb::next_wake(now).min(until).min(net::next_wake(now)).min(sound::next_wake(now));
    #[cfg(feature = "wyse")]
    let mut wake = usb::next_wake(now)
        .min(until)
        .min(net::next_wake(now))
        .min(sound::next_wake(now))
        .min(hda::kern::next_wake(now));
    #[cfg(feature = "pi5")]
    {
        wake = wake.min(fan::next_wake());
    }
    // Pi only: the PL011 ring is sent from here before the sleep. On the Wyse
    // the transmitter-empty interrupt sends it.
    #[cfg(not(feature = "wyse"))]
    uart::drain();
    if vfs::checking() || swap::busy() || uart::pending() || block::busy() {
        wake = wake.min(now.saturating_add(timer::us_to_ticks(1_000)));
    }
    if let Some(t) = input::next_deadline() {
        wake = wake.min(t);
    }
    #[cfg(not(feature = "wyse"))]
    if let Some(t) = bluetooth::next_wake(now) {
        wake = wake.min(t);
    }
    if let Some(t) = console::settle(now) {
        wake = wake.min(t);
    }
    cpu::irq_disable();
    let start = timer::now();
    #[cfg(not(feature = "wyse"))]
    let awake = !uart::has_input() && !input::has_input() && !bluetooth::has_input();
    #[cfg(feature = "wyse")]
    let awake = !uart::has_input() && !input::has_input();
    if awake && start < wake {
        timer::wake_at(wake);
        if smp::waiting() {
            cpu::irq_enable();
            #[cfg(not(feature = "wyse"))]
            smp::core0_rest(wake);
            #[cfg(feature = "wyse")]
            crate::idle::park(0, start, Some(wake));
        } else {
            cpu::wfi();
        }
        timer::add_idle(timer::now().saturating_sub(start));
        IDLE_WAKES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }
    cpu::irq_enable();
}

// The wait a command does while it runs, the same on both boards: one round is one
// pass of the main loop, with the same laps and accounting. Left out on purpose: the
// console session, which is the caller, the actions a pass may take, and any step
// that can run past `until` - the caller waits for those, so they must not wait here.
fn pump(ahead: &mut VecDeque<u8>, until: Option<u64>, want: shell::Want) -> shell::Poll {
    let _kernel = console::kernel_output();
    loop {
        if let Some(p) = shell::from_queue(ahead, want) {
            return p;
        }
        let now = timer::now();
        smp::count_pass(0);
        smp::note_pass();
        let _polling = console::polling();
        polls(now);
        power::watchdog_pet(WATCHDOG_SECONDS);
        while let Some(b) = uart::read_byte().or_else(keyboard) {
            shell::queue_key(ahead, b, TYPEAHEAD);
        }
        {
            let _part = smp::section(smp::LAP_SERVICES);
            shell::step_services();
        }
        {
            let _part = smp::section(smp::LAP_WINSERVER);
            winserver::poll(now);
        }
        // No share job here: `ctl_files::step` runs one to its end and waits inside
        // it, up to the whole connect time, so a command would wait for the job.
        if let Some(p) = shell::from_queue(ahead, want) {
            return p;
        }
        match until {
            Some(t) if timer::now() < t => {
                let _part = smp::section(smp::LAP_IDLE);
                idle(now, t.min(now.saturating_add(timer::us_to_ticks(1_000_000))).min(shell::service_wake().unwrap_or(u64::MAX)));
            }
            _ => return shell::Poll::Idle,
        }
    }
}

#[cfg(not(feature = "wyse"))]
fn setup_heap(info: &board::Info, dtb: u64) -> u64 {
    let floor = dma::pool_range().1;
    let map = initrd::memory(dtb, board::RAM_START, info.ram_end);
    let mut ram = [(0u64, 0u64); 16];
    let mut count = 0;
    if let Some(m) = &map {
        for &(s, e) in &m.ram[..m.ram_len] {
            if e > s && count < ram.len() {
                ram[count] = (s, e);
                count += 1;
            }
        }
    }
    if count == 0 {
        ram[0] = (board::RAM_START, info.ram_end);
        count = 1;
    }
    let mut holes = [(0u64, 0u64); 32];
    let mut n = 0;
    let mut hole = |s: u64, e: u64| {
        if e > s && n < holes.len() {
            holes[n] = (s & !0xFFF, e.next_multiple_of(0x1000));
            n += 1;
        }
    };
    hole(0, floor);
    if let Some((s, e)) = initrd::range() {
        hole(s, e);
    }
    if let Some(fb) = &info.framebuffer {
        hole(fb.base as u64, fb.base as u64 + fb.size as u64);
    }
    if let Some((s, e)) = v3d::memory() {
        hole(s, e);
    }
    if let Some(m) = &map {
        for &(s, e) in &m.reserved[..m.reserved_len] {
            hole(s, e);
        }
    }
    let holes = &holes[..n];
    let mut total = 0;
    for &(start, end) in &ram[..count] {
        total += end - start;
        let mut at = start;
        while at < end {
            if let Some(&(_, e)) = holes.iter().filter(|h| h.0 <= at && at < h.1).max_by_key(|h| h.1) {
                at = e;
                continue;
            }
            let stop = holes.iter().filter(|h| h.0 > at && h.0 < end).map(|h| h.0).min().unwrap_or(end);
            let (s, e) = if at >= info.ram_end || stop > info.ram_end {
                let low_end = stop.min(info.ram_end).max(at);
                if low_end > at {
                    heap::add(at, low_end);
                }
                let high = at.max(info.ram_end).next_multiple_of(2 << 20);
                (high, mmu::map_ram(high, stop))
            } else {
                (at, stop)
            };
            heap::add(s, e);
            at = stop;
        }
    }
    total
}

pub fn save_log() {
    let log = console::log_text();
    vfs::with(|v| {
        if v.can_save() {
            let _ = v.save("boot.log", &log);
        }
    });
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    power::panic(info)
}
