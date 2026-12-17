//! ACPI S5 soft-off: the `\_S5` sleep-state package and the two PM1 writes.
//!
//! A full AML interpreter is out of scope; switching the machine off needs
//! only the SLP_TYP values from `\_S5` and two register writes to the PM1a
//! and PM1b control blocks. `\_PTS(5)` (the prepare-to-sleep method) is NOT
//! run — most firmware does not need it for a cold S5, but the caller must
//! stop the other cores and flush disks first.
//!
//! Hardware-reduced ACPI (`hw_reduced`) uses the FADT sleep-control register
//! instead of the PM1 blocks; that path is out of scope and `power_off`
//! refuses it.

use crate::acpi;

/// The name `_S5_` as it appears in AML (four characters, no terminator).
const S5_NAME: &[u8] = b"_S5_";

/// How many bytes the PkgLength starting with `lead` takes: its top two bits
/// count the bytes that follow it (ACPI 6.5, 20.2.4). The length itself is not
/// needed, only where the package's contents start.
const fn pkg_length_bytes(lead: u8) -> usize {
    1 + (lead >> 6) as usize
}

/// Decode the first element of a package body. Only the opcodes an `\_S5`
/// package realistically uses: ZeroOp, OneOp, ByteConst, WordConst and
/// DWordConst. Word and dword constants keep only the low 3 bits (the SLP
/// field is 3 bits wide); anything else yields None.
fn const_value(aml: &[u8], pos: usize) -> Option<(u8, usize)> {
    match *aml.get(pos)? {
        0x00 => Some((0, 1)), // ZeroOp
        0x01 => Some((1, 1)), // OneOp
        0x0A => Some((aml.get(pos + 1)? & 7, 2)), // BytePrefix
        0x0B => {
            // WordPrefix, little endian, low 3 bits.
            let v = u16::from_le_bytes([*aml.get(pos + 1)?, *aml.get(pos + 2)?]);
            Some((v as u8 & 7, 3))
        }
        0x0C => {
            // DWordPrefix, little endian, low 3 bits.
            let v = u32::from_le_bytes([
                *aml.get(pos + 1)?,
                *aml.get(pos + 2)?,
                *aml.get(pos + 3)?,
                *aml.get(pos + 4)?,
            ]);
            Some((v as u8 & 7, 5))
        }
        _ => None,
    }
}

/// Find the `\_S5` package in a DSDT/SSDT body (the AML after the 36-byte
/// header). Returns (SLP_TYPa, SLP_TYPb). Never panics: every read is
/// bounds-checked and a malformed table simply yields None.
///
/// The definition is `NameOp [RootChar] "_S5_" PackageOp`, seven or eight
/// fixed bytes in a row, which is what is matched. Nothing is skipped on the
/// way: a byte that starts a string or a constant in one place is plain data
/// in another, and only a full interpreter can tell them apart.
pub fn find_s5(aml: &[u8]) -> Option<(u8, u8)> {
    (1..aml.len().saturating_sub(S5_NAME.len())).find_map(|i| {
        let named = aml[i - 1] == 0x08 || (aml[i - 1] == 0x5C && i >= 2 && aml[i - 2] == 0x08);
        let after = i + S5_NAME.len();
        if named && aml[i..].starts_with(S5_NAME) { s5_values(aml, after) } else { None }
    })
}

/// The first two elements of the package at `pos`, or None when there is no
/// package there: PackageOp, PkgLength, NumElements, elements.
fn s5_values(aml: &[u8], pos: usize) -> Option<(u8, u8)> {
    if aml.get(pos) != Some(&0x12) {
        return None;
    }
    let first = pos + 1 + pkg_length_bytes(*aml.get(pos + 1)?) + 1;
    let (a, used) = const_value(aml, first)?;
    let (b, _) = const_value(aml, first + used)?;
    Some((a, b))
}

/// The new PM1 CNT value after setting SLP_TYP (bits 12:10) and SLP_EN
/// (bit 13) while preserving everything else (SCI_EN bit 0 and the status
/// bits the caller may want to keep).
pub const fn pm1_sleep_value(current: u16, slp_typ: u8) -> u16 {
    let slp = ((slp_typ & 7) as u16) << 10;
    let en = 1u16 << 13;
    (current & !((7 << 10) | en)) | slp | en
}

/// Power button pressed (PM1 status) and its enable (PM1 enable): bit 8 of
/// each (ACPI 6.5, 4.8.4.1.1 and 4.8.4.1.2).
pub const PWRBTN: u16 = 1 << 8;
/// PM1 control bit 0: the machine is in ACPI mode, and power management
/// events raise the SCI instead of firmware interrupts.
pub const SCI_EN: u16 = 1;
/// PM1 status bit 15: the machine has woken. Cleared before going down.
pub const WAK_STS: u16 = 1 << 15;

