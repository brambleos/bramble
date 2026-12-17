#![allow(dead_code)] // not wired into the kernel until the Wyse boot path arrives
use core::fmt::Write;
use core::sync::atomic::{AtomicU64, Ordering};

// ACPI table reader: RSDP (v0 and v2), the RSDT/XSDT walk, the MADT, FADT,
// HPET, MCFG and the decoded summary in `log_lines`.
//
// No allocation; every length and offset the firmware supplies is checked
// before use, so a malformed table is skipped or reported as an error value,
// never a panic, and a zero-length entry can never loop.
//
// All offsets and endianness per the ACPI 5.0/6.x specification.

/// How many RSDT/XSDT entries to keep. QEMU lists a handful of tables; real
/// Intel firmware lists twenty to forty (one SSDT per power, graphics and
/// thermal feature), and the Wyse 5070's Dell firmware failed the whole parse
/// at the old limit of 16 - no MADT, so no cores, no I/O APIC and no PCI
/// layout. Past this the first entries are kept and the rest counted, never
/// a failure: the tables this reader wants are listed early everywhere seen.
const MAX_TABLES: usize = 64;

/// A table may not declare more than this many bytes. Most are a page or two;
/// the DSDT, which holds the firmware's whole program, runs to a few hundred
/// kilobytes.
const MAX_TABLE: usize = 1 << 21;

/// Error values; nothing in this module panics on malformed input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// A signature this reader expects is not there.
    Signature,
    /// The 20-byte RSDP checksum is wrong.
    RsdpChecksum,
    /// The 36-byte extended RSDP checksum is wrong.
    ExtendedChecksum,
    /// A table header checksum is wrong.
    Checksum,
    /// A table declares an impossible length.
    Length,
    /// The memory reader ran out of memory.
    Truncated,
    /// The RSDT/XSDT lists more tables than fit here.
    Limit,
    /// The requested table is not in the RSDT/XSDT.
    NotFound,
}

/// The sum of bytes modulo 256; an ACPI checksum is this over the whole
/// table (or RSDP) and must be zero.
fn sum(b: &[u8]) -> u8 {
    b.iter().fold(0u8, |a, &c| a.wrapping_add(c))
}

fn le16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn le32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn le64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}

/// The RSDP, decoded and checksum-verified.
struct Rsdp {
    /// 0 for ACPI 1.0 (20-byte RSDP), 2+ for the 36-byte revision.
    revision: u8,
    /// RSDT physical address; always present.
    rsdt: u64,
    /// XSDT physical address; 0 when the RSDP is revision 0.
    xsdt: u64,
}

fn read_rsdp<'a>(addr: u64, mem: &dyn Fn(u64, usize) -> Option<&'a [u8]>) -> Result<Rsdp, Error> {
    let p = mem(addr, 20).ok_or(Error::Truncated)?;
    if &p[0..8] != b"RSD PTR " {
        return Err(Error::Signature);
    }
    // Checksum at 8: the sum of bytes 0..20 must be zero.
    if sum(&p[0..20]) != 0 {
        return Err(Error::RsdpChecksum);
    }
    let revision = p[15];
    let rsdt = le32(p, 16) as u64;
    if revision < 2 {
        return Ok(Rsdp { revision, rsdt, xsdt: 0 });
    }
    // Revision 2+ is 36 bytes: length, XSDT address, extended checksum.
    let p = mem(addr, 36).ok_or(Error::Truncated)?;
    if le32(p, 20) as usize != 36 {
        return Err(Error::Length);
    }
    // Extended checksum at 32: the sum of bytes 0..36 must be zero.
    if sum(&p[0..36]) != 0 {
        return Err(Error::ExtendedChecksum);
    }
    Ok(Rsdp { revision, rsdt, xsdt: le64(p, 24) })
}

/// The RSDT or XSDT: its header plus the physical address list it carries.
fn read_list<'a>(
    addr: u64,
    expected: &str,
    stride: usize,
    mem: &dyn Fn(u64, usize) -> Option<&'a [u8]>,
) -> Result<([u64; MAX_TABLES], usize), Error> {
    let h = mem(addr, 36).ok_or(Error::Truncated)?;
    if &h[0..4] != expected.as_bytes() {
        return Err(Error::Signature);
    }
    let len = le32(h, 4) as usize;
    // The address list must be a whole number of entries and a sane size.
    if len < 36 || !(len - 36).is_multiple_of(stride) || len > MAX_TABLE {
        return Err(Error::Length);
    }
    let body = mem(addr, len).ok_or(Error::Truncated)?;
    if sum(body) != 0 {
        return Err(Error::Checksum);
    }
    // More entries than fit: keep the first MAX_TABLES rather than failing.
    let n = ((len - 36) / stride).min(MAX_TABLES);
    let mut tables = [0u64; MAX_TABLES];
    for (i, addr) in tables[..n].iter_mut().enumerate() {
        let off = 36 + i * stride;
        *addr = if stride == 4 {
            le32(body, off) as u64
        } else {
            le64(body, off)
        };
    }
    Ok((tables, n))
}

