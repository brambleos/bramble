#![no_std]
#![no_main]
#![cfg_attr(feature = "virt", allow(dead_code))]

extern crate alloc;

mod accounts;
mod app;
mod block;
mod bluetooth;
mod board;
mod cache;
mod clock;
mod console;
mod cpu;
mod cursor;
mod crypt;
mod dma;
mod ed25519;
mod exception;
#[cfg(feature = "pi5")]
mod fan;
mod fiber;
mod font;
mod framebuffer;
mod gpu;
mod fs;
mod gfx;
mod health;
mod heap;
mod initrd;
mod input;
mod irq;
mod mailbox;
mod mmio;
mod mmu;
mod net;
mod netfs;
mod notify;
#[cfg(not(feature = "pi3"))]
mod pcie;
mod power;
mod prefs;
mod process;
mod ramfs;
mod selftest;
#[cfg(any(feature = "qemu-exit", feature = "sim"))]
mod semihost;
#[cfg(not(feature = "virt"))]
mod sd;
#[cfg(all(any(feature = "pi3", feature = "pi5"), not(feature = "qemu")))]
mod sdio;
mod sha1;
mod sha512;
mod shell;
mod shutdown;
mod smp;
mod sound;
mod swap;
mod sync;
mod syscall;
mod task;
mod timer;
mod tz;
mod uart;
mod update;
mod usb;
#[cfg(any(feature = "pi3", feature = "pi4"))]
mod vchiq;
mod v3d;
mod vfs;
mod wifi;
mod winserver;

use alloc::collections::VecDeque;
use core::panic::PanicInfo;

core::arch::global_asm!(include_str!("boot.s"));

const WATCHDOG_SECONDS: u32 = 15;
const TYPEAHEAD: usize = 256;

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
    if let Some(fb) = info.framebuffer {
        console::attach_screen(fb);
    }
    gpu::init(info.framebuffer);
    dma::init();
    let found = initrd::locate(dtb, board::RAM_START, info.ram_end);
    let ram_total = setup_heap(&info, dtb);
    gfx::font::install();
    process::set_machine(board::name(info.revision), ram_total);
    process::init(start);
    clock::init();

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
    v3d::init(dtb);
    cpu::irq_enable();
    smp::start();

    let ok = selftest::run();
    #[cfg(not(feature = "qemu-exit"))]
    if power::watchdog_start(WATCHDOG_SECONDS) {
        println!("watchdog armed: {WATCHDOG_SECONDS} s");
    }
    #[cfg(not(feature = "virt"))]
    sd::init();
    #[cfg(feature = "pi5")]
    net::gem::probe();
    usb::init();
    sound::init();
    #[cfg(feature = "pi5")]
    fan::init();
    wifi::init();
    bluetooth::init();
    let (keyboards, mice) = usb::input_devices();
    println!("input: {keyboards} keyboard(s), {mice} mouse/mice, serial console");
    net::init();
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
    shell::restore_packages();
    health::start();
    update::boot();
    net::load_config();
    tz::init();
    net::pf::load_config();
    shell::load_names();
    wifi::autojoin();
    bluetooth::load_pairings();
    save_log();
    let mut session = shell::Session::new(board::name(info.revision), ram_total, start);
    shell::start_at_boot(board::name(info.revision), ram_total, start);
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
            println!("windowserver: no window server is installed; the text console has the screen");
        }
        session.start();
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
fn input_test(session: &mut shell::Session) -> bool {
    println!("input test: log in, type, move the mouse, then run poweroff");
    session.start();
    let outcome = run(session, Some(timer::deadline_us(90_000_000)));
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

enum Outcome {
    Reboot,
    PowerOff,
    #[cfg_attr(not(feature = "qemu-exit"), allow(dead_code))]
    TimedOut,
}

fn run(session: &mut shell::Session, deadline: Option<u64>) -> Outcome {
    let mut ahead = VecDeque::new();
    loop {
        let now = timer::now();
        usb::poll(now);
        sound::poll(now);
        input::tick(now);
        bluetooth::poll(now);
        net::poll(now);
        #[cfg(feature = "pi5")]
        fan::poll(now);
        health::poll(now);
        vfs::poll();
        session.tick(now);
        shell::step_services();
        winserver::poll(now);
        shell::step_share_jobs(&mut |until| {
            pump(&mut ahead, Some(until), shell::Want::Quiet);
        });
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
            match session.feed(b, timer::now(), &mut tick) {
                shell::Action::None => {}
                shell::Action::Reboot => return Outcome::Reboot,
                shell::Action::PowerOff => return Outcome::PowerOff,
            }
        }
        power::watchdog_pet(WATCHDOG_SECONDS);
        if deadline.is_some_and(|d| now > d) {
            return Outcome::TimedOut;
        }
        let mut wake = now.saturating_add(timer::us_to_ticks(1_000_000));
        for t in [session.next_deadline(), deadline, shell::service_wake(), winserver::next_wake()].into_iter().flatten() {
            wake = wake.min(t);
        }
        idle(now, wake);
    }
}

fn keyboard() -> Option<u8> {
    if winserver::owns_input() { None } else { input::read_byte() }
}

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
}

fn idle(now: u64, until: u64) {
    let mut wake = usb::next_wake(now).min(until).min(net::next_wake(now)).min(sound::next_wake(now));
    #[cfg(feature = "pi5")]
    {
        wake = wake.min(fan::next_wake());
    }
    if vfs::checking() || swap::busy() {
        wake = wake.min(now.saturating_add(timer::us_to_ticks(1_000)));
    }
    if let Some(t) = input::next_deadline() {
        wake = wake.min(t);
    }
    if let Some(t) = bluetooth::next_wake(now) {
        wake = wake.min(t);
    }
    cpu::irq_disable();
    let start = timer::now();
    if !uart::has_input() && !input::has_input() && !bluetooth::has_input() && start < wake {
        timer::wake_at(wake);
        if smp::waiting() {
            cpu::irq_enable();
            cpu::wfe();
        } else {
            cpu::wfi();
        }
        timer::add_idle(timer::now().saturating_sub(start));
    }
    cpu::irq_enable();
}

fn pump(ahead: &mut VecDeque<u8>, until: Option<u64>, want: shell::Want) -> shell::Poll {
    loop {
        if let Some(p) = shell::from_queue(ahead, want) {
            return p;
        }
        let now = timer::now();
        usb::poll(now);
        sound::poll(now);
        input::tick(now);
        bluetooth::poll(now);
        net::poll(now);
        #[cfg(feature = "pi5")]
        fan::poll(now);
        health::poll(now);
        vfs::poll();
        power::watchdog_pet(WATCHDOG_SECONDS);
        while let Some(b) = uart::read_byte().or_else(keyboard) {
            shell::queue_key(ahead, b, TYPEAHEAD);
        }
        shell::step_services();
        winserver::poll(now);
        if let Some(p) = shell::from_queue(ahead, want) {
            return p;
        }
        match until {
            Some(t) if timer::now() < t => idle(now, t.min(now.saturating_add(timer::us_to_ticks(1_000_000))).min(shell::service_wake().unwrap_or(u64::MAX))),
            _ => return shell::Poll::Idle,
        }
    }
}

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
