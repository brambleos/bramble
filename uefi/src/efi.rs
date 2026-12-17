// Hand-written UEFI definitions, from the UEFI specification (public).
// Only what the loader needs; offsets match the 64-bit firmware ABI.

#![allow(dead_code)]

use crate::bootinfo;

pub type Handle = *mut core::ffi::c_void;
pub type EfiFn = unsafe extern "efiapi" fn();

pub const STATUS_SUCCESS: Status = 0;
// EFI_ERROR codes carry the 64-bit sign bit; OVMF returns these, not the raw
// leaf numbers, and every firmware comparison depends on it.
pub const STATUS_NOT_FOUND: Status = 0x800000000000000E;
pub const STATUS_BUFFER_TOO_SMALL: Status = 0x8000000000000005;
pub const STATUS_INVALID_PARAMETER: Status = 0x8000000000000002;
pub const STATUS_UNSUPPORTED: Status = 0x8000000000000003;

pub type Status = usize;

pub const EFI_PAGE_SIZE: usize = 0x1000;

// EFI_MEMORY_TYPE counts from 0 in the order of the UEFI specification's table
// in 7.2 (AllocatePages). The same numbers as the kernel's memmap.rs.
pub const MEM_RESERVED: u32 = 0;
pub const MEM_LOADER_CODE: u32 = 1;
pub const MEM_LOADER_DATA: u32 = 2;
pub const MEM_BOOT_SERVICES_CODE: u32 = 3;
pub const MEM_BOOT_SERVICES_DATA: u32 = 4;
pub const MEM_RUNTIME_SERVICES_CODE: u32 = 5;
pub const MEM_RUNTIME_SERVICES_DATA: u32 = 6;
pub const MEM_CONVENTIONAL: u32 = 7;
// Bramble handoff types, above the spec's 0x70000000 limit.
pub const MEMTYPE_KERNEL: u32 = bootinfo::MEM_KERNEL;
pub const MEMTYPE_INITRD: u32 = bootinfo::MEM_INITRD;
pub const MEMTYPE_BOOTINFO: u32 = bootinfo::MEM_BOOTINFO;

pub const ALLOCATE_ANY_PAGES: u32 = 0;
pub const ALLOCATE_MAX_ADDRESS: u32 = 1;
pub const ALLOCATE_ADDRESS: u32 = 2;

pub const EFI_FILE_MODE_READ: u64 = 0x1;
pub const EFI_FILE_MODE_WRITE: u64 = 0x2;
pub const EFI_FILE_POSITION_EOF: u64 = u64::MAX;

#[repr(C, align(8))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Guid(pub [u8; 16]);