/// How many MCFG segment allocations to keep.
pub const MAX_SEGMENTS: usize = 8;

/// The decoded ACPI tables: the RSDT/XSDT address list and the parsed MADT,
/// FADT, HPET and MCFG. A missing or corrupt table leaves its field at the
/// empty value (or zero entries) and never fails the whole parse.
#[derive(Debug, PartialEq)]
pub struct Acpi {
    tables: [u64; MAX_TABLES],
    n_tables: usize,
    /// The decoded MADT; empty if the firmware has no valid "APIC" table.
    pub madt: Madt,
    /// The decoded FADT, or None if the firmware has no valid "FACP".
    pub fadt: Option<Fadt>,
    /// The sleep types that switch the machine off, for PM1a and PM1b, from
    /// `\_S5` in the DSDT or the first SSDT that has it. Read here because the
    /// tables' memory is only certain to be intact while the machine starts.
    pub s5: Option<(u8, u8)>,
    /// The decoded HPET, or None if there is no valid "HPET" table.
    pub hpet: Option<Hpet>,
    /// The MCFG PCI host-bridge segment allocations, in table order.
    pub mcfg: [Segment; MAX_SEGMENTS],
    pub n_mcfg: usize,
    /// The decoded DMAR (Intel VT-d) table, or None when the firmware has no
    /// "DMAR". Decoded during the parse pass, with the hardware's own state read
    /// there, so no caller ever has to touch a firmware-named address later:
    /// `crate::pci` is the consumer, and it decides from this whether a plain
    /// local APIC message can be delivered at all.
    pub dmar: Option<Dmar>,
}

impl Acpi {
    /// How many table addresses the RSDT/XSDT listed.
    pub fn n_tables(&self) -> usize {
        self.n_tables
    }

    /// Find the first table with this four-letter signature, validating the
    /// header and checksum of each candidate; a bad table is skipped, not a
    /// fault. Returns the whole table, header included.
    pub fn find<'a>(
        &self,
        signature: &str,
        mem: &dyn Fn(u64, usize) -> Option<&'a [u8]>,
    ) -> Result<&'a [u8], Error> {
        self.tables[..self.n_tables].iter().find_map(|&addr| table_at(addr, signature, mem)).ok_or(Error::NotFound)
    }
}

/// The table at `addr`, header included, when it is there, carries this
/// signature and its checksum holds.
fn table_at<'a>(addr: u64, signature: &str, mem: &dyn Fn(u64, usize) -> Option<&'a [u8]>) -> Option<&'a [u8]> {
    if addr == 0 {
        return None;
    }
    let h = mem(addr, 36)?;
    let len = le32(h, 4) as usize;
    if &h[0..4] != signature.as_bytes() || !(36..=MAX_TABLE).contains(&len) {
        return None;
    }
    mem(addr, len).filter(|body| sum(body) == 0)
}

/// Parse the ACPI tables from the RSDP at `rsdp_addr`, reading memory through
/// `mem` (identity-mapped physical memory in the kernel, a byte buffer in
/// host tests). A missing or bad RSDT/XSDT is an error; a missing MADT is not
/// (a PIC-only board), it just leaves `Acpi::madt` empty.
pub fn parse<'a>(
    rsdp_addr: u64,
    mem: &dyn Fn(u64, usize) -> Option<&'a [u8]>,
) -> Result<Acpi, Error> {
    let r = read_rsdp(rsdp_addr, mem)?;
    // Prefer the 64-bit XSDT when the firmware offers one.
    let (addr, expected, stride) = if r.revision >= 2 && r.xsdt != 0 {
        (r.xsdt, "XSDT", 8)
    } else {
        (r.rsdt, "RSDT", 4)
    };
    let (tables, n_tables) = read_list(addr, expected, stride, mem)?;
    let mut acpi = Acpi {
        tables,
        n_tables,
        madt: Madt::default(),
        fadt: None,
        s5: None,
        hpet: None,
        mcfg: [Segment::default(); MAX_SEGMENTS],
        n_mcfg: 0,
        dmar: None,
    };
    if let Ok(m) = acpi.find("APIC", mem) {
        acpi.madt = parse_madt(m);
    }
    if let Ok(f) = acpi.find("FACP", mem) {
        let f = parse_fadt(f);
        let dsdt = table_at(f.dsdt, "DSDT", mem);
        let ssdts = tables[..n_tables].iter().filter_map(|&addr| table_at(addr, "SSDT", mem));
        acpi.s5 = dsdt.into_iter().chain(ssdts).find_map(|t| crate::acpi_s5::find_s5(&t[36..]));
        acpi.fadt = Some(f);
    }
    if let Ok(h) = acpi.find("HPET", mem) {
        acpi.hpet = parse_hpet(h);
    }
    if let Ok(s) = acpi.find("MCFG", mem) {
        (acpi.mcfg, acpi.n_mcfg) = parse_mcfg(s);
    }
    if let Ok(d) = acpi.find("DMAR", mem) {
        acpi.dmar = parse_dmar(d, mem);
    }
    Ok(acpi)
}

