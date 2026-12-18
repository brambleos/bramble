//! Kernel entry for the Wyse build, handed the UEFI system table pointer
//! per the boot protocol in docs/uefi-port.md. Stage 1 step 4: validate the
//! BootInfo, print the entry line, build the kernel's own identity page map
//! (paging.rs) with W^X/NX, load the GDT/TSS and IDT (exception::init), and
//! report the board and memory lines. The scheduler and console init
//! (step 5) replace the COM1 banner and the halting-point stop.

use core::fmt::Write;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use super::serial;
use crate::println;

#[path = "../../../uefi/src/bootinfo.rs"]
mod bootinfo;
use bootinfo::{BootInfo, BOOTINFO_MAGIC, BOOTINFO_VERSION};
pub use bootinfo::{FLAG_CONSOLE, FLAG_VERBOSE};

unsafe extern "C" {
    static __kernel_start: u8;
    static __text_end: u8;
    static __rodata_end: u8;
    static __kernel_end: u8;
}

/// Text rows left to the boot loader's lines when the kernel attaches the
/// screen at entry: two lines in the firmware font, plus the handoff line and
/// room for one warning.

/// A boot progress mark on the screen only (`console::screen_note`): what a
/// photo of a real machine that stopped shows, at no cost on the serial line.
macro_rules! mark {
    ($($arg:tt)*) => {
        crate::console::screen_note(format_args!("boot: {}", format_args!($($arg)*)))
    };
}

/// CR3 of the kernel map, shared by every core; the APs (step 9) load this
/// same PML4 rather than build their own.
pub static KERNEL_CR3: AtomicU64 = AtomicU64::new(0);

/// The screen rows the loader's lines may take.
const LOADER_ROWS: usize = 4;

/// The words of `cmdline.txt` on the boot partition, read by the loader: the
/// FLAG_ values of BootInfo.
static ASKED: AtomicU32 = AtomicU32::new(0);

pub fn asked(flag: u32) -> bool {
    ASKED.load(Ordering::Relaxed) & flag != 0
}

/// Bytes at `p`, read without trusting alignment.
fn u64_at(p: usize) -> u64 {
    unsafe { core::ptr::read_unaligned(p as *const u64) }
}

fn sym(p: *const u8) -> u64 {
    p as u64
}

/// Boot page-table pool size; the builder needs a few tens of pages, the
/// rest is slack for later boot-time mappings.
const SLAB_BYTES: u64 = 1 << 20;

/// The boot page-table pool, page aligned, in .bss: inside the kernel image,
/// so the loader has reserved it and no free list ever offers it. Free RAM
/// is not safe for it: until entry_main reloads CR3 the firmware's page
/// tables are live in boot-services memory, which the map calls free, and
/// zeroing one of them pulls the mapping out from under the builder.
#[repr(C, align(4096))]
struct Slab([u8; SLAB_BYTES as usize]);
static mut BOOT_SLAB: Slab = Slab([0; SLAB_BYTES as usize]);

