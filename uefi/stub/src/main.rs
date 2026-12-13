// Stub stand-in for the Intel kernel: checks the BootInfo handoff, prints a
// summary on COM1, paints colour bars, exits the QEMU emulator via port 0xF4.

#![no_std]
#![no_main]

// The stub only checks a few fields of the handoff, so the rest of the
// contract is unused here.
#[allow(dead_code)]
#[path = "../../src/bootinfo.rs"]
mod bootinfo;

use core::arch::asm;
use core::fmt::{self, Write as _};
use core::mem::size_of;
use core::ptr::{read_unaligned, read_volatile, write_volatile};

use bootinfo::{BootInfo, BOOTINFO_MAGIC, BOOTINFO_VERSION, FB_NONE};

const COM1: u16 = 0x3f8;
const LSR_THRE: u8 = 0x20;
const PUTC_TRIES: u32 = 200_000;

#[repr(C)]
struct MemoryDescriptor {
    kind: u32,
    _pad: u32,
    physical_start: u64,
    virtual_start: u64,
    number_of_pages: u64,
    attribute: u64,
}

const MEM_BOOT_SERVICES_CODE: u32 = 4;
const MEM_BOOT_SERVICES_DATA: u32 = 5;
const MEM_CONVENTIONAL: u32 = 7;

fn outb(port: u16, val: u8) {
    unsafe { asm!("out dx, al", in("al") val, in("dx") port, options(nomem, nostack, preserves_flags)) };
}

fn inb(port: u16) -> u8 {
    let v: u8;
    unsafe { asm!("in al, dx", out("al") v, in("dx") port, options(nomem, nostack, preserves_flags)) };
    v
}

// 16550 at 0x3f8, 115200 8N1. No unbounded waits anywhere.
fn serial_init() {
    outb(COM1 + 1, 0x00); // no interrupts
    outb(COM1 + 3, 0x80); // DLAB on
    outb(COM1, 0x01); // divisor 1: 115200 baud
    outb(COM1 + 1, 0x00);
    outb(COM1 + 3, 0x03); // 8 data bits, no parity, 1 stop
    outb(COM1 + 2, 0xc7); // FIFO on, cleared
    outb(COM1 + 4, 0x0b); // DTR, RTS, OUT2
}

fn putc(c: u8) {
    let mut tries = PUTC_TRIES;
    while inb(COM1 + 5) & LSR_THRE == 0 {
        tries -= 1;
        if tries == 0 {
            return;
        }
    }
    outb(COM1, c);
}

struct Line {
    buf: [u8; 160],
    len: usize,
}

impl fmt::Write for Line {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for &b in s.as_bytes() {
            if self.len < self.buf.len() {
                self.buf[self.len] = b;
                self.len += 1;
            }
        }
        Ok(())
    }
}

fn line(args: fmt::Arguments) {
    let mut l = Line { buf: [0; 160], len: 0 };
    let _ = l.write_fmt(args);
    if l.len < l.buf.len() {
        l.buf[l.len] = b'\n';
        l.len += 1;
    }
    for &b in &l.buf[..l.len] {
        putc(b);
    }
}

macro_rules! line {
    ($($a:tt)*) => { line(format_args!($($a)*)) };
}

fn hang() -> ! {
    loop {
        unsafe { asm!("hlt", options(nomem, nostack)) };
    }
}

// RSD PTR signature and the ACPI 1.0 checksum over the first 20 bytes.
fn rsdp_ok(rsdp: u64) -> bool {
    if rsdp == 0 {
        return false;
    }
    let p = rsdp as *const u8;
    if unsafe { core::slice::from_raw_parts(p, 8) } != b"RSD PTR " {
        return false;
    }
    let mut sum = 0u8;
    for i in 0..20 {
        sum = sum.wrapping_add(unsafe { read_volatile(p.add(i)) });
    }
    sum == 0
}

/// Kernel entry: the loader jumps here with RDI pointing at the BootInfo.
///
/// # Safety
/// The loader must have exited boot services, cleared interrupts and built a
/// valid BootInfo at `bi_ptr`; nothing checks the pointer beyond its magic.
#[unsafe(no_mangle)]
#[unsafe(link_section = ".text.stub_start")]
pub unsafe extern "C" fn stub_start(bi_ptr: *const BootInfo) -> ! {
    serial_init();

    if bi_ptr.is_null() {
        line!("stub: bootinfo null");
        hang();
    }
    let bi = unsafe { &*bi_ptr };
    if bi.magic != BOOTINFO_MAGIC
        || bi.version != BOOTINFO_VERSION
        || bi.size as usize != size_of::<BootInfo>()
    {
        line!("stub: bootinfo bad");
        hang();
    }
    line!("stub: bootinfo v1 ok");

    line!(
        "stub: screen {}x{} stride {} format {}",
        bi.fb_width,
        bi.fb_height,
        bi.fb_stride,
        bi.fb_format
    );

    let mut count = 0u64;
    let mut usable = 0u64;
    let mut addr = bi.mmap;
    let end = bi.mmap.wrapping_add(bi.mmap_size);
    while addr != 0 && addr + bi.mmap_desc_size <= end {
        let d = addr as *const MemoryDescriptor;
        let kind = unsafe { read_unaligned(core::ptr::addr_of!((*d).kind)) };
        let pages = unsafe { read_unaligned(core::ptr::addr_of!((*d).number_of_pages)) };
        count += 1;
        if kind == MEM_CONVENTIONAL || kind == MEM_BOOT_SERVICES_CODE || kind == MEM_BOOT_SERVICES_DATA {
            usable += pages * 0x1000;
        }
        addr += bi.mmap_desc_size;
    }
    line!(
        "stub: memory map {} descriptors, {} MiB usable",
        count,
        usable / (1024 * 1024)
    );

    if rsdp_ok(bi.rsdp) {
        line!("stub: rsdp 0x{:X} ok", bi.rsdp);
    } else {
        line!("stub: rsdp 0x{:X} bad", bi.rsdp);
    }

    let cpio_ok = bi.initrd != 0
        && bi.initrd_size >= 6
        && unsafe { core::slice::from_raw_parts(bi.initrd as *const u8, 6) } == b"070701";
    line!("stub: firmware {} bytes, cpio {}", bi.initrd_size, if cpio_ok { "ok" } else { "bad" });

    line!(
        "stub: boot partition kind {} number {}",
        bi.boot_part_kind,
        bi.boot_part_number
    );

    line!("stub: ready");

    if bi.fb_format != FB_NONE && bi.fb_base != 0 && bi.fb_size > 0 && bi.fb_width > 0 && bi.fb_height > 0 {
        const COLOURS: [u32; 6] = [0xff0000, 0x00ff00, 0x0000ff, 0xffff00, 0xffffff, 0x404040];
        let bar = (bi.fb_height / 6).max(1);
        let fb = bi.fb_base as *mut u32;
        for (i, &c) in COLOURS.iter().enumerate() {
            let y0 = i as u32 * bar;
            let y1 = ((i as u32 + 1) * bar).min(bi.fb_height);
            for y in y0..y1 {
                let row = y as u64 * bi.fb_stride as u64;
                for x in 0..bi.fb_width {
                    unsafe { write_volatile(fb.add((row + x as u64) as usize), c) };
                }
            }
        }
    }

    // isa-debug-exit at 0xf4: QEMU exits with status 33.
    outb(0xf4, 0x10);
    hang();
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    hang()
}
