//! The RTC decode, encode and retry logic, and the GPT finder.

use crate::gpt::{self, BootPartitionInfo, Partition};
use crate::rtc;

// --- CMOS time decoding ----------------------------------------------------

/// 2026-12-13 08:15:02 UTC, the example the plan quotes: 2026-12-12 is
/// day 1_797_033_600 / 86_400, so this day starts 86_400 later.
const T: u64 = 1_797_149_702;

#[test]
fn decode_bcd_and_binary_agree() {
    // BCD, 24-hour: 02 15 08 13 12 26.
    let bcd = [0x02, 0x15, 0x08, 0x13, 0x12, 0x26];
    // Binary, 24-hour: the same time as plain counts.
    let bin = [0x02, 0x0F, 0x08, 0x0D, 0x0C, 0x1A];
    let status_bcd = rtc::STATUS_B_24H;
    let status_bin = rtc::STATUS_B_24H | rtc::STATUS_B_BINARY;
    let a = rtc::decode(bcd, None, status_bcd);
    let b = rtc::decode(bin, None, status_bin);
    assert_eq!(a, b);
    assert_eq!(a, T);
}

#[test]
fn decode_twelve_hour_with_pm() {
    // 08:15:02 in 12-hour mode is plain BCD 0x08 (AM, no PM bit).
    let raw = [0x02, 0x15, 0x08, 0x13, 0x12, 0x26];
    let t = rtc::decode(raw, None, 0);
    assert_eq!(t, T);
    // The PM bit turns the same 8 into 20:15:02.
    let pm = [0x02, 0x15, 0x88, 0x13, 0x12, 0x26];
    assert_eq!(rtc::decode(pm, None, 0), T + 12 * 3600);
    // 08:15:02 AM encodes as plain 0x08; 20:15:02 as 0x88 with PM set.
    assert_eq!(rtc::hour_to_reg(8, false, false), 0x08);
    assert_eq!(rtc::hour_to_reg(20, false, false), 0x88);
    // Midnight and noon: 12 AM is 0x0C, 12 PM is 0x8C (10..=12 are the
    // plain count in the low field, BCD and binary coincide below 10).
    assert_eq!(rtc::hour_to_reg(0, false, false), 0x0C);
    assert_eq!(rtc::hour_to_reg(12, false, false), 0x8C);
    // Round trip every hour through the 12-hour encoding.
    for h in 0..24u8 {
        for binary in [false, true] {
            assert_eq!(rtc::hour_from(rtc::hour_to_reg(h, binary, false), binary, false), h);
            assert_eq!(rtc::hour_from(rtc::hour_to_reg(h, binary, true), binary, true), h);
        }
    }
}

#[test]
fn decode_century() {
    let raw = [0x02, 0x15, 0x08, 0x13, 0x12, 0x26];
    // FADT century register in Status B's encoding: 0x20 BCD = 20.
    assert_eq!(rtc::decode(raw, Some(0x20), rtc::STATUS_B_24H), T);
    // Binary mode reads the same registers as plain counts.
    let bin = [0x02, 0x0F, 0x08, 0x0D, 0x0C, 0x1A];
    assert_eq!(
        rtc::decode(bin, Some(20), rtc::STATUS_B_24H | rtc::STATUS_B_BINARY),
        T
    );
    // A century outside 19..=21, or absent, means 20xx.
    assert_eq!(rtc::decode(raw, Some(0x99), rtc::STATUS_B_24H), T);
    assert_eq!(rtc::decode(raw, None, rtc::STATUS_B_24H), T);
    // 19xx and 21xx decode when the register says so.
    let y19 = rtc::decode([0x02, 0x15, 0x08, 0x13, 0x12, 0x99], Some(0x19), rtc::STATUS_B_24H);
    assert_eq!(rtc::civil_of(y19).0, 1999);
    let y21 = rtc::decode([0x02, 0x15, 0x08, 0x13, 0x12, 0x01], Some(0x21), rtc::STATUS_B_24H);
    assert_eq!(rtc::civil_of(y21).0, 2101);
}

#[test]
fn civil_round_trip() {
    assert_eq!(rtc::civil_to_unix(2026, 12, 13, 8, 15, 2), T);
    assert_eq!(rtc::civil_of(T), (2026, 12, 13, 8, 15, 2));
    // Leap day, era boundary and the epoch itself.
    for (y, m, d, h, mi, s) in [
        (2000, 2, 29, 23, 59, 58),
        (1970, 1, 1, 0, 0, 0),
        (2024, 2, 29, 0, 0, 1),
        (2100, 3, 1, 12, 0, 0),
        (1999, 12, 31, 23, 59, 59),
    ] {
        let ts = rtc::civil_to_unix(y, m, d, h, mi, s);
        assert_eq!(rtc::civil_of(ts), (y, m, d, h, mi, s));
    }
}