/// From the BootInfo pointer the loader leaves in RDI (the system table is
/// still at `uefi_system_table` inside it, for step 10): validate the
/// handoff, switch to the kernel's own mappings and tables, print the board
/// and memory lines, and stop at the step's halt. Does not return until
/// step 5 brings up the scheduler.
#[unsafe(no_mangle)]
pub extern "C" fn entry_main(bootinfo: u64) -> ! {
    let t_entry = crate::timer::now();
    // Locks on from the first instruction. `SpinLock` stays a no-op until
    // `sync::mmu_on`, which on the Pi waits for the MMU because exclusive
    // loads need cacheable memory; a LOCK-prefixed x86 atomic is coherent
    // from reset, so there is nothing to wait for. Without this every lock
    // on the Wyse was a no-op while four cores ran.
    crate::sync::mmu_on();
    let mut com1 = serial::COM1;
    let _ = writeln!(com1, "bramble: x86_64 entry, bootinfo at {:#x}", bootinfo);
    // The 16550 line above is the only record before the console log exists, so
    // this line could never reach dmesg. Land the same text in the kernel log
    // now, via the dmesg sink: it writes the log ring and KMSG but not the
    // 16550, so the serial line above is not duplicated. Heap is not up yet,
    // so this uses the existing println!/sink path rather than alloc::format!.
    // It is the first KMSG write, so it also sets the log clock origin: every
    // later dmesg timestamp is measured from the true kernel entry.
    // (Only the boot core runs here, so the brief global-sink swap is race-free.)
    let prev = crate::console::to_dmesg();
    println!("bramble: x86_64 entry, bootinfo at {:#x}", bootinfo);
    crate::console::restore_sink(prev);
    if bootinfo == 0 || bootinfo & 7 != 0 {
        let _ = writeln!(com1, "bramble: null bootinfo, halting");
        halt()
    }
    let bi = bootinfo as usize;
    if u64_at(bi) != BOOTINFO_MAGIC || u32_at(bi + 8) != BOOTINFO_VERSION {
        let _ = writeln!(com1, "bramble: bad bootinfo magic, halting");
        halt()
    }
    let info = unsafe { &*(bi as *const BootInfo) };
    if core::mem::size_of::<BootInfo>() != info.size as usize {
        let _ = writeln!(com1, "bramble: bootinfo size {} want {}", info.size, core::mem::size_of::<BootInfo>());
        halt()
    }
    ASKED.store(info.flags, Ordering::Relaxed);

    // The screen first, while still on the firmware's page tables, which map
    // the GOP framebuffer. It goes black and waits for the boot picture; a
    // fault before that brings the text up with the log so far. With `verbose`
    // every mark below is drawn under the loader's lines instead. The
    // pixel format decides the byte swap; the GOP pitch is in pixels, the
    // framebuffer's is in bytes.
    let mut screen = None;
    if info.fb_base != 0 && info.fb_size != 0 && info.fb_format != bootinfo::FB_NONE {
        let fb = crate::framebuffer::Framebuffer {
            base: info.fb_base as usize,
            bus: 0,
            size: info.fb_size as usize,
            width: info.fb_width,
            height: info.fb_height,
            pitch: info.fb_stride * 4,
            // Bramble's pixels are 0xAARRGGBB words, which lie in memory as
            // blue, green, red: what the firmware calls BGRX is already right,
            // and only an RGBX screen needs red and blue exchanged.
            swap_rb: info.fb_format == bootinfo::FB_RGBX,
        };
        if asked(FLAG_VERBOSE) {
            crate::console::attach_screen_at(fb, LOADER_ROWS);
        } else {
            crate::splash::begin(Some(fb));
        }
        screen = Some(fb);
    }
    mark!("kernel entered, bootinfo {:#x}", bootinfo);
    // The boot partition the loader started from, for the saved-files attach:
    // with the record set, the stick's own partition is matched exactly
    // (saved.rs record tier). Without this call nothing ever set it, and only
    // the removable-ESP fallback could claim the stick.
    crate::saved::set(
        info.boot_part_kind,
        info.boot_part_number,
        info.boot_part_start_lba,
        info.boot_part_size_lba,
        &info.boot_part_signature,
    );

    // Classify the memory map, then build the identity map over all RAM:
    // W^X/NX kernel sections, UC device windows, a WB slab for the tables.
    let bytes = unsafe { core::slice::from_raw_parts(info.mmap as *const u8, info.mmap_size as usize) };
    let stride = info.mmap_desc_size as usize;
    let map = {
        let mut m = super::memmap::MemoryMap::parse(bytes, stride);
        // The kernel was copied into memory UEFI still calls free; carve it
        // and the boot slab out before either is offered anywhere.
        // The loader reports the end of the last load segment; the linker's
        // end marker is the authority for the whole image, stacks included.
        let image_end = core::ptr::addr_of!(__kernel_end) as u64;
        m.exclude(info.kernel_start, info.kernel_end.max(image_end));
        // The firmware archive is read in place for the life of the machine
        // (ramfs keeps its files as slices of it), and the map can still offer
        // its pages as free memory: the allocator then hands them to a program
        // once everything below them is used, and the files read back as the
        // zeroes and leftovers of whoever got the frames. Cut it out as well.
        if info.initrd != 0 && info.initrd_size != 0 {
            m.exclude(info.initrd & !0xfff, (info.initrd + info.initrd_size).next_multiple_of(0x1000));
        }
        // Step 9: the AP trampoline page below 1 MiB, out of every free list.
        let _ = super::ap::reserve(bytes, stride, &mut m);
        m
    };
    // One entry per contiguous run of RAM, not per descriptor: firmware lists
    // RAM in many adjacent descriptors of different types (OVMF gives well
    // over 96), and a full list used to drop the rest silently - the high
    // ones, the loader's stack and the ACPI tables among them, were then
    // missing from the kernel map and faulted on first touch after the CR3
    // switch. Anything that still does not fit is reported, never dropped
    // quietly.
    let mut ram = [(0u64, 0u64); 256];
    let mut nram = 0;
    let mut ram_dropped = 0usize;
    for d in super::memmap::descriptors(bytes, stride) {
        let Some(r) = d.range() else { continue };
        // Map as writable memory only what can hold data: free, ACPI, the
        // firmware's runtime, and our loader's pools. Reserved ranges and
        // the giant MMIO hole stay out; device windows arrive below.
        if matches!(
            super::memmap::use_of(d.kind),
            super::memmap::Use::Free | super::memmap::Use::Acpi | super::memmap::Use::Nvs | super::memmap::Use::Runtime | super::memmap::Use::Loader
        ) {
            if nram > 0 && ram[nram - 1].1 == r.start {
                ram[nram - 1].1 = r.end;
            } else if nram < ram.len() {
                ram[nram] = (r.start, r.end);
                nram += 1;
            } else {
                ram_dropped += 1;
            }
        }
    }
    if ram_dropped != 0 {
        let _ = writeln!(com1, "bramble: memory map: {} RAM ranges did not fit and are NOT mapped", ram_dropped);
    }
    mark!("memory map read, {} RAM ranges", nram);
    let mut devices = [(0u64, 0u64); 64];
    let mut ndev = 0;
    // The legacy VGA window sits inside conventional RAM and the local APIC
    // page inside reserved RAM; both must be uncached whatever the map said.
    devices[ndev] = (0xa_0000, 0xc_0000);
    ndev += 1;
    devices[ndev] = (0xfee0_0000, 0xfee0_1000);
    ndev += 1;
    for i in 0..map.mmio.len() {
        if ndev == devices.len() {
            break;
        }
        if let Some(r) = map.mmio.get(i) {
            devices[ndev] = (r.start, r.end);
            ndev += 1;
        }
    }
    // ACPI before the page tables: the MADT, HPET and MCFG name the device
    // windows the map must cover uncached. The walk only reads RAM (the
    // tables are ACPI memory the identity map already carries).
    let acpi = unsafe { crate::acpi::parse_phys(info.rsdp) };
    match &acpi {
        Ok(_) => mark!("acpi tables read"),
        Err(e) => mark!("acpi tables NOT read: {:?}", e),
    }
    // Record the RSDP so the `acpi` command can re-walk the tables at run time
    // (only the address, nothing else is kept alive).
    crate::acpi::store_rsdp(info.rsdp);
    if let Ok(a) = &acpi {
        if a.madt.local != 0 && ndev < devices.len() {
            devices[ndev] = (a.madt.local, a.madt.local + 0x1000);
            ndev += 1;
        }
        for ioapic in a.madt.ioapics.iter().take(a.madt.n_ioapic) {
            if ndev == devices.len() {
                break;
            }
            let base = ioapic.address as u64;
            devices[ndev] = (base, base + 0x1000);
            ndev += 1;
        }
        if let Some(h) = &a.hpet
            && h.base.space == crate::acpi::Gas::SPACE_MEMORY
            && h.base.address != 0
            && ndev < devices.len()
        {
            devices[ndev] = (h.base.address, h.base.address + 0x1000);
            ndev += 1;
        }
        for s in a.mcfg.iter().take(a.n_mcfg) {
            if ndev == devices.len() {
                break;
            }
            if s.base != 0 {
                let span = (u64::from(s.end_bus) - u64::from(s.start_bus) + 1) << 20;
                devices[ndev] = (s.base, s.base + span);
                ndev += 1;
            }
        }
    }
    let slab_start = core::ptr::addr_of!(BOOT_SLAB) as u64;
    let slab = (slab_start, slab_start + SLAB_BYTES);
    // Stage 1 (shared start): the shared page-frame heap (src/heap.rs) is
    // the kernel allocator - the boot bump pool is gone. Every free range
    // reaches it before the first allocation the boot path performs; the
    // kernel, the trampoline page and the slab are already carved out, the
    // loader's own pools (initrd, BootInfo copies) were subtracted by the
    // parser, and the framebuffer and ACPI tables never enter `free`.
    // Cost: one pass over the free list, once per boot.
    for i in 0..map.free.len() {
        if let Some(r) = map.free.get(i) {
            crate::heap::add(r.start, r.end);
        }
    }
    mark!("heap filled");
    let pool = [slab];
    let (kstart, tend, rend, kend) = (
        core::ptr::addr_of!(__kernel_start),
        core::ptr::addr_of!(__text_end),
        core::ptr::addr_of!(__rodata_end),
        core::ptr::addr_of!(__kernel_end),
    );
    let guards = super::ap::guard_holes();
    let km = super::paging::KernelMap {
        ram: &ram[..nram],
        text: (sym(kstart), sym(tend)),
        rodata: (sym(tend), sym(rend)),
        data: (sym(rend), sym(kend)),
        fb: (info.fb_base != 0).then(|| (info.fb_base, info.fb_base + info.fb_size)),
        devices: &devices[..ndev],
        holes: &guards,
        gigabyte: super::cpu::cpuid(0x8000_0001, 0).3 & (1 << 26) != 0,
    };
    unsafe { super::paging::load_pat() };
    // The user runtime wants rdfsbase/wrfsbase; the instruction set gate.
    if super::cpu::cpuid(7, 0).1 & 1 != 0 {
        unsafe { super::cr::write_cr4(super::cr::cr4() | super::cr::CR4_FSGSBASE) };
    }
    // The IST stub's GS compare needs RDPID (CPUID.(EAX=7,ECX=0):ECX[22]) to
    // name the core; ap::init_core writes TSC_AUX on the same gate.
    if super::cpu::has_rdpid() {
        super::idt::X86_IST_DISC.store(1, core::sync::atomic::Ordering::Relaxed);
    }
    let be = &mut super::paging::Bump::new(&pool[..]);
    let cr3 = match super::paging::build_kernel_map(be, &km) {
        Ok(c) => c,
        Err(_) => {
            let _ = writeln!(com1, "bramble: page table build failed, halting");
            halt()
        }
    };
    mark!("page tables built");
    // No-execute on before the switch. The kernel map marks data, stacks and
    // device windows execute-disable, and an entry with the XD bit is a
    // reserved-bit fault unless EFER.NXE is set. OVMF sets NXE for its own
    // use; the 5070's Dell firmware does not, and its first start stopped
    // exactly here: the first stack push through the new tables faulted into
    // the firmware's handlers. The APs set NXE in the trampoline (smpboot.rs);
    // core 0 had relied on the firmware. A BIOS with Execute Disable turned
    // off hides NX in CPUID, and then the map cannot be used at all: say so.
    if super::cpu::cpuid(0x8000_0001, 0).3 & (1 << 20) == 0 {
        mark!("the CPU reports no execute-disable bit: turn on Execute Disable in the BIOS");
        let _ = writeln!(com1, "bramble: no NX (CPUID 80000001h EDX[20]); Execute Disable is off in the BIOS, halting");
        halt()
    }
    unsafe { super::msr::wrmsr(super::msr::IA32_EFER, super::msr::rdmsr(super::msr::IA32_EFER) | super::msr::EFER_NXE) };
    // Ring 0 must fault on a read-only page: the copies into a program's memory
    // (exception.rs) rely on it to stop at a page that fork has just shared.
    // Firmware usually leaves it on; the other cores set it in the trampoline.
    unsafe { super::cr::write_cr0(super::cr::cr0() | super::cr::CR0_WP) };
    mark!("no-execute on");
    KERNEL_CR3.store(cr3, Ordering::Relaxed);
    // Process-context ids when the silicon has them: from here every CR3 write
    // this core takes carries one (id 1 for the kernel, one per program context
    // after that), and the probe reads the live CR4 bit. CPUID.01H:ECX[17] is
    // the PCID bit; the 0x8000_0008 EDX[12] the first probe read is AMD's
    // INVLPGB, which Intel reports as zero, so the Wyse's PCIDs went unfound
    // and every switch cost a flush. Global pages are CPUID.01H:EDX[13] and go
    // on with them: a tagged context whose kernel half is dropped by the write
    // anyway is a tag with nothing left to keep.
    let caps = super::cpu::cpuid(1, 0);
    if caps.1 & (1 << 17) != 0 {
        unsafe { super::cr::write_cr4(super::cr::cr4() | super::cr::CR4_PCIDE) };
    }
    let pge = caps.2 & (1 << 13) != 0;
    if pge {
        unsafe { super::cr::write_cr4(super::cr::cr4() | super::cr::CR4_PGE) };
    }
    super::paging::cr4_pge_changed(pge);
    // Loads the kernel root under the id this core will use, and registers the
    // core with the context engine before it can take an interrupt.
    super::mmu::boot_contexts();
    mark!("kernel page tables live");
    // The heap is up and the picture memory is mapped write-combining: the logo.
    crate::gfx::font::install();
    crate::splash::start();
    // The firmware archive rides at the address the loader picked; the
    // shared discovery path wants a device tree or a fixed address, and a
    // UEFI handoff has neither, so bind it straight from the table. RAM is
    // identity-mapped here, so the bytes are already readable.
    if info.initrd != 0 && info.initrd_size >= 110 {
        crate::initrd::bind(info.initrd, info.initrd + info.initrd_size);
    }
    // Which file set the loader started, and whether this is the trial of an
    // armed update: the update engine keeps the slot record straight from it,
    // so a power cut can never leave it guessing which half of the disk is
    // the one that works. The values sit in the extension region past the v1
    // prefix (bootinfo.rs); a loader without the slots leaves it untouched,
    // so the marker word must match and both values must be slot values we
    // understand before they are trusted.
    let layout = u32_at(bi + bootinfo::BI_EXT_LAYOUT);
    let mut slot = u32::MAX;
    let mut trial = bootinfo::SLOT_NONE;
    if layout == bootinfo::BI_LAYOUT_EXT {
        let s = u32_at(bi + bootinfo::BI_EXT_SLOT);
        let t = u32_at(bi + bootinfo::BI_EXT_TRIAL);
        if s <= 2 && t <= 3 {
            slot = s;
            trial = t;
        }
    }
    crate::initrd::BOOT_SLOT.store(slot, Ordering::Relaxed);
    crate::initrd::BOOT_TRIAL.store(trial, Ordering::Relaxed);
    super::exception::init();
    mark!("interrupt table loaded");
    // Step 9: core 0's GS area and TSC_AUX = 0 (after the GDT load zeroed GS).
    unsafe { super::ap::init_boot_core() };
    mark!("core 0 area set");
    // Ring 3 on for this core: SYSCALL/SYSRET selectors, FMASK, SMEP/SMAP
    // and FSGSBASE as CPUID allows, TSC readable from user. Per core, once.
    super::user::init_user();
    mark!("user mode registers set");
    crate::uart::init();
    mark!("serial ready; interrupt controllers and timer next");
    // Step 8: the local APIC, the I/O APIC chips, this core's timer, and the
    // serial line, before the console prints the report.
    let irq_line = match &acpi {
        Ok(a) => bring_up_irqs(a),
        Err(_) => "irq: no ACPI, no interrupt controller",
    };
    // Past the stretch that has no other record: start the log at the top of
    // a cleared screen, as before the marks existed. Left in place they push
    // every later line down, and each line past the bottom is a full-screen
    // scroll - measured +80 ms to ready in QEMU, several milliseconds a line
    // at 1080p on the real machine. The clear is one fill through the
    // kernel's own mapping of the framebuffer, now live.
    if let Some(fb) = screen {
        if asked(FLAG_VERBOSE) {
            crate::console::attach_screen(fb);
        }
        // The window server draws into this same framebuffer: hand it to the
        // gpu module (framebuffer()); the display engine answers "not
        // supported" and the desktop composites on the CPU.
        crate::gpu::init(Some(fb));
    }

    // Proof the trap path works before anything else relies on it: one
    // guarded access to mapped device memory must survive, one to absent
    // memory must be caught by the fixup table, and an INT3 must be counted
    // rather than kill us. (Step 5 moves these into the shared self-tests.)
    let probe_ok = super::exception::probe_faults(0xfee0_0000 + 0x20, false);
    let guard_ok = super::exception::probe_faults(0x2000_0000_0000, true);
    super::cpu::breakpoint();
    let bp = super::exception::breakpoints();
    // As early as a missing register can be survived, so that the rest of the
    // start-up runs at the full speed too.
    super::pstate::begin(0);
    let _ = writeln!(com1, "bramble: exceptions: idt on {} vectors, guarded probe {} absent write {} int3 {}", 256, probe_ok, guard_ok, bp);
    // As with the entry line: this went only to the 16550 before the console
    // log was live, so it never reached dmesg. Land it in the log now without
    // duplicating the serial line. log_line() writes the log + KMSG directly
    // (no 16550, no screen) and does not touch the global SINK - important here
    // because the other cores are already printing and must not be misrouted.
    // Heap is up by this point, so the value can be formatted into a String.
    let idt = alloc::format!("bramble: exceptions: idt on {} vectors, guarded probe {} absent write {} int3 {}", 256, probe_ok, guard_ok, bp);
    crate::console::log_line(&idt);
    println!("bramble: console on 16550 {}x{}{}", info.fb_width, info.fb_height, if info.fb_base == 0 { ", no framebuffer" } else { "" });
    if !irq_line.is_empty() {
        println!("{irq_line}");
    }
    match &acpi {
        Ok(a) => a.log_lines(&mut |l| println!("{l}")),
        Err(e) => println!("bramble: acpi: table walk failed: {e:?}"),
    }
    if let Ok(a) = &acpi {
        let cores = (0..a.madt.n_proc).filter(|&i| a.madt.procs[i].usable()).count();
        println!("bramble: board Wyse 5070, {} cores visible, acpi platform", cores);
    }

    println!("bramble: kernel {} at {:#x}-{:#x}, rsdp {:#x}, initrd {} bytes at {:#x}", env!("CARGO_PKG_VERSION"), sym(kstart), sym(kend), info.rsdp, info.initrd_size, info.initrd);
    let (vendor, brand) = cpu_text();
    println!("bramble: board Wyse 5070, {} cpu {}", core::str::from_utf8(&vendor).unwrap_or("?"), core::str::from_utf8(&brand).unwrap_or("?"));
    println!("bramble: memory {} MiB usable in {} regions, ram top {:#x}, identity map on, boot slab {:#x}, GDT/IDT loaded", map.total_usable >> 20, nram, map.ram_top, slab.0);
    // The package thermal path on core 0: the CPUID check and the Tjmax
    // read (two MSR reads at most, no AML), the Tjmax fallback limits and the
    // absent line. Core 1 arms the sensor itself once its local APIC is on
    // (`smp::secondary_main`). The firmware's `_PSV`/`_CRT` are read only on
    // demand, `thermal limits`, in thread context.
    crate::thermal::boot();
    // The shared start in the Pi's order (kernel_main): interrupts on,
    // cores join the scheduler, every self-test runs, then the ready line.
    // Cost: the self-tests cost the allocator a few hundred KiB of churn,
    // the signature maths a millisecond, and the timer test one tick
    // period; all of it once, on core 0, before anything user-facing.
    super::cpu::irq_enable();
    // The timer self-test needs 100 ticks at 1000 Hz on this core. Start the
    // beat now, so the ticks arrive under the core start-up and the device
    // bring-up below, instead of as a wait of their own after them. Cost:
    // one timer interrupt a millisecond on core 0 until the check ends.
    crate::selftest::arm_timer_check();
    crate::smp::start();
    let late = super::ap::stragglers();
    if late > 0 {
        println!("smp: {late} signalled core(s) had not reached the kernel when start-up ended; the start-up page stays executable this boot");
    }
    let (arrived, madt) = (APIC_IDS.load(Ordering::Acquire), MADT_IDS.load(Ordering::Relaxed));
    if arrived != madt {
        let n = crate::smp::online().min(4);
        let mut ids = [0u8; 4];
        for (i, id) in ids.iter_mut().enumerate().take(n) {
            *id = (arrived >> (i * 8)) as u8;
        }
        // dmesg only: a fact for diagnosis, not worth a screen row.
        crate::console::log_line(&alloc::format!("smp: cores arrived out of MADT order; APIC ids by core {:?}", &ids[..n]));
    }
    // Stage 2: the bus and the devices on it, once the cores are up. The order
    // inside `devices::init` is the plan's, and it is where every Stage 2
    // driver's one line lives. Without ACPI there is no MCFG, so no bus and
    // nothing to bring up: one line in the log says why.
    match &acpi {
        Ok(a) => super::devices::init(a),
        Err(_) => println!("bramble: no ACPI, so no PCI and no devices behind it"),
    }
    // The stage 1 goal facts in one line, just above the self-tests and the
    // ready line: on a real 1080p boot the board, processor, memory and smp
    // lines scroll off long before ready, and a photo of the last screen is
    // the stage 1 check. Cost: one line.
    let cores_seen = acpi.as_ref().map_or(0, |a| (0..a.madt.n_proc).filter(|&i| a.madt.procs[i].usable()).count());
    println!(
        "bramble: summary: Wyse 5070, {}, {} of {} cores online, {} MiB usable",
        core::str::from_utf8(&brand).unwrap_or("?").trim(),
        crate::smp::online(),
        cores_seen,
        map.total_usable >> 20,
    );
    if let Some(line) = super::pstate::report() {
        println!("{line}");
    }
    let ok = crate::selftest::run();
    // The x86 counterpart of `make test-smpstress` (which needs userspace,
    // and stage 1 has none): a wake-IPI storm at every online core, with a
    // bounded wait on each core's own wake counter, so a lost wake fails
    // the run rather than hanging it.
    #[cfg(feature = "smpstress")]
    let ok = smp_stress(ok);
    #[cfg(feature = "smpstress")]
    crate::arch::x86_64::mmu::stress_switch();
    println!(
        "{} in {} us",
        if ok { "ready" } else { "self-test FAILED" },
        crate::timer::ticks_to_us(crate::timer::now().saturating_sub(t_entry))
    );
    // The real shell now builds for wyse, so the console session starts
    // here instead of the halt the stage-1 placeholder did. It does not
    // return; the session answers `reboot` and `poweroff` itself. It owns
    // the whole post-"ready" order, including the saved-files mount
    // (`devices::after_ready`), which it calls before the services that
    // depend on it.
    crate::shell::wyse::ready(ok, map.total_usable, t_entry)
}

