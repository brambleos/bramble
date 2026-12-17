// BOOTX64.EFI: loads the kernel ELF and the firmware archive from the boot
// partition, builds the BootInfo handoff and jumps to the kernel entry.

#![no_std]
#![no_main]

#[path = "bootinfo.rs"]
mod bootinfo;
mod edid;
mod efi;
mod load;

use core::arch::{asm, x86_64::_rdtsc};
use core::fmt::{self, Write as _};
use core::mem::size_of;
use core::ptr::null_mut;

use crate::bootinfo::{
    BootInfo, BOOTINFO_MAGIC, BOOTINFO_VERSION, FB_BGRX, FB_NONE, FB_RGBX, PART_GPT, PART_MBR,
    PART_NONE,
};
use crate::efi::*;
use crate::load::{Kernel, LoadErr};

const STACK_PAGES: usize = 16; // 64 KiB
const MMAP_SLACK_DESCRIPTORS: usize = 8;

macro_rules! say {
    ($st:expr, $($a:tt)*) => { say($st, format_args!($($a)*)) };
}

// One line to COM1 as well: with -display none the firmware console goes
// nowhere, and the boot log the tests read is the 16550. Poll the Line
// Status Register (bit 5: transmit holding empty), bounded, so an absent
// port costs a few microseconds and never hangs the boot.
fn com1(args: fmt::Arguments) {
    let mut buf = [0u8; 512];
    let mut len = 0;
    struct Sink<'a>(&'a mut [u8], &'a mut usize);
    impl fmt::Write for Sink<'_> {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            for &b in s.as_bytes() {
                if *self.1 < self.0.len() {
                    self.0[*self.1] = b;
                    *self.1 += 1;
                }
            }
            Ok(())
        }
    }
    let _ = write!(Sink(&mut buf, &mut len), "{}", args);
    for &b in &buf[..len] {
        unsafe {
            for _ in 0..100_000 {
                let lsr: u8;
                asm!("in al, dx", out("al") lsr, in("dx") 0x3FDu16);
                if lsr & 0x20 != 0 {
                    break;
                }
            }
            asm!("out dx, al", in("dx") 0x3F8u16, in("al") b);
        }
    }
}

macro_rules! com1ln {
    ($($a:tt)*) => { com1(format_args!($($a)*)) };
}

// Print one line on ConOut, converting to UTF-16 with CRLF line endings.
fn say(st: *const SystemTable, args: fmt::Arguments) {
    let mut buf = [0u8; 512];
    let mut len = 0;
    struct Sink<'a>(&'a mut [u8], &'a mut usize);
    impl fmt::Write for Sink<'_> {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            for &b in s.as_bytes() {
                if *self.1 < self.0.len() {
                    self.0[*self.1] = b;
                    *self.1 += 1;
                }
            }
            Ok(())
        }
    }
    let _ = write!(Sink(&mut buf, &mut len), "{}", args);
    let mut u = [0u16; 600];
    let mut n = 0;
    for &b in &buf[..len] {
        if b == b'\n' {
            u[n] = b'\r' as u16;
            n += 1;
        }
        u[n] = b as u16;
        n += 1;
    }
    u[n] = 0;
    unsafe { ((*(*st).con_out).output_string)((*st).con_out, &raw const u as *const u16) };
}

// EFI_ERROR: the failure bit of EFI_STATUS.
fn err(status: usize) -> Status {
    status | (1 << 63)
}

// Return to the firmware with a failure code.
//
// EFI_APPLICATION (0xB0000, i.e. 2 << 16) is the conventional image return
// code, and it is also what isa-debug-exit turns into exit status
// (0xB0000 << 1) | 1 = 33, which the QEMU test harness looks for. A raw
// EFI_STATUS here would be reported as a firmware-level error instead.
fn exit_code(status: usize) -> Status {
    let _ = status;
    0xB0000
}

// Print a failure and wait 10 s before giving the machine back to the firmware.
fn die(st: *const SystemTable, bs: &BootServices, msg: fmt::Arguments, status: usize) -> Status {
    say!(st, "bramble-uefi: error: {}\n", msg);
    // Stall is mandatory in the spec and OVMF implements it; the pause lets a
    // human read the line on a screen console before the firmware reboots.
    for _ in 0..10 {
        unsafe { bs.stall(1_000_000) };
    }
    exit_code(status)
}

