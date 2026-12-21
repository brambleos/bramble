//! System Information: what this Bramble machine is, in prose you can copy out.
//!
//! One `Facts` snapshot feeds both the window and the plain-text report, so the two
//! cannot disagree. The facts are re-read from the kernel every `REFRESH_US`, and only
//! while a window is on screen.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use super::assoc;
use crate::prefs;
use bramble_draw::ui::{human, mac, mem_size};
use crate::gfx::rgb;
#[cfg(not(feature = "wyse"))]
use crate::{board, dma, mailbox, wifi};
use crate::{accounts, block, clock, cpu, gpu, heap, initrd, mmu, net, shell, smp, timer, usb, vfs};

const SECTIONS: [&str; 7] = ["Overview", "Hardware", "Memory", "Displays", "Storage", "Network", "Software"];
const LABEL: usize = 22;
const KERNEL: u32 = rgb(48, 128, 255);
#[cfg(not(feature = "wyse"))]
const CLOCK_ARM: u32 = mailbox::CLOCK_ARM;
#[cfg(not(feature = "wyse"))]
const CLOCK_CORE: u32 = mailbox::CLOCK_CORE;
const HEAP: u32 = rgb(52, 199, 89);
const POOL: u32 = rgb(255, 176, 32);
const CACHE: u32 = rgb(175, 82, 222);
const FREE: u32 = rgb(142, 142, 147);

#[derive(Clone)]
struct Part {
    label: &'static str,
    bytes: u64,
    color: u32,
}

/// One card of the pane: an optional heading, label and value rows, an optional
/// capacity bar, fixed text lines and a closing note.
#[derive(Clone)]
struct Block {
    heading: Option<String>,
    rows: Vec<(String, String)>,
    bar: Vec<Part>,
    total: u64,
    lines: Vec<String>,
    note: Option<String>,
    /// The bar measures memory, so its legend counts in powers of two;
    /// the other bars measure disks and files and count in powers of ten.
    mem: bool,
}

impl Block {
    fn card(heading: &str, list: Vec<(&str, String)>) -> Self {
        Block {
            heading: Some(String::from(heading)),
            rows: rows(list),
            bar: Vec::new(),
            total: 0,
            lines: Vec::new(),
            note: None,
            mem: false,
        }
    }

    fn plain(heading: &str) -> Self {
        Block::card(heading, Vec::new())
    }
}

fn size(bytes: u64) -> String {
    human(bytes)
}

fn rate(hz: Option<u32>) -> String {
    hz.map_or_else(|| String::from("not reported"), |h| format!("{} MHz", (h + 500_000) / 1_000_000))
}

fn temp_text(t: Option<u32>) -> String {
    match t {
        Some(t) => format!("{}.{} °C", t / 1000, t % 1000 / 100),
        None => String::from(if cfg!(feature = "wyse") { "not reported by the processor" } else { "not reported by the firmware" }),
    }
}

/// The firmware's throttle and under-voltage bits, in words.
fn throttle_text(bits: Option<u32>) -> String {
    let Some(bits) = bits else {
        return String::from("not reported by the firmware");
    };
    const NAMES: [(&str, u32); 6] = [
        ("over-voltage", 1),
        ("under-voltage", 1 << 1),
        ("the ARM frequency is capped", 1 << 2),
        ("temperature limit reached", 1 << 3),
        ("the soft temperature limit is active", 1 << 4),
        ("temperature limit exceeded again", 1 << 16),
    ];
    let held: Vec<&str> = NAMES.iter().filter(|(_, b)| bits & *b != 0).map(|(n, _)| *n).collect();
    if held.is_empty() {
        format!("nothing, and nothing was capped (flags {bits:#08x})")
    } else {
        format!("{} (flags {bits:#08x})", held.join(", "))
    }
}

fn hex(bits: Option<u32>) -> String {
    bits.map_or_else(|| String::from("not reported"), |v| format!("{v:#04x}"))
}

fn clock_text(epoch: u64) -> String {
    let c = clock::civil(prefs::local(epoch));
    format!("{:04}-{:02}-{:02} {:02}:{:02}", c.year, c.month, c.day, c.hour, c.minute)
}