/// Read a slice of identity-mapped physical memory. `None` when the address
/// is null, the length is zero, or the range overflows the 64-bit address
/// space. Only safe once the UEFI identity map covers every physical page.
fn phys_read(addr: u64, len: usize) -> Option<&'static [u8]> {
    if addr == 0 || len == 0 || addr > u64::MAX - len as u64 {
        return None;
    }
    unsafe { Some(core::slice::from_raw_parts(addr as *const u8, len)) }
}

/// `parse` over identity-mapped physical memory. Only safe once the UEFI
/// identity map covers every physical page.
pub unsafe fn parse_phys(rsdp_addr: u64) -> Result<Acpi, Error> {
    parse(rsdp_addr, &phys_read)
}

/// The RSDP physical address, set once at boot and read by the `acpi` command
/// at run time. Zero means the machine has no usable RSDP. Held in an atomic
/// because it is written by the boot core and read later by the shell's core;
/// no lock is needed, and nothing is spent until the command reads it.
static RSDP: AtomicU64 = AtomicU64::new(0);

/// Record the RSDP address at boot so the `acpi` command can re-walk the
/// tables later, without keeping any parsed table alive.
pub fn store_rsdp(addr: u64) {
    RSDP.store(addr, Ordering::Relaxed);
}

/// The recorded RSDP address, or zero when the machine has no ACPI.
pub fn rsdp() -> u64 {
    RSDP.load(Ordering::Relaxed)
}

/// One ACPI table as the `acpi` command finds it at run time: its physical
/// address, its four-letter signature and its declared length.
#[derive(Clone, Copy, Debug)]
pub struct TableRef {
    pub addr: u64,
    pub sig: [u8; 4],
    pub len: u32,
}

/// Validate one table at `addr`: its four-letter signature must match `sig`,
/// its declared length must be possible, and (unless `need_checksum` is false)
/// its checksum must still hold. The FACS is mutable at run time (its Global
/// Lock moves under us), so it is checked without its checksum. Returns the
/// table's address, signature and length when it is sound.
fn table_ref(addr: u64, sig: &[u8; 4], need_checksum: bool) -> Option<TableRef> {
    if addr == 0 {
        return None;
    }
    let h = phys_read(addr, 36)?;
    if &h[0..4] != sig {
        return None;
    }
    let len = le32(h, 4) as usize;
    if !(36..=MAX_TABLE).contains(&len) {
        return None;
    }
    let body = phys_read(addr, len)?;
    if need_checksum && sum(body) != 0 {
        return None;
    }
    Some(TableRef {
        addr,
        sig: [h[0], h[1], h[2], h[3]],
        len: len as u32,
    })
}

/// Re-walk the RSDT/XSDT from the recorded RSDP at run time and list every
/// table, with its signature and length, in namespace order: the DSDT first
/// (it is never in the RSDT/XSDT - the FACP points to it), then the tables in
/// the list (the SSDTs among them), then the FACS when the FACP names it. A
/// table whose header cannot be read, whose declared length is impossible, or
/// whose checksum no longer holds is skipped, not a failure: `acpi save` must
/// work even when some table has gone. An error means the RSDP itself, or the
/// list it points at, is unreadable.
pub fn table_list() -> Result<alloc::vec::Vec<TableRef>, Error> {
    let rsdp_addr = RSDP.load(Ordering::Relaxed);
    if rsdp_addr == 0 {
        return Err(Error::NotFound);
    }
    let r = read_rsdp(rsdp_addr, &phys_read)?;
    let (addr, expected, stride) = if r.revision >= 2 && r.xsdt != 0 {
        (r.xsdt, "XSDT", 8)
    } else {
        (r.rsdt, "RSDT", 4)
    };
    let (tables, n) = read_list(addr, expected, stride, &phys_read)?;
    let mut out = alloc::vec::Vec::new();
    // The DSDT and the FACS come from the FACP's pointers, not the list; the
    // DSDT first, because the namespace loads it before every table in the
    // list. The FACS is added at the end (it is not part of the namespace).
    let mut facs = None;
    for &taddr in tables[..n].iter() {
        if taddr == 0 {
            continue;
        }
        let Some(h) = phys_read(taddr, 36) else {
            continue;
        };
        if &h[0..4] != b"FACP" {
            continue;
        }
        let len = le32(h, 4) as usize;
        if !(36..=MAX_TABLE).contains(&len) {
            continue;
        }
        if let Some(body) = phys_read(taddr, len) {
            let f = parse_fadt(body);
            if let Some(d) = table_ref(f.dsdt, b"DSDT", true) {
                out.push(d);
            }
            facs = table_ref(f.facs, b"FACS", false);
        }
        break;
    }
    for &taddr in tables[..n].iter() {
        if taddr == 0 {
            continue;
        }
        let Some(h) = phys_read(taddr, 36) else {
            continue;
        };
        let len = le32(h, 4) as usize;
        if !(36..=MAX_TABLE).contains(&len) {
            continue;
        }
        let Some(body) = phys_read(taddr, len) else {
            continue;
        };
        if sum(body) != 0 {
            continue;
        }
        out.push(TableRef {
            addr: taddr,
            sig: [h[0], h[1], h[2], h[3]],
            len: len as u32,
        });
    }
    if let Some(f) = facs {
        out.push(f);
    }
    Ok(out)
}

