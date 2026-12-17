// Host tests for the ACPI reader against a synthetic image of physical
// memory. The image is 64 KiB: RSDP at 0xF000 (inside the first MiB, as a
// real RSDP is), RSDT at 0x1000, XSDT at 0x2000, MADT at 0x3000, a dummy
// table at 0x4000.

use super::acpi;

const RSDP: u64 = 0xF000;
const RSDT: u64 = 0x1000;
const XSDT: u64 = 0x2000;
const MADT: u64 = 0x3000;
const DBGM: u64 = 0x4000;

/// Read `len` bytes at physical `addr` out of the image, or None if the
/// range is not fully inside it.
fn mem<'b>(buf: &'b [u8]) -> impl Fn(u64, usize) -> Option<&'b [u8]> {
    move |a, l| {
        let s = usize::try_from(a).ok()?;
        buf.get(s..s.saturating_add(l))
    }
}

fn image() -> Vec<u8> {
    vec![0u8; 0x10000]
}

/// Copy a built table into the image at its address.
fn place(img: &mut [u8], addr: u64, data: &[u8]) {
    let s = addr as usize;
    img[s..s + data.len()].copy_from_slice(data);
}

// -- builders ---------------------------------------------------------------

/// Zero the RSDP checksums (the 20-byte one at 8, the extended one at 32
/// when the RSDP is 36 bytes).
fn fix_rsdp(v: &mut [u8]) {
    let s: u8 = v[..20].iter().fold(0u8, |a, &c| a.wrapping_add(c));
    v[8] = s.wrapping_neg();
    if v.len() == 36 {
        let s: u8 = v.iter().fold(0u8, |a, &c| a.wrapping_add(c));
        v[32] = s.wrapping_neg();
    }
}

/// A valid RSDP: revision `rev` (0 or 2), pointing at RSDT/XSDT.
fn rsdp(rev: u8, rsdt: u32, xsdt: u64) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"RSD PTR ");
    v.push(0); // checksum placeholder, fixed below
    v.extend_from_slice(b"BRMBLE"); // OEM ID, 6 bytes at 9
    v.push(rev); // revision at 15
    v.extend_from_slice(&rsdt.to_le_bytes()); // RSDT address at 16
    if rev >= 2 {
        v.extend_from_slice(&36u32.to_le_bytes());
        v.extend_from_slice(&xsdt.to_le_bytes());
        v.push(0);
        v.extend_from_slice(&[0, 0, 0]);
    }
    fix_rsdp(&mut v);
    v
}