fn built_text() -> String {
    clock_text(env!("BRAMBLE_BUILD_EPOCH").parse().unwrap_or(0))
}

fn long_uptime(s: u64) -> String {
    let (d, h, m) = (s / 86_400, s / 3600 % 24, s / 60 % 60);
    let words = |n: u64, one: &str, many: &str| format!("{} {}", n, if n == 1 { one } else { many });
    match (d, h) {
        (0, 0) => words(m, "minute", "minutes"),
        (0, _) => format!("{} {}", words(h, "hour", "hours"), words(m, "minute", "minutes")),
        _ => format!("{} {}", words(d, "day", "days"), words(h, "hour", "hours")),
    }
}

fn rows(list: Vec<(&str, String)>) -> Vec<(String, String)> {
    list.into_iter().map(|(l, v)| (String::from(l), v)).collect()
}

fn yes(on: bool) -> String {
    String::from(if on { "yes" } else { "no" })
}

fn kind_text(kind: &str) -> String {
    match kind {
        "bramblefs" => String::from("BrambleFS"),
        "vfat" => String::from("FAT32"),
        "exfat" => String::from("exFAT"),
        "ext2" | "ext3" | "ext4" => String::from(kind),
        "ramfs" => String::from("in memory"),
        "tmpfs" => String::from("in memory"),
        k => String::from(k).to_uppercase(),
    }
}

fn volume_name(v: &vfs::Volume) -> String {
    if v.system && (v.path.is_empty() || v.path == "/") { String::from("Bramble") } else { v.name.clone() }
}

fn link_status(l: &net::Info) -> String {
    if !l.up {
        return String::from("down");
    }
    match l.addr {
        Some(_) => String::from("up"),
        None if l.addrs6.iter().any(|a| a.state.usable() && !net::ipv6::link_local(&a.ip)) => String::from("up, IPv6 only"),
        None => String::from("up, no address yet"),
    }
}

fn mac_text(hardware: [u8; 6]) -> String {
    if hardware == [0u8; 6] { String::from("not reported") } else { mac(hardware) }
}

fn ips(list: &[net::Ip]) -> String {
    if list.is_empty() {
        return String::from("none");
    }
    list.iter().map(|&ip| net::show(ip)).collect::<Vec<_>>().join(", ")
}

fn fact(slot: &AtomicU64) -> Option<u32> {
    let v = slot.load(Ordering::Relaxed);
    (v != u64::MAX).then_some(v as u32)
}

fn fan_level() -> Option<usize> {
    #[cfg(feature = "pi5")]
    {
        crate::fan::status().map(|(_, level)| level)
    }
    #[cfg(not(feature = "pi5"))]
    {
        None
    }
}

/// Everything the window shows, read from the kernel in one go.
#[derive(Clone)]
struct Facts {
    board: String,
    revision: Option<u32>,
    build: &'static str,
    soc: &'static str,
    core: &'static str,
    part: Option<u32>,
    stepping: Option<(u32, u32)>,
    cores: usize,
    caps: String,
    ram: u64,
    kernel: u64,
    heap_used: u64,
    heap_size: u64,
    dma_used: u64,
    dma_pool: u64,
    files: u64,
    quota: u64,
    card: (usize, usize, u64),
    swap: (u64, u64),
    nodes: usize,
    node_limit: usize,
    temp: Option<u32>,
    flags: Option<u32>,
    fan: Option<usize>,
    arm_hz: Option<u32>,
    core_hz: Option<u32>,
    reset: Option<u32>,
    milliamps: Option<u32>,
    links: Vec<net::Info>,
    #[cfg(not(feature = "wyse"))]
    wifi: Option<wifi::Status>,
    usb: Vec<String>,
    disks: Vec<block::Info>,
    volumes: Vec<vfs::Volume>,
    compositing: String,
    fb: Option<(u32, u32, u32, u32)>,
    procs: usize,
    ssh: bool,
    users: usize,
    apps: Vec<String>,
    packages: usize,
    commands: usize,
    devtools: bool,
    initrd: (usize, usize),
    up_s: u64,
    user: String,
    timed: Option<String>,
}