/// The raw bytes of the table at `addr`, length `len`, read from the identity
/// map. `None` when the table is no longer readable at its original address.
pub fn table_bytes(addr: u64, len: u32) -> Option<alloc::vec::Vec<u8>> {
    let body = phys_read(addr, len as usize)?;
    Some(body.to_vec())
}


/// A Generic Address Structure: how to reach one register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gas {
    /// Address space: 0 system memory, 1 system I/O, 2 PCI config; any other
    /// value is kept raw for the caller to decide.
    pub space: u8,
    /// Width of the register in bits.
    pub bit_width: u8,
    /// Bit offset of the register within its address.
    pub bit_offset: u8,
    /// Access size: 0 undefined, 1 byte, 2 word, 3 dword, 4 qword.
    pub access: u8,
    /// The register address.
    pub address: u64,
}

impl Gas {
    /// The GAS address space is system memory.
    pub const SPACE_MEMORY: u8 = 0;
    /// The GAS address space is system I/O.
    pub const SPACE_IO: u8 = 1;
    /// The GAS address space is PCI configuration.
    pub const SPACE_PCI: u8 = 2;

    /// Decode the 12-byte structure at `off`; `b` must cover `off..off+12`
    /// (callers inside this module always check that first).
    pub fn at(b: &[u8], off: usize) -> Gas {
        Gas {
            space: b[off],
            bit_width: b[off + 1],
            bit_offset: b[off + 2],
            access: b[off + 3],
            address: le64(b, off + 4),
        }
    }
}

/// How many processor entries the MADT keeps.
pub const MAX_PROCS: usize = 64;
/// How many I/O APICs the MADT keeps.
pub const MAX_IOAPICS: usize = 8;
/// How many interrupt source overrides the MADT keeps.
pub const MAX_OVERRIDES: usize = 24;
/// How many local APIC NMI entries the MADT keeps.
pub const MAX_NMIS: usize = 8;

/// One processor entry in the MADT (local APIC or x2APIC).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Proc {
    /// The ACPI processor UID.
    pub uid: u32,
    /// The APIC id (8-bit for a local APIC, 32-bit for x2APIC).
    pub id: u32,
    /// Enabled (flags bit 0).
    pub enabled: bool,
    /// Online capable (flags bit 1).
    pub online: bool,
    /// An x2APIC entry rather than a local APIC one.
    pub x2: bool,
}

impl Proc {
    /// A usable core is enabled. An online-capable-only core is a hot-plug
    /// slot (QEMU marks empty slots this way); starting it would only cost
    /// a start-up timeout, so it is left out of the kernel's boot CPU set.
    pub fn usable(&self) -> bool {
        self.enabled
    }
}

/// An I/O APIC in the MADT.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IoApic {
    /// The I/O APIC id.
    pub id: u8,
    /// The base address of the I/O APIC's registers.
    pub address: u32,
    /// The GSI number of its first interrupt line.
    pub gsi_base: u32,
}

/// An interrupt source override in the MADT.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Override {
    /// The bus; 0 is the ISA bus.
    pub bus: u8,
    /// The interrupting IRQ number.
    pub irq: u8,
    /// The GSI the interrupt is mapped to.
    pub gsi: u32,
    /// Polarity (bits 1:0) and trigger (bits 3:2), raw from the table.
    pub flags: u16,
}

/// A local APIC (or x2APIC) NMI entry in the MADT.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Nmi {
    /// The processor UID, or 0xFFFF for all of them.
    pub uid: u32,
    /// Polarity (bits 1:0) and trigger (bits 3:2), raw from the table.
    pub flags: u16,
    /// The LINT input, 0 or 1.
    pub lint: u8,
}

/// The decoded MADT ("APIC"), with fixed capacities.
#[derive(Debug, PartialEq)]
pub struct Madt {
    /// The local APIC base address, after any address override.
    pub local: u64,
    /// PCAT_COMPAT: dual 8259s are present.
    pub pic: bool,
    pub procs: [Proc; MAX_PROCS],
    pub n_proc: usize,
    pub ioapics: [IoApic; MAX_IOAPICS],
    pub n_ioapic: usize,
    pub overrides: [Override; MAX_OVERRIDES],
    pub n_override: usize,
    pub nmis: [Nmi; MAX_NMIS],
    pub n_nmi: usize,
}