#[test]
fn fields_valid_rejects_dead_cmos() {
    let good = [0x02, 0x15, 0x08, 0x13, 0x12, 0x26];
    assert!(rtc::fields_valid(good, rtc::STATUS_B_24H));
    // All-zero and all-one registers never form a real date.
    assert!(!rtc::fields_valid([0x00; 6], rtc::STATUS_B_24H));
    assert!(!rtc::fields_valid([0xFF; 6], 0));
    // Month 13 out of range; day 0 out of range.
    assert!(!rtc::fields_valid([0x02, 0x15, 0x08, 0x13, 0x13, 0x26], rtc::STATUS_B_24H));
    assert!(!rtc::fields_valid([0x02, 0x15, 0x08, 0x00, 0x12, 0x26], rtc::STATUS_B_24H));
    // A second past 59 keeps its value (no masking) and fails the check;
    // checking the raw fields is what catches this - the decoded timestamp
    // would carry it into the minutes and look fine.
    assert!(!rtc::fields_valid([0x75, 0x15, 0x08, 0x13, 0x12, 0x26], rtc::STATUS_B_BINARY | rtc::STATUS_B_24H));
}

/// The update-in-progress bound, with the CMOS driven through an injected
/// register reader: a stuck UIP flag gives up after exactly five tries; a
/// clock that changes between the two passes gives up too; one update
/// window between the passes is skipped and the read succeeds.
#[test]
fn update_in_progress_bound() {
    use core::cell::Cell;

    // UIP stuck set: every try gives up at the first status read, and the
    // loop is bounded at 5 tries - no time register ever gets read.
    let reads = Cell::new(0usize);
    let mut rd = |reg: u8| -> u8 {
        reads.set(reads.get() + 1);
        if reg == 0x0A {
            return rtc::STATUS_A_UPDATE;
        }
        0
    };
    assert_eq!(rtc::read_two_pass(&mut rd, None), None);
    assert_eq!(reads.get(), 5);

    // The time changes between the two passes every time (a clock ticking
    // faster than the read): five failed tries, then give up, bounded.
    let reads = Cell::new(0usize);
    let sec = Cell::new(0u8);
    let mut rd = |reg: u8| -> u8 {
        reads.set(reads.get() + 1);
        match reg {
            0x0A => 0,
            0x0B => rtc::STATUS_B_24H,
            0x00 => {
                sec.set(sec.get().wrapping_add(1));
                sec.get()
            }
            _ => 0x10,
        }
    };
    assert_eq!(rtc::read_two_pass(&mut rd, None), None);
    // Each try reads two status bytes and twelve time registers.
    assert!(reads.get() <= 70, "unbounded retry: {}", reads.get());

    // One update window between the passes: the first try is thrown away,
    // the second agrees and decodes. Status reads alternate clear, set.
    let status_n = Cell::new(0usize);
    let regs: [u8; 0x80] = {
        let mut regs = [0u8; 0x80];
        regs[0x00] = 0x02;
        regs[0x02] = 0x15;
        regs[0x04] = 0x08;
        regs[0x07] = 0x13;
        regs[0x08] = 0x12;
        regs[0x09] = 0x26;
        regs[0x0B] = rtc::STATUS_B_24H;
        regs
    };
    let mut rd = |reg: u8| -> u8 {
        if reg == 0x0A {
            status_n.set(status_n.get() + 1);
            // The second status read of the first try sees UIP set.
            if status_n.get() == 2 {
                return rtc::STATUS_A_UPDATE;
            }
            return 0;
        }
        regs[reg as usize]
    };
    assert_eq!(rtc::read_two_pass(&mut rd, None), Some(T));
}

// --- GPT boot-partition finder ----------------------------------------------

