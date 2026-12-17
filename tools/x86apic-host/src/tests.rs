//! Host checks for the APIC encoders, I/O APIC entries, calibration math
//! and the trampoline page contract. Pure values only - the hardware paths
//! are cfg'd to x86_64 and get disassembly-verified separately.

use super::apic;
use super::hpet;
use super::ioapic;
use super::smpboot;
use alloc::vec;
use alloc::vec::Vec;

// Local APIC.

#[test]
fn every_named_register_has_the_interface_offset_the_sdm_prints() {
    // The x2APIC MSR side first, in the order the task lists them.
    assert_eq!(apic::Reg::Id.x2msr(), 0x802);
    assert_eq!(apic::Reg::Tpr.x2msr(), 0x808);
    assert_eq!(apic::Reg::Eoi.x2msr(), 0x80B);
    assert_eq!(apic::Reg::Svr.x2msr(), 0x80F);
    assert_eq!(apic::Reg::LvtTimer.x2msr(), 0x832);
    assert_eq!(apic::Reg::InitialCount.x2msr(), 0x838);
    assert_eq!(apic::Reg::CurrentCount.x2msr(), 0x839);
    assert_eq!(apic::Reg::Divide.x2msr(), 0x83E);
    // And the MMIO side.
    assert_eq!(apic::Reg::Id.xapic_off(), 0x20);
    assert_eq!(apic::Reg::Tpr.xapic_off(), 0x80);
    assert_eq!(apic::Reg::Eoi.xapic_off(), 0xB0);
    assert_eq!(apic::Reg::Svr.xapic_off(), 0xF0);
    assert_eq!(apic::Reg::LvtTimer.xapic_off(), 0x320);
    assert_eq!(apic::Reg::InitialCount.xapic_off(), 0x380);
    assert_eq!(apic::Reg::CurrentCount.xapic_off(), 0x390);
    assert_eq!(apic::Reg::Divide.xapic_off(), 0x3E0);
    // The ICR is not in the Reg map: it is special-cased per interface,
    // and its offsets are named.
    assert_eq!(apic::xapic::ICR_LOW, 0x300);
    assert_eq!(apic::xapic::ICR_HIGH, 0x310);
    assert_eq!(apic::x2apic::ICR, 0x830);
}

/// The INIT and SIPI command words, pinned as numbers. A wrong bit here is an
/// AP that never comes up, and the failure on the machine is a silent timeout
/// eleven seconds later, so the encoding is worth pinning where it can be
/// seen: 0x4500 is what the SDM's MP-init sequence writes, and 0x4600|page is
/// the SIPI that follows it.
#[test]
fn the_init_and_startup_commands_are_the_ones_the_mp_init_sequence_writes() {
    assert_eq!(apic::icr_low(0, apic::DELIVERY_INIT, apic::Shorthand::None), 0x4500);
    assert_eq!(apic::icr_low(9, apic::DELIVERY_STARTUP, apic::Shorthand::None), 0x4609);
    assert_eq!(apic::icr_low(0x20, apic::DELIVERY_STARTUP, apic::Shorthand::None) & 0xFF, 0x20, "the vector is the page");
    // What those numbers are made of, so a change to the field layout shows up
    // as a failing test rather than a core that stays parked.
    assert_eq!(apic::icr_low(0, apic::DELIVERY_INIT, apic::Shorthand::None) & (1 << apic::ICR_LEVEL), 1 << 14, "bit 14 is the level bit, and an INIT assert sets it");
    assert_eq!(apic::icr_low(0, apic::DELIVERY_INIT, apic::Shorthand::None) & (1 << apic::ICR_TRIGGER), 0, "trigger mode is bit 15 and is left at edge");
    assert_eq!(apic::icr_low(0, apic::DELIVERY_INIT, apic::Shorthand::None) & (1 << 13), 0, "bit 13 is reserved and stays clear");
    assert_eq!(apic::ICR_BUSY, 12, "delivery status is bit 12, the bit a sender polls");
    // The de-assert this driver deliberately does not send: level triggered
    // with the level bit clear. If it ever comes back, it is not this value.
    assert_ne!(apic::icr_low(0, apic::DELIVERY_INIT, apic::Shorthand::None), 0x8500);
    assert_eq!(apic::x2_icr_phys(0, apic::DELIVERY_INIT, 3) as u32, 0x4500, "x2APIC sends the same command");
    assert_eq!(apic::x2_icr_phys(0, apic::DELIVERY_INIT, 3) >> 32, 3, "and the destination is the id, not a shifted mask");
}