// Call a boot-services function straight through the typed table: the
// SystemTable and BootServices structs are the spec layout, asserted by
// offset_of! checks in efi.rs, so the field IS the slot. This used to load
// the slot as a raw usize and guard a poison value, a theory that turned out
// to hide a missing SystemTable field; the typed call is what the ABI wants.
macro_rules! bs_call {
    ($bs:expr, $name:ident ( $( $arg:expr ),* $(,)? )) => {
        unsafe { (($bs).$name)( $( $arg ),* ) }
    };
}

// Fetch a protocol interface from an object handle.
fn proto<T>(bs: &BootServices, handle: Handle, guid: &Guid) -> Result<*mut T, usize> {
    let mut out: *mut u8 = null_mut();
    let _dbg = (handle, guid);
    let status = bs_call!(bs, handle_protocol(handle, guid as *const Guid, &raw mut out));
    if status != STATUS_SUCCESS || out.is_null() {
        return Err(status);
    }
    Ok(out as *mut T)
}

// Read a whole file into a pool buffer. Ok(None) when it is not there.
fn read_file(bs: &BootServices, root: *mut File, name: &[u16]) -> Result<Option<(*mut u8, usize)>, usize> {
    let mut file: *mut File = null_mut();
    let status =
        unsafe { ((*root).open)(root, &mut file, name.as_ptr(), EFI_FILE_MODE_READ, 0) };
    if status == STATUS_NOT_FOUND {
        return Ok(None);
    }
    if status != STATUS_SUCCESS {
        return Err(status);
    }
    let mut pos = 0u64;
    unsafe {
        if ((*file).set_position)(file, EFI_FILE_POSITION_EOF) != STATUS_SUCCESS
            || ((*file).get_position)(file, &mut pos) != STATUS_SUCCESS
        {
            ((*file).close)(file);
            return Err(STATUS_INVALID_PARAMETER);
        }
    }
    let size = pos as usize;
    // The size probe left the read cursor at EOF; rewind or Read returns zero.
    if unsafe { ((*file).set_position)(file, 0) } != STATUS_SUCCESS {
        unsafe { ((*file).close)(file) };
        return Err(STATUS_INVALID_PARAMETER);
    }
    let mut buf: *mut u8 = null_mut();
    let status = bs_call!(bs, allocate_pool(MEM_LOADER_DATA, size, &mut buf));
    if status != STATUS_SUCCESS {
        unsafe { ((*file).close)(file) };
        return Err(status);
    }
    let mut got = size;
    let status = unsafe { ((*file).read)(file, &mut got, buf) };
    unsafe { ((*file).close)(file) };
    if status != STATUS_SUCCESS || got != size {
        bs_call!(bs, free_pool(buf));
        return Err(if status != STATUS_SUCCESS { status } else { STATUS_INVALID_PARAMETER });
    }
    Ok(Some((buf, size)))
}

// One early memory map for the kernel range checks. Freed by the caller.
fn temp_map(bs: &BootServices) -> Result<(*mut MemoryDescriptor, usize, usize), usize> {
    let mut size = 0usize;
    let mut desc_size = 0usize;
    let mut desc_version = 0u32;
    let mut key = 0usize;
    let mut status =
        bs_call!(bs, get_memory_map(&raw mut size, null_mut(), &raw mut key, &raw mut desc_size, &raw mut desc_version));
    if status != STATUS_BUFFER_TOO_SMALL {
        return Err(status);
    }
    let alloc = size + 0x1000;
    let mut buf: *mut u8 = null_mut();
    status = bs_call!(bs, allocate_pool(MEM_BOOT_SERVICES_DATA, alloc, &mut buf));
    if status != STATUS_SUCCESS {
        return Err(status);
    }
    size = alloc;
    status = bs_call!(bs, get_memory_map(
        &mut size,
        buf as *mut MemoryDescriptor,
        &mut key,
        &mut desc_size,
        &mut desc_version,
    ));
    if status != STATUS_SUCCESS {
        bs_call!(bs, free_pool(buf));
        return Err(status);
    }
    Ok((buf as *mut MemoryDescriptor, desc_size, size))
}