/// Wake storm: every online core, R rounds. The secondary_main loop runs
/// with interrupts masked, so a wake IPI to an idle core is *designed* to
/// be ignored (the event-register break is what moves a masked core, and
/// an idle core does not re-scan anything); the counters the storm can
/// honestly move are the sender-side ones. The pass condition is thus:
/// the storm fits its time budget, every online core is still online and
/// unstuck afterwards (serve counters frozen at zero is the stage-1
/// truth; liveness shows as no stall), and no spurious vector piled up.
/// Cost: R x (MAX_CORES-1) IPIs plus one fixup-handled fault each, once
/// per boot with the feature on; zero instructions with it off.
#[cfg(feature = "smpstress")]
fn smp_stress(ok: bool) -> bool {
    use super::{ap, cpu};
    let hz = crate::timer::freq().max(1);
    let n = crate::smp::online().min(ap::MAX_CORES);
    let rounds: u64 = 2048;
    let start = crate::timer::now();
    let deadline = start + hz / 2; // the whole run: half a second
    for round in 0..rounds {
        for core in 1..n {
            crate::irq::x86::wake_core(core); // coalescing is allowed: IF=0 idle
            cpu::send_event(); // the wake that a masked core does honour
            // A guarded write that faults, on the deepest legal address,
            // every round: the fixup path under live IPI and timer load.
            crate::exception::probe_faults(crate::mmu::stack_guard(), false);
        }
        if crate::timer::now() > deadline {
            println!("smpstress: STALLED in round {round} of {rounds}");
            return false;
        }
    }
    let us = crate::timer::ticks_to_us(crate::timer::now().saturating_sub(start));
    let spur: u64 = (0..n).map(|c| crate::irq::x86::spurious(c)).sum();
    let still = crate::smp::online();
    // The switch cost the resumer will pay: a full 512-byte FXSAVE area
    // out and back in, 10000 rounds on a live area (the task's first-FPU
    // #NM path costs one trap more than this, warm).
    #[repr(align(64))]
    struct Area([u8; 512]);
    let mut area = Area([0u8; 512]);
    let t0 = crate::timer::now();
    for _ in 0..10_000u32 {
        unsafe {
            core::arch::asm!("fxsave [{}]", in(reg) &mut area, options(nostack));
            core::arch::asm!("fxrstor [{}]", in(reg) &area, options(nostack));
        }
    }
    let fpu_ns = crate::timer::ticks_to_us(crate::timer::now().saturating_sub(t0)) * 1000 / 10_000;
    println!("smpstress: fpu save+restore {} ns each", fpu_ns);
    println!(
        "smpstress: syscall round trip {} us (0 until a program has returned through the gate)",
        crate::arch::user::syscall_round_trip_us()
    );
    println!(
        "smpstress: {} wake ipis in {} us, online {}/{} after, spurious {}",
        rounds * (n - 1) as u64,
        us,
        still,
        n,
        spur
    );
    ok && still == n && spur == 0
}