#[test]
fn an_icr_low_says_what_the_interrupt_is_and_who_carries_it() {
    // Fixed, vector 0x31, no shorthand, level deasserted so the edge fires.
    assert_eq!(apic::icr_low(0x31, apic::DELIVERY_FIXED, apic::Shorthand::None), 0x31 | (1 << 14));
    assert_eq!(apic::icr_low(0xF1, apic::DELIVERY_LOWEST, apic::Shorthand::AllExcludingSelf), 0xF1 | (1 << 8) | (3 << 18) | (1 << 14));
    // The delivery modes the task names, by their table value.
    assert_eq!(apic::DELIVERY_FIXED, 0b000);
    assert_eq!(apic::DELIVERY_NMI, 0b100);
    assert_eq!(apic::DELIVERY_INIT, 0b101);
    assert_eq!(apic::DELIVERY_STARTUP, 0b110);
    // A high word is just the destination in its byte.
    assert_eq!(apic::icr_high_phys(3), 3 << 24);
    assert_eq!(apic::icr_high_phys(0xFF), 0xFF << 24);
    // Shorthands in 19:18, Intel SDM vol. 3A ICR figure: 00 none, 01 self,
    // 10 all including self, 11 all excluding self. The old table had the
    // last three rotated, so "all but me" INITs reset core 0 too.
    assert_eq!(apic::Shorthand::None.bits(), 0);
    assert_eq!(apic::Shorthand::Self_.bits(), 1 << 18);
    assert_eq!(apic::Shorthand::All.bits(), 2 << 18);
    assert_eq!(apic::Shorthand::AllExcludingSelf.bits(), 3 << 18);
    // The broadcast INIT and SIPI words the AP start sends.
    assert_eq!(apic::icr_low(0, apic::DELIVERY_INIT, apic::Shorthand::AllExcludingSelf), 0xC4500);
    assert_eq!(apic::icr_low(0x9F, apic::DELIVERY_STARTUP, apic::Shorthand::AllExcludingSelf), 0xC469F);
}

#[test]
fn the_x2apic_icr_is_the_low_word_with_the_destination_pushed_up() {
    // One write: command in 31:0, APIC id in 63:32, physical mode.
    let icr = apic::x2_icr_phys(0x31, apic::DELIVERY_FIXED, 3);
    assert_eq!(icr as u32, apic::icr_low(0x31, apic::DELIVERY_FIXED, apic::Shorthand::None));
    assert_eq!(icr >> 32, 3);
    let icr = apic::x2_icr_phys(0x31, apic::DELIVERY_FIXED, 0xAB);
    assert_eq!(icr >> 32, 0xAB);
    // A broadcast carries no destination at all.
    let icr = apic::x2_icr_sh(0xF1, apic::DELIVERY_FIXED, apic::Shorthand::AllExcludingSelf);
    assert_eq!(icr >> 32, 0);
    assert_eq!(icr & 0xFF, 0xF1);
    assert_eq!((icr >> 18) & 0b11, 0b11, "the excluding-self shorthand is in there");
    // SIPI puts the page number's low byte in the vector field.
    assert_eq!(apic::sipi_vector(0x80), 0x80);
    assert_eq!(apic::sipi_vector(0x1FFF), 0xFF, "the page number is 8 bits of vector");
}

#[test]
fn the_timer_entry_and_the_lint_inputs_encode_their_documented_bits() {
    // Mode lives in 18:17, vector in 7:0.
    assert_eq!(apic::TIMER_MODE_DEADLINE >> 17 & 3, 0b10, "TSC deadline");
    assert_eq!(apic::TIMER_MODE_ONESHOT, 0, "one-shot is the zero encoding");
    assert_eq!(apic::TIMER_MODE_PERIODIC >> 17 & 3, 0b01);
    let t = apic::timer_lvt(apic::TIMER_MODE_DEADLINE, 0xEC);
    assert_eq!(t & 0xFF, 0xEC);
    assert_eq!(t >> 17 & 3, 0b10);
    assert_eq!(t & apic::LVT_MASKED, 0, "the timer entry init_core writes is unmasked");
    // LINT inputs: masked is bit 16, NMI delivery 10:8 = 100b, polarity 13,
    // trigger 15.
    assert_eq!(apic::lint_lvt(apic::Lint::MASKED), apic::LVT_MASKED);
    let nmi = apic::lint_lvt(apic::Lint::NMI);
    assert_eq!(nmi & apic::LVT_MASKED, 0);
    assert_eq!(nmi >> 8 & 7, 0b100, "LINT1 as NMI");
    assert_eq!(nmi & (1 << 13), 0);
    let edge_low = apic::lint_lvt(apic::Lint { masked: false, delivery_nmi: false, polarity_low: true, trigger_level: false });
    assert_eq!(edge_low, 1 << 13);
    let level = apic::lint_lvt(apic::Lint { masked: false, delivery_nmi: false, polarity_low: false, trigger_level: true });
    assert_eq!(level, 1 << 15);
    // The spurious setup: global enable in bit 8, vector in the low byte.
    assert_eq!(apic::SVR_ENABLE, 1 << 8);
    assert_eq!(apic::SPURIOUS_VECTOR, 0xFF);
}

