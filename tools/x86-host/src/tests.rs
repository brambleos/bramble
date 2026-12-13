//! Host tests for the pure parts of the processor layer.

use crate::cpuid::{decode_version, features_from, nominal_crystal_hz, tsc_hz_from, Cpu};

#[test]
fn tsc_hz_from_with_crystal() {
    // 19.2 MHz crystal at a 10:1 ratio (250:25).
    assert_eq!(tsc_hz_from(25, 250, 19_200_000, 0, 6, 0x7A), Some(192_000_000));
    // 24 MHz crystal at a 48:1 ratio.
    assert_eq!(tsc_hz_from(48, 2304, 24_000_000, 0, 6, 0x5E), Some(1_152_000_000));
    // The ratio wins over any leaf 0x16 fallback.
    assert_eq!(tsc_hz_from(1, 3, 10_000_000, 999, 6, 0x7A), Some(30_000_000));
}

#[test]
fn tsc_hz_from_nominal_crystal() {
    // ECX 0 on known models uses the SDM nominal table.
    assert_eq!(tsc_hz_from(1, 1, 0, 0, 6, 0x7A), Some(19_200_000)); // Gemini Lake
    assert_eq!(tsc_hz_from(16, 32, 0, 0, 6, 0x5C), Some(38_400_000)); // Goldmont
    assert_eq!(tsc_hz_from(10, 15, 0, 0, 6, 0x5F), Some(37_500_000)); // Denverton
    assert_eq!(tsc_hz_from(8, 24, 0, 0, 6, 0x9E), Some(72_000_000));
    // ECX 0 on an unknown model: no known crystal, so no frequency
    // (the leaf 0x16 value does not rescue it).
    assert_eq!(tsc_hz_from(4, 8, 0, 100, 6, 0x99), None);
    // Non-family-6 models have no nominal table entry.
    assert_eq!(nominal_crystal_hz(5, 0x5F), None);
}

#[test]
fn tsc_hz_from_ratio_zero_falls_back_to_leaf16() {
    assert_eq!(tsc_hz_from(0, 0, 0, 123, 6, 0x7A), Some(123_000_000));
    assert_eq!(tsc_hz_from(4, 0, 19_200_000, 99, 6, 0x7A), Some(99_000_000));
}

#[test]
fn tsc_hz_from_nothing_known() {
    assert_eq!(tsc_hz_from(0, 0, 0, 0, 6, 0x7A), None);
}

#[test]
fn family_model_stepping() {
    // Pentium Silver J5005 (Gemini Lake): family 6, model 0x7A, stepping 0.
    assert_eq!(decode_version(0x000706A0), Cpu { family: 6, model: 0x7A, stepping: 0 });
    // Goldmont: family 6, model 0x5C, stepping 4.
    assert_eq!(decode_version(0x000506C4), Cpu { family: 6, model: 0x5C, stepping: 4 });
    // Broadwell: family 6, model 0x0A, stepping 2.
    assert_eq!(decode_version(0x000006A2), Cpu { family: 6, model: 0x0A, stepping: 2 });
    // Extended family: base 0xF + 0 => family 15, model is not extended.
    assert_eq!(decode_version(0x00000F75), Cpu { family: 15, model: 7, stepping: 5 });
}

#[test]
fn features_from_bits() {
    // Gemini Lake J5005 shape: SSE 4.2, x2APIC, TSC deadline, RDRAND,
    // FSGSBASE, PCID, INVPCID, SMEP, SMAP, 1 GiB pages, NX, RDPID;
    // no AVX, no AVX2, no OS-XSAVE; invariant TSC and SYSCALL from the
    // extended leaves; RDTSCP present.
    let leaf1_ecx: u32 = (1 << 0) | (1 << 9) | (1 << 10) | (1 << 17) | (1 << 18) | (1 << 20)
        | (1 << 21) | (1 << 22) | (1 << 30);
    let leaf1_edx: u32 = (1 << 11) | (1 << 12) | (1 << 26);
    let leaf7_ecx: u32 = 0;
    let leaf80000001_ecx: u32 = 1;
    let leaf80000001_edx: u32 = 1 << 27;
    let leaf80000007_edx: u32 = 1 << 8;
    let f = features_from(
        leaf1_ecx,
        leaf1_edx,
        leaf7_ecx,
        leaf80000001_ecx,
        leaf80000001_edx,
        leaf80000007_edx,
    );
    assert!(f.sse42 && f.x2apic && f.tsc_deadline && f.rdrand);
    assert!(f.fsgsbase && f.pcid && f.invpcid && f.smep && f.smap);
    assert!(f.large_1gb && f.nx && f.rdpid && f.syscall && f.rdtscp);
    assert!(f.invariant_tsc);
    assert!(!f.avx && !f.avx2 && !f.xsave && !f.osxsave && !f.umip);
}