// (descriptor iteration is stride-aware; see load::EfiMap)

// The RSDP: ACPI 2.0 first, ACPI 1.0 as a fallback.
fn find_rsdp(st: *const SystemTable) -> u64 {
    let mut fallback = 0u64;
    for i in 0..unsafe { (*st).number_of_table_entries } {
        let e = unsafe { &*(*st).configuration_table.add(i) };
        if e.vendor_guid == GUID_ACPI_20 {
            return e.vendor_table as u64;
        }
        if e.vendor_guid == GUID_ACPI_10 {
            fallback = e.vendor_table as u64;
        }
    }
    fallback
}

struct PartInfo {
    kind: u32,
    number: u32,
    start_lba: u64,
    size_lba: u64,
    signature: [u8; 16],
}

// Walk the device path of the boot device for the Hard Drive media node.
fn boot_partition(bs: &BootServices, dev: Handle) -> PartInfo {
    let none = PartInfo {
        kind: PART_NONE,
        number: 0,
        start_lba: 0,
        size_lba: 0,
        signature: [0; 16],
    };
    let dp: *const DevicePathNode = match proto(bs, dev, &GUID_DEVICE_PATH) {
        Ok(p) => p,
        Err(_) => return none,
    };
    let mut node = dp;
    let mut found = none;
    unsafe {
        for _ in 0..128 {
            if (*node).kind == DEV_PATH_END {
                break;
            }
            if (*node).kind == DEV_PATH_MEDIA && (*node).sub_type == DEV_PATH_MEDIA_HARDDRIVE {
                let hd = node as *const HardDriveMediaNode;
                found = PartInfo {
                    kind: match (*hd).partition_format {
                        PARTITION_FORMAT_MBR => PART_MBR,
                        PARTITION_FORMAT_GPT => PART_GPT,
                        _ => PART_NONE,
                    },
                    number: (*hd).partition_number,
                    start_lba: (*hd).start_lba,
                    size_lba: (*hd).size_lba,
                    signature: (*hd).signature,
                };
            }
            node = (node as usize + (*node).length as usize) as *const DevicePathNode;
        }
    }
    found
}

// The panel's preferred timing, from the EDID the firmware keeps (spec
// 12.9): active first, else discovered, both read off the GOP handle (the
// EDID protocols live on the console device, not in the global registry).
// The first detailed timing descriptor carries the preferred resolution:
// horizontal active = byte 2 (upper 8 bits) | byte 4, vertical active =
// byte 6 upper nibble | byte 7.
fn edid_preferred(bs: &BootServices, handles: &[Handle]) -> Option<(u32, u32)> {
    for handle in handles {
        for guid in [&GUID_EDID_ACTIVE, &GUID_EDID_DISCOVERED] {
            let e: *mut EdidActive = match proto(bs, *handle, guid) {
                Ok(p) => p,
                Err(_) => continue,
            };
            if unsafe { (*e).size_of_edid } < 128 || unsafe { (*e).edid.is_null() } {
                continue;
            }
            let (edid_ptr, edid_len) = unsafe { ((*e).edid, (*e).size_of_edid as usize) };
            let b = unsafe { core::slice::from_raw_parts(edid_ptr, edid_len) };
            if let size @ Some(_) = edid::preferred(b) {
                return size;
            }
        }
    }
    None
}