#[test]
fn the_divide_config_is_four_bits_and_nothing_above_them() {
    assert_eq!(apic::divide_bits(1), Some(0b1011), "divide-by-one is the 1011b the table gives, with no bit-4 mirror");
    assert_eq!(apic::divide_bits(2), Some(0b00000));
    assert_eq!(apic::divide_bits(16), Some(0b00011));
    assert_eq!(apic::divide_bits(128), Some(0b00110));
    assert_eq!(apic::divide_bits(3), None, "not a power of two");
    assert_eq!(apic::divide_bits(256), None, "out of the prescaler");
    for (d, bits) in [(1u32, 0b1011u32), (2, 0), (4, 1), (8, 2), (16, 3), (32, 4), (64, 5), (128, 6)] {
        let v = apic::divide_bits(d).unwrap();
        assert_eq!(v & 0xF, bits, "the low nibble for {d}");
        assert_eq!(v >> 4, 0, "bits 63:4 are reserved; a write of one is #GP on the x2APIC MSR ({d})");
    }
}

#[test]
fn the_cpuid_fold_picks_deadline_x2apic_and_the_deep_sleep_answer() {
    // A Gemini Lake core: ECX bit 24 and bit 21 set, leaf 6 EAX bit 2 (ARAT).
    let caps = apic::TimerCaps::from_cpuid(1 << 24 | 1 << 21, 1 << 2);
    assert!(caps.deadline && caps.x2apic && caps.always_running && caps.deep_mwait_safe());
    // No deadline, no x2APIC, no ARAT: one-shot, MMIO interface, shallow
    // MWAIT hints only.
    let caps = apic::TimerCaps::from_cpuid(0, 0);
    assert!(!caps.deadline && !caps.x2apic && !caps.deep_mwait_safe());
    // The bits are independent: deadline without ARAT is the common
    // pre-ARAT server case, and the park code must still stay shallow.
    let caps = apic::TimerCaps::from_cpuid(1 << 24, 0);
    assert!(caps.deadline && !caps.deep_mwait_safe());
    assert_eq!(apic::APIC_BASE_MASK, 0x000F_FFFF_FFFF_F000, "IA32_APIC_BASE[51:12]");
}

// I/O APIC.

#[test]
fn the_redirection_registers_walk_the_table_two_words_apart() {
    // Entry 0 at internal registers 0x10/0x11, entry 23 at 0x3E/0x3F.
    assert_eq!(ioapic::redir_reg(0, false), 0x10);
    assert_eq!(ioapic::redir_reg(0, true), 0x11);
    assert_eq!(ioapic::redir_reg(23, false), 0x3E);
    assert_eq!(ioapic::redir_reg(23, true), 0x3F);
    assert_eq!(ioapic::redir_reg(63, false), 0x10 + 126);
    assert_eq!(ioapic::IOREGSEL, 0x00);
    assert_eq!(ioapic::IOWIN, 0x10);
}

#[test]
fn a_redirection_entry_says_vector_form_polarity_trigger_mask_and_target() {
    // The default boot state: masked, fixed, high, edge, to APIC 0.
    let e = ioapic::entry(0x20, ioapic::Polarity::High, ioapic::Trigger::Edge, true, 0);
    assert_eq!(e & 0xFF, 0x20, "vector");
    assert_eq!(e & (1 << 16), 1 << 16, "starts masked");
    assert_eq!(e & (1 << 11), 0, "physical destination");
    assert_eq!(e & (1 << 13), 0, "active high");
    assert_eq!(e & (1 << 15), 0, "edge");
    // A level, active-low shared line aimed at core 2: what an ISA override
    // produces, plus the destination byte at the top.
    let e = ioapic::entry(0x45, ioapic::Polarity::Low, ioapic::Trigger::Level, false, 2);
    assert_eq!(e & 0xFF, 0x45);
    assert_eq!(e & (1 << 13), 1 << 13, "active low");
    assert_eq!(e & (1 << 15), 1 << 15, "level");
    assert_eq!(e & (1 << 16), 0, "unmasked for a live driver");
    assert_eq!(e >> 56, 2, "the destination is entry bits 63:56");
    // Delivery mode bits 10:8 are Fixed (000B) and destination mode bit 11 is
    // physical, so the entry goes to the one APIC id in bits 63:56: the
    // destination is chosen by the caller, and it never has to be core 0 -
    // core 3 in, out. Anything but 000B in bits 10:8 would be SMI, NMI or a
    // reserved mode, not a device interrupt.
    let e = ioapic::entry(0x45, ioapic::Polarity::High, ioapic::Trigger::Edge, false, 3);
    assert_eq!(e >> 8 & 0b111, 0, "bits 10:8: Fixed, the only mode a route writes");
    assert_eq!(e & (1 << 11), 0, "bit 11: physical destination mode");
    assert_eq!(e & (1 << 12), 0, "bit 12 is delivery status (read-only), never written");
    assert_eq!(e >> 56, 3);
    let e = ioapic::entry(0x45, ioapic::Polarity::High, ioapic::Trigger::Edge, false, 0);
    assert_eq!(e >> 56, 0, "core 0 is a choice, not a constant");
}