/// u32 at `p`, unaligned.
fn u32_at(p: usize) -> u32 {
    unsafe { core::ptr::read_unaligned(p as *const u32) }
}

/// Vendor and brand for the board line, brand padded of trailing NULs.
fn cpu_text() -> ([u8; 12], [u8; 48]) {
    let mut b = super::cpuid::brand();
    let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    b[n..].fill(b' ');
    (super::cpuid::vendor(), b)
}

/// The first 1 MiB of the lowest free range, to carve the boot page-table
/// slab from. Low conventional memory: OVMF leaves several high ranges in the
/// map present but read-only, which is where a top-of-map slab lands. Step 5
/// excludes the slab from the heap like everything else static.
fn lowest_free(map: &super::memmap::MemoryMap) -> Option<(u64, u64)> {
    for i in 0..map.free.len() {
        let r = map.free.get(i)?;
        if r.end - r.start >= SLAB_BYTES {
            return Some((r.start, r.start + SLAB_BYTES));
        }
    }
    None
}

/// STAGE (step 9): wait for an INIT or Startup to run on rather than halt a
/// live core; halting core 0 before the APs exist is the same triple fault
/// the ARM layer's halt performs.
pub fn halt() -> ! {
    // A permanent stop, not a wait: interrupts stay masked, so no handler
    // runs on whatever state made the caller halt. `wfi` now opens an
    // interrupt window around its HLT, which is right for a sleep and wrong
    // here.
    loop {
        unsafe { core::arch::asm!("cli", "hlt", options(nomem, nostack)) };
    }
}