/// The 16-bit PM1 register `offset` bytes into a block. The width the table
/// gives is the whole block's, and a 32-bit write to an event block would put
/// zeroes in its enable half.
pub const fn word_at(g: &acpi::Gas, offset: u64) -> acpi::Gas {
    acpi::Gas { space: g.space, bit_width: 16, bit_offset: 0, access: 2, address: g.address + offset }
}

/// As [`word_at`] for the byte-wide general purpose event registers.
pub const fn byte_at(g: &acpi::Gas, offset: u64) -> acpi::Gas {
    acpi::Gas { space: g.space, bit_width: 8, bit_offset: 0, access: 1, address: g.address + offset }
}

/// Read a register through its GAS.
///
/// # Safety
///
/// The GAS address must be valid: a port for system I/O, a mapped register for
/// system memory.
#[cfg(target_arch = "x86_64")]
pub unsafe fn read_gas(g: &acpi::Gas) -> u16 {
    unsafe {
        match g.space {
            acpi::Gas::SPACE_IO => read_io(g.address as u16, g.bit_width),
            acpi::Gas::SPACE_MEMORY => read_mem(g.address, g.bit_width),
            // PCI config space or anything unknown: assume zero.
            _ => 0,
        }
    }
}

/// Write a register through its GAS.
///
/// # Safety
///
/// As [`read_gas`].
#[cfg(target_arch = "x86_64")]
pub unsafe fn write_gas(g: &acpi::Gas, v: u16) {
    unsafe {
        match g.space {
            acpi::Gas::SPACE_IO => write_io(g.address as u16, g.bit_width, v),
            acpi::Gas::SPACE_MEMORY => write_mem(g.address, g.bit_width, v),
            _ => {}
        }
    }
}

/// Switch the machine off through ACPI S5: the sleep type into every PM1
/// control block, then the same again with SLP_EN. It returns, because the
/// transition takes a moment and may not come: the caller waits and then says
/// so. False when the machine has no PM1 control block to write, or keeps its
/// sleep control elsewhere (hardware-reduced ACPI).
///
/// # Safety
///
/// The PM1 registers must be reachable, storage must be flushed, and
/// interrupts must be off.
#[cfg(target_arch = "x86_64")]
pub unsafe fn power_off(fadt: &acpi::Fadt, s5: (u8, u8)) -> bool {
    if fadt.hw_reduced || fadt.pm1a_cnt.is_none() {
        return false;
    }
    for g in [&fadt.pm1a_evt, &fadt.pm1b_evt].into_iter().flatten() {
        unsafe { write_gas(&word_at(g, 0), WAK_STS) };
    }
    let blocks = [(&fadt.pm1a_cnt, s5.0), (&fadt.pm1b_cnt, s5.1)];
    for enable in [false, true] {
        for (g, typ) in blocks {
            let Some(g) = g.as_ref().map(|g| word_at(g, 0)) else { continue };
            let v = pm1_sleep_value(unsafe { read_gas(&g) }, typ);
            unsafe { write_gas(&g, if enable { v } else { v & !(1 << 13) }) };
        }
    }
    true
}

#[cfg(target_arch = "x86_64")]
unsafe fn read_io(port: u16, bit_width: u8) -> u16 {
    let r: u16;
    unsafe {
        if bit_width == 8 {
            let b: u8;
            core::arch::asm!("in al, dx", in("dx") port, out("al") b, options(nomem, nostack, preserves_flags));
            r = b as u16;
        } else {
            core::arch::asm!("in ax, dx", in("dx") port, out("ax") r, options(nomem, nostack, preserves_flags));
        }
    }
    r
}

#[cfg(target_arch = "x86_64")]
unsafe fn write_io(port: u16, bit_width: u8, v: u16) {
    unsafe {
        if bit_width == 8 {
            core::arch::asm!("out dx, al", in("dx") port, in("al") v as u8, options(nomem, nostack, preserves_flags));
        } else {
            core::arch::asm!("out dx, ax", in("dx") port, in("ax") v, options(nomem, nostack, preserves_flags));
        }
    }
}

#[cfg(target_arch = "x86_64")]
unsafe fn read_mem(addr: u64, bit_width: u8) -> u16 {
    unsafe {
        if bit_width == 8 {
            core::ptr::read_volatile(addr as *const u8) as u16
        } else {
            core::ptr::read_volatile(addr as *const u16)
        }
    }
}

#[cfg(target_arch = "x86_64")]
unsafe fn write_mem(addr: u64, bit_width: u8, v: u16) {
    unsafe {
        if bit_width == 8 {
            core::ptr::write_volatile(addr as *mut u8, v as u8)
        } else {
            core::ptr::write_volatile(addr as *mut u16, v)
        }
    }
}