#[cfg(not(feature = "wyse"))]
fn caps_text((cap, cap2): (u64, u64)) -> String {
    let mut held: Vec<&str> = Vec::new();
    if cap & 1 << 11 != 0 {
        held.push("floating point");
    }
    if cap & 1 << 12 != 0 {
        held.push("NEON");
    }
    if cap & 1 << 1 != 0 {
        held.push("AES");
    }
    if cap2 & 1 << 5 != 0 {
        held.push("SHA-1");
    }
    if cap2 & 1 << 13 != 0 {
        held.push("SHA-256 and SHA-512");
    }
    if held.is_empty() {
        return String::from("none reported");
    }
    held.join(", ")
}

fn usb_lines() -> Vec<String> {
    let mut text = String::new();
    usb::list(&mut text);
    text.lines().filter(|l| !l.trim().is_empty()).map(String::from).collect()
}

fn extras() -> (bool, usize) {
    vfs::with(|fs| {
        let tools = fs.resolve(vfs::ROOT, "/usr/bin/gcc").is_ok();
        let packages = fs
            .resolve(vfs::ROOT, vfs::PACKAGES)
            .ok()
            .and_then(|id| fs.children(id).ok())
            .map_or(0, |kids| kids.len());
        (tools, packages)
    })
    .unwrap_or((false, 0))
}