impl Guid {
    pub const fn from_fields(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> Self {
        Guid([
            d1 as u8,
            (d1 >> 8) as u8,
            (d1 >> 16) as u8,
            (d1 >> 24) as u8,
            d2 as u8,
            (d2 >> 8) as u8,
            d3 as u8,
            (d3 >> 8) as u8,
            d4[0],
            d4[1],
            d4[2],
            d4[3],
            d4[4],
            d4[5],
            d4[6],
            d4[7],
        ])
    }
}

pub const GUID_LOADED_IMAGE: Guid =
    Guid::from_fields(0x5b1b31a1, 0x9562, 0x11d2, [0x8e, 0x3f, 0x00, 0xa0, 0xc9, 0x69, 0x72, 0x3b]);
pub const GUID_SIMPLE_FILE_SYSTEM: Guid =
    Guid::from_fields(0x964e5b22, 0x6459, 0x11d2, [0x8e, 0x39, 0x00, 0xa0, 0xc9, 0x69, 0x72, 0x3b]);
pub const GUID_DEVICE_PATH: Guid =
    Guid::from_fields(0x09576e91, 0x6d3f, 0x11d2, [0x8e, 0x39, 0x00, 0xa0, 0xc9, 0x69, 0x72, 0x3b]);
pub const GUID_GOP: Guid =
    Guid::from_fields(0x9042a9de, 0x23dc, 0x4a38, [0x96, 0xfb, 0x7a, 0xde, 0xd0, 0x80, 0x51, 0x6a]);
pub const GUID_EDID_ACTIVE: Guid =
    Guid::from_fields(0xbd8c1056, 0x9f36, 0x44ec, [0x92, 0xa8, 0xa6, 0x33, 0x7f, 0x81, 0x79, 0x86]);
pub const GUID_EDID_DISCOVERED: Guid =
    Guid::from_fields(0x1c0c34f6, 0xd380, 0x41fa, [0xa0, 0x49, 0x8b, 0xd0, 0xc8, 0x83, 0xf8, 0x88]);
pub const GUID_ACPI_20: Guid =
    Guid::from_fields(0x8868e871, 0xe4f1, 0x11d3, [0xbc, 0x22, 0x00, 0x80, 0xc7, 0x3c, 0x88, 0x81]);
pub const GUID_ACPI_10: Guid =
    Guid::from_fields(0xeb9d2d30, 0x2d88, 0x11d3, [0x9a, 0x16, 0x00, 0x90, 0x27, 0x3f, 0xc1, 0x4d]);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct TableHeader {
    pub signature: u64,
    pub revision: u32,
    pub header_size: u32,
    pub crc32: u32,
    pub reserved: u32,
}

#[repr(C)]
pub struct ConfigurationTable {
    pub vendor_guid: Guid,
    pub vendor_table: *mut core::ffi::c_void,
}

#[repr(C)]
pub struct SystemTable {
    pub hdr: TableHeader,
    pub firmware_vendor: *const u16,
    pub firmware_revision: u32,
    _pad0: u32,
    pub console_in_handle: Handle,
    pub con_in: *mut core::ffi::c_void,
    pub console_out_handle: Handle,
    pub con_out: *mut SimpleTextOutput,
    pub standard_error_handle: Handle,
    pub std_err: *mut SimpleTextOutput,
    pub runtime_services: *const core::ffi::c_void,
    pub boot_services: *const BootServices,
    pub number_of_table_entries: usize,
    pub configuration_table: *const ConfigurationTable,
}

#[repr(C)]
pub struct SimpleTextOutput {
    pub reset: EfiFn,
    pub output_string: unsafe extern "efiapi" fn(*const SimpleTextOutput, *const u16) -> Status,
    pub test_string: EfiFn,
    pub query_mode: EfiFn,
    pub set_mode: EfiFn,
    pub set_attribute: EfiFn,
    pub clear_screen: EfiFn,
    pub set_cursor_position: EfiFn,
    pub enable_cursor: EfiFn,
    pub mode: *const core::ffi::c_void,
}

#[repr(C)]
pub struct MemoryDescriptor {
    pub kind: u32,
    _pad: u32,
    pub physical_start: u64,
    pub virtual_start: u64,
    pub number_of_pages: u64,
    pub attribute: u64,
}

#[repr(C)]
pub struct BootServices {
    pub hdr: TableHeader,
    pub raise_tpl: EfiFn,
    pub restore_tpl: EfiFn,
    pub allocate_pages:
        unsafe extern "efiapi" fn(alloc: u32, kind: u32, pages: usize, out: *mut u64) -> Status,
    pub free_pages: unsafe extern "efiapi" fn(addr: u64, pages: usize) -> Status,
    pub get_memory_map: unsafe extern "efiapi" fn(
        size: *mut usize,
        map: *mut MemoryDescriptor,
        key: *mut usize,
        desc_size: *mut usize,
        desc_version: *mut u32,
    ) -> Status,
    pub allocate_pool:
        unsafe extern "efiapi" fn(kind: u32, size: usize, out: *mut *mut u8) -> Status,
    pub free_pool: unsafe extern "efiapi" fn(ptr: *mut u8) -> Status,
    pub create_event: EfiFn,
    pub set_timer: EfiFn,
    pub wait_for_event: EfiFn,
    pub signal_event: EfiFn,
    pub close_event: EfiFn,
    pub check_event: EfiFn,
    pub install_protocol_interface: EfiFn,
    pub reinstall_protocol_interface: EfiFn,
    pub uninstall_protocol_interface: EfiFn,
    pub handle_protocol:
        unsafe extern "efiapi" fn(handle: Handle, protocol: *const Guid, out: *mut *mut u8) -> Status,
    // EFI_BOOT_SERVICES.Reserved: the spec places it after HandleProtocol.
    // OVMF leaves whatever the table constant held there, so this slot must
    // never be treated as callable.
    pub reserved: *mut core::ffi::c_void,
    pub register_protocol_notify: EfiFn,
    pub locate_handle: EfiFn,
    pub locate_device_path: EfiFn,
    pub install_configuration_table: EfiFn,
    pub load_image: EfiFn,
    pub start_image: EfiFn,
    pub exit: EfiFn,
    pub unload_image: EfiFn,
    pub exit_boot_services:
        unsafe extern "efiapi" fn(image: Handle, map_key: usize) -> Status,
    pub get_next_monotonic_count: EfiFn,
    pub stall: unsafe extern "efiapi" fn(microseconds: usize) -> Status,
    pub set_watchdog_timer:
        unsafe extern "efiapi" fn(timeout: usize, data_len: usize, data: *const u16, code: *const u16) -> Status,
    pub connect_controller: EfiFn,
    pub disconnect_controller: EfiFn,
    pub open_protocol: EfiFn,
    pub close_protocol: EfiFn,
    pub open_protocol_information: EfiFn,
    pub protocols_per_handle: EfiFn,
    pub locate_handle_buffer: unsafe extern "efiapi" fn(
        search_type: u32,
        protocol: *const Guid,
        search_key: *mut u8,
        no_handles: *mut usize,
        buffer: *mut *mut Handle,
    ) -> Status,
    pub locate_protocol:
        unsafe extern "efiapi" fn(protocol: *const Guid, registration: Handle, out: *mut *mut u8) -> Status,
    pub install_multiple_protocol_interfaces: EfiFn,
    pub uninstall_multiple_protocol_interfaces: EfiFn,
    pub calculate_crc32: EfiFn,
    pub copy_mem: unsafe extern "efiapi" fn(dst: *mut u8, src: *const u8, len: usize),
    pub set_mem: unsafe extern "efiapi" fn(dst: *mut u8, len: usize, value: u8),
    pub create_event_ex: EfiFn,
}

// Boot-services calls go straight through the typed table: the struct is
// the spec layout (offset-checked below), and every slot we call - Stall,
// GetMemoryMap, HandleProtocol - is mandatory in the spec, so OVMF fills it.

impl BootServices {
    pub unsafe fn stall(&self, microseconds: usize) -> Status {
        unsafe { (self.stall)(microseconds) }
    }

