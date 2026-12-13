//! Host checks for the restart wiring: GAS interpretation, the 0xCF8
//! encoding and the attempt order. Pure values; the port writes and the
//! triple fault are proven by the boot test (`reboot` restarting QEMU).

use super::reset::{self, AcpiTarget, Step};

#[test]
fn io_space_becomes_a_port_write() {
    // The form Gemini Lake and QEMU advertise: System I/O, 0xCF9, 0x06.
    assert_eq!(reset::acpi_target(1, 0xCF9, 0x06), Some(AcpiTarget::Io { port: 0xCF9, value: 0x06 }));
    assert_eq!(reset::acpi_target(1, 0x100C, 0x01), Some(AcpiTarget::Io { port: 0x100C, value: 0x01 }));
}

#[test]
fn memory_space_becomes_a_volatile_byte_write() {
    assert_eq!(reset::acpi_target(0, 0xFE_0000_CF9C, 0x07), Some(AcpiTarget::Mem { addr: 0xFE_0000_CF9C, value: 0x07 }));
}

#[test]
fn pci_space_decodes_by_the_table_5_2_layout() {
    // ACPI 6.5 Table 5.2's own example: offset 0x23 of Function 2 on device
    // 7 on bus 0 segment 0 is 0x0000_0007_0002_0023. Bits 63:48 reserved
    // (must be 0), device 47:32, function 31:16, offset 15:0.
    let address = 0x0000_0007_0002_0023u64;
    assert_eq!(address, 7u64 << 32 | 2u64 << 16 | 0x23);
    assert_eq!(reset::acpi_target(2, address, 0x06), Some(AcpiTarget::Pci { dev: 7, func: 2, off: 0x23, value: 0x06 }));
    // The largest accepted form: device 31, function 7, offset 0xFF.
    let address = 31u64 << 32 | 7u64 << 16 | 0xFF;
    assert_eq!(reset::acpi_target(2, address, 0x06), Some(AcpiTarget::Pci { dev: 31, func: 7, off: 0xFF, value: 0x06 }));
}

#[test]
fn unusable_pci_addresses_are_refused() {
    // A non-zero reserved word, bits 63:48.
    assert_eq!(reset::acpi_target(2, 1u64 << 48 | 0x0000_0007_0002_0023, 0x06), None);
    // Device number above 31 (bits 47:32).
    assert_eq!(reset::acpi_target(2, 32u64 << 32, 0x06), None);
    // Function above 7 (bits 31:16).
    assert_eq!(reset::acpi_target(2, 8u64 << 16, 0x06), None);
    // Offset beyond the 256 bytes the 0xCF8 path reaches.
    assert_eq!(reset::acpi_target(2, 0x100, 0x06), None);
}

#[test]
fn unusable_forms_are_refused() {
    // Embedded controller (3), undefined (4) and garbage (0xFF) spaces.
    assert_eq!(reset::acpi_target(3, 0x400, 0x06), None);
    assert_eq!(reset::acpi_target(4, 0x400, 0x06), None);
    assert_eq!(reset::acpi_target(0xFF, 0x400, 0x06), None);
    // A GAS the firmware left blank.
    assert_eq!(reset::acpi_target(0, 0, 0x06), None);
    assert_eq!(reset::acpi_target(1, 0, 0x06), None);
    assert_eq!(reset::acpi_target(2, 0, 0x06), None);
    // An I/O address above the 16-bit port window cannot be an outb.
    assert_eq!(reset::acpi_target(1, 0x1_0000, 0x06), None);
}

#[test]
fn pci_cfg_word_is_the_cf8_encoding() {
    // The classic config address: enable, bus 0, dev 31, func 2, dword 0xC0.
    assert_eq!(reset::pci_cfg_word(31, 2, 0xC0), 0x8000_FAC0);
    // Device and function are masked to their fields, the offset to the
    // containing doubleword: nothing spills into the enable or bus bits.
    assert_eq!(reset::pci_cfg_word(0, 0, 0x00), 0x8000_0000);
    assert_eq!(reset::pci_cfg_word(31, 0, 0xFF), 0x8000_F8FC);
    assert_eq!(reset::pci_cfg_word(0, 7, 0xFD), 0x8000_07FC);
    assert_eq!(reset::pci_cfg_word(0x1FF, 0x0F, 0xFFFF), 0x8000_FFFC); // all masked
    // The byte lane stays in the offset for the 0xCFC access.
    let w = reset::pci_cfg_word(31, 2, 0xC3);
    assert_eq!(w, reset::pci_cfg_word(31, 2, 0xC0));
    assert_eq!(0xCFC + (0xC3 & 3), 0xCFF);
}

#[test]
fn the_acpi_register_leads_when_there_is_one() {
    let r = (1u8, 0xCF9u64, 0x06u8);
    assert_eq!(
        reset::plan(Some(r)),
        [Step::Acpi { space: 1, address: 0xCF9, value: 0x06 }, Step::PcF9, Step::Keyboard, Step::TripleFault]
    );
}

#[test]
fn without_an_acpi_register_the_list_still_ends_in_guaranteed_reset() {
    assert_eq!(reset::plan(None), [Step::PcF9, Step::Keyboard, Step::TripleFault, Step::TripleFault]);
}

#[test]
fn the_plan_carries_the_gas_verbatim_even_if_unusable() {
    // The skipping happens when the step runs, not when the plan is built:
    // an embedded-controller register must not silently drop a later slot.
    let r = (3u8, 0x400u64, 0x06u8);
    assert_eq!(reset::plan(Some(r))[0], Step::Acpi { space: 3, address: 0x400, value: 0x06 });
}