use crate::cr;
use crate::rtc;
use crate::reset;

#[test]
fn bcd_to_bin_values() {
    assert_eq!(rtc::bcd_to_bin(0x00), 0);
    assert_eq!(rtc::bcd_to_bin(0x09), 9);
    assert_eq!(rtc::bcd_to_bin(0x10), 10);
    assert_eq!(rtc::bcd_to_bin(0x59), 59);
    assert_eq!(rtc::bcd_to_bin(0x99), 99);
}

#[test]
fn hour_from_twelve_hour() {
    // BCD: bit 7 is PM, low nibble is the hour.
    assert_eq!(rtc::hour_from(0x0C, false, false), 0); // 12 AM
    assert_eq!(rtc::hour_from(0x01, false, false), 1); // 1 AM
    assert_eq!(rtc::hour_from(0x8C, false, false), 12); // 12 PM
    assert_eq!(rtc::hour_from(0x8B, false, false), 23); // 11 PM
    // Binary: same encoding, no BCD step.
    assert_eq!(rtc::hour_from(0x0C, true, false), 0);
    assert_eq!(rtc::hour_from(0x01, true, false), 1);
    assert_eq!(rtc::hour_from(0x8C, true, false), 12);
    assert_eq!(rtc::hour_from(0x8B, true, false), 23);
}

#[test]
fn hour_from_twenty_four_hour() {
    assert_eq!(rtc::hour_from(0x00, false, true), 0);
    assert_eq!(rtc::hour_from(0x23, false, true), 23);
    assert_eq!(rtc::hour_from(0x12, false, true), 12);
    assert_eq!(rtc::hour_from(0, true, true), 0);
    assert_eq!(rtc::hour_from(23, true, true), 23);
    assert_eq!(rtc::hour_from(12, true, true), 12);
}

#[test]
fn civil_to_unix_epoch_and_vectors() {
    assert_eq!(rtc::civil_to_unix(1970, 1, 1, 0, 0, 0), 0);
    assert_eq!(rtc::civil_to_unix(2000, 2, 29, 12, 0, 0), 951_825_600);
    assert_eq!(rtc::civil_to_unix(2026, 12, 12, 0, 0, 0), 1_797_033_600);
    // 2100 is not a leap year; this catches a wrong century rule.
    assert_eq!(rtc::civil_to_unix(2100, 3, 1, 0, 0, 0), 4_107_542_400);
}

#[test]
fn reset_plan_with_acpi_register() {
    let steps = reset::plan(Some((1, 0xB004, 0x06)));
    assert_eq!(
        steps,
        [
            reset::Step::Acpi { space: 1, address: 0xB004, value: 0x06 },
            reset::Step::PcF9,
            reset::Step::Keyboard,
            reset::Step::TripleFault,
        ]
    );
}

#[test]
fn reset_plan_without_acpi_register() {
    let steps = reset::plan(None);
    assert_eq!(
        steps,
        [
            reset::Step::PcF9,
            reset::Step::Keyboard,
            reset::Step::TripleFault,
            reset::Step::TripleFault,
        ]
    );
}

#[test]
fn cr0_bit_positions_match_sdm() {
    for (value, bit) in [
        (cr::CR0_PE, 0),
        (cr::CR0_MP, 1),
        (cr::CR0_EM, 2),
        (cr::CR0_TS, 3),
        (cr::CR0_ET, 4),
        (cr::CR0_NE, 5),
        (cr::CR0_WP, 16),
        (cr::CR0_AM, 18),
        (cr::CR0_NW, 29),
        (cr::CR0_CD, 30),
        (cr::CR0_PG, 31),
    ] {
        assert_eq!(value, 1u64 << bit, "CR0 bit {bit}");
    }
    let vals: [u64; 11] = [
        cr::CR0_PE, cr::CR0_MP, cr::CR0_EM, cr::CR0_TS, cr::CR0_ET, cr::CR0_NE,
        cr::CR0_WP, cr::CR0_AM, cr::CR0_NW, cr::CR0_CD, cr::CR0_PG,
    ];
    for i in 0..vals.len() {
        for j in (i + 1)..vals.len() {
            assert_eq!(vals[i] & vals[j], 0, "CR0 overlap at bits {i}/{j}");
        }
    }
}