/// A 36-byte SDT header with a zero checksum; the caller fills the body
/// and calls `fix` with the final length.
fn header(v: &mut Vec<u8>, sig: &str, len: u32, rev: u8) {
    v.extend_from_slice(sig.as_bytes());
    v.extend_from_slice(&len.to_le_bytes());
    v.push(rev);
    v.push(0);
    v.extend_from_slice(b"BRMBLE");
    v.extend_from_slice(b"TEST0000");
    v.extend_from_slice(&0u32.to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    v.extend_from_slice(&1u32.to_le_bytes());
}

/// Zero the table checksum at byte 9 over the first `len` bytes.
fn fix(v: &mut [u8], len: usize) {
    let s: u8 = v[..len].iter().fold(0u8, |a, &c| a.wrapping_add(c));
    v[9] = s.wrapping_neg();
}

fn rsdt(addrs: &[u64]) -> Vec<u8> {
    let len = 36 + 4 * addrs.len();
    let mut v = Vec::new();
    header(&mut v, "RSDT", len as u32, 1);
    for &a in addrs {
        v.extend_from_slice(&(a as u32).to_le_bytes());
    }
    fix(&mut v, len);
    v
}

fn xsdt(addrs: &[u64]) -> Vec<u8> {
    let len = 36 + 8 * addrs.len();
    let mut v = Vec::new();
    header(&mut v, "XSDT", len as u32, 1);
    for &a in addrs {
        v.extend_from_slice(&a.to_le_bytes());
    }
    fix(&mut v, len);
    v
}

/// A small table with this signature, for the `find` tests.
fn dummy(sig: &str) -> Vec<u8> {
    let mut v = Vec::new();
    header(&mut v, sig, 44, 1);
    v.extend_from_slice(&[0u8; 8]);
    fix(&mut v, 44);
    v
}

#[test]
fn rsdp_v0_rsdt() {
    let mut img = image();
    place(&mut img, RSDT, &rsdt(&[MADT, DBGM]));
    place(&mut img, DBGM, &dummy("DBGM"));
    place(&mut img, RSDP, &rsdp(0, RSDT as u32, 0));
    // The RSDT lists an address with no MADT there: absence is not an error.
    let a = acpi::parse(RSDP, &mem(&img)).expect("rev 0 RSDP with RSDT");
    assert_eq!(a.n_tables(), 2);
    assert_eq!(a.madt.n_proc, 0);
}

#[test]
fn rsdp_v2_prefers_xsdt() {
    let mut img = image();
    // The RSDT lists one table, the XSDT two: two means the XSDT won.
    place(&mut img, RSDT, &rsdt(&[MADT]));
    place(&mut img, XSDT, &xsdt(&[MADT, DBGM]));
    place(&mut img, DBGM, &dummy("DBGM"));
    place(&mut img, RSDP, &rsdp(2, RSDT as u32, XSDT));
    let a = acpi::parse(RSDP, &mem(&img)).expect("rev 2 RSDP with XSDT");
    assert_eq!(a.n_tables(), 2);
}

#[test]
fn rsdp_v2_zero_xsdt_falls_back_to_rsdt() {
    let mut img = image();
    place(&mut img, RSDT, &rsdt(&[MADT, DBGM]));
    place(&mut img, DBGM, &dummy("DBGM"));
    place(&mut img, RSDP, &rsdp(2, RSDT as u32, 0));
    let a = acpi::parse(RSDP, &mem(&img)).expect("rev 2 RSDP, xsdt zero");
    assert_eq!(a.n_tables(), 2);
}

#[test]
fn bad_rsdp_checksum_is_an_error() {
    let mut img = image();
    let mut p = rsdp(0, RSDT as u32, 0);
    p[8] ^= 0xFF; // corrupt the 20-byte checksum
    place(&mut img, RSDP, &p);
    assert_eq!(acpi::parse(RSDP, &mem(&img)), Err(acpi::Error::RsdpChecksum));
}

#[test]
fn bad_extended_checksum_is_an_error() {
    let mut img = image();
    let mut p = rsdp(2, RSDT as u32, XSDT);
    p[32] ^= 0xFF; // corrupt the 36-byte checksum (byte 8 is still valid)
    place(&mut img, RSDP, &p);
    assert_eq!(acpi::parse(RSDP, &mem(&img)), Err(acpi::Error::ExtendedChecksum));
}

#[test]
fn bad_rsdt_checksum_is_an_error() {
    let mut img = image();
    let mut t = rsdt(&[MADT]);
    t[9] ^= 0xFF; // corrupt the table checksum
    place(&mut img, RSDT, &t);
    place(&mut img, RSDP, &rsdp(0, RSDT as u32, 0));
    assert_eq!(acpi::parse(RSDP, &mem(&img)), Err(acpi::Error::Checksum));
}

#[test]
fn table_longer_than_memory_is_truncated() {
    let mut img = image();
    // The RSDT at 0x1000 claims 0x10000 bytes, but only 0xF000 remain in
    // the 0x10000-byte image.
    let mut t = rsdt(&[MADT, DBGM, DBGM, DBGM]);
    t[4..8].copy_from_slice(&0x10000u32.to_le_bytes());
    fix(&mut t, 44); // keep the checksum valid over the real 44 bytes
    place(&mut img, RSDT, &t);
    place(&mut img, RSDP, &rsdp(0, RSDT as u32, 0));
    assert_eq!(acpi::parse(RSDP, &mem(&img)), Err(acpi::Error::Truncated));
}

// -- MADT entry builders -----------------------------------------------------

fn apic_entry(v: &mut Vec<u8>, uid: u8, apic_id: u8, flags: u32) {
    v.push(0); // type: Processor Local APIC
    v.push(8); // length
    v.push(uid);
    v.push(apic_id);
    v.extend_from_slice(&flags.to_le_bytes());
}

fn x2apic_entry(v: &mut Vec<u8>, x2id: u32, flags: u32, uid: u32) {
    v.push(9); // type: Processor Local x2APIC
    v.push(16); // length
    v.extend_from_slice(&0u16.to_le_bytes()); // reserved @2
    v.extend_from_slice(&x2id.to_le_bytes()); // x2apic_id @4
    v.extend_from_slice(&flags.to_le_bytes()); // flags @8
    v.extend_from_slice(&uid.to_le_bytes()); // acpi_processor_uid @12
}

fn ioapic_entry(v: &mut Vec<u8>, id: u8, addr: u32, gsi: u32) {
    v.push(1); // type: I/O APIC
    v.push(12); // length
    v.push(id);
    v.push(0); // reserved
    v.extend_from_slice(&addr.to_le_bytes());
    v.extend_from_slice(&gsi.to_le_bytes());
}

fn override_entry(v: &mut Vec<u8>, bus: u8, irq: u8, gsi: u32, flags: u16) {
    v.push(2); // type: Interrupt Source Override
    v.push(10); // length
    v.push(bus); // bus @2 (0 = ISA)
    v.push(irq); // source @3
    v.extend_from_slice(&gsi.to_le_bytes()); // gsi @4
    v.extend_from_slice(&flags.to_le_bytes()); // flags @8
}

fn nmi_entry(v: &mut Vec<u8>, uid: u8, flags: u16, lint: u8) {
    v.push(4); // type: Local APIC NMI
    v.push(6); // length
    v.push(uid);
    v.extend_from_slice(&flags.to_le_bytes());
    v.push(lint);
}

/// A MADT with its fixed fields, then the entries `build` appends.
fn madt(local: u32, flags: u32, build: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut entries = Vec::new();
    build(&mut entries);
    let len = 44 + entries.len();
    let mut v = Vec::new();
    header(&mut v, "APIC", len as u32, 3);
    v.extend_from_slice(&local.to_le_bytes());
    v.extend_from_slice(&flags.to_le_bytes());
    v.extend_from_slice(&entries);
    fix(&mut v, len);
    v
}

/// The image a full MADT test wants: RSDP -> RSDT -> [MADT, DBGM].
fn image_with_madt(madt: &[u8]) -> Vec<u8> {
    let mut img = image();
    place(&mut img, MADT, madt);
    place(&mut img, DBGM, &dummy("DBGM"));
    place(&mut img, RSDT, &rsdt(&[MADT, DBGM]));
    place(&mut img, RSDP, &rsdp(0, RSDT as u32, 0));
    img
}

#[test]
fn madt_decodes_every_entry_type() {
    // Polarity active-low (3) and trigger level (2 << 2): the IRQ9 shape.
    let level_low: u16 = (2 << 2) | 3;
    let m = madt(0xFEE00000, 1, |v| {
        for (uid, id) in [(0u8, 0u8), (1, 2), (2, 4), (3, 6)] {
            apic_entry(v, uid, id, 0b11); // enabled + online
        }
        apic_entry(v, 4, 7, 0); // disabled: no flags
        apic_entry(v, 5, 9, 0b10); // online-capable only: a hot-plug slot
        x2apic_entry(v, 0x100, 0b11, 8);
        ioapic_entry(v, 8, 0xFEC00000, 0);
        override_entry(v, 0, 0, 2, 0); // IRQ0 -> GSI2
        override_entry(v, 0, 9, 9, level_low); // IRQ9 level, active-low
        nmi_entry(v, 0xFF, level_low, 1);
    });
    let a = acpi::parse(RSDP, &mem(&image_with_madt(&m))).expect("full MADT");
    let m = &a.madt;
    assert_eq!(m.local, 0xFEE00000);
    assert!(m.pic);
    assert_eq!(m.n_proc, 7);
    assert_eq!(m.procs[0], acpi::Proc { uid: 0, id: 0, enabled: true, online: true, x2: false });
    assert_eq!(m.procs[3].id, 6);
    assert!(!m.procs[4].usable()); // the disabled core
    assert!(!m.procs[5].usable()); // online-capable only: not started at boot
    assert_eq!(m.procs[6], acpi::Proc { uid: 8, id: 0x100, enabled: true, online: true, x2: true });
    assert_eq!(m.n_ioapic, 1);
    assert_eq!(
        m.ioapics[0],
        acpi::IoApic { id: 8, address: 0xFEC00000, gsi_base: 0 },
    );
    assert_eq!(m.n_override, 2);
    assert_eq!(
        m.overrides[0],
        acpi::Override { bus: 0, irq: 0, gsi: 2, flags: 0 },
    );
    assert_eq!(
        m.overrides[1],
        acpi::Override { bus: 0, irq: 9, gsi: 9, flags: level_low },
    );
    assert_eq!(m.n_nmi, 1);
    assert_eq!(
        m.nmis[0],
        acpi::Nmi { uid: 0xFF, flags: level_low, lint: 1 },
    );
}

#[test]
fn zero_length_madt_entry_stops_the_walk() {
    // One valid entry, then a type with length 0 (which would loop forever
    // if trusted), then another valid entry that must not be read.
    let m = madt(0xFEE00000, 0, |v| {
        apic_entry(v, 0, 0, 0b11);
        v.push(0xEE); // unknown type
        v.push(0); // length zero: the walk must stop here
        apic_entry(v, 1, 1, 0b11);
    });
    let a = acpi::parse(RSDP, &mem(&image_with_madt(&m))).expect("short entry walk");
    assert_eq!(a.madt.n_proc, 1);
    assert_eq!(a.madt.procs[0].uid, 0);
}

#[test]
fn find_skips_a_bad_table_and_finds_the_good_one() {
    let mut img = image_with_madt(&madt(0xFEE00000, 0, |v| apic_entry(v, 0, 0, 0b11)));
    let s = DBGM as usize;
    img[s + 9] ^= 0xFF; // corrupt the dummy table's checksum
    let a = acpi::parse(RSDP, &mem(&img)).expect("parse");
    let r = mem(&img);
    assert_eq!(a.find("DBGM", &r), Err(acpi::Error::NotFound));
    let t = a.find("APIC", &r).expect("the MADT is still findable");
    assert_eq!(&t[0..4], b"APIC");
    // A signature nobody listed is a miss too.
    assert_eq!(a.find("HGET", &r), Err(acpi::Error::NotFound));
}

#[test]
fn gas_decodes_the_twelve_bytes() {
    let mut g = [0u8; 12];
    g[0] = acpi::Gas::SPACE_MEMORY; // space
    g[1] = 32; // bit width
    g[2] = 0; // bit offset
    g[3] = 3; // dword access
    g[4..12].copy_from_slice(&0xFED00000u64.to_le_bytes());
    let gas = acpi::Gas::at(&g, 0);
    assert_eq!(
        gas,
        acpi::Gas {
            space: acpi::Gas::SPACE_MEMORY,
            bit_width: 32,
            bit_offset: 0,
            access: 3,
            address: 0xFED00000,
        },
    );
}

// -- FADT / HPET / MCFG ------------------------------------------------------

const FADT: u64 = 0x5000;
const HPET: u64 = 0x6000;
const MCFG: u64 = 0x7000;

fn put(v: &mut [u8], off: usize, x: &[u8]) {
    v[off..off + x.len()].copy_from_slice(x);
}
fn put16(v: &mut [u8], off: usize, x: u16) {
    put(v, off, &x.to_le_bytes());
}
fn put32(v: &mut [u8], off: usize, x: u32) {
    put(v, off, &x.to_le_bytes());
}
fn put64(v: &mut [u8], off: usize, x: u64) {
    put(v, off, &x.to_le_bytes());
}

/// Place a 12-byte GAS at `off` (space 0 memory, 1 system I/O).
fn put_gas(v: &mut [u8], off: usize, space: u8, addr: u64) {
    v[off] = space;
    v[off + 1] = if space == 1 { 16 } else { 64 };
    v[off + 3] = 3; // dword access
    v[off + 4..off + 12].copy_from_slice(&addr.to_le_bytes());
}

/// A FADT of `len` bytes (116 for revision 1, 276 for 6.x) with the fields
/// `set` writes.
fn fadt(len: usize, rev: u8, set: impl FnOnce(&mut [u8])) -> Vec<u8> {
    let mut v = Vec::new();
    header(&mut v, "FACP", len as u32, rev);
    v.resize(len, 0);
    set(&mut v);
    fix(&mut v, len);
    v
}

/// A 56-byte HPET: `eid` the event timer block id, `base` the GAS address.
fn hpet(eid: u32, base: u64, number: u8, min_tick: u16) -> Vec<u8> {
    let mut v = Vec::new();
    header(&mut v, "HPET", 56, 1);
    v.resize(56, 0);
    put32(&mut v, 36, eid);
    put_gas(&mut v, 40, 0, base);
    v[52] = number;
    put16(&mut v, 53, min_tick);
    v[55] = 1; // page protected
    fix(&mut v, 56);
    v
}

fn mcfg_table(segs: &[(u64, u16, u8, u8)]) -> Vec<u8> {
    let len = 36 + 8 + 16 * segs.len();
    let mut v = Vec::new();
    header(&mut v, "MCFG", len as u32, 1);
    v.resize(len, 0);
    for (i, s) in segs.iter().enumerate() {
        let o = 44 + 16 * i;
        put64(&mut v, o, s.0);
        put16(&mut v, o + 8, s.1);
        v[o + 10] = s.2;
        v[o + 11] = s.3;
    }
    fix(&mut v, len);
    v
}

/// An image whose RSDT lists `tables`, each placed at its own address.
fn image_with<T: AsRef<[u8]>>(tables: &[(u64, T)]) -> Vec<u8> {
    let mut img = image();
    let mut addrs: Vec<u64> = vec![];
    for (addr, t) in tables {
        place(&mut img, *addr, t.as_ref());
        addrs.push(*addr);
    }
    place(&mut img, RSDT, &rsdt(&addrs));
    place(&mut img, RSDP, &rsdp(0, RSDT as u32, 0));
    img
}

#[test]
fn fadt_rev6_reads_reset_and_x_fields() {
    let f = fadt(276, 6, |v| {
        put32(v, 40, 0x5000); // DSDT (32-bit)
        put16(v, 46, 0x09); // SCI_INT
        put32(v, 76, 0x1000); // PM_TMR_BLK: ignored, X_ wins
        v[91] = 4; // PM_TMR_LEN: 4 bytes, as per spec
        put32(v, 64, 0x100); // PM1a_CNT_BLK port
        v[89] = 2; // PM1_CNT_LEN: 2 bytes (16-bit) with a word access
        v[90] = 1; // PM2_CNT_LEN: must not affect the PM1 blocks
        v[108] = 0x32; // CENTURY: the CMOS index of the century register
        put16(v, 109, 0b0111); // legacy + 8042 + VGA absent
        put32(v, 112, (1 << 10) | (1 << 20)); // RESET_REG_SUP + HW_REDUCED
        put_gas(v, 116, 1, 0xCF9); // RESET_REG
        v[128] = 6; // RESET_VALUE
        v[131] = 2; // minor version
        put64(v, 140, 0x40_5000); // X_DSDT
        put_gas(v, 208, 0, 0x1804_0000); // X_PM_TMR_BLK: 64-bit memory
    });
    let img = image_with(&[(FADT, f)]);
    let a = acpi::parse(RSDP, &mem(&img)).expect("parse");
    let f = a.fadt.expect("FADT");
    assert_eq!(f.sci, 0x09);
    assert_eq!(f.dsdt, 0x40_5000); // X_DSDT beat DSDT
    assert_eq!(
        f.pm_timer,
        Some(acpi::Gas {
            space: acpi::Gas::SPACE_MEMORY,
            bit_width: 64,
            bit_offset: 0,
            access: 3,
            address: 0x1804_0000,
        }),
    );
    assert!(!f.pm_timer_32bit);
    assert_eq!(
        f.pm1a_cnt,
        Some(acpi::Gas {
            space: acpi::Gas::SPACE_IO,
            bit_width: 16,
            bit_offset: 0,
            access: 2, // word access: SLP_TYP|SLP_EN is written 16-bit
            address: 0x100,
        }),
    );
    assert_eq!(f.pm1b_cnt, None); // the port is zero
    assert_eq!(
        f.reset,
        Some((
            acpi::Gas {
                space: acpi::Gas::SPACE_IO,
                bit_width: 16,
                bit_offset: 0,
                access: 3,
                address: 0xCF9,
            },
            6,
        )),
    );
    assert_eq!(f.century_index, Some(0x32));
    assert!(f.legacy_devices && f.has_8042 && f.vga_absent);
    assert!(!f.msi_unsupported && !f.cmos_rtc_absent);
    assert!(f.hw_reduced);
}

#[test]
fn fadt_rev1_has_no_reset_or_x_fields() {
    // 116 bytes: the reset register (116+), RESET_VALUE (128+) and the X_
    // fields (132+) are not there, so none of them may be read.
    let f = fadt(116, 1, |v| {
        put32(v, 40, 0x5000);
        put16(v, 46, 0x09);
        put32(v, 64, 0x100);
        put32(v, 76, 0x408); // PM_TMR_BLK
        v[89] = 2; // PM1_CNT_LEN: 2 bytes (16-bit)
        v[91] = 4; // PM_TMR_LEN: 4 bytes (32-bit register)
        put16(v, 109, 2); // 8042 only
    });
    let img = image_with(&[(FADT, f)]);
    let a = acpi::parse(RSDP, &mem(&img)).expect("parse");
    let f = a.fadt.expect("FADT");
    assert_eq!(f.dsdt, 0x5000); // the 32-bit field, no X_
    assert_eq!(
        f.pm_timer,
        Some(acpi::Gas {
            space: acpi::Gas::SPACE_IO,
            bit_width: 32,
            bit_offset: 0,
            access: 3,
            address: 0x408,
        }),
    );
    assert!(!f.pm_timer_32bit); // the counter is 24-bit; the register is not
    assert_eq!(f.reset, None);
    assert_eq!(f.century_index, None); // zero means none
    assert!(f.has_8042 && !f.legacy_devices);
    assert!(!f.hw_reduced);
}

#[test]
fn fadt_tmr_val_ext_marks_the_pm_timer_32bit() {
    let f = fadt(276, 6, |v| {
        put32(v, 76, 0x408);
        v[91] = 4; // 4-byte block; the width is 32 anyway
        put32(v, 112, 1 << 8); // TMR_VAL_EXT: the counter is 32-bit
    });
    let img = image_with(&[(FADT, f)]);
    let a = acpi::parse(RSDP, &mem(&img)).expect("parse");
    let f = a.fadt.expect("FADT");
    assert!(f.pm_timer_32bit);
    assert_eq!(
        f.pm_timer,
        Some(acpi::Gas {
            space: acpi::Gas::SPACE_IO,
            bit_width: 32,
            bit_offset: 0,
            access: 3,
            address: 0x408,
        }),
    );
    assert_eq!(f.reset, None); // RESET_REG_SUP not set
}

#[test]
fn hpet_decodes_eid_base_and_ticks() {
    // 8 comparators -> bits 12:8 = 7; 64-bit counter -> bit 13; vendor 0x8086.
    let eid = (7u32 << 8) | (1 << 13) | (0x8086 << 16);
    let h = hpet(eid, 0xFED0_0000, 3, 321);
    let img = image_with(&[(HPET, h)]);
    let a = acpi::parse(RSDP, &mem(&img)).expect("parse");
    let h = a.hpet.expect("HPET");
    assert_eq!(
        h.base,
        acpi::Gas {
            space: acpi::Gas::SPACE_MEMORY,
            bit_width: 64,
            bit_offset: 0,
            access: 3,
            address: 0xFED0_0000,
        },
    );
    assert_eq!(h.comparators, 8);
    assert!(h.counter_64bit);
    assert_eq!(h.min_tick, 321);
    assert_eq!(h.number, 3);
}

#[test]
fn mcfg_reads_one_and_two_segments() {
    let one = mcfg_table(&[(0xE000_0000, 0, 0, 255)]);
    let img = image_with(&[(MCFG, one)]);
    let a = acpi::parse(RSDP, &mem(&img)).expect("parse");
    assert_eq!(a.n_mcfg, 1);
    assert_eq!(
        a.mcfg[0],
        acpi::Segment { base: 0xE000_0000, segment: 0, start_bus: 0, end_bus: 255 },
    );

    let two = mcfg_table(&[(0xE000_0000, 0, 0, 255), (0xF000_0000, 1, 0, 63)]);
    let img = image_with(&[(MCFG, two)]);
    let a = acpi::parse(RSDP, &mem(&img)).expect("parse");
    assert_eq!(a.n_mcfg, 2);
    assert_eq!(
        a.mcfg[1],
        acpi::Segment { base: 0xF000_0000, segment: 1, start_bus: 0, end_bus: 63 },
    );
}

#[test]
fn corrupt_hpet_is_none_and_the_rest_still_parses() {
    let m = madt(0xFEE00000, 0, |v| apic_entry(v, 0, 0, 0b11));
    let f = fadt(276, 6, |v| put32(v, 76, 0x408));
    let mut h = hpet(7 << 8, 0xFED0_0000, 0, 0);
    h[9] ^= 0xFF; // corrupt the HPET table checksum
    let img = image_with(&[(MADT, m), (FADT, f), (HPET, h)]);
    let a = acpi::parse(RSDP, &mem(&img)).expect("parse");
    assert_eq!(a.hpet, None);
    assert_eq!(a.madt.n_proc, 1);
    assert!(a.fadt.is_some());
}

#[test]
fn log_lines_for_a_complete_set() {
    let m = madt(0xFEE00000, 0, |v| {
        for (uid, id) in [(0u8, 0u8), (1, 2), (2, 4), (3, 6)] {
            apic_entry(v, uid, id, 1); // enabled
        }
        ioapic_entry(v, 8, 0xFEC00000, 0);
    });
    let f = fadt(276, 6, |v| {
        put32(v, 76, 0x408); // PM_TMR_BLK
        v[91] = 4; // 4-byte block; the counter is 24-bit (no TMR_VAL_EXT)
        put32(v, 112, 1 << 10); // RESET_REG_SUP
        put_gas(v, 116, 1, 0xCF9);
        v[128] = 6;
    });
    let h = hpet((7u32 << 8) | (1 << 13), 0xFED0_0000, 0, 0);
    let c = mcfg_table(&[(0xE000_0000, 0, 0, 255)]);
    let img = image_with(&[(MADT, m), (FADT, f), (HPET, h), (MCFG, c)]);
    let a = acpi::parse(RSDP, &mem(&img)).expect("parse");
    let mut lines: Vec<String> = vec![];
    a.log_lines(&mut |l| lines.push(l.to_string()));
    assert_eq!(
        lines,
        vec![
            "acpi: 4 cores (local APIC ids 0 2 4 6), local APIC 0xFEE00000",
            "acpi: I/O APIC 8 at 0xFEC00000, GSI base 0",
            "acpi: HPET at 0xFED00000, 8 comparators, 64-bit",
            "acpi: PM timer at port 0x408, 24-bit; reset register port 0xCF9 value 0x6",
            "acpi: PCI config space 0xE0000000, segment 0, buses 0-255",
        ],
    );
}

#[test]
fn log_lines_says_no_for_missing_tables() {
    let m = madt(0xFEE00000, 0, |v| apic_entry(v, 0, 0, 1));
    let img = image_with(&[(MADT, m)]);
    let a = acpi::parse(RSDP, &mem(&img)).expect("parse");
    let mut lines: Vec<String> = vec![];
    a.log_lines(&mut |l| lines.push(l.to_string()));
    assert_eq!(
        lines,
        vec![
            "acpi: 1 cores (local APIC ids 0), local APIC 0xFEE00000",
            "acpi: no I/O APICs",
            "acpi: no HPET",
            "acpi: no PM timer",
            "acpi: no PCI config space",
        ],
    );
}

#[test]
fn pm_timer_port_len_4_is_a_32bit_register() {
    let f = fadt(276, 6, |v| {
        put32(v, 76, 0x408); // PM_TMR_BLK
        v[91] = 4; // PM_TMR_LEN: 4 bytes, as per spec
    });
    let a = acpi::parse(RSDP, &mem(&image_with(&[(FADT, f)]))).expect("parse");
    let f = a.fadt.expect("FADT");
    assert_eq!(
        f.pm_timer,
        Some(acpi::Gas {
            space: acpi::Gas::SPACE_IO,
            bit_width: 32,
            bit_offset: 0,
            access: 3,
            address: 0x408,
        }),
    );

    // A length that is not 4 bytes means the block is absent.
    let f = fadt(276, 6, |v| {
        put32(v, 76, 0x408);
        v[91] = 2;
    });
    let a = acpi::parse(RSDP, &mem(&image_with(&[(FADT, f)]))).expect("parse");
    assert_eq!(a.fadt.expect("FADT").pm_timer, None);
}

#[test]
fn pm1_counters_take_their_width_from_pm1_cnt_len() {
    let f = fadt(276, 6, |v| {
        put32(v, 64, 0x100); // PM1a_CNT_BLK
        put32(v, 68, 0x104); // PM1b_CNT_BLK
        v[89] = 2; // PM1_CNT_LEN: 2 bytes -> 16-bit, word access
        v[90] = 1; // PM2_CNT_LEN: must not leak into the PM1 blocks
    });
    let a = acpi::parse(RSDP, &mem(&image_with(&[(FADT, f)]))).expect("parse");
    let f = a.fadt.expect("FADT");
    for (port, gas) in [(0x100, f.pm1a_cnt), (0x104, f.pm1b_cnt)] {
        assert_eq!(
            gas,
            Some(acpi::Gas {
                space: acpi::Gas::SPACE_IO,
                bit_width: 16,
                bit_offset: 0,
                access: 2,
                address: port as u64,
            }),
        );
    }
}

#[test]
fn pm1_cnt_len_out_of_range_is_absent() {
    let f = fadt(276, 6, |v| {
        put32(v, 64, 0x100);
        put32(v, 68, 0x104);
        v[89] = 0xFF; // malformed PM1_CNT_LEN
    });
    let a = acpi::parse(RSDP, &mem(&image_with(&[(FADT, f)]))).expect("parse");
    let f = a.fadt.expect("FADT");
    assert_eq!(f.pm1a_cnt, None);
    assert_eq!(f.pm1b_cnt, None);
}

// -- S5 (src/acpi_s5.rs) ---------------------------------------------------

use super::acpi_s5::{find_s5, pm1_sleep_value};

/// The plain `Name(_S5_, Package(4){ByteConst 5, ByteConst 5, Zero, Zero})`
/// form: NameOp, bare name, PackageOp, PkgLength (1 byte: NumElements plus
/// four element bytes), NumElements, elements.
const S5_PLAIN: &[u8] = &[0x08, 0x5F, 0x53, 0x35, 0x5F, 0x12, 0x07, 0x04, 0x0A, 0x05, 0x0A, 0x05, 0x00, 0x00];

#[test]
fn s5_byte_constants() {
    assert_eq!(find_s5(S5_PLAIN), Some((5, 5)));
}

#[test]
fn s5_intel_pch_style() {
    // ByteConst 0x07 for both types.
    let aml = [0x08, 0x5F, 0x53, 0x35, 0x5F, 0x12, 0x07, 0x04, 0x0A, 0x07, 0x0A, 0x07, 0x00, 0x00];
    assert_eq!(find_s5(&aml), Some((7, 7)));
}

#[test]
fn s5_qemu_style_zeros() {
    // Package(4){Zero, Zero, Zero, Zero}.
    let aml = [0x08, 0x5F, 0x53, 0x35, 0x5F, 0x12, 0x05, 0x04, 0x00, 0x00, 0x00, 0x00];
    assert_eq!(find_s5(&aml), Some((0, 0)));
}

#[test]
fn s5_root_prefixed() {
    // Name(\_S5_, ...) with the 0x5C root prefix.
    let aml = [0x08, 0x5C, 0x5F, 0x53, 0x35, 0x5F, 0x12, 0x07, 0x04, 0x0A, 0x05, 0x0A, 0x03, 0x00, 0x00];
    assert_eq!(find_s5(&aml), Some((5, 3)));
}

#[test]
fn s5_word_and_dword_prefixes() {
    // WordConst 0x0006 and DWordConst 0x00000002: low 3 bits each.
    let aml = [
        0x08, 0x5F, 0x53, 0x35, 0x5F, 0x12, 0x0B, 0x04, 0x0B, 0x06, 0x00, 0x0C, 0x02, 0x00, 0x00,
        0x00,
    ];
    assert_eq!(find_s5(&aml), Some((6, 2)));
}

#[test]
fn s5_two_byte_pkg_length() {
    // PkgLength in two bytes: the lead byte's low nibble is the low one, so
    // 0x49 0x00 is nine, the package from the length to its last byte.
    let aml = [0x08, 0x5F, 0x53, 0x35, 0x5F, 0x12, 0x49, 0x00, 0x04, 0x0A, 0x05, 0x0A, 0x05, 0x00, 0x00];
    assert_eq!(find_s5(&aml), Some((5, 5)));
}

#[test]
fn s5_inside_a_longer_name_is_rejected() {
    // Name(XP_S5_, ...): the "_S5_" tail must not match; nothing else does.
    let aml = [0x08, 0x58, 0x50, 0x5F, 0x53, 0x35, 0x5F, 0x12, 0x07, 0x04, 0x0A, 0x05, 0x0A, 0x05, 0x00, 0x00];
    assert_eq!(find_s5(&aml), None);
}

#[test]
fn s5_inside_a_string_is_rejected() {
    // A quoted string whose content mentions _S5_, then the real definition.
    let mut aml = vec![0x0D, b'x', b'_', b'S', b'5', b'_', b'!', 0x00];
    aml.extend_from_slice(S5_PLAIN);
    assert_eq!(find_s5(&aml), Some((5, 5)));
    // ... and the string alone matches nothing.
    assert_eq!(find_s5(&aml[..aml.len() - S5_PLAIN.len()]), None);
}

#[test]
fn s5_is_found_behind_bytes_that_look_like_a_string() {
    // 0x0D starts a string in one place and is a length or a constant in
    // another, and so is every other byte: none may hide what follows it.
    for b in 0..=255u8 {
        let mut aml = vec![0x08, b'A', b'B', b'C', b'D', 0x0A, b, 0x0A, 0x07];
        aml.extend_from_slice(S5_PLAIN);
        assert_eq!(find_s5(&aml), Some((5, 5)), "behind {b:#x}");
    }
}

/// An AML table: `pad` bytes of nothing, then `aml`.
fn aml_table(sig: &str, pad: usize, aml: &[u8]) -> Vec<u8> {
    let len = 36 + pad + aml.len();
    let mut v = Vec::new();
    header(&mut v, sig, len as u32, 2);
    v.resize(36 + pad, 0xA3);
    v.extend_from_slice(aml);
    fix(&mut v, len);
    v
}

#[test]
fn s5_is_read_from_the_dsdt_or_an_ssdt() {
    // The DSDT is named by the FADT, not the root table, and a real one is
    // far longer than any other table.
    const DSDT: u64 = 0x2_0000;
    const SSDT: u64 = 0x8000;
    let f = || fadt(276, 6, |v| put32(v, 40, DSDT as u32));
    let place_dsdt = |img: &mut Vec<u8>, t: &[u8]| {
        img.resize(DSDT as usize + t.len(), 0);
        place(img, DSDT, t);
    };
    let mut img = image_with(&[(FADT, f())]);
    place_dsdt(&mut img, &aml_table("DSDT", 150_000, S5_PLAIN));
    assert_eq!(acpi::parse(RSDP, &mem(&img)).expect("parse").s5, Some((5, 5)));
    // Not in the DSDT: the first SSDT that has it.
    let ssdts = [(FADT, f()), (MADT, aml_table("SSDT", 9, &[])), (SSDT, aml_table("SSDT", 9, S5_PLAIN))];
    let mut img = image_with(&ssdts);
    place_dsdt(&mut img, &aml_table("DSDT", 100, &[]));
    assert_eq!(acpi::parse(RSDP, &mem(&img)).expect("parse").s5, Some((5, 5)));
    // Nowhere, or in a table whose checksum is wrong.
    let mut bad = aml_table("DSDT", 100, S5_PLAIN);
    bad[40] ^= 1;
    let mut img = image_with(&[(FADT, f())]);
    place_dsdt(&mut img, &bad);
    assert_eq!(acpi::parse(RSDP, &mem(&img)).expect("parse").s5, None);
}

/// The event blocks, the SMI command and the general purpose event blocks: the
/// X_ form wins, and a table without them gives none.
#[test]
fn fadt_reads_the_event_blocks() {
    let f = fadt(276, 6, |v| {
        put32(v, 48, 0xB2);
        v[52] = 0xF0;
        put32(v, 56, 0x1800);
        v[88] = 4;
        put32(v, 80, 0x1880);
        v[92] = 32;
        put32(v, 60, 0x0404);
        put_gas(v, 160, 0, 0x1804_0000);
    });
    let img = image_with(&[(FADT, f)]);
    let f = acpi::parse(RSDP, &mem(&img)).expect("parse").fadt.expect("FADT");
    assert_eq!((f.smi_cmd, f.acpi_enable, f.pm1_evt_len), (0xB2, 0xF0, 4));
    let a = f.pm1a_evt.expect("PM1a");
    assert_eq!((a.space, a.address), (acpi::Gas::SPACE_IO, 0x1800));
    let b = f.pm1b_evt.expect("PM1b");
    assert_eq!((b.space, b.address), (acpi::Gas::SPACE_MEMORY, 0x1804_0000));
    assert_eq!(f.gpe[0].map(|(g, n)| (g.address, n)), Some((0x1880, 32)));
    assert_eq!(f.gpe[1], None);
}

#[test]
fn s5_truncated_package_is_none() {
    // PkgLength claims more than the table holds.
    let aml = [0x08, 0x5F, 0x53, 0x35, 0x5F, 0x12, 0x07, 0x04, 0x0A, 0x05];
    assert_eq!(find_s5(&aml), None);
    // No elements at all: only NumElements survives.
    let aml = [0x08, 0x5F, 0x53, 0x35, 0x5F, 0x12, 0x01, 0x04];
    assert_eq!(find_s5(&aml), None);
}

#[test]
fn s5_name_not_followed_by_package_is_ignored() {
    // Name(_S5_, 0x05): a constant, not a package.
    let aml = [0x08, 0x5F, 0x53, 0x35, 0x5F, 0x0A, 0x05];
    assert_eq!(find_s5(&aml), None);
    // A real _S5 later in the table is still found.
    let mut full = aml.to_vec();
    full.extend_from_slice(S5_PLAIN);
    assert_eq!(find_s5(&full), Some((5, 5)));
}

#[test]
fn s5_empty_and_garbage_never_panic() {
    assert_eq!(find_s5(&[]), None);
    for len in 0..S5_PLAIN.len() {
        // Every truncation must be safe; before the two element constants
        // land (byte 12 of the table) nothing can be decoded yet.
        let _ = find_s5(&S5_PLAIN[..len]);
        if len < 12 {
            assert_eq!(find_s5(&S5_PLAIN[..len]), None, "len {len}");
        }
    }
    let _ = find_s5(&[0xFF; 200]);
}

#[test]
fn pm1_sleep_value_sets_and_preserves() {
    // SCI_EN (bit 0) and an arbitrary status bit (bit 1) survive; an old
    // SLP_TYP and a stale SLP_EN are replaced.
    let v = pm1_sleep_value(0x0003 | (5 << 10) | (1 << 13), 7);
    assert_eq!(v, 0x0003 | (7 << 10) | (1 << 13));
    // From a clean register.
    assert_eq!(pm1_sleep_value(0x0001, 0), 0x0001 | (1 << 13));
    // SLP_TYP over 7 keeps only its low 3 bits.
    assert_eq!(pm1_sleep_value(0, 0xFF), (7 << 10) | (1 << 13));
}

#[test]
fn a_firmware_sized_xsdt_is_read_and_its_late_tables_found() {
    // Real Intel firmware lists twenty to forty tables; the 5070's failed the
    // whole parse at the old limit of 16. Forty entries here, the table the
    // reader wants at index 37.
    let mut img = image();
    let mut list = vec![0x5000u64; 40];
    list[37] = DBGM;
    place(&mut img, XSDT, &xsdt(&list));
    place(&mut img, DBGM, &dummy("DBGM"));
    place(&mut img, RSDP, &rsdp(2, RSDT as u32, XSDT));
    let a = acpi::parse(RSDP, &mem(&img)).expect("a 40-entry XSDT must parse");
    assert_eq!(a.n_tables(), 40);
    assert!(a.find("DBGM", &mem(&img)).is_ok(), "a table listed past entry 16 is found");
}

#[test]
fn more_entries_than_kept_are_truncated_not_an_error() {
    let mut img = image();
    let mut list = vec![0x5000u64; 100];
    list[3] = DBGM;
    place(&mut img, XSDT, &xsdt(&list));
    place(&mut img, DBGM, &dummy("DBGM"));
    place(&mut img, RSDP, &rsdp(2, RSDT as u32, XSDT));
    let a = acpi::parse(RSDP, &mem(&img)).expect("an oversized XSDT still parses");
    assert_eq!(a.n_tables(), 64);
    assert!(a.find("DBGM", &mem(&img)).is_ok());
}
