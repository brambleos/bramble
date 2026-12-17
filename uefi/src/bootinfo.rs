// Boot handoff structure shared by the UEFI loader and the kernel.
// Self-contained: no std, no dependencies, included verbatim by both sides.

pub const BOOTINFO_MAGIC: u64 = u64::from_le_bytes(*b"BRAMBLE1");
pub const BOOTINFO_VERSION: u32 = 1;
/// `flags`: a word in `cmdline.txt` on the boot partition asked for the boot
/// log on the screen. A loader from before the flags leaves them all zero.
pub const FLAG_VERBOSE: u32 = 1;
/// `flags`: stay at the text login until `desktop present`.
pub const FLAG_CONSOLE: u32 = 2;
pub const MEM_KERNEL: u32 = 0x8000_0001;
pub const MEM_INITRD: u32 = 0x8000_0002;
pub const MEM_BOOTINFO: u32 = 0x8000_0003;
pub const FB_RGBX: u32 = 0;
pub const FB_BGRX: u32 = 1;
pub const FB_NONE: u32 = 3;
pub const PART_NONE: u32 = 0;
pub const PART_MBR: u32 = 1;
pub const PART_GPT: u32 = 2;

// The extension region the slot-aware loader appends after the v1 prefix, at
// fixed offsets past it. The magic, version and size fields stay exactly as
// v1: a kernel that predates the slots validates only the prefix and ignores
// the tail, so it starts from the new loader; a kernel with the extension
// reads the tail only when the marker word is the one the new loader writes,
// and an old loader never writes the tail at all.
pub const BI_EXT_LAYOUT: usize = 184;
pub const BI_EXT_SLOT: usize = 188;
pub const BI_EXT_TRIAL: usize = 192;
pub const BI_EXT_TOTAL: usize = 196;
pub const BI_LAYOUT_EXT: u32 = 2;

// Slot values for the extension region and the on-volume record. The loader
// itself names them through its own record module; these are the shared
// values the kernel side compares against.
#[allow(dead_code)]
pub const SLOT_ROOT: u32 = 0;
#[allow(dead_code)]
pub const SLOT_A: u32 = 1;
#[allow(dead_code)]
pub const SLOT_B: u32 = 2;
pub const SLOT_NONE: u32 = 3;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct BootInfo {
    pub magic: u64,
    pub version: u32,
    pub size: u32,
    pub fb_base: u64,
    pub fb_size: u64,
    pub fb_width: u32,
    pub fb_height: u32,
    pub fb_stride: u32,
    pub fb_format: u32,
    pub mmap: u64,
    pub mmap_size: u64,
    pub mmap_desc_size: u64,
    pub mmap_desc_version: u32,
    pub boot_part_kind: u32,
    pub rsdp: u64,
    pub initrd: u64,
    pub initrd_size: u64,
    pub kernel_start: u64,
    pub kernel_end: u64,
    pub uefi_system_table: u64,
    pub boot_part_number: u32,
    pub flags: u32,
    pub boot_part_start_lba: u64,
    pub boot_part_size_lba: u64,
    pub boot_part_signature: [u8; 16],
    pub loader_tsc_start: u64,
    pub loader_tsc: u64,
}

// Layout: one field per line above, in declaration order.
// magic 0, version 8, size 12, fb 16..48, mmap 48, mmap_size 56, mmap_desc_size 64,
// mmap_desc_version 72, boot_part_kind 76, rsdp 80, initrd 88, initrd_size 96,
// kernel_start 104, kernel_end 112, uefi_system_table 120, boot_part_number 128,
// flags 132, boot_part_start_lba 136, boot_part_size_lba 144, boot_part_signature 152,
// loader_tsc_start 168, loader_tsc 176.
const _: () = assert!(core::mem::size_of::<BootInfo>() == 184);
const _: () = assert!(core::mem::offset_of!(BootInfo, fb_base) == 16);
const _: () = assert!(core::mem::offset_of!(BootInfo, fb_format) == 44);
const _: () = assert!(core::mem::offset_of!(BootInfo, mmap) == 48);
const _: () = assert!(core::mem::offset_of!(BootInfo, boot_part_kind) == 76);
const _: () = assert!(core::mem::offset_of!(BootInfo, rsdp) == 80);
const _: () = assert!(core::mem::offset_of!(BootInfo, kernel_start) == 104);
const _: () = assert!(core::mem::offset_of!(BootInfo, uefi_system_table) == 120);
const _: () = assert!(core::mem::offset_of!(BootInfo, boot_part_number) == 128);
const _: () = assert!(core::mem::offset_of!(BootInfo, boot_part_start_lba) == 136);
const _: () = assert!(core::mem::offset_of!(BootInfo, boot_part_signature) == 152);
const _: () = assert!(core::mem::offset_of!(BootInfo, loader_tsc_start) == 168);
const _: () = assert!(core::mem::offset_of!(BootInfo, loader_tsc) == 176);

impl BootInfo {
    pub const fn zeroed() -> Self {
        Self {
            magic: 0,
            version: 0,
            size: 0,
            fb_base: 0,
            fb_size: 0,
            fb_width: 0,
            fb_height: 0,
            fb_stride: 0,
            fb_format: FB_NONE,
            mmap: 0,
            mmap_size: 0,
            mmap_desc_size: 0,
            mmap_desc_version: 0,
            boot_part_kind: PART_NONE,
            rsdp: 0,
            initrd: 0,
            initrd_size: 0,
            kernel_start: 0,
            kernel_end: 0,
            uefi_system_table: 0,
            boot_part_number: 0,
            flags: 0,
            boot_part_start_lba: 0,
            boot_part_size_lba: 0,
            boot_part_signature: [0; 16],
            loader_tsc_start: 0,
            loader_tsc: 0,
        }
    }
}
