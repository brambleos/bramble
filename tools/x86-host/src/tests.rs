//! Host tests for the pure parts of the processor layer.

use crate::pstate;
use crate::cpuid::{decode_version, nominal_crystal_hz, tsc_hz_from, Cpu};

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
    // ACPI 6.5 Table 5.2, PCI configuration space: device in 47:32,
    // function in 31:16, offset in 15:0, bus 0, segment 0.
    let address = (3u64 << 32) | (1u64 << 16) | 0x40;
    assert_eq!(
        reset::acpi_target(2, address, 0x06),
        Some(reset::AcpiTarget::Pci { dev: 3, func: 1, off: 0x40, value: 0x06 })
    );
    // The spec's own example: offset 0x23 of function 2 on device 7.
    assert_eq!(
        reset::acpi_target(2, 0x0000_0007_0002_0023, 0x06),
        Some(reset::AcpiTarget::Pci { dev: 7, func: 2, off: 0x23, value: 0x06 })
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

#[test]
fn speed_is_set_only_where_it_is_known_how() {
    use pstate::{Way, way};
    const EIST: u32 = 1 << 7;
    const HWP: u32 = 1 << 7;
    // The 5070's Pentium Silver J5005: family 6, model 7AH.
    assert_eq!(way(true, 6, 0x7A, 0, EIST), Way::Ratio);
    assert_eq!(way(true, 6, 0x7A, 0, 0), Way::No);
    // Any processor that says it chooses its own speed.
    assert_eq!(way(true, 6, 0x9E, HWP, EIST), Way::Own);
    // Others keep the ratios in other registers.
    assert_eq!(way(true, 6, 0x37, 0, EIST), Way::No);
    assert_eq!(way(false, 6, 0x7A, HWP, EIST), Way::No);
}

#[test]
fn speed_ratios_come_out_of_the_registers() {
    // Base 15, burst 28 for one or two busy cores and 27 for more.
    let (info, limit) = (15u64 << 8, 0x1B1B_1C1C);
    assert_eq!(pstate::ratios(info, limit, true), Some((15, 28)));
    assert_eq!(pstate::ratios(info, limit, false), Some((15, 15)));
    // No limit register, or one that holds nonsense: the base speed.
    assert_eq!(pstate::ratios(info, 0, true), Some((15, 15)));
    assert_eq!(pstate::ratios(info, u64::MAX, true), Some((15, 15)));
    // A limit below the base never slows the processor down.
    assert_eq!(pstate::ratios(info, 0x0808, true), Some((15, 15)));
    // A processor that answers zero is left alone.
    assert_eq!(pstate::ratios(0, limit, true), None);
}

#[test]
fn speed_request_stays_between_guaranteed_and_highest() {
    // Highest 28, guaranteed 15, efficient 11, lowest 8.
    assert_eq!(pstate::own_request(0x080B_0F1C), Some((0x1C0F, 15, 28)));
    assert_eq!(pstate::own_request(0), None);
    assert_eq!(pstate::own_request(0x0000_1C0F), None);
}

#[test]
fn speed_average_is_the_ratio_of_the_counters() {
    assert_eq!(pstate::average(1500, 2_800_000, 1_500_000), Some(2800));
    assert_eq!(pstate::average(1500, 1_500_000, 1_500_000), Some(1500));
    assert_eq!(pstate::average(1500, 5, 0), None);
    assert_eq!(pstate::average(1500, u64::MAX / 2, u64::MAX / 2), Some(1500));
}