fn put32(d: &mut [u8], o: usize, v: u32) {
    d[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

fn put64(d: &mut [u8], o: usize, v: u64) {
    d[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

const EFI_TYPE: [u8; 16] = [
    0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B,
];

/// One entry as (type GUID, unique GUID, first LBA, last LBA).
type Entry = ([u8; 16], [u8; 16], u64, u64);

/// Build a (header, entries) table with correct CRCs: the header points
/// at a 128-entry, 128-byte array; usable range 34..1000.
fn table(my_lba: u64, alt_lba: u64, parts: &[Entry]) -> (Vec<u8>, Vec<u8>) {
    let mut ents = vec![0u8; 128 * 128];
    for (i, (t, y, first, last)) in parts.iter().enumerate() {
        let e = &mut ents[i * 128..(i + 1) * 128];
        e[..16].copy_from_slice(t);
        e[16..32].copy_from_slice(y);
        put64(e, 32, *first);
        put64(e, 40, *last);
    }
    let ecrc = gpt::crc32(&ents);
    let mut h = vec![0u8; 92];
    h[..8].copy_from_slice(b"EFI PART");
    put32(&mut h, 8, 0x0001_0000);
    put32(&mut h, 12, 92);
    put64(&mut h, 24, my_lba);
    put64(&mut h, 32, alt_lba);
    put64(&mut h, 40, 34);
    put64(&mut h, 48, 10_000_000);
    put64(&mut h, 72, 2);
    put32(&mut h, 80, 128);
    put32(&mut h, 84, 128);
    put32(&mut h, 88, ecrc);
    let c = gpt::crc32(&h);
    put32(&mut h, 16, c);
    (h, ents)
}

fn two_partitions() -> [Entry; 2] {
    [
        (EFI_TYPE, [0x11; 16], 2048, 2_097_151),
        (EFI_TYPE, [0x22; 16], 2_097_152, 4_194_303),
    ]
}

#[test]
fn gpt_matches_by_number() {
    let (h, e) = table(1, 9999, &two_partitions());
    let boot = BootPartitionInfo { number: 2, signature: [0; 16] };
    assert_eq!(
        gpt::find_boot_partition(&h, &e, &boot),
        Some(Partition { index: 2, start: 2_097_152, size: 4_194_303 - 2_097_152 + 1 })
    );
}

#[test]
fn gpt_matches_by_guid_when_number_unknown() {
    let (h, e) = table(1, 9999, &two_partitions());
    let boot = BootPartitionInfo { number: 0, signature: [0x11; 16] };
    assert_eq!(
        gpt::find_boot_partition(&h, &e, &boot),
        Some(Partition { index: 1, start: 2048, size: 2_097_151 - 2048 + 1 })
    );
    // Nothing known matches nothing.
    assert_eq!(gpt::find_boot_partition(&h, &e, &BootPartitionInfo::UNKNOWN), None);
}

#[test]
fn gpt_guid_wins_over_a_stale_number() {
    let (h, e) = table(1, 9999, &two_partitions());
    // Firmware says partition 1 but hands the unique GUID of partition 2.
    let boot = BootPartitionInfo { number: 1, signature: [0x22; 16] };
    assert_eq!(
        gpt::find_boot_partition(&h, &e, &boot),
        Some(Partition { index: 2, start: 2_097_152, size: 4_194_303 - 2_097_152 + 1 })
    );
}

#[test]
fn gpt_header_crc_failure() {
    let (mut h, e) = table(1, 9999, &two_partitions());
    h[30] ^= 0xFF; // inside the CRC-covered range, past the CRC field
    let boot = BootPartitionInfo { number: 1, signature: [0; 16] };
    assert_eq!(gpt::find_boot_partition(&h, &e, &boot), None);
    // A broken signature in the header is not "EFI PART" any more.
    let (mut h2, _) = table(1, 9999, &two_partitions());
    h2[0] = b'X';
    assert_eq!(gpt::find_boot_partition(&h2, &e, &boot), None);
}

#[test]
fn gpt_backup_fallback() {
    let (mut ph, pe) = table(1, 9999, &two_partitions());
    let (mut bh, be) = table(9999, 1, &two_partitions());
    let boot = BootPartitionInfo { number: 2, signature: [0; 16] };
    // Both good: the primary answers.
    assert_eq!(
        gpt::find_boot_partition_with_backup(&ph, &pe, &bh, &be, &boot),
        Some(Partition { index: 2, start: 2_097_152, size: 4_194_303 - 2_097_152 + 1 })
    );
    // Primary header CRC broken: the backup takes over.
    ph[28] ^= 0xFF;
    assert_eq!(
        gpt::find_boot_partition_with_backup(&ph, &pe, &bh, &be, &boot),
        Some(Partition { index: 2, start: 2_097_152, size: 4_194_303 - 2_097_152 + 1 })
    );
    // Primary entry-array CRC broken (flip a byte in the array, the stored
    // CRC no longer matches): still the backup.
    let (ph2, mut pe2) = table(1, 9999, &two_partitions());
    pe2[300] ^= 0xFF;
    assert_eq!(
        gpt::find_boot_partition_with_backup(&ph2, &pe2, &bh, &be, &boot),
        Some(Partition { index: 2, start: 2_097_152, size: 4_194_303 - 2_097_152 + 1 })
    );
    // Both bad: nothing.
    bh[40] ^= 0xFF;
    assert_eq!(gpt::find_boot_partition_with_backup(&ph2, &pe2, &bh, &be, &boot), None);
}

#[test]
fn gpt_rejects_out_of_range_and_short_tables() {
    let boot = BootPartitionInfo { number: 1, signature: [0; 16] };
    // A partition starting below the usable range.
    let (h, e) = table(1, 9999, &[(EFI_TYPE, [0x11; 16], 1, 100)]);
    assert_eq!(gpt::find_boot_partition(&h, &e, &boot), None);
    // The entry array shorter than the header says.
    let (h, e) = table(1, 9999, &two_partitions());
    assert_eq!(gpt::find_boot_partition(&h, &e[..1000], &boot), None);
}