// `request` is the boot partition's optional \bramble-screen size; it is
// honored only when a 32-bit mode of exactly that size is within the cap,
// and it yields to the panel's EDID preferred size, which is the hardware.
// The second return option is the request as honored (None when it was
// absent, over cap, or matched no offered mode).
fn screen(bs: &BootServices, request: Option<(u32, u32)>) -> (u64, u64, u32, u32, u32, u32, [u8; 320], usize, Option<(u32, u32)>, Option<(u32, u32)>) {
    // The GOP handle: the EDID protocols hang off it too.
    let mut nhandles = 0usize;
    let mut handles: *mut Handle = null_mut();
    let hstatus = bs_call!(bs, locate_handle_buffer(
        2, // ByProtocol
        &GUID_GOP as *const Guid,
        null_mut(),
        &raw mut nhandles,
        &raw mut handles,
    ));
    if hstatus != STATUS_SUCCESS || handles.is_null() || nhandles == 0 {
        return (0, 0, 0, 0, 0, FB_NONE, [0; 320], 0, None, None);
    }
    let handle = unsafe { *handles };
    let gop: *mut GraphicsOutput = match proto(bs, handle, &GUID_GOP) {
        Ok(p) => p,
        Err(_) => return (0, 0, 0, 0, 0, FB_NONE, [0; 320], 0, None, None),
    };
    let gop = unsafe { &*gop };
    let m0 = unsafe { &*gop.mode };
    // The 32-bit modes on offer: (index, width, height, rgbx). A fixed
    // array, no allocation in the loader; 24 covers every firmware seen.
    let mut modes = [(0usize, 0u32, 0u32, false); 24];
    let mut nmodes = 0usize;
    for i in 0..m0.max_mode {
        let mut info_size = 0usize;
        let mut info: *mut GopModeInfo = null_mut();
        let status = unsafe { (gop.query_mode)(gop, i, &raw mut info_size, &raw mut info) };
        if status != STATUS_SUCCESS || info.is_null() {
            continue;
        }
        let inf = unsafe { &*info };
        if inf.format != GOP_RGBX && inf.format != GOP_BGRX {
            continue;
        }
        if nmodes < modes.len() {
            modes[nmodes] = (i as usize, inf.width, inf.height, inf.format == GOP_RGBX);
            nmodes += 1;
        }
    }
    let key = |k: usize| (modes[k].1 as u64 * modes[k].2 as u64) << 1 | modes[k].3 as u64;
    let panel = edid_preferred(bs, unsafe { core::slice::from_raw_parts(handles, nhandles) });
    // The panel's preferred size among the modes, when the EDID says and
    // the compositing cap allows it.
    let panel_mode = panel.and_then(|(w, h)| {
        edid::within_cap((w, h))
            .then(|| (0..nmodes).find(|&k| modes[k].1 == w && modes[k].2 == h))
            .flatten()
    });
    // The requested size, the same way: within the cap, an exact match.
    let requested = request.and_then(|(w, h)| {
        edid::within_cap((w, h))
            .then(|| (0..nmodes).find(|&k| modes[k].1 == w && modes[k].2 == h))
            .flatten()
    });
    let mut fit: Option<usize> = None; // largest mode within the cap (edid.rs::within_cap)
    let mut any: Option<usize> = None; // smallest 32-bit mode overall
    for k in 0..nmodes {
        let (_, w, h, _) = modes[k];
        let want = key(k);
        if edid::within_cap((w, h)) && fit.is_none_or(|b| want > key(b)) {
            fit = Some(k);
        }
        if any.is_none_or(|b| want < key(b)) {
            any = Some(k);
        }
    }
    let chosen = panel_mode.or(requested).or(fit).or(any);
    // The request as honored: it wins only when the choice fell on its mode.
    let honored = match (chosen, request) {
        (Some(c), Some(r)) if requested == Some(c) => Some(r),
        _ => None,
    };
    if let Some(k) = chosen {
        unsafe { (gop.set_mode)(gop, modes[k].0 as u32) };
    }
    // The one line the boot log keeps: every mode offered, then the choice.
    let mut list = [0u8; 320];
    let mut nlist = 0usize;
    {
        struct Sink<'a>(&'a mut [u8; 320], &'a mut usize);
        impl fmt::Write for Sink<'_> {
            fn write_str(&mut self, s: &str) -> fmt::Result {
                for &b in s.as_bytes() {
                    if *self.1 < self.0.len() {
                        self.0[*self.1] = b;
                        *self.1 += 1;
                    }
                }
                Ok(())
            }
        }
        let mut w = Sink(&mut list, &mut nlist);
        for k in 0..nmodes {
            let (_, w_, h_, _) = modes[k];
            let _ = write!(w, "{}x{}, ", w_, h_);
        }
    }
    let m = unsafe { &*gop.mode };
    let inf = unsafe { &*m.info };
    let format = match inf.format {
        GOP_RGBX => FB_RGBX,
        GOP_BGRX => FB_BGRX,
        _ => FB_NONE,
    };
    let stride = inf.pixels_per_scan_line;
    let size = if m.framebuffer_size != 0 {
        m.framebuffer_size as u64
    } else {
        stride as u64 * inf.height as u64 * 4
    };
    (m.framebuffer, size, inf.width, inf.height, stride, format, list, nlist, panel, honored)
}