#[test]
fn a_gsi_belongs_to_a_chip_only_after_its_base() {
    assert_eq!(ioapic::redir_index(4, 0), Some(4));
    assert_eq!(ioapic::redir_index(0, 0), Some(0));
    assert_eq!(ioapic::redir_index(3, 4), None, "below this chip's base");
    assert_eq!(ioapic::redir_index(40, 24), Some(16), "the second chip's 17th line");
}

// HPET and the TSC.

#[test]
fn the_capabilities_word_yields_the_base_frequency() {
    // A whole-megahertz period divides exactly.
    assert_eq!(hpet::hpet_hz(125_000_000), 8_000_000);
    // The base rate's period to the nearest femtosecond: the integer
    // reciprocal is off the nominal by less than a hertz, which at 10 ms
    // windows is 0.000007 of the measurement.
    let hz = hpet::hpet_hz(69_841_279);
    assert!((hz as i64 - hpet::BASE_HZ as i64).abs() < 2, "{hz} Hz for the base rate");
    // A blank period field is not a frequency.
    assert_eq!(hpet::hpet_hz(0), 0);
    // The caps word assembled as a machine would read it: 64-bit counter,
    // 3 comparators (field says 2), period in the top half.
    let caps = (69_841_279u64 << 32) | (1 << 13) | (2 << 8);
    let hpet = hpet::Hpet::new(0xFED0_0000, caps);
    assert_eq!(hpet.base, 0xFED0_0000);
    assert!(hpet.counter_64());
    assert_eq!(hpet.timers(), 3);
    assert!((hpet.hz() as i64 - hpet::BASE_HZ as i64).abs() < 2);
    assert_eq!(hpet::MAIN_COUNTER, 0x0F0);
    assert_eq!(hpet::GEN_CONFIG, 0x010);
    assert_eq!(hpet::CONFIG_ENABLE, 1);
    assert_eq!(hpet::PM_TIMER_HZ, 3_579_545);
}

#[test]
fn tsc_rate_from_samples_divides_the_wrapped_difference() {
    // Plain case: a 2.4 GHz TSC against the HPET over 10 ms: 143_180
    // reference ticks (32-bit), 24_000_000 TSC ticks, offset starts so the
    // difference is what matters, not the absolute values.
    let hz = hpet::tsc_hz_from_samples(1_000, 1_000 + 24_000_000, 500_000, 500_000 + 143_180, hpet::BASE_HZ, 32);
    assert!(hz > 2_400_000_000 && hz < 2_400_100_000, "2.4 GHz ± 100 ppm, got {hz}");
    // A 24-bit PM timer that wrapped between samples: ref0 just under the
    // top, ref1 just past zero. The difference is 96 ticks, not a huge
    // negative number.
    assert_eq!(hpet::tsc_hz_from_samples(0, 343_636, (1 << 24) - 50, 46, hpet::PM_TIMER_HZ, 24), 343_636 * hpet::PM_TIMER_HZ / 96);
    // A 32-bit wrap on the HPET: same shape, wider modulus.
    assert_eq!(hpet::tsc_hz_from_samples(0, 100_000, 0xFFFF_FFF0, 0x10, hpet::BASE_HZ, 32), 100_000 * hpet::BASE_HZ / 32);
    // A zero elapsed reference is a caller error: answer 0, do not divide.
    assert_eq!(hpet::tsc_hz_from_samples(0, 1000, 7, 7, hpet::BASE_HZ, 32), 0);
    // And the TSC not moving forwards is equally unusable.
    assert_eq!(hpet::tsc_hz_from_samples(1000, 1000, 0, 100, hpet::BASE_HZ, 32), 0);
    assert_eq!(hpet::tsc_hz_from_samples(1000, 999, 0, 100, hpet::BASE_HZ, 32), 0);
}

#[test]
fn the_u128_path_survives_a_tsc_that_says_8_gigahertz() {
    // The multiply must not wrap 64 bits: 80_000_000 TSC ticks times
    // 14_318_180 Hz is above 2^63.
    let hz = hpet::tsc_hz_from_samples(0, 80_000_000, 0, 143_180, hpet::BASE_HZ, 32);
    assert!(hz > 7_900_000_000 && hz < 8_100_000_000, "8 GHz measured, got {hz}");
}

// The trampoline page.

fn page() -> Vec<u8> {
    vec![0u8; 4096]
}