#[test]
fn cr4_bit_positions_match_sdm() {
    for (value, bit) in [
        (cr::CR4_PAE, 5),
        (cr::CR4_PGE, 7),
        (cr::CR4_OSFXSR, 9),
        (cr::CR4_OSXMMEXCPT, 10),
        (cr::CR4_UMIP, 11),
        (cr::CR4_FSGSBASE, 16),
        (cr::CR4_PCIDE, 17),
        (cr::CR4_OSXSAVE, 18),
        (cr::CR4_SMEP, 20),
        (cr::CR4_SMAP, 21),
    ] {
        assert_eq!(value, 1u64 << bit, "CR4 bit {bit}");
    }
    let vals: [u64; 10] = [
        cr::CR4_PAE, cr::CR4_PGE, cr::CR4_OSFXSR, cr::CR4_OSXMMEXCPT, cr::CR4_UMIP,
        cr::CR4_FSGSBASE, cr::CR4_PCIDE, cr::CR4_OSXSAVE, cr::CR4_SMEP, cr::CR4_SMAP,
    ];
    for i in 0..vals.len() {
        for j in (i + 1)..vals.len() {
            assert_eq!(vals[i] & vals[j], 0, "CR4 overlap at bits {i}/{j}");
        }
    }
}

#[test]
fn field_from_needs_no_mask() {
    // BCD: the value runs past 0x3F (59 s, 31 days).
    assert_eq!(rtc::field_from(0x59, false), 59);
    assert_eq!(rtc::field_from(0x99, false), 99);
    // Binary: no flag bits on these registers either.
    assert_eq!(rtc::field_from(59, true), 59);
    assert_eq!(rtc::field_from(99, true), 99);
}

#[test]
fn decode_bcd_with_century_register() {
    // 2026-12-12 18:30:59, BCD, 24-hour (hour 18 = 0x18);
    // century register 0x20 BCD = 20.
    let raw = [0x59u8, 0x30, 0x18, 0x12, 0x0C, 0x26];
    assert_eq!(rtc::decode(raw, Some(0x20), rtc::STATUS_B_24H), 1_797_100_259);
}

#[test]
fn decode_bcd_without_century_register() {
    // Same clock, no FADT century register: century assumed to be 20.
    let raw = [0x59u8, 0x30, 0x18, 0x12, 0x0C, 0x26];
    assert_eq!(rtc::decode(raw, None, rtc::STATUS_B_24H), 1_797_100_259);
}

#[test]
fn decode_twelve_hour_pm() {
    // 18:30:59 in 12-hour BCD: hour register 0x86 (PM | 6).
    let raw = [0x59u8, 0x30, 0x86, 0x12, 0x0C, 0x26];
    assert_eq!(rtc::decode(raw, Some(0x20), 0), 1_797_100_259);
}

#[test]
fn reset_plan_memory_space() {
    let steps = reset::plan(Some((0, 0xB000_0000, 0x01)));
    assert_eq!(
        steps,
        [
            reset::Step::Acpi { space: 0, address: 0xB000_0000, value: 0x01 },
            reset::Step::PcF9,
            reset::Step::Keyboard,
            reset::Step::TripleFault,
        ]
    );
}

#[test]
fn reset_plan_io_space() {
    let steps = reset::plan(Some((1, 0xB004, 0x06)));
    assert_eq!(
        steps[0],
        reset::Step::Acpi { space: 1, address: 0xB004, value: 0x06 }
    );
}

#[test]
fn reset_plan_pci_space() {
    // GAS address: device 3, function 1, register 0x40.
    let address = (3u64 << 47) | (1u64 << 31) | 0x40;
    let steps = reset::plan(Some((2, address, 0x06)));
    assert_eq!(
        steps[0],
        reset::Step::Acpi { space: 2, address, value: 0x06 }
    );
}

#[test]
fn acpi_target_decodes_each_space() {
    assert_eq!(
        reset::acpi_target(0, 0xB000_0000, 0x01),
        Some(reset::AcpiTarget::Mem { addr: 0xB000_0000, value: 0x01 })
    );
    assert_eq!(
        reset::acpi_target(1, 0xB004, 0x06),
        Some(reset::AcpiTarget::Io { port: 0xB004, value: 0x06 })
    );
    let address = (3u64 << 47) | (1u64 << 31) | 0x40;
    assert_eq!(
        reset::acpi_target(2, address, 0x06),
        Some(reset::AcpiTarget::Pci { dev: 3, func: 1, off: 0x40, value: 0x06 })
    );
}

#[test]
fn acpi_target_skips_embedded_controller_space() {
    // Space 3 = embedded controller: no defined byte reset, skipped.
    assert_eq!(reset::acpi_target(3, 0xB000, 0xFE), None);
    assert_eq!(reset::acpi_target(4, 0, 0), None);
}

#[test]
fn pci_cfg_word_layout() {
    // Enable + bus 0, device 3, function 1, dword-aligned offset 0x40.
    assert_eq!(reset::pci_cfg_word(3, 1, 0x40), 0x8000_1940);
    // Low two bits of the offset are masked out of the address word.
    assert_eq!(reset::pci_cfg_word(0, 0, 0x01), 0x8000_0000);
}