fn fb_name(format: u32) -> &'static str {
    match format {
        FB_RGBX => "RGBX",
        FB_BGRX => "BGRX",
        _ => "NONE",
    }
}

fn part_name(kind: u32) -> &'static str {
    match kind {
        PART_MBR => "MBR",
        PART_GPT => "GPT",
        _ => "NONE",
    }
}

#[unsafe(no_mangle)]
extern "efiapi" fn efi_main(image: Handle, st: *const SystemTable) -> Status {
    let tsc_start = unsafe { _rdtsc() };
    let bs_raw = unsafe { core::ptr::read_volatile(&raw const (*st).boot_services) };
    let bs = unsafe { &*bs_raw };


    say!(st, "bramble-uefi: starting\n");

    let li: *mut LoadedImage = match proto(bs, image, &GUID_LOADED_IMAGE) {
        Ok(p) => p,
        Err(s) => return die(st, bs, format_args!("no loaded image protocol ({})", s), s),
    };
    let dev = unsafe { (*li).device_handle };
    let sfs: *mut SimpleFileSystem = match proto(bs, dev, &GUID_SIMPLE_FILE_SYSTEM) {
        Ok(p) => p,
        Err(s) => return die(st, bs, format_args!("no file system on boot device ({})", s), s),
    };
    let mut root: *mut File = null_mut();
    let status = unsafe { ((*sfs).open_volume)(sfs, &mut root) };
    if status != STATUS_SUCCESS {
        return die(st, bs, format_args!("open_volume failed ({})", status), status);
    }

    // Kernel image: missing or bad is fatal after a 10 s pause on screen.
    let kernel_img = match read_file(bs, root, &bramble_wide(b"\\bramble-wyse.img")) {
        Ok(Some(f)) => f,
        Ok(None) => return die(st, bs, format_args!("no bramble-wyse.img on boot partition"), STATUS_NOT_FOUND),
        Err(s) => return die(st, bs, format_args!("bramble-wyse.img read failed ({})", s), s),
    };

    // Firmware archive: missing is only a warning.
    let firmware = match read_file(bs, root, &bramble_wide(b"\\bramble-firmware.cpio")) {
        Ok(Some(f)) => Some(f),
        Ok(None) => {
            say!(st, "bramble-uefi: warning: no bramble-firmware.cpio, initrd = 0\n");
            None
        }
        Err(s) => {
            say!(st, "bramble-uefi: warning: bramble-firmware.cpio read failed ({}), initrd = 0\n", s);
            None
        }
    };
    // Optional screen request: one line `WxH`. Missing is the ordinary
    // pick order; unparseable is a warning, because a typo would otherwise
    // choose silently.
    let request = match read_file(bs, root, &bramble_wide(b"\\bramble-screen")) {
        Ok(None) => None,
        Ok(Some(f)) => match edid::screen_request(unsafe { slice(f.0, f.1) }) {
            Some(size) => Some(size),
            None => {
                say!(st, "bramble-uefi: warning: bramble-screen is not `WxH`, ignored\n");
                None
            }
        },
        Err(s) => {
            say!(st, "bramble-uefi: warning: bramble-screen read failed ({}), ignored\n", s);
            None
        }
    };
    if let Some((w, h)) = request {
        say!(st, "bramble-uefi: screen requested {}x{}\n", w, h);
    }
    unsafe { ((*root).close)(root) };

    // Early memory map, for the kernel range checks.
    let (map_ptr, desc_size, map_size) = match temp_map(bs) {
        Ok(m) => m,
        Err(s) => return die(st, bs, format_args!("GetMemoryMap failed ({})", s), s),
    };
    let map = load::EfiMap { ptr: map_ptr as *const u8, size: map_size, stride: desc_size };

    // Kernel ELF into p_paddr, firmware archive anywhere.
    let kernel: Kernel = match load::load_kernel(unsafe { slice(kernel_img.0, kernel_img.1) }, &map) {
        Ok(k) => k,
        Err(LoadErr::Bad(why)) => return die(st, bs, format_args!("bad kernel: {}", why), STATUS_INVALID_PARAMETER),
        Err(LoadErr::Range { start, end, kind }) => {
            return die(
                st,
                bs,
                format_args!("kernel range 0x{:X}-0x{:X} overlaps memory type {}", start, end, kind),
                STATUS_NOT_FOUND,
            );
        }
    };
    // Before anything else is allocated: nothing allocated from here on may
    // land in the range the kernel is copied to after ExitBootServices.
    let fenced = load::fence_range(&map, bs, kernel.start, kernel.end);
    let (initrd, initrd_size) = match firmware {
        Some(f) => match load::load_cpio(unsafe { slice(f.0, f.1) }, bs) {
            Ok(v) => v,
            Err(s) => return die(st, bs, format_args!("firmware load failed ({})", s), s),
        },
        None => (0, 0),
    };
    // The kernel image buffer must survive until after ExitBootServices,
    // which is when its bytes land in the fixed link addresses. Freeing it
    // then is impossible (boot services are gone), so it leaks: a
    // BootServicesData pool the kernel reclaims as free memory.
    if let Some(f) = firmware {
        bs_call!(bs, free_pool(f.0));
    }
    bs_call!(bs, free_pool(map_ptr as *mut u8));

    let (fb_base, fb_size, fb_width, fb_height, fb_stride, fb_format, mode_list, nmode_list, panel, honored) = screen(bs, request);
    // A request that parsed but was not honored: over cap, or no offered
    // mode of that size. Named here, because the fallback choice below is
    // otherwise indistinguishable from "no request at all".
    if let Some((w, h)) = request
        && honored != Some((w, h))
    {
        com1ln!("bramble-uefi: warning: screen request {}x{} not honored\n", w, h);
        say!(st, "bramble-uefi: warning: screen request {}x{} not honored\n", w, h);
    }
    // One line on both consoles: the modes the firmware offered, the EDID
    // preferred size (or none), then the mode chosen (the kernel gets the
    // choice in BootInfo's fb fields).
    let list = core::str::from_utf8(&mode_list[..nmode_list]).unwrap_or("");
    match (panel, honored) {
        (Some((w, h)), Some((rw, rh))) => {
            com1ln!(
                "bramble-uefi: screen modes {}edid preferred {}x{}, requested {}x{}, chose {}x{} {}\n",
                list, w, h, rw, rh, fb_width, fb_height, fb_name(fb_format)
            );
            say!(
                st,
                "bramble-uefi: screen modes {}edid preferred {}x{}, requested {}x{}, chose {}x{} {}\n",
                list, w, h, rw, rh, fb_width, fb_height, fb_name(fb_format)
            );
        }
        (Some((w, h)), None) => {
            com1ln!(
                "bramble-uefi: screen modes {}edid preferred {}x{}, chose {}x{} {}\n",
                list, w, h, fb_width, fb_height, fb_name(fb_format)
            );
            say!(
                st,
                "bramble-uefi: screen modes {}edid preferred {}x{}, chose {}x{} {}\n",
                list, w, h, fb_width, fb_height, fb_name(fb_format)
            );
        }
        (None, Some((rw, rh))) => {
            com1ln!(
                "bramble-uefi: screen modes {}no edid, requested {}x{}, chose {}x{} {}\n",
                list, rw, rh, fb_width, fb_height, fb_name(fb_format)
            );
            say!(
                st,
                "bramble-uefi: screen modes {}no edid, requested {}x{}, chose {}x{} {}\n",
                list, rw, rh, fb_width, fb_height, fb_name(fb_format)
            );
        }
        (None, None) => {
            com1ln!(
                "bramble-uefi: screen modes {}no edid, chose {}x{} {}\n",
                list, fb_width, fb_height, fb_name(fb_format)
            );
            say!(
                st,
                "bramble-uefi: screen modes {}no edid, chose {}x{} {}\n",
                list, fb_width, fb_height, fb_name(fb_format)
            );
        }
    }
    let rsdp = find_rsdp(st);
    let part = boot_partition(bs, dev);

    say!(
        st,
        "bramble-uefi: kernel 0x{:X}-0x{:X}, firmware {} bytes, screen {}x{} {} stride {}, \
         ACPI RSDP 0x{:X}, boot partition {} #{}\n",
        kernel.start,
        kernel.end,
        initrd_size,
        fb_width,
        fb_height,
        fb_name(fb_format),
        fb_stride,
        rsdp,
        part_name(part.kind),
        part.number
    );

    // Handoff memory: BootInfo, memory map with slack, 64 KiB stack, all in
    // MEM_BOOTINFO, before the final GetMemoryMap.
    let mut bi_ptr: *mut u8 = null_mut();
    let status = bs_call!(bs, allocate_pool(MEM_LOADER_DATA, size_of::<BootInfo>(), &mut bi_ptr));
    if status != STATUS_SUCCESS {
        return die(st, bs, format_args!("BootInfo allocation failed ({})", status), status);
    }
    let mut stack = 0u64;
    let status = bs_call!(bs, allocate_pages(ALLOCATE_ANY_PAGES, MEM_LOADER_DATA, STACK_PAGES, &mut stack));
    if status != STATUS_SUCCESS {
        return die(st, bs, format_args!("stack allocation failed ({})", status), status);
    }
    // Where the handoff lives, on screen before the final memory map: on a
    // real machine this line and the kernel's first marks are the whole
    // record of a start that stops in between.
    say!(
        st,
        "bramble-uefi: handoff BootInfo 0x{:X}, stack 0x{:X}, firmware archive 0x{:X}, {} kernel pages fenced\n",
        bi_ptr as u64,
        stack,
        initrd,
        fenced
    );

    let mut size = 0usize;
    let mut desc_size = 0usize;
    let mut desc_version = 0u32;
    let mut key = 0usize;
    let status = bs_call!(bs, get_memory_map(&mut size, null_mut(), &mut key, &mut desc_size, &mut desc_version));
    if status != STATUS_BUFFER_TOO_SMALL {
        return die(st, bs, format_args!("GetMemoryMap probe failed ({})", status), status);
    }
    let mut alloc = size + MMAP_SLACK_DESCRIPTORS * desc_size;
    let mut mmap_buf: *mut u8 = null_mut();
    let mut mmap_size = 0usize;
    let mut mapped = false;
    for _ in 0..3 {
        let status = bs_call!(bs, allocate_pool(MEM_LOADER_DATA, alloc, &mut mmap_buf));
        if status != STATUS_SUCCESS {
            return die(st, bs, format_args!("memory map allocation failed ({})", status), status);
        }
        mmap_size = alloc;
        let status = bs_call!(bs, get_memory_map(
                &mut mmap_size,
                mmap_buf as *mut MemoryDescriptor,
                &mut key,
                &mut desc_size,
                &mut desc_version,
            ));
        if status == STATUS_SUCCESS {
            mapped = true;
            break;
        }
        bs_call!(bs, free_pool(mmap_buf));
        if status != STATUS_BUFFER_TOO_SMALL {
            return die(st, bs, format_args!("GetMemoryMap failed ({})", status), status);
        }
        alloc = mmap_size + MMAP_SLACK_DESCRIPTORS * desc_size;
    }
    if !mapped {
        return die(st, bs, format_args!("GetMemoryMap did not settle"), STATUS_BUFFER_TOO_SMALL);
    }
    // Every buffer the kernel is handed must survive the kernel copy: one in
    // [kernel.start, kernel.end) would be overwritten after ExitBootServices,
    // and the kernel would start on a corrupt stack or a corrupt BootInfo with
    // nothing on screen. The fence above should make this impossible; this
    // says so on screen, while boot services can still print, if it did not.
    let handoff = [
        ("BootInfo", bi_ptr as u64, size_of::<BootInfo>() as u64),
        ("stack", stack, (STACK_PAGES * 0x1000) as u64),
        ("memory map", mmap_buf as u64, alloc as u64),
        ("firmware archive", initrd, initrd_size),
    ];
    for (what, at, len) in handoff {
        if load::overlaps(at, len, kernel.start, kernel.end) {
            return die(
                st,
                bs,
                format_args!(
                    "{} at 0x{:X} overlaps the kernel range 0x{:X}-0x{:X} ({} pages fenced)",
                    what, at, kernel.start, kernel.end, fenced
                ),
                STATUS_INVALID_PARAMETER,
            );
        }
    }

    let bi = unsafe { &mut *(bi_ptr as *mut BootInfo) };
    *bi = BootInfo::zeroed();
    bi.magic = BOOTINFO_MAGIC;
    bi.version = BOOTINFO_VERSION;
    bi.size = size_of::<BootInfo>() as u32;
    bi.fb_base = fb_base;
    bi.fb_size = fb_size;
    bi.fb_width = fb_width;
    bi.fb_height = fb_height;
    bi.fb_stride = fb_stride;
    bi.fb_format = fb_format;
    bi.mmap = mmap_buf as u64;
    bi.mmap_size = mmap_size as u64;
    bi.mmap_desc_size = desc_size as u64;
    bi.mmap_desc_version = desc_version;
    bi.boot_part_kind = part.kind;
    bi.rsdp = rsdp;
    bi.initrd = initrd;
    bi.initrd_size = initrd_size;
    bi.kernel_start = kernel.start;
    bi.kernel_end = kernel.end;
    bi.uefi_system_table = st as u64;
    bi.boot_part_number = part.number;
    bi.boot_part_start_lba = part.start_lba;
    bi.boot_part_size_lba = part.size_lba;
    bi.boot_part_signature = part.signature;
    bi.loader_tsc_start = tsc_start;

    let exit_status = unsafe { bs.exit_boot_services(image, key) };
    if exit_status == STATUS_INVALID_PARAMETER {
        // The map moved under us: refresh it, no allocations in between, once.
        mmap_size = alloc;
        let status = bs_call!(bs, get_memory_map(
                &mut mmap_size,
                mmap_buf as *mut MemoryDescriptor,
                &mut key,
                &mut desc_size,
                &mut desc_version,
            ));
        if status == STATUS_SUCCESS {
            bi.mmap = mmap_buf as u64;
            bi.mmap_size = mmap_size as u64;
            bi.mmap_desc_size = desc_size as u64;
            bi.mmap_desc_version = desc_version;
        }
        let retry = unsafe { bs.exit_boot_services(image, key) };
        if retry != STATUS_SUCCESS {
            say!(st, "bramble-uefi: ExitBootServices failed twice ({})\n", retry);
            return err(retry);
        }
    } else if exit_status != STATUS_SUCCESS {
        say!(st, "bramble-uefi: ExitBootServices failed ({})\n", exit_status);
        return err(exit_status);
    }

    // Boot services are gone and their pages are ours: land every PT_LOAD
    // at its physical address, zero the memsz past filesz, then jump. Until
    // this copy, the kernel's fixed base still held OVMF's own code.
    for i in 0..kernel.nsegs {
        let s = kernel.segs[i];
        unsafe {
            let dst = s.paddr as *mut u8;
            core::ptr::copy_nonoverlapping(kernel_img.0.add(s.off), dst, s.filesz);
            dst.add(s.filesz).write_bytes(0, s.memsz - s.filesz);
        }
    }

    // cli, cld, fresh stack, BootInfo in RDI, into the kernel. Never back.
    let entry = kernel.entry;
    let bi_addr = bi as *mut BootInfo as u64;
    let stack_top = (stack + STACK_PAGES as u64 * 0x1000) & !0xf;
    bi.loader_tsc = unsafe { _rdtsc() };
    unsafe {
        asm!(
            "cli",
            "cld",
            "mov rsp, {stack}",
            "xor ebp, ebp",
            "mov rdi, {bi}",
            "jmp {entry}",
            stack = in(reg) stack_top,
            bi = in(reg) bi_addr,
            entry = in(reg) entry,
            options(noreturn)
        );
    }
}

// UTF-16, null-terminated path for EFI_FILE_PROTOCOL.open.
const fn bramble_wide(name: &[u8]) -> [u16; 32] {
    let mut out = [0u16; 32];
    let mut i = 0;
    while i < name.len() && i < 31 {
        out[i] = name[i] as u16;
        i += 1;
    }
    out
}

unsafe fn slice(p: *mut u8, len: usize) -> &'static [u8] {
    unsafe { core::slice::from_raw_parts(p, len) }
}

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    loop {
        unsafe { asm!("hlt", options(nomem, nostack)) };
    }
}