// The cores run the two legs at the same moment, so a far pointer written by one
// leg must never be a location the other leg writes. With one shared pointer, a
// core in the 32-bit leg stored selector 0x18 and the 64-bit entry between
// another core's store and its `ljmpl`; that core ran the 64-bit leg as 32-bit
// code and triple-faulted (seen in about 2 starts of 60 under QEMU).
#[test]
fn the_two_legs_use_different_far_pointers() {
    let text = smpboot::TRAMP_ASM;
    let leg1 = &text[..text.find(".code32").unwrap()];
    let rest = &text[text.find(".code32").unwrap()..];
    let leg2 = &rest[..rest.find(".code64").unwrap()];
    // Every store whose operand is a (0xNNN) page offset, with the width of the store.
    fn stores(leg: &str) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for line in leg.lines() {
            let l = line.trim();
            let width = if l.starts_with("movl %eax, (0x") {
                4
            } else if l.starts_with("movw $") && l.contains(", (0x") {
                2
            } else {
                continue;
            };
            let at = l.find("(0x").unwrap() + 3;
            let hex: String = l[at..].chars().take_while(|c| c.is_ascii_hexdigit()).collect();
            out.push((usize::from_str_radix(&hex, 16).unwrap(), width));
        }
        out
    }
    let (a, b) = (stores(leg1), stores(leg2));
    assert!(a.len() >= 2 && b.len() >= 2, "each leg builds a far pointer: {a:?} {b:?}");
    for &(x, xw) in &a {
        for &(y, yw) in &b {
            assert!(x + xw <= y || y + yw <= x, "leg 1 stores {x:#x}+{xw} and leg 2 stores {y:#x}+{yw}: the pointers overlap");
        }
    }
    assert!(smpboot::P_FAR2 >= smpboot::P_FAR + 6 && smpboot::P_FAR2 + 6 <= smpboot::P_STACKS, "the second pointer has its own six bytes");
}

#[test]
fn the_parameter_block_is_disjoint_and_inside_the_page() {
    let offs = [smpboot::P_CR3, smpboot::P_ENTRY, smpboot::P_GDT_PTR, smpboot::P_FAR, smpboot::P_NEXT, smpboot::P_FAR2, smpboot::P_STACKS, smpboot::P_READY, smpboot::P_XCSR];
    for (a, b) in offs.iter().zip(offs.iter().skip(1)) {
        assert!(a < b, "the block is in order");
    }
    assert!(smpboot::P_CR3 >= 0x100, "the blob gets its own space first");
    assert_eq!(smpboot::TABLE_SLOTS, (smpboot::P_READY - smpboot::P_STACKS) / 8, "one slot, one stack, one flag");
    assert_eq!(smpboot::TABLE_SLOTS, 64, "the tables hold 64 entries each");
    assert!(smpboot::MAX_AP <= smpboot::TABLE_SLOTS, "the claim limit cannot outrun the tables");
    assert_eq!(smpboot::TRAMP_MAX, smpboot::MAX_AP as u64, "the assembly's guard is MAX_AP");
    assert_eq!(smpboot::P_END, smpboot::P_READY + smpboot::TABLE_SLOTS * 8);
    assert_eq!(smpboot::GDT_OFF, smpboot::P_END);
    assert!(smpboot::GDT_OFF + 32 <= 4096, "everything fits one page");
    assert_eq!(smpboot::P_XCSR, smpboot::GDT_OFF + 32, "the MXCSR scratch sits right past the GDT");
    assert!(smpboot::P_XCSR + 4 <= 4096, "and the scratch does too");
    assert_eq!(smpboot::CR4_AP_ON, (1 << 5) | (1 << 9) | (1 << 10), "PAE with OSFXSR and OSXMMEXCPT");
    assert_eq!(smpboot::MXCSR_RESET, 0x1F80, "the reset value: all masks on, no flags");
    assert_eq!(smpboot::CR0_AP_INIT_OFF, !(1 << 2 | 1 << 29 | 1 << 30), "EM is bit 2, and CD/NW (29,30) go with it: INIT leaves CR0 at 60000010H");
    assert_eq!(smpboot::CR0_AP_INIT_OFF & (1 << 4), 1 << 4, "ET from INIT survives the mask");
    assert_eq!(smpboot::CR0_AP_INIT_OFF & (1 << 0), 1 << 0, "bit 0 stays set in the mask, so PE from the 16-bit leg is left alone");
    assert_eq!(smpboot::MAX_AP, 4, "the 5070 has four cores");
}

#[test]
fn the_flat_gdt_in_the_page_is_the_same_encodings_as_the_kernel_uses() {
    assert_eq!(smpboot::GDT_CODE64, 0x00AF_9A00_0000_FFFF, "identical to the kernel's slot 1");
    assert_eq!(smpboot::GDT_DATA, 0x00CF_9200_0000_FFFF, "identical to the kernel's slot 2");
    assert_eq!(smpboot::GDT_CODE32 >> 40 & 0xFF, 0x9A, "protected-mode code, flat, big-limit");
    assert_eq!(smpboot::GDT_LIMIT, 32 - 1);
}