/// The COM1 vector route_gsi handed back (bit 32 set when routed), for the
/// serial driver's own reporting; 0 when the line is not ours.
static COM1_VECTOR: AtomicU64 = AtomicU64::new(0);
/// The four APIC ids by kernel core index, eight bits each, core 0 in the
/// low byte; `irq::x86` asks for them through a bare fn pointer.
static APIC_IDS: AtomicU64 = AtomicU64::new(0);
/// The same table in MADT order, as the boot core first assumed it; kept only
/// to say in the log when the cores arrived in another order.
static MADT_IDS: AtomicU64 = AtomicU64::new(0);
/// The chips discovered from the MADT; add_ioapic wants 'static references.
static mut IO_CHIPS: [core::mem::MaybeUninit<super::ioapic::IoApic>; 4] =
    [const { core::mem::MaybeUninit::uninit() }; 4];

fn hw_eoi() {
    super::apic::eoi();
}

fn hw_ipi(id: u8, vector: u8) {
    super::apic::send_ipi(u32::from(id), vector);
}

fn hw_id_of(core: usize) -> u8 {
    (APIC_IDS.load(Ordering::Relaxed) >> (core * 8)) as u8
}

/// Record the APIC id a core actually has, by its kernel core index. A
/// secondary's index is its arrival order at the trampoline (`ap.rs`), not
/// its place in the MADT, and the cores race there: with the MADT order kept,
/// a boot where two cores arrive swapped aimed every MSI and wake IPI for one
/// at the other, whose vector table has no handler for it, so the interrupt
/// was dropped (seen as lost SATA completions on about a third of boots).
/// Each secondary calls this for itself before it counts as arrived, so the
/// table is right before anything can target it. Cost: one CAS per core, once.
pub(super) fn record_apic_id(core: usize, id: u8) {
    if core >= 8 {
        return;
    }
    let shift = core * 8;
    let _ = APIC_IDS.try_update(Ordering::AcqRel, Ordering::Acquire, |w| {
        Some((w & !(0xffu64 << shift)) | (u64::from(id) << shift))
    });
}