fn facts(info: &SysInfo, user: &str) -> Facts {
    let (heap_used, heap_size) = heap::usage();
    #[cfg(not(feature = "wyse"))]
    let (dma_used, dma_pool) = dma::usage();
    #[cfg(feature = "wyse")]
    let (dma_used, dma_pool) = (0usize, 0usize);
    let (files, quota, nodes, node_limit) = vfs::with(|fs| fs.usage()).unwrap_or((0, 0, 0, 0));
    let (devtools, packages) = extras();
    let procs = crate::process::list();
    let fb = gpu::framebuffer();
    #[cfg(not(feature = "wyse"))]
    #[cfg(not(feature = "wyse"))]
    let (revision, soc, temp, flags, arm_hz, core_hz, wifi_status) = (mailbox::board_revision().filter(|&r| r != 0), board::SOC, mailbox::temperature(), mailbox::throttled(), mailbox::clock_rate(CLOCK_ARM), mailbox::clock_rate(CLOCK_CORE), wifi::status().ok());
    #[cfg(feature = "wyse")]
    // No mailbox, DMA pool or Wi-Fi on this machine: the Hardware and Network
    // pages leave those facts out. The temperature is the processor's own.
    let (revision, soc, temp, flags, arm_hz, core_hz): (Option<u32>, &'static str, Option<u32>, Option<u32>, Option<u32>, Option<u32>) = (None, "Intel", crate::thermal::milli_celsius(), None, None, None);
    Facts {
        board: String::from(info.board),
        revision,
        build: {
            #[cfg(not(feature = "wyse"))]
            let build = board::BUILD;
            #[cfg(feature = "wyse")]
            let build = "Wyse 5070";
            build
        },
        soc,
        core: cpu::model(),
        part: cpu::part(),
        stepping: cpu::stepping(),
        cores: smp::online().max(1),
        #[cfg(not(feature = "wyse"))]
        caps: caps_text(cpu::hwcap()),
        #[cfg(feature = "wyse")]
        caps: cpu::features(),
        ram: info.ram,
        kernel: mmu::kernel_size(),
        heap_used: heap_used as u64,
        heap_size: heap_size as u64,
        dma_used: dma_used as u64,
        dma_pool: dma_pool as u64,
        files: files as u64,
        quota: quota as u64,
        card: vfs::layers(),
        swap: crate::swap::totals(),
        nodes,
        node_limit,
        temp,
        flags,
        fan: fan_level(),
        arm_hz,
        core_hz,
        reset: fact(&initrd::POWER_RESET),
        milliamps: fact(&initrd::MAX_CURRENT),
        links: net::interfaces(),
        #[cfg(not(feature = "wyse"))]
        wifi: wifi_status,
        usb: usb_lines(),
        disks: block::list(),
        volumes: vfs::with(|fs| fs.volumes()).unwrap_or_default(),
        compositing: gpu::compositing(),
        fb: fb.map(|f| (f.width, f.height, f.pitch, f.bus)),
        procs: procs.len(),
        ssh: procs.iter().any(|p| p.name.contains("dropbear")),
        users: accounts::count(),
        apps: assoc::installed_apps(None).into_iter().filter(|a| !a.hidden).map(|a| a.title).collect(),
        packages,
        commands: shell::command_names().len(),
        devtools,
        initrd: initrd::summary(),
        up_s: timer::ticks_to_us(timer::now().saturating_sub(info.boot)) / 1_000_000,
        user: String::from(user),
        timed: net::sntp::last(),
    }
}

fn capacity(vols: &[vfs::Volume]) -> (u64, u64) {
    let (mut total, mut free) = (0u64, 0u64);
    for v in vols {
        if v.total == 0 {
            continue;
        }
        total += v.total;
        free += v.free;
    }
    (total, free)
}

fn percent(part: u64, total: u64) -> u64 {
    if total == 0 {
        0
    } else {
        ((part as u128 * 100) / total as u128).min(100) as u64
    }
}

/// The cards for one section. The window and the text report both come from here.
fn cards(f: &Facts, at: usize, screen: (u32, u32)) -> Vec<Block> {
    match at {
        0 => {
            let (total, free) = capacity(&f.volumes);
            let mut b = Block::card(
                "This machine",
                vec![
                    ("Model", f.board.clone()),
                    ("Chip", format!("{} × {}", f.cores, f.core)),
                    ("Memory", mem_size(f.ram)),
                    ("Bramble", format!("Version {}", env!("CARGO_PKG_VERSION"))),
                    ("Display", format!("{} × {}", screen.0, screen.1)),
                    ("Up for", long_uptime(f.up_s)),
                ],
            );
            if total > 0 {
                b.bar = vec![Part { label: "Used", bytes: total - free, color: prefs::accent() }, Part { label: "Free", bytes: free, color: FREE }];
                b.total = total;
            }
            // The Wyse is one of the machines Bramble runs on, so its sentence
            // says so; on the card builds the original wording stands.
            b.note = Some(String::from(if cfg!(feature = "wyse") {
                "Bramble's kernel is written new in Rust and implements the Linux system call interface, so ordinary POSIX programs run on it. It runs on Raspberry Pi 3, 4 and 5 and on the Wyse 5070."
            } else {
                "Bramble's kernel is written new in Rust and implements the Linux system call interface, so ordinary POSIX programs run on it. It boots Raspberry Pi 3, 4 and 5 from one card."
            }));
            vec![b]
        }
        1 => {
            let machine = Block::card(
                "Board",
                vec![
                    ("Model", f.board.clone()),
                    ("SoC", String::from(f.soc)),
                    ("Cores", format!("{} × {}", f.cores, f.core)),
                    ("Core stepping", match f.stepping {
                        Some((model, step)) if cfg!(feature = "wyse") => format!("family 6, model {model}, stepping {step}"),
                        Some((v, r)) => format!("r{v}p{r} (part {:#05x})", f.part.unwrap_or(0)),
                        None => if cfg!(feature = "wyse") { String::from("not reported") } else { String::from("not an Arm core identity") },
                    }),
                    ("Instruction set", if cfg!(feature = "wyse") { String::from("x86-64") } else { String::from("ARMv8-A, 64-bit") }),
                    ("Extensions", f.caps.clone()),
                    ("Revision", hex(f.revision)),
                    ("Firmware", if cfg!(feature = "wyse") { String::from("not reported") } else { String::from("the GPU firmware on the SD card, through the property mailbox") }),
                ],
            );
            let mut power = Block::card(
                "Power and heat",
                vec![
                    ("CPU temperature", temp_text(f.temp)),
                    ("Throttling", throttle_text(f.flags)),
                    ("Fan", match f.fan {
                        Some(level) => format!("speed {} of 4", level + 1),
                        None => String::from("nothing to control"),
                    }),
                    ("ARM clock", rate(f.arm_hz)),
                    ("Core clock", rate(f.core_hz)),
                    ("Reset flags", hex(f.reset)),
                    ("Supply limit", f.milliamps.map_or_else(|| String::from("not reported"), |ma| format!("{ma} mA"))),
                ],
            );
            // No mailbox on the Wyse: its processor answers for itself, and the
            // firmware's fields do not exist there.
            #[cfg(feature = "wyse")]
            {
                power.rows = rows(vec![
                    ("CPU temperature", temp_text(f.temp)),
                    ("Processor clock", crate::pstate::speeds().map_or_else(|| String::from("not reported"), |(base, top)| if top > base { format!("{base} MHz, up to {top} MHz") } else { format!("{base} MHz") })),
                    ("Fan", String::from("none; the case cools the processor")),
                ]);
            }
            power.note = Some(String::from(if cfg!(feature = "wyse") {
                "Bramble reads the temperature from the processor itself, only while this window is open."
            } else {
                "The firmware reports temperature, clocks and throttle flags; Bramble asks it only while this window is open. The fan follows the same steps as Raspberry Pi OS."
            }));
            let mut usb = Block::plain("USB");
            usb.lines = f.usb.clone();
            vec![machine, power, usb]
        }
        2 => {
            let used = f.kernel + f.dma_used + f.heap_used;
            let free = f.ram.saturating_sub(used + f.files);
            let mut mem_rows = vec![
                ("Size", mem_size(f.ram)),
                ("Kernel image", mem_size(f.kernel)),
                ("Kernel heap", format!("{} of {} in use", mem_size(f.heap_used), mem_size(f.heap_size))),
            ];
            // The Wyse has no DMA pool; its row would read zero of zero.
            if !cfg!(feature = "wyse") {
                mem_rows.push(("DMA pool", format!("{} of {} in use", mem_size(f.dma_used), mem_size(f.dma_pool))));
            }
            mem_rows.push(("Files in memory", format!("{} of {}", mem_size(f.files), mem_size(f.quota))));
            mem_rows.push(("Open files and folders", format!("{} of {} nodes", f.nodes, f.node_limit)));
            let mut b = Block::card("Physical memory", mem_rows);
            if f.card.0 > 0 {
                let media = if cfg!(feature = "wyse") { "disk" } else { "SD card" };
                let pkg_word = if f.card.0 == 1 { String::from("1 package") } else { format!("{} packages", f.card.0) };
                b.rows.push((String::from("Package files"), format!("{} in {pkg_word}, read from the {media}, not held in memory", size(f.card.2))));
            }
            b.rows.push((String::from("Swap"), match f.swap {
                (0, _) => String::from("off"),
                (total, free) => format!("{} of {} in use", size(total.saturating_sub(free)), size(total)),
            }));
            b.bar = vec![
                Part { label: "Kernel", bytes: f.kernel, color: KERNEL },
                Part { label: "Heap", bytes: f.heap_used, color: HEAP },
                Part { label: "DMA", bytes: f.dma_used, color: POOL },
                Part { label: "Files", bytes: f.files, color: CACHE },
                Part { label: "Free", bytes: free, color: FREE },
            ];
            b.total = f.ram;
            b.mem = true;
            let mut how = Block::plain("How Bramble uses it");
            // The Wyse has no mailbox and no DMA pool, so its version of the
            // note drops them and says disk instead of SD card.
            how.note = Some(String::from(if cfg!(feature = "wyse") {
                "The kernel heap holds the kernel's structures and the memory of running programs. When it runs low, file pages read from the disk are dropped first, then pages programs have not touched lately go to swap and come back when they are touched. Files in memory are the folders that are not kept on the disk."
            } else {
                "The kernel heap holds the kernel's structures and the memory of running programs. When it runs low, file pages read from the SD card are dropped first, then pages programs have not touched lately go to swap and come back when they are touched. The DMA pool holds buffers devices read into, and files in memory are the folders that are not kept on the SD card."
            }));
            vec![b, how]
        }
        3 => {
            let mut b = Block::card(
                "Display",
                vec![
                    ("Resolution", format!("{} × {}", screen.0, screen.1)),
                    ("Colour depth", String::from("32-bit, 8 bits a channel")),
                    ("Frame buffer", match f.fb {
                        Some((w, h, pitch, bus)) => format!("{} × {}, {} bytes a line, firmware address {bus:#010x}", w, h, pitch),
                        None => String::from("none, no screen was found at boot"),
                    }),
                    ("Composited", f.compositing.clone()),
                    ("Text", String::from("Inter for the desktop, DejaVu Sans Mono, JetBrains Mono, Fira Mono and Courier Prime for Terminal")),
                ],
            );
            b.note = Some(String::from(if cfg!(feature = "wyse") {
                "The CPU draws each window into memory and recomposes only the parts that changed."
            } else {
                "The CPU draws each window into memory and recomposes only the parts that changed. On the Pi 3B and Pi 5 the pointer, the dock, the menu bar, menus, alerts and a window being dragged are hardware planes over the desktop."
            }));
            vec![b]
        }
        4 => {
            let mut out = Vec::new();
            for v in &f.volumes {
                let mut b = Block::card(
                    &volume_name(v),
                    vec![],
                );
                b.rows = rows(vec![
                    ("Format", kind_text(v.kind)),
                    ("Capacity", size(v.total)),
                    ("Available", size(v.free)),
                    ("Mounted at", if v.path.is_empty() { String::from("/") } else { v.path.clone() }),
                    ("Device", if v.device.is_empty() { String::from("memory") } else { v.device.clone() }),
                    ("Model", if v.model.is_empty() { String::from("not reported") } else { v.model.clone() }),
                    (if cfg!(feature = "wyse") { "Kept on the disk" } else { "Kept on the card" }, yes(v.system)),
                    ("Writable", yes(!v.read_only)),
                ]);
                if v.total > 0 {
                    b.bar = vec![
                        Part { label: "Used", bytes: v.total - v.free, color: prefs::accent() },
                        Part { label: "Free", bytes: v.free, color: FREE },
                    ];
                    b.total = v.total;
                }
                if let Some(h) = &v.health {
                    b.rows.push((String::from("Health"), h.clone()));
                }
                if let Some(c) = &v.checked {
                    b.rows.push((String::from("Last checked"), c.clone()));
                }
                out.push(b);
            }
            for d in &f.disks {
                out.push(Block::card(
                    "Disk",
                    vec![
                        ("Device", d.name.clone()),
                        ("Model", if d.model.is_empty() { String::from("not reported") } else { d.model.clone() }),
                        ("Size", size(d.bytes())),
                        ("Block size", format!("{} bytes", d.block_size)),
                        ("Kind", String::from(if d.system { "system disk" } else if d.removable { "removable" } else { "internal" })),
                        ("Writable", yes(!d.read_only)),
                    ],
                ));
            }
            if out.is_empty() {
                let mut b = Block::plain("Storage");
                b.note = Some(String::from("No disks. Folders live in memory, so they last until the next restart."));
                out.push(b);
            }
            out
        }
        5 => {
            let mut out = Vec::new();
            for l in &f.links {
                let mut b = Block::card(&l.name, vec![]);
                b.rows = rows(vec![
                    ("Status", link_status(l)),
                        ("Speed", l.speed.as_ref().map_or_else(|| String::from("unknown"), net::link_text)),
                        ("Hardware address", mac_text(l.mac)),
                        ("IP address", l.addr.map_or_else(|| String::from("none"), |(ip, p)| format!("{}/{}", net::show(ip), p))),
                        ("Subnet mask", l.addr.map_or_else(|| String::from("none"), |(_, p)| net::show(mmask(p)))),
                        ("Router", l.gateway.map_or_else(|| String::from("none"), net::show)),
                        ("Name servers", ips(&l.dns)),
                    ("Configuration", String::from(l.dhcp)),
                ]);
                let mut v6: Vec<&net::Addr6> = l.addrs6.iter().filter(|a| a.state.usable()).collect();
                v6.sort_by_key(|a| net::ipv6::link_local(&a.ip));
                if !v6.is_empty() {
                    b.rows.push((String::from("IPv6 addresses"), v6.iter().map(|a| format!("{}/{}", net::ipv6::show(a.ip), a.prefix)).collect::<Vec<_>>().join(", ")));
                }
                if let Some((r, _)) = l.routers6.first() {
                    b.rows.push((String::from("IPv6 router"), net::ipv6::show(*r)));
                }
                if !l.dns6.is_empty() {
                    b.rows.push((String::from("IPv6 name servers"), l.dns6.iter().map(|d| net::ipv6::show(*d)).collect::<Vec<_>>().join(", ")));
                }
                if let Some(left) = l.lease_left_s {
                    b.rows.push((String::from("Lease left"), format!("{} min", left / 60)));
                }
                b.rows.extend([
                    (String::from("Received"), format!("{} in {} packets", size(l.stats.rx_bytes), l.stats.rx_packets)),
                    (String::from("Sent"), format!("{} in {} packets", size(l.stats.tx_bytes), l.stats.tx_packets)),
                    (String::from("Dropped"), format!("{}", l.stats.dropped)),
                ]);
                out.push(b);
            }
            #[cfg(not(feature = "wyse"))]
            if let Some(w) = &f.wifi {
                let mut b = Block::card(
                    "Wi-Fi",
                    vec![
                        ("Chip", String::from(w.chip)),
                        ("Firmware", w.firmware.clone()),
                        ("Status", w.state.clone()),
                        ("Network", w.network.clone().unwrap_or_else(|| String::from("not connected"))),
                        ("Signal", w.rssi.map_or_else(|| String::from("unknown"), |r| format!("{r} dBm"))),
                        ("Hardware address", mac_text(w.mac)),
                    ],
                );
                b.note = Some(String::from("WPA2 is done by the chip's own supplicant; Bramble drives the chip itself over SDIO."));
                out.push(b);
            }
            if out.is_empty() {
                let mut b = Block::plain("Network");
                b.note = Some(String::from(if cfg!(feature = "wyse") {
                    "No network interfaces were found on this machine."
                } else {
                    "No interfaces. Wired Ethernet is built into the Pi 3B, 3B+ and Pi 5, Wi-Fi into the Pi 3B and the Pi 5, and QEMU has one on the virt board."
                }));
                out.push(b);
            }
            out
        }
        _ => {
            let system = Block::card(
                "System",
                vec![
                    ("Bramble version", String::from(env!("CARGO_PKG_VERSION"))),
                    // Matches uname: the card builds report aarch64, the Wyse its own architecture.
                    ("Kernel", format!("#1 SMP {}, built {}", if cfg!(feature = "wyse") { "PREEMPT x86_64" } else { "aarch64" }, built_text())),
                    ("Board build", String::from(f.build)),
                    ("Host name", crate::syscall::hostname()),
                    ("Time", format!("{} ({})", clock_text(clock::now()), time_source(f))),
                    ("Logged in as", f.user.clone()),
                    ("Accounts", format!("{}", f.users)),
                    ("Processes", format!("{}", f.procs)),
                    ("Shell commands", format!("{}", f.commands)),
                    ("Sharing", String::from(if f.ssh { "SSH server running" } else { "SSH server not running" })),
                ],
            );
            let mut apps = Block::plain("Apps");
            if f.apps.is_empty() {
                apps.note = Some(String::from("Nothing beyond the apps that come with Bramble. `pkg install NAME` adds signed ones to /Packages, and ~/Applications holds your own."));
            } else {
                apps.lines = f.apps.clone();
            }
            let mut more = Block::card(
                "More",
                vec![
                    ("Packages", format!("{} in {}", f.packages, vfs::PACKAGES)),
                    ("Developer tools", String::from(if f.devtools { "GCC and binutils with musl, mounted read-only at /usr" } else if cfg!(feature = "wyse") { "not on this disk" } else { "not on this card" })),
                    ("Initrd files", format!("{} of {} KiB", f.initrd.0, f.initrd.1 >> 10)),
                    ("File system", String::from("BrambleFS, copy-on-write with checksums, in one file on the boot partition")),
                ],
            );
            more.note = Some(String::from(if cfg!(feature = "wyse") {
                "Settings live in bramble/settings.txt on the disk this machine starts from."
            } else {
                "Settings live in bramble/settings.txt on the card, so the card can be read on another computer."
            }));
            vec![system, apps, more]
        }
    }
}

fn time_source(f: &Facts) -> String {
    match &f.timed {
        Some(from) => format!("from {from}"),
        None => String::from("from the last time Bramble saw it"),
    }
}

fn mmask(prefix: u8) -> net::Ip {
    if prefix == 0 {
        [0; 4]
    } else {
        (u32::MAX << (32 - prefix as u32)).to_be_bytes()
    }
}

#[derive(Clone, Copy)]
pub struct SysInfo {
    pub board: &'static str,
    pub ram: u64,
    pub boot: u64,
    pub width: u32,
    pub height: u32,
}

static CONTEXT: crate::sync::SpinLock<Option<(SysInfo, String)>> = crate::sync::SpinLock::new(None);

pub fn set_context(info: &SysInfo, user: &str) {
    *CONTEXT.lock() = Some((*info, String::from(user)));
}

fn context() -> Option<(SysInfo, String)> {
    CONTEXT.lock().clone()
}

fn clean(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}

pub fn proc_text() -> String {
    let Some((info, user)) = context() else { return String::new() };
    let mut f = facts(&info, &user);
    f.up_s = timer::ticks_to_us(timer::now().saturating_sub(info.boot)) / 1_000_000;
    let screen = (info.width, info.height);
    let mut out = format!("version\t{}\nboard\t{}\nram\t{}\ndisplay\t{}\t{}\n", env!("CARGO_PKG_VERSION"), clean(info.board), info.ram, info.width, info.height);
    for (at, name) in SECTIONS.iter().enumerate() {
        out.push_str(&format!("section\t{name}\n"));
        for b in cards(&f, at, screen) {
            out.push_str("card\n");
            if let Some(h) = &b.heading {
                out.push_str(&format!("heading\t{}\n", clean(h)));
            }
            for (l, v) in &b.rows {
                out.push_str(&format!("row\t{}\t{}\n", clean(l), clean(v)));
            }
            if !b.bar.is_empty() {
                out.push_str(&format!("bar\t{}\n", b.total));
                for part in &b.bar {
                    out.push_str(&format!("part\t{}\t{}\t{:08x}\n", clean(part.label), part.bytes, part.color));
                }
            }
            for l in &b.lines {
                out.push_str(&format!("line\t{}\n", clean(l)));
            }
            if let Some(n) = &b.note {
                out.push_str(&format!("note\t{}\n", clean(n)));
            }
        }
    }
    out
}

pub fn report_text() -> String {
    let Some((info, user)) = context() else { return String::new() };
    let mut f = facts(&info, &user);
    f.up_s = timer::ticks_to_us(timer::now().saturating_sub(info.boot)) / 1_000_000;
    write_report(&f, (info.width, info.height))
}

fn write_report(f: &Facts, screen: (u32, u32)) -> String {
    let mut out = String::new();
    out.push_str(&format!("Bramble {} system report\n", env!("CARGO_PKG_VERSION")));
    out.push_str(&format!("Generated {} for {} at {}\n", clock_text(clock::now()), f.user, crate::syscall::hostname()));
    for (at, name) in SECTIONS.iter().enumerate() {
        out.push('\n');
        out.push_str(name);
        out.push('\n');
        out.push_str(&"=".repeat(name.len()));
        out.push('\n');
        for card in cards(f, at, screen) {
            report_card(&mut out, &card);
        }
    }
    out
}

fn report_card(out: &mut String, b: &Block) {
    if let Some(h) = &b.heading {
        out.push_str(&format!("\n{h}\n"));
    }
    let width = LABEL;
    for (label, value) in &b.rows {
        out.push_str(&format!("  {label:<width$}  {value}\n"));
    }
    if !b.bar.is_empty() {
        let total = b.total.max(1);
        let sized = |n: u64| if b.mem { mem_size(n) } else { size(n) };
        for p in &b.bar {
            out.push_str(&format!("  {:<width$}  {} ({} %)\n", p.label, sized(p.bytes), percent(p.bytes, total)));
        }
    }
    for line in &b.lines {
        out.push_str(&format!("  {line}\n"));
    }
    if let Some(n) = &b.note {
        for line in wrap76(n) {
            out.push_str(&format!("  {line}\n"));
        }
    }
}

/// Wraps a note for the text report at 76 columns.
fn wrap76(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut line = String::new();
    for word in text.split(' ') {
        let long = if line.is_empty() { word.len() } else { line.len() + 1 + word.len() };
        if long > 76 && !line.is_empty() {
            out.push(core::mem::take(&mut line));
            line = String::from(word);
        } else {
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
    }
    if !line.is_empty() {
        out.push(line);
    }
    out
}