#[test]
fn patching_a_page_writes_exactly_the_contract_says() {
    let mut p = page();
    let ok = smpboot::patch(&mut p, 0x9_0000, 0x1000, 0xF000_0000, &[0x8100_f000, 0x8200_f000]);
    assert!(ok);
    let word = |o: usize| u64::from_le_bytes(p[o..o + 8].try_into().unwrap());
    assert_eq!(word(smpboot::P_CR3), 0x1000);
    assert_eq!(word(smpboot::P_ENTRY), 0xF000_0000, "under 4 GiB, the only thing the 32-bit legs can reach");
    assert_eq!(word(smpboot::P_STACKS), 0x8100_f000, "first claim gets the first stack");
    assert_eq!(word(smpboot::P_STACKS + 8), 0x8200_f000);
    assert_eq!(word(smpboot::P_STACKS + 16), 0, "the unused slots say no-stack");
    assert_eq!(word(smpboot::P_NEXT), 0, "the claim counter starts empty");
    for i in 0..smpboot::MAX_AP {
        assert_eq!(word(smpboot::P_READY + i * 8), 0, "no flags set before boot");
    }
    // The lgdt operand: limit 31, base = page + GDT_OFF.
    assert_eq!(&p[smpboot::GDT_LIMIT_OFF..smpboot::GDT_LIMIT_OFF + 2], &31u16.to_le_bytes());
    assert_eq!(u32::from_le_bytes(p[smpboot::GDT_PTR_OFF..smpboot::GDT_PTR_OFF + 4].try_into().unwrap()), (0x9_0000 + smpboot::GDT_OFF as u64) as u32);
    // The four descriptors, in order.
    assert_eq!(word(smpboot::GDT_OFF), smpboot::GDT_NULL);
    assert_eq!(word(smpboot::GDT_OFF + 8), smpboot::GDT_CODE32);
    assert_eq!(word(smpboot::GDT_OFF + 16), smpboot::GDT_DATA);
    assert_eq!(word(smpboot::GDT_OFF + 24), smpboot::GDT_CODE64);
    // Nothing past the contract moved, MXCSR scratch included: the blob
    // brings its own value there at run time, patch never writes it.
    assert_eq!(word(smpboot::P_XCSR), 0, "patch leaves the MXCSR scratch alone");
    assert_eq!(word(smpboot::P_XCSR + 8), 0);
}

#[test]
fn patch_refuses_addresses_the_32bit_legs_cannot_reach_and_writes_nothing_then() {
    // The point of the checks: a CR3 or entry at or above 4 GiB would be
    // silently truncated by the 32-bit loads in the trampoline.
    let mut p = page();
    let untouched = p.clone();
    assert!(!smpboot::patch(&mut p, 0x9_0000, 1 << 32, 0x10, &[]));
    assert_eq!(p, untouched, "a refusal is silent");
    assert!(!smpboot::patch(&mut p, 0x9_0000, 0x10, 1 << 32, &[]));
    assert!(!smpboot::patch(&mut p, 0x9_0000, 0x10, 0x10, &[0; 5][..]));
    // The page has to hold the MXCSR scratch past the GDT as well.
    let mut short = vec![0u8; smpboot::P_XCSR + 3];
    assert!(!smpboot::patch(&mut short, 0x9_0000, 0x10, 0x10, &[]), "a page without room for the scratch is refused");
    // And the boundary under the limit is accepted.
    assert!(smpboot::patch(&mut p, 0x9_0000, (1 << 32) - 1, (1 << 32) - 1, &[0x1234]));
    assert!(smpboot::patch(&mut p, 0x9_0000, 0x10, 0x10, &[0; 4][..]), "exactly MAX_AP stacks");
    assert_eq!(&p[0..0x100], &untouched[0..0x100], "the blob's own space is never written");
}