impl Default for Madt {
    fn default() -> Self {
        Madt {
            local: 0,
            pic: false,
            procs: [Proc::default(); MAX_PROCS],
            n_proc: 0,
            ioapics: [IoApic::default(); MAX_IOAPICS],
            n_ioapic: 0,
            overrides: [Override::default(); MAX_OVERRIDES],
            n_override: 0,
            nmis: [Nmi::default(); MAX_NMIS],
            n_nmi: 0,
        }
    }
}

/// One remapping unit as the DMAR table describes it, plus the state read from
/// the hardware itself. `scale`/`addr_width` are not kept: nothing asks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Dmar {
    /// Where the unit's registers are.
    pub base: u64,
    /// Global status bit 31 (RTES): the remapping tables are live, so a message
    /// that is not translated by the IOMMU is dropped. Firmware usually leaves
    /// VT-d off in the BIOS setup; a board that does not must be known before a
    /// driver programs a plain local APIC message.
    pub enabled: bool,
}

/// Decode the DMAR table's DRHD substructures. The register base is read through
/// `mem` like any other firmware data, which is the point: the caller is still
/// under whatever map the firmware left, and after the kernel's own page tables
/// are up a firmware-named address may not be reachable at all.
fn parse_dmar<'a>(t: &'a [u8], mem: &dyn Fn(u64, usize) -> Option<&'a [u8]>) -> Option<Dmar> {
    // The substructures start at byte 48: 2-byte type, 2 reserved, 2-byte
    // length, and for a DRHD (type 0) the register base as a qword at byte 16.
    let mut at = 48;
    while at + 16 <= t.len() {
        let kind = le16(t, at);
        let len = le16(t, at + 4) as usize;
        if len < 16 || at + len > t.len() {
            return None; // a broken length stops the walk rather than trusts it
        }
        if kind == 0 {
            let base = le64(t, at + 16);
            if base == 0 || base & 0xFFF != 0 || base >= 1 << 48 {
                return None;
            }
            let global = base.checked_add(0x34).and_then(|a| mem(a, 4));
            let enabled = global.map(|w| le32(w, 0) & (1 << 31) != 0).unwrap_or(false);
            return Some(Dmar { base, enabled }); // one unit is enough to answer
        }
        at += len;
    }
    None
}

/// Decode the MADT table; `find` has already validated its header and
/// checksum. Unknown entry types are skipped by their own length; a known
/// type with a short length, or an entry running past the table, stops the
/// walk (everything before it has been taken).
fn parse_madt(t: &[u8]) -> Madt {
    let mut m = Madt::default();
    if t.len() < 44 {
        return m; // shorter than header plus the two fixed fields
    }
    m.local = le32(t, 36) as u64;
    m.pic = le32(t, 40) & 1 != 0;
    // Entries start at 44: type u8, length u8, then the payload.
    let mut off = 44;
    while off + 2 <= t.len() {
        let kind = t[off];
        let len = t[off + 1] as usize;
        if len < 2 {
            break; // a zero-length entry would loop forever; stop
        }
        let end = off + len;
        if end > t.len() {
            break; // the entry runs past the table; stop
        }
        let known = match kind {
            0 => 8, // Processor Local APIC
            1 => 12, // I/O APIC
            2 => 10, // Interrupt Source Override
            4 => 6, // Local APIC NMI
            5 => 12, // Local APIC Address Override
            9 => 16, // Processor Local x2APIC
            10 => 12, // Local x2APIC NMI
            _ => 0, // unknown type: skip it by its length
        };
        if known != 0 && len >= known {
            // The capacity guards are on the arms, not in the bodies, so a
            // full array just stops collecting further entries of that kind.
            match kind {
                0 if m.n_proc < MAX_PROCS => {
                    let flags = le32(t, off + 4);
                    m.procs[m.n_proc] = Proc {
                        uid: t[off + 2] as u32,
                        id: t[off + 3] as u32,
                        enabled: flags & 1 != 0,
                        online: flags & 2 != 0,
                        x2: false,
                    };
                    m.n_proc += 1;
                }
                1 if m.n_ioapic < MAX_IOAPICS => {
                    m.ioapics[m.n_ioapic] = IoApic {
                        id: t[off + 2],
                        address: le32(t, off + 4),
                        gsi_base: le32(t, off + 8),
                    };
                    m.n_ioapic += 1;
                }
                2 if m.n_override < MAX_OVERRIDES => {
                    m.overrides[m.n_override] = Override {
                        bus: t[off + 2],
                        irq: t[off + 3],
                        gsi: le32(t, off + 4),
                        flags: le16(t, off + 8),
                    };
                    m.n_override += 1;
                }
                4 if m.n_nmi < MAX_NMIS => {
                    m.nmis[m.n_nmi] = Nmi {
                        uid: t[off + 2] as u32,
                        flags: le16(t, off + 3),
                        lint: t[off + 5],
                    };
                    m.n_nmi += 1;
                }
                5 => m.local = le64(t, off + 4),
                9 if m.n_proc < MAX_PROCS => {
                    let flags = le32(t, off + 8);
                    m.procs[m.n_proc] = Proc {
                        uid: le32(t, off + 12),
                        id: le32(t, off + 4),
                        enabled: flags & 1 != 0,
                        online: flags & 2 != 0,
                        x2: true,
                    };
                    m.n_proc += 1;
                }
                10 if m.n_nmi < MAX_NMIS => {
                    m.nmis[m.n_nmi] = Nmi {
                        uid: le32(t, off + 4),
                        flags: le16(t, off + 2),
                        lint: t[off + 8],
                    };
                    m.n_nmi += 1;
                }
                _ => {}
            }
        }
        off = end;
    }
    m
}