    pub unsafe fn set_watchdog_timer(
        &self,
        timeout: usize,
        data_len: usize,
        data: *const u16,
        code: *const u16,
    ) -> Status {
        unsafe { (self.set_watchdog_timer)(timeout, data_len, data, code) }
    }

    pub unsafe fn exit_boot_services(&self, image: Handle, map_key: usize) -> Status {
        unsafe { (self.exit_boot_services)(image, map_key) }
    }
}

// EFI_LOADED_IMAGE_PROTOCOL (UEFI 2.x, section 5.3).
#[repr(C)]
pub struct LoadedImage {
    pub revision: u32,
    _pad: u32,
    pub parent_handle: Handle,
    pub system_table: *const SystemTable,
    pub device_handle: Handle,
    pub file_path: *const DevicePathNode,
    pub reserved: *mut core::ffi::c_void,
    pub load_options_size: u32,
    _pad2: u32,
    pub load_options: *mut core::ffi::c_void,
    pub image_base: u64,
    pub image_size: u64,
    pub image_code_type: u32,
    pub image_data_type: u32,
    pub unload: *mut core::ffi::c_void,
}

// EFI_FILE_PROTOCOL (UEFI 2.x, section 13.3).
#[repr(C)]
pub struct File {
    pub revision: u64,
    pub open: unsafe extern "efiapi" fn(
        this: *const File,
        out: *mut *mut File,
        path: *const u16,
        mode: u64,
        attrs: u64,
    ) -> Status,
    pub close: unsafe extern "efiapi" fn(this: *const File) -> Status,
    pub delete: EfiFn,
    pub read: unsafe extern "efiapi" fn(this: *const File, size: *mut usize, buf: *mut u8) -> Status,
    pub write: unsafe extern "efiapi" fn(this: *const File, size: *mut usize, buf: *const u8) -> Status,
    pub get_position: unsafe extern "efiapi" fn(this: *const File, pos: *mut u64) -> Status,
    pub set_position: unsafe extern "efiapi" fn(this: *const File, pos: u64) -> Status,
    pub get_info: unsafe extern "efiapi" fn(
        this: *const File,
        kind: *const Guid,
        size: *mut usize,
        info: *mut core::ffi::c_void,
    ) -> Status,
    pub set_info: EfiFn,
    pub flush: unsafe extern "efiapi" fn(this: *const File) -> Status,
    pub open_ex: EfiFn,
    pub read_ex: EfiFn,
    pub write_ex: EfiFn,
    pub flush_ex: EfiFn,
}

// EFI_SIMPLE_FILE_SYSTEM_PROTOCOL.
#[repr(C)]
pub struct SimpleFileSystem {
    pub revision: u64,
    pub open_volume:
        unsafe extern "efiapi" fn(this: *const SimpleFileSystem, out: *mut *mut File) -> Status,
}

// Device path node header and the Hard Drive media node (type 4, subtype 1).
#[repr(C)]
pub struct DevicePathNode {
    pub kind: u8,
    pub sub_type: u8,
    pub length: u16,
}

pub const DEV_PATH_END: u8 = 0x7f;
pub const DEV_PATH_MEDIA: u8 = 0x04;
pub const DEV_PATH_MEDIA_HARDDRIVE: u8 = 0x01;

#[repr(C)]
pub struct HardDriveMediaNode {
    pub header: DevicePathNode,
    pub partition_number: u32,
    pub start_lba: u64,
    pub size_lba: u64,
    pub signature: [u8; 16],
    pub partition_format: u8,
    pub signature_type: u8,
}

pub const PARTITION_FORMAT_MBR: u8 = 1;
pub const PARTITION_FORMAT_GPT: u8 = 2;
pub const SIGNATURE_TYPE_MBR: u8 = 1;
pub const SIGNATURE_TYPE_GUID: u8 = 2;

// EFI_MEMORY_ATTRIBUTE (UEFI 2.10, table 4.5). Bits 0..3 and 62..63 apply
// to memory the OS keeps in the identity map without SetMemoryAttributes.
pub const MEM_ATTR_RO: u64 = 1;
pub const MEM_ATTR_RW: u64 = 2;
pub const MEM_ATTR_XO: u64 = 4;
pub const MEM_ATTR_XO_RW: u64 = 8;
pub const MEM_ATTR_XP: u64 = 1 << 63;

// Layout cross-check against the UEFI specification. The loader reads every
// one of these fields by offset through the firmware ABI, so a field in the
// wrong place is a wild jump, not a compile error. offset_of! checks run at
// compile time; the numbers are the spec offsets in bytes.
const _: () = {
    use core::mem::{offset_of, size_of};
    assert!(offset_of!(SystemTable, runtime_services) == 88);
    assert!(offset_of!(SystemTable, boot_services) == 96);
    assert!(offset_of!(SystemTable, number_of_table_entries) == 104);
    assert!(offset_of!(SystemTable, configuration_table) == 112);
    assert!(offset_of!(BootServices, allocate_pages) == 40);
    assert!(offset_of!(BootServices, handle_protocol) == 152);
    assert!(offset_of!(BootServices, reserved) == 160);
    assert!(offset_of!(BootServices, locate_protocol) == 320);
    assert!(offset_of!(BootServices, stall) == 248);
    assert!(offset_of!(BootServices, set_watchdog_timer) == 256);
    assert!(offset_of!(BootServices, connect_controller) == 264);
    assert!(offset_of!(BootServices, exit_boot_services) == 232);
    assert!(offset_of!(BootServices, create_event_ex) == 368);
    assert!(offset_of!(SimpleTextOutput, output_string) == 8);
    assert!(offset_of!(File, open) == 8);
    assert!(offset_of!(File, close) == 16);
    assert!(offset_of!(File, delete) == 24);
    assert!(offset_of!(File, read) == 32);
    assert!(offset_of!(File, get_info) == 64);
    assert!(offset_of!(SimpleFileSystem, open_volume) == 8);
    assert!(offset_of!(LoadedImage, parent_handle) == 8);
    assert!(offset_of!(LoadedImage, system_table) == 16);
    assert!(offset_of!(LoadedImage, device_handle) == 24);
    assert!(offset_of!(LoadedImage, file_path) == 32);
    assert!(offset_of!(LoadedImage, reserved) == 40);
    assert!(offset_of!(LoadedImage, load_options_size) == 48);
    assert!(offset_of!(LoadedImage, load_options) == 56);
    assert!(offset_of!(LoadedImage, image_base) == 64);
    assert!(offset_of!(LoadedImage, image_size) == 72);
    assert!(offset_of!(LoadedImage, image_code_type) == 80);
    assert!(offset_of!(LoadedImage, image_data_type) == 84);
    assert!(offset_of!(LoadedImage, unload) == 88);
    assert!(offset_of!(GraphicsOutput, query_mode) == 0);
    assert!(offset_of!(GraphicsOutput, set_mode) == 8);
    assert!(offset_of!(GraphicsOutput, blt) == 16);
    assert!(offset_of!(GraphicsOutput, mode) == 24);
    assert!(offset_of!(GopMode, max_mode) == 0);
    assert!(offset_of!(GopMode, mode) == 4);
    assert!(offset_of!(GopMode, info) == 8);
    assert!(offset_of!(GopMode, info_size) == 16);
    assert!(offset_of!(GopMode, framebuffer) == 24);
    assert!(offset_of!(GopMode, framebuffer_size) == 32);
    assert!(offset_of!(GopModeInfo, version) == 0);
    assert!(offset_of!(GopModeInfo, width) == 4);
    assert!(offset_of!(GopModeInfo, height) == 8);
    assert!(offset_of!(GopModeInfo, format) == 12);
    assert!(offset_of!(GopModeInfo, pixel_info) == 16);
    assert!(offset_of!(GopModeInfo, pixels_per_scan_line) == 32);
    assert!(size_of::<GopModeInfo>() == 36);
    assert!(offset_of!(MemoryDescriptor, physical_start) == 8);
    assert!(offset_of!(MemoryDescriptor, number_of_pages) == 24);
    assert!(offset_of!(MemoryDescriptor, attribute) == 32);
};

// EFI_EDID_ACTIVE_PROTOCOL / EFI_EDID_DISCOVERED_PROTOCOL (spec 12.9): the
// panel's EDID as the firmware keeps it.
#[repr(C)]
pub struct EdidActive {
    pub size_of_edid: u32,
    pub edid: *mut u8,
}

// EFI_GRAPHICS_OUTPUT_PROTOCOL and its mode.
#[repr(C)]
pub struct GraphicsOutput {
    pub query_mode: unsafe extern "efiapi" fn(
        this: *const GraphicsOutput,
        mode: u32,
        info_size: *mut usize,
        info: *mut *mut GopModeInfo,
    ) -> Status,
    pub set_mode: unsafe extern "efiapi" fn(this: *const GraphicsOutput, mode: u32) -> Status,
    pub blt: EfiFn,
    pub mode: *const GopMode,
}

#[repr(C)]
pub struct GopMode {
    pub max_mode: u32,
    pub mode: u32,
    pub info: *const GopModeInfo,
    pub info_size: usize,
    pub framebuffer: u64,
    pub framebuffer_size: usize,
}

// Pixel format values of EFI_GRAPHICS_OUTPUT_MODE_INFORMATION.
pub const GOP_RGBX: u32 = 0;
pub const GOP_BGRX: u32 = 1;
pub const GOP_BITMASK: u32 = 2;
pub const GOP_BLT_ONLY: u32 = 3;

#[repr(C)]
pub struct GopModeInfo {
    pub version: u32,
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub pixel_info: [u32; 4],
    pub pixels_per_scan_line: u32,
}