/// The displacements the assembly uses against the page, pulled out of the
/// text: every `(0x100)(%ebx)`-style operand must name a constant, and every
/// constant a documented offset.
#[test]
fn the_trampoline_text_touches_the_page_only_through_the_named_offsets() {
    let text = smpboot::TRAMP_ASM;
    for name in ["x86_tramp_entry", "tramp32", "tramp64", "x86_tramp_end"] {
        assert!(text.contains(name), "the text defines {name}");
    }
    // The three code widths, in order, with the entry in 16-bit.
    let c16 = text.find(".code16").unwrap();
    let c32 = text.find(".code32").unwrap();
    let c64 = text.find(".code64").unwrap();
    let entry = text.find("x86_tramp_entry:").unwrap();
    assert!(c16 < entry && entry < c32 && c32 < text.find("tramp32:").unwrap());
    assert!(c32 < text.find("tramp64:").unwrap() && text.find("tramp64:").unwrap() < c64 || c64 < text.find("tramp64:").unwrap());
    assert!(c64 < text.find(".Ltramp_dead").unwrap(), "the park loop is 64-bit code");
    // Every displacement against the base registers is a contract offset.
    let named = [
        (smpboot::P_CR3, "(0x100)"),
        (smpboot::P_ENTRY, "(0x108)"),
        (smpboot::P_GDT_PTR, "(0x110)"),
        (smpboot::P_FAR, "(0x118)"),
        (smpboot::P_NEXT, "(0x120)"),
        (smpboot::P_FAR2, "(0x140)"),
        (smpboot::P_STACKS, "(0x180)"),
        (smpboot::P_READY, "(0x380)"),
        (smpboot::P_XCSR, "(0x5a0)"),
    ];
    for (off, spelt) in named {
        assert_eq!(format!("(0x{:03x})", off), spelt, "the constant and its spelling");
        assert!(text.contains(spelt), "the assembly mentions {spelt}");
    }
    // The far jumps go through the scratch, never through a hard address;
    // the target offsets are label differences the assembler resolves.
    assert_eq!(text.matches("ljmp *").count() + text.matches("ljmpl *").count(), 2, "one per mode switch leg");
    // The 16-bit leg's jump must be ljmpl (m16:32): a plain 16-bit ljmp reads
    // m16:16 and takes its selector from 0x11A, the target's high half.
    let leg1 = &text[..text.find(".code32").unwrap()];
    assert!(leg1.contains("ljmpl *(0x118)") && !leg1.contains("ljmp *"), "the 16-bit far jump is the 32-bit operand form");
    // Real-mode data accesses stay inside DS's 64 KiB limit: DS = CS and the
    // operands are bare page offsets, never (off)(%ebx), which is ~0x9E000 up.
    assert!(leg1.contains("movw %ax, %ds") && !leg1.contains("(%ebx)"), "the 16-bit leg addresses the page through DS = CS");
    assert!(leg1.contains("lgdtl (0x110)"), "lgdtl loads the full 32-bit GDT base");
    assert!(text.contains("(tramp32 - x86_tramp_entry)"), "the legs chain by label difference, not by hard-coded offsets");
    assert!(text.contains("(tramp64 - x86_tramp_entry)"));
    // The mode-control sequence, in SDM "Initializing IA-32e Mode" order:
    // PE alone in 16-bit; PAE, CR3, LME|NXE, then PG|WP in 32-bit.
    assert!(text.contains("lgdt") && text.contains("%cr3") && text.contains("%cr4") && text.contains("$0xC0000080") && text.contains("%cr0"));
    let code32 = text.find(".code32").unwrap();
    let cr4 = text.find("%cr4").unwrap();
    let cr3 = text.find("%cr3").unwrap();
    let efer = text.find("$0xC0000080").unwrap();
    let cr0_pg = text.rfind("%cr0").unwrap();
    assert!(code32 < cr4 && cr4 < cr3 && cr3 < efer && efer < cr0_pg, "PAE, then CR3, then LME, then PG: 32-bit leg order");
    let cr0_pe = text.find("%cr0").unwrap();
    assert!(cr0_pe < code32, "PE is set in the 16-bit leg");
    assert!(text.contains("orl $0x1, %eax"), "CR0.PE alone before any far jump");
    assert!(text.contains("orl $0x620, %eax"), "PAE, OSFXSR and OSXMMEXCPT in one CR4 write");
    assert!(text.contains(&format!("orl $0x{:X}, %eax", smpboot::EFER_AP_BITS)), "EFER.LME|NXE together");
    assert!(text.contains("orl $0x80010000, %eax"), "CR0.PG|WP");
    // The first far pointer is built before PE is set, so no instruction
    // ever executes under a half-installed protected mode.
    assert!(text.find("(0x11C)").unwrap() < cr0_pe, "the leg-1 pointer exists before CR0.PE");
    let cli = text.find("cli").unwrap();
    assert!(cli < cr0_pe, "the sequence runs with interrupts off from the first instruction");
    // The claim guard is the named constant, spelt by the test's format.
    assert!(text.contains(&format!("cmpq ${}, %rax", smpboot::TRAMP_MAX)));
    // The claim is atomic, the guard is MAX_AP, the flag store precedes the
    // jump into the kernel.
    assert!(text.contains("lock xaddq"));
    // The xadd increment is 1: with 0 every core claims index 0 and they
    // share a stack and a TSS.
    let xadd = text.find("lock xaddq").unwrap();
    let inc = text[..xadd].rfind("movl $1, %eax").expect("the claim loads its increment");
    assert!(!text[inc..xadd].contains("%eax, %eax"), "nothing zeroes the increment between the load and the xadd");
    let flag = text.find("movq %rcx, (0x380)").unwrap();
    let jump = text.rfind("jmp *%r8").unwrap();
    assert!(flag < jump, "the ready flag rises before the core hands itself to the kernel");
    assert!(text.find("movq (0x180)(%rbx, %rax, 8), %rsp").unwrap() < flag, "the stack comes up before anything writes to it");
}