/// The decoded FADT ("FACP"). The optional fields are None when the table
/// is too short to cover them, the field is zero, or (for the reset
/// register) the firmware did not advertise RESET_REG_SUP.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fadt {
    /// The SCI interrupt number.
    pub sci: u16,
    /// The SMI command port, and the value that asks the firmware for ACPI
    /// mode there. Zero in either means the machine is always in ACPI mode.
    pub smi_cmd: u32,
    pub acpi_enable: u8,
    /// The PM1a/PM1b event blocks and their length in bytes: a status half,
    /// then an enable half.
    pub pm1a_evt: Option<Gas>,
    pub pm1b_evt: Option<Gas>,
    pub pm1_evt_len: u8,
    /// The two general purpose event blocks and their lengths in bytes, laid
    /// out the same way.
    pub gpe: [Option<(Gas, u8)>; 2],
    /// The PM timer register; the 64-bit X_ GAS wins over the 32-bit port.
    pub pm_timer: Option<Gas>,
    /// Flags bit 8: the PM timer is 32-bit, not 24-bit.
    pub pm_timer_32bit: bool,
    /// The PM1a control/status block; X_ preferred over the port.
    pub pm1a_cnt: Option<Gas>,
    /// The PM1b control/status block; X_ preferred over the port.
    pub pm1b_cnt: Option<Gas>,
    /// The ACPI reset register and the value to write to it.
    pub reset: Option<(Gas, u8)>,
    /// The CMOS RAM index of the RTC century register (e.g. 0x32); None
    /// when the field is zero.
    pub century_index: Option<u8>,
    /// IAPC_BOOT_ARCH bit 0: legacy devices are present.
    pub legacy_devices: bool,
    /// IAPC_BOOT_ARCH bit 1: an 8042 (PS/2) controller is present.
    pub has_8042: bool,
    /// IAPC_BOOT_ARCH bit 2: the VGA is not present.
    pub vga_absent: bool,
    /// IAPC_BOOT_ARCH bit 3: MSI is not supported.
    pub msi_unsupported: bool,
    /// IAPC_BOOT_ARCH bit 5: the CMOS RTC is not present.
    pub cmos_rtc_absent: bool,
    /// Flags bit 20: hardware-reduced ACPI.
    pub hw_reduced: bool,
    /// The DSDT address; X_DSDT preferred over DSDT.
    pub dsdt: u64,
    /// The FACS address; X_FIRMWARE_CTRL preferred over FIRMWARE_CTRL. Zero
    /// when the firmware names no FACS (legal for hardware-reduced ACPI).
    pub facs: u64,
}

/// An event block's base: the 64-bit X_ register where the table has one, else
/// the 32-bit port. Callers add their own offsets, so only the address space
/// and the address mean anything here.
fn event_block(t: &[u8], x_off: usize, port_off: usize) -> Option<Gas> {
    if t.len() >= x_off + 12 && Gas::at(t, x_off).address != 0 {
        return Some(Gas::at(t, x_off));
    }
    let port = if t.len() >= port_off + 4 { le32(t, port_off) } else { 0 };
    (port != 0).then_some(Gas { space: Gas::SPACE_IO, bit_width: 16, bit_offset: 0, access: 2, address: port as u64 })
}