fn hw_ipi_others(vector: u8) -> bool {
    if super::apic::kind() == super::apic::Kind::Disabled {
        return false;
    }
    super::apic::send_ipi_others(vector);
    true
}

fn hw_irr(out: &mut [u32]) {
    // apic.rs names the in-service registers as a read range, not a call; the
    // seam keeps its contract and reports nothing pending for now.
    out.fill(0);
}

static HW: crate::irq::x86::Hardware = crate::irq::x86::Hardware {
    eoi: hw_eoi,
    ipi: hw_ipi,
    id_of: hw_id_of,
    self_core: super::cpu::core_id,
    ipi_others: hw_ipi_others,
    irr: hw_irr,
};

/// Step 8 on the boot core: LAPIC interface, MADT targets and ids, chips,
/// the vector seam, this core's timer entry, and the COM1 line, then a
/// bounded probe that the timer interrupt really lands. Cost: once per boot
/// on core 0, ~2 ms worst case in the probe, no ongoing work. The report is
/// one line for the boot log.
fn bring_up_irqs(a: &crate::acpi::Acpi) -> &'static str {
    use super::{apic, cpu, ioapic, msr};
    // Step 10 (restart): hand the FADT reset register to the firmware layer
    // now, while the table is in hand; `reboot` then takes the designed path
    // instead of guessing. An empty or unusable GAS leaves None, and the
    // reset order falls back to 0xCF9.
    let reset_gas = a
        .fadt
        .as_ref()
        .and_then(|f| f.reset)
        .filter(|(g, _)| g.address != 0 && (g.space == crate::acpi::Gas::SPACE_MEMORY || g.space == crate::acpi::Gas::SPACE_IO));
    super::firmware::set_reset_register(reset_gas.map(|(g, v)| (g.space, g.address, v)));
    let caps = apic::TimerCaps::from_cpuid(cpu::cpuid(1, 0).2, cpu::cpuid(6, 0).0);
    if caps.x2apic {
        unsafe { msr::wrmsr(msr::IA32_APIC_BASE, msr::rdmsr(msr::IA32_APIC_BASE) | 3 << 10) };
    }
    let kind = unsafe { apic::init(caps) };
    if kind == apic::Kind::Disabled {
        return "irq: no local APIC, one-core boot";
    }
    // The HPET, adopted from the ACPI table and enabled: the clock the timer
    // layer measures the TSC and the LAPIC count rate against. Its page is
    // already mapped device memory from the step 7 device list.
    let hpet = a.hpet.as_ref().and_then(|h| {
        if h.base.space != crate::acpi::Gas::SPACE_MEMORY {
            return None;
        }
        let base = h.base.address;
        let caps_word = unsafe { core::ptr::read_volatile(base as *const u64) };
        let h = super::hpet::Hpet::new(base, caps_word);
        unsafe { h.enable() };
        Some(h)
    });
    // Kernel core order: the BSP is core 0, the other usable MADT ids follow.
    let bsp = apic::id();
    let mut ids = [0u32; super::ap::MAX_CORES];
    ids[0] = bsp;
    let mut n_ids = 1;
    for p in a.madt.procs.iter().take(a.madt.n_proc) {
        if p.usable() && p.id != bsp && n_ids < ids.len() {
            ids[n_ids] = p.id;
            n_ids += 1;
        }
    }
    super::ap::set_targets(&ids[1..n_ids]);
    let by_madt = ids.iter().enumerate().fold(0u64, |w, (i, id)| w | ((u64::from(*id as u8)) << (i * 8)));
    APIC_IDS.store(by_madt, Ordering::Relaxed);
    MADT_IDS.store(by_madt, Ordering::Relaxed);
    let chips = a.madt.n_ioapic.min(4);
    for (i, ch) in a.madt.ioapics.iter().enumerate().take(chips) {
        let io = unsafe { ioapic::IoApic::discover(u64::from(ch.address), ch.gsi_base) };
        let slot = unsafe { &mut *core::ptr::addr_of_mut!(IO_CHIPS).cast::<core::mem::MaybeUninit<super::ioapic::IoApic>>().add(i) };
        slot.write(io);
        // The slot is a static and never written again, so the chip lives for
        // the boot, which is what add_ioapic promises.
        crate::irq::x86::add_ioapic(unsafe { &*slot.as_ptr() });
    }
    crate::irq::x86::set_hardware(&HW);
    crate::irq::init();
    // irq::init_core now also arms this core's local APIC (spurious, timer
    // mode, LVT masks): the same call the shared smp.rs makes on every AP,
    // so no core has a second, divergent arming path.
    crate::irq::init_core(0);
    // Measure the TSC and the LAPIC count rate (the fallback one-shot needs
    // it) against the HPET, once, over a millisecond window.
    let (tsc_hz, lapic_hz, clock_source) = crate::timer::calibrate(hpet.as_ref());
    // One boot line from the calibration triple, through the console lock so
    // it cannot interleave with anything else (finding 3).
    println!(
        "irq: lapic {}, tsc {} Hz lapic {} Hz from {}",
        if kind == apic::Kind::X2apic { "x2apic" } else { "xapic" },
        tsc_hz,
        lapic_hz,
        clock_source
    );
    super::idle::init();
    // COM1 is legacy IRQ 4; the MADT says which GSI that is (q35: GSI 4) and
    // what polarity the override asks for; level, high-active by default.
    let mut gsi = 4u32;
    let mut flags = 0u16;
    for o in a.madt.overrides.iter().take(a.madt.n_override) {
        if o.irq == 4 {
            gsi = o.gsi;
            flags = o.flags;
        }
    }
    let pol_high = flags & 2 == 0;
    let edge = flags & 8 == 0;
    let com1 = crate::irq::x86::route_gsi(
        gsi,
        if pol_high { ioapic::Polarity::High } else { ioapic::Polarity::Low },
        if edge { ioapic::Trigger::Edge } else { ioapic::Trigger::Level },
        0,
        crate::irq::x86::Handler::Entry(com1_irq, 0),
    );
    let ok = probe_timer_irq();
    if ok {
        crate::timer::attest_irq();
    } else {
        // Fail fast in the log; the shared self-test repeats the verdict.
        println!("  FAIL  timer interrupts: no deadline interrupt within 50 ms");
    }
    if let Some(v) = com1 {
        COM1_VECTOR.store(v as u64 | 1 << 32, Ordering::Relaxed);
        // The line has a handler now; from here only the interrupt reads RBR.
        crate::uart::enable_rx_irq();
    }
    println!("irq: com1 routed on vector {}", com1.map_or(0, |v| v as u32));
    super::firmware::init_power(a);
    ""
}

fn com1_irq(_cookie: usize) {
    crate::uart::on_irq();
}

/// One deadline interrupt, twenty ticks out, with a bounded wait: the tick
/// counter moving proves IDT, gate, table dispatch, handler and EOI all work
/// together. Worst case cost is the 50 ms bound, once, on the boot core.
fn probe_timer_irq() -> bool {
    use super::cpu;
    let was = crate::timer::ticks();
    let flags = cpu::irq_save();
    crate::timer::wake_at(crate::timer::deadline_us(200));
    cpu::irq_enable();
    let bound = crate::timer::deadline_us(50_000);
    while crate::timer::ticks() == was && crate::timer::now() < bound {
        core::hint::spin_loop();
    }
    cpu::irq_restore(flags);
    crate::timer::disarm();
    crate::timer::ticks() != was
}