/// The SSE enablement, in SDM Vol. 3 11.6.3 order and where it can run: a
/// hard-float kernel emits SSE and FXSAVE from its first instruction, so a
/// core that reaches Rust without OSFXSR takes #UD on it.
#[test]
fn the_trampoline_turns_sse_on_before_it_enables_paging() {
    let text = smpboot::TRAMP_ASM;
    let cr4 = text.find("%cr4").unwrap();
    let fninit = text.find("fninit").unwrap();
    let store = text.find(&format!("movl $0x{:X}, (0x{:x})(%ebx)", smpboot::MXCSR_RESET, smpboot::P_XCSR)).unwrap();
    let ldmxcsr = text.find("ldmxcsr").unwrap();
    let cr3 = text.find("%cr3").unwrap();
    assert!(text.contains(&format!("orl $0x{:X}, %eax", smpboot::CR0_AP_FPU)), "CR0.MP set");
    let cr0_off = (smpboot::CR0_AP_INIT_OFF & 0xFFFF_FFFF) as u32;
    assert_eq!(cr0_off, 0x9FFF_FFFB, "the mask the assembly must spell");
    assert!(text.contains(&format!("andl $0x{:X}, %eax", cr0_off)), "CR0.EM, CD and NW cleared in one write, nothing else moved");
    assert!(cr4 < fninit && fninit < store && store < ldmxcsr, "OSFXSR first, then FNINIT, then LDMXCSR: 11.6.3 order");
    assert!(ldmxcsr < cr3, "and all of it before the kernel's page tables are live, so the scratch is addressed physically");
    assert_eq!(text.matches("fninit").count(), 1, "once per leg into long mode, on every core the same way");
    assert_eq!(text.matches("ldmxcsr").count(), 1);
    // The scratch is past everything patch writes, so the two sides cannot
    // trip over each other in the page.
    assert!(smpboot::P_XCSR >= smpboot::GDT_OFF + 32, "the scratch is outside what patch writes");
}

#[test]
fn ready_and_claimed_read_back_what_patch_and_the_core_wrote() {
    let mut p = page();
    assert!(smpboot::patch(&mut p, 0x9_0000, 0x10, 0x20, &[1, 2, 3, 4]));
    assert!(!smpboot::ready(&p, 0));
    assert_eq!(smpboot::claimed(&p), 0);
    // What the trampoline does to P_NEXT and one flag, done by hand.
    p[smpboot::P_NEXT..smpboot::P_NEXT + 8].copy_from_slice(&1u64.to_le_bytes());
    p[smpboot::P_READY..smpboot::P_READY + 8].copy_from_slice(&1u64.to_le_bytes());
    assert_eq!(smpboot::claimed(&p), 1);
    assert!(smpboot::ready(&p, 0));
    assert!(!smpboot::ready(&p, 1));
    assert!(!smpboot::ready(&p, smpboot::MAX_AP), "out of range answers no, it does not run off");
    assert_eq!(smpboot::blob().len(), 0, "off the Intel hardware there is no blob, and the host says so instead of lying");
}

/// The two interface tables describe one register set, so the x2APIC index
/// has to be `0x800 + (xAPIC offset / 16)` for every register, which is how
/// Volume 3C lists them. The LVT entries were once two slots low on the MSR
/// side, and init then masked the thermal and performance counters in place
/// of LINT0 and LINT1 and left the NMI input armed; walking `Reg::ALL` is
/// what stops that happening again to the next register someone adds.
#[test]
fn both_interface_tables_address_the_same_register_for_every_entry() {
    for reg in apic::Reg::ALL {
        let off = reg.xapic_off();
        assert_eq!(off % 16, 0, "{reg:?} is not on a 16-byte register boundary");
        assert_eq!(
            reg.x2msr(),
            0x800 + (off / 16) as u32,
            "{reg:?}: the MSR index must follow the offset, not be retyped from prose"
        );
    }
    // The four the last break touched, spelled out, so a table-wide rule
    // passing cannot hide a pair of names being swapped.
    assert_eq!(apic::Reg::LvtThermal.x2msr(), 0x833);
    assert_eq!(apic::Reg::LvtLint0.x2msr(), 0x835);
    assert_eq!(apic::Reg::LvtLint1.x2msr(), 0x836);
    assert_eq!(apic::Reg::LvtError.x2msr(), 0x837);
    assert_eq!(apic::Reg::Esr.x2msr(), 0x828);
    assert_eq!(apic::x2apic::LVT_THERMAL, 0x833, "the thermal entry is not 0x837");
}

/// What init masks before it raises the enable bit. The entries reset
/// masked, so the list is there for the firmware and SMI-handler state the
/// boot inherits; it has to hold every entry that can raise a vector, or the
/// enable opens a window in which one fires at a vector Bramble never bound.
#[test]
fn init_masks_every_local_vector_entry_before_it_enables() {
    let mask_list = apic::ALL_LVT;
    for reg in [apic::Reg::LvtTimer, apic::Reg::LvtThermal, apic::Reg::LvtLint0, apic::Reg::LvtLint1, apic::Reg::LvtError] {
        assert!(mask_list.contains(&reg), "{reg:?} can raise a vector and init does not mask it");
    }
    assert_eq!(mask_list.len(), 5, "no entry joins the list without the check above naming it");
    for reg in mask_list {
        // Every one of them masks to the same bit, and each is addressable
        // on both interfaces, so the write cannot silently target nothing.
        assert_ne!(reg.xapic_off(), 0);
        assert_ne!(reg.x2msr(), 0);
    }
    // The mask value itself: bit 16, vector bits zero, so a masked entry
    // that somehow fired would still be an illegal-vector rather than a
    // plausible one.
    assert_eq!(apic::LVT_MASKED, 1 << 16);
    assert_eq!(apic::LVT_MASKED & 0xFF, 0);
}