/// Decode the FADT; `find` has already validated its header and checksum.
/// A revision 1 FADT is 116 bytes and has no reset register or X_ fields, so
/// each field is read only if the declared length covers it. The 32-bit
/// ports become system-I/O GASes; the PM timer must be 4 bytes (PM_TMR_LEN,
/// in bytes, offset 91) or it is treated as absent, and the PM1 counters
/// take their width from PM1_CNT_LEN (in bytes, offset 89).
fn parse_fadt(t: &[u8]) -> Fadt {
    let covers = |off: usize, n: usize| t.len() >= off + n;
    let flags = if covers(112, 4) { le32(t, 112) } else { 0 };
    let iapc = if covers(109, 2) { le16(t, 109) } else { 0 };
    let mut f = Fadt {
        sci: if covers(46, 2) { le16(t, 46) } else { 0 },
        smi_cmd: if covers(48, 4) { le32(t, 48) } else { 0 },
        acpi_enable: if covers(52, 1) { t[52] } else { 0 },
        pm1a_evt: event_block(t, 148, 56),
        pm1b_evt: event_block(t, 160, 60),
        pm1_evt_len: if covers(88, 1) { t[88] } else { 0 },
        gpe: [(220, 80, 92), (232, 84, 93)].map(|(x, port, len)| event_block(t, x, port).filter(|_| covers(len, 1)).map(|g| (g, t[len]))),
        pm_timer: None,
        pm_timer_32bit: flags & (1 << 8) != 0,
        pm1a_cnt: None,
        pm1b_cnt: None,
        reset: None,
        century_index: if covers(108, 1) && t[108] != 0 {
            Some(t[108])
        } else {
            None
        },
        legacy_devices: iapc & 1 != 0,
        has_8042: iapc & 2 != 0,
        vga_absent: iapc & 4 != 0,
        msi_unsupported: iapc & 8 != 0,
        cmos_rtc_absent: iapc & 0x20 != 0,
        hw_reduced: flags & (1 << 20) != 0,
        dsdt: if covers(40, 4) { le32(t, 40) as u64 } else { 0 },
        // FIRMWARE_CTRL is at byte 36; X_FIRMWARE_CTRL at byte 132.
        facs: if covers(132, 8) && le64(t, 132) != 0 {
            le64(t, 132)
        } else if covers(36, 4) {
            le32(t, 36) as u64
        } else {
            0
        },
    };
    // X_DSDT wins over DSDT when present and non-zero.
    if covers(140, 8) && le64(t, 140) != 0 {
        f.dsdt = le64(t, 140);
    }
    // The PM timer: the 64-bit X_ register wins over the 32-bit port. The
    // port is 4 bytes per the spec (PM_TMR_LEN, in bytes, offset 91); any
    // other value means the block is absent. The register is always 32
    // bits wide with a dword access; the 24-vs-32-bit counter is the
    // TMR_VAL_EXT flag, not the length.
    if covers(208, 12) && Gas::at(t, 208).address != 0 {
        f.pm_timer = Some(Gas::at(t, 208));
    } else if covers(76, 4) && covers(91, 1) && t[91] == 4 {
        let p = le32(t, 76);
        if p != 0 {
            f.pm_timer = Some(Gas {
                space: Gas::SPACE_IO,
                bit_width: 32,
                bit_offset: 0,
                access: 3,
                address: p as u64,
            });
        }
    }
    // The PM1a/PM1b counters: X_ wins, else the 32-bit port as a
    // system-I/O GAS. Both widths come from PM1_CNT_LEN (in bytes, offset
    // 89, normally 2): 16 bits with a word access.
    for (x_off, port_off, slot) in [
        (172, 64, &mut f.pm1a_cnt),
        (184, 68, &mut f.pm1b_cnt),
    ] {
        if covers(x_off, 12) && Gas::at(t, x_off).address != 0 {
            *slot = Some(Gas::at(t, x_off));
        } else if covers(port_off, 4) {
            let p = le32(t, port_off);
            if p != 0 {
                let len = if covers(89, 1) { t[89] } else { 2 }; // bytes
                // PM1_CNT_LEN is 1 to 4 bytes (normally 2); anything else
                // means the block is absent, and the range keeps the width
                // from ever overflowing u8 arithmetic.
                if let 1..=4 = len {
                    let width = len * 8;
                    *slot = Some(Gas {
                        space: Gas::SPACE_IO,
                        bit_width: width,
                        bit_offset: 0,
                        access: if width <= 8 {
                            1
                        } else if width <= 16 {
                            2
                        } else {
                            3
                        },
                        address: p as u64,
                    });
                }
            }
        }
    }
    // The reset register: valid only when advertised and covered (offset 129).
    if flags & (1 << 10) != 0 && covers(128, 1) {
        f.reset = Some((Gas::at(t, 116), t[128]));
    }
    f
}

/// The decoded HPET ("HPET").
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hpet {
    /// The base address of the event timer block.
    pub base: Gas,
    /// The number of comparator registers.
    pub comparators: u8,
    /// A 64-bit main counter, not 32-bit.
    pub counter_64bit: bool,
    /// The minimum timer tick in nanoseconds.
    pub min_tick: u16,
    /// This HPET's number on the board.
    pub number: u8,
}

/// Decode the HPET; `find` has already validated the header and checksum.
/// The layout is fixed at 56 bytes: a shorter table is corrupt, so None.
fn parse_hpet(t: &[u8]) -> Option<Hpet> {
    if t.len() < 56 {
        return None;
    }
    let id = le32(t, 36); // bits 12:8 comparators-1, bit 13 64-bit, 31:16 PCI vendor
    Some(Hpet {
        base: Gas::at(t, 40),
        comparators: (((id >> 8) & 0x1F) + 1) as u8,
        counter_64bit: id & (1 << 13) != 0,
        min_tick: le16(t, 53),
        number: t[52],
    })
}

/// One PCI host-bridge segment allocation from the MCFG.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Segment {
    /// The base address of the PCI configuration space.
    pub base: u64,
    /// The PCI segment number.
    pub segment: u16,
    /// The first bus in the range.
    pub start_bus: u8,
    /// The last bus in the range.
    pub end_bus: u8,
}

/// Decode the MCFG: a 36-byte header, 8 reserved bytes, then 16-byte
/// segment allocations. A partial trailing allocation is ignored; at most
/// `MAX_SEGMENTS` are kept.
fn parse_mcfg(t: &[u8]) -> ([Segment; MAX_SEGMENTS], usize) {
    let mut segs = [Segment::default(); MAX_SEGMENTS];
    let mut n = 0;
    let mut off = 44;
    while n < MAX_SEGMENTS && off + 16 <= t.len() {
        segs[n].base = le64(t, off);
        segs[n].segment = le16(t, off + 8);
        segs[n].start_bus = t[off + 10];
        segs[n].end_bus = t[off + 11];
        n += 1;
        off += 16;
    }
    (segs, n)
}

/// A stack buffer that writes through `core::fmt::Write`; a line that does
/// not fit is dropped whole rather than truncated (it is ASCII, so a size
/// check is a full check).
struct W {
    buf: [u8; 256],
    n: usize,
}

impl W {
    fn new() -> Self {
        W { buf: [0; 256], n: 0 }
    }
    /// Hand the line formatted so far to `out` and clear the buffer.
    fn take(&mut self, out: &mut dyn FnMut(&str)) {
        let s = core::str::from_utf8(&self.buf[..self.n]).expect("only ASCII is written");
        out(s);
        self.n = 0;
    }
}

impl core::fmt::Write for W {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let b = s.as_bytes();
        if b.len() > self.buf.len() - self.n {
            return Err(core::fmt::Error);
        }
        self.buf[self.n..self.n + b.len()].copy_from_slice(b);
        self.n += b.len();
        Ok(())
    }
}

impl Acpi {
    /// Describe the decoded tables, one line per fact, in the order
    /// processors, I/O APICs, HPET, PM timer, PCI config space (one line per
    /// MCFG segment). A table that is missing, or that lacks a specific
    /// field, prints its "no ..." line in its place. Lines carry no
    /// trailing newline; a line that overflows the 256-byte buffer is
    /// dropped. GASes in system memory print "memory 0x...", I/O ones
    /// "port 0x...".
    pub fn log_lines(&self, out: &mut dyn FnMut(&str)) {
        let mut w = W::new();
        let m = &self.madt;
        if m.n_proc > 0 {
            let n = (0..m.n_proc).filter(|&i| m.procs[i].usable()).count();
            core::write!(w, "acpi: {} cores (local APIC ids", n).ok();
            for p in m.procs.iter().take(m.n_proc) {
                if p.usable() {
                    core::write!(w, " {}", p.id).ok();
                }
            }
            core::write!(w, "), local APIC 0x{:X}", m.local).ok();
            w.take(out);
        } else {
            core::write!(w, "acpi: no processors").ok();
            w.take(out);
        }
        if m.n_ioapic > 0 {
            for a in m.ioapics.iter().take(m.n_ioapic) {
                core::write!(
                    w,
                    "acpi: I/O APIC {} at 0x{:X}, GSI base {}",
                    a.id,
                    a.address,
                    a.gsi_base,
                )
                .ok();
                w.take(out);
            }
        } else {
            core::write!(w, "acpi: no I/O APICs").ok();
            w.take(out);
        }
        match self.hpet {
            Some(h) => {
                core::write!(
                    w,
                    "acpi: HPET at 0x{:X}, {} comparators, {}-bit",
                    h.base.address,
                    h.comparators,
                    if h.counter_64bit { 64 } else { 32 },
                )
                .ok();
                w.take(out);
            }
            None => {
                core::write!(w, "acpi: no HPET").ok();
                w.take(out);
            }
        }
        match self.fadt {
            Some(ref f) if f.pm_timer.is_some() => {
                let g = f.pm_timer.expect("checked above");
                let space = if g.space == Gas::SPACE_IO { "port" } else { "memory" };
                core::write!(
                    w,
                    "acpi: PM timer at {} 0x{:X}, {}-bit",
                    space,
                    g.address,
                    if f.pm_timer_32bit { 32 } else { 24 },
                )
                .ok();
                if let Some((r, v)) = f.reset {
                    let rs = if r.space == Gas::SPACE_IO { "port" } else { "memory" };
                    core::write!(
                        w,
                        "; reset register {} 0x{:X} value 0x{:X}",
                        rs,
                        r.address,
                        v,
                    )
                    .ok();
                }
                w.take(out);
            }
            _ => {
                core::write!(w, "acpi: no PM timer").ok();
                w.take(out);
            }
        }
        if self.n_mcfg > 0 {
            for s in self.mcfg.iter().take(self.n_mcfg) {
                core::write!(
                    w,
                    "acpi: PCI config space 0x{:X}, segment {}, buses {}-{}",
                    s.base,
                    s.segment,
                    s.start_bus,
                    s.end_bus,
                )
                .ok();
                w.take(out);
            }
        } else {
            core::write!(w, "acpi: no PCI config space").ok();
            w.take(out);
        }
    }
}

