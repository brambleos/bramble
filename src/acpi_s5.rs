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

/// A byte that may legally continue a NameSeg (ACPI name characters:
/// A-Z, a-z, 0-9, underscore). Used to reject `_S5_` found as the tail of a
/// longer name such as `XP_S5_`.
const fn is_name_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Decode the PkgLength at `pos` (ACPI 20.2.4): the top two bits of the
/// first byte say how many bytes follow (00 -> 1-byte total, 01 -> the low
/// 6 bits are the high bits of a 2-byte length, and so on). Returns the
/// length in bytes and how many bytes the encoding took.
fn pkg_length(aml: &[u8], pos: usize) -> Option<(usize, usize)> {
    let b0 = *aml.get(pos)?;
    let rest = match b0 >> 6 {
        0 => return Some((b0 as usize & 0x3F, 1)),
        1 => 2,
        2 => 3,
        _ => 4,
    };
    if pos + rest > aml.len() {
        return None;
    }
    let mut len = (b0 as usize & 0x3F) << (8 * (rest - 1));
    for i in 1..rest {
        len |= (aml[pos + i] as usize) << (8 * (rest - 1 - i));
    }
    Some((len, rest))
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
/// String operands (DoubleQuoteOp 0x02) are skipped, and `_S5_` must either
/// stand alone after a NameOp, sit behind a `\_` (0x5C) or `^` (0x5E)
/// prefix, or not be the tail of a longer name.
pub fn find_s5(aml: &[u8]) -> Option<(u8, u8)> {
    let mut i = 0;
    while i + S5_NAME.len() <= aml.len() {
        // Skip quoted strings wholesale so `_S5_` inside one never matches.
        if aml[i] == 0x02 {
            i += 1;
            while i < aml.len() && aml[i] != 0x00 {
                i += 1;
            }
            i += 1;
            continue;
        }
        if &aml[i..i + S5_NAME.len()] == S5_NAME {
            // Accept when at the very start, right after a NameOp (0x08),
            // behind a root (0x5C) or parent-scope (0x5E) prefix; reject
            // when the byte before is part of a longer NameSeg.
            let ok = i == 0
                || aml[i - 1] == 0x5C
                || aml[i - 1] == 0x5E
                || aml[i - 1] == 0x08
                || !is_name_char(aml[i - 1]);
            if ok && matches_s5_package(aml, i + S5_NAME.len()) {
                if let Some(v) = s5_values(aml, i + S5_NAME.len()) {
                    return Some(v);
                }
            }
        }
        i += 1;
    }
    None
}

/// True when the byte at `pos` is a PackageOp (0x12) with a readable
/// PkgLength and NumElements.
fn matches_s5_package(aml: &[u8], pos: usize) -> bool {
    aml.get(pos) == Some(&0x12)
        && pkg_length(aml, pos + 1).is_some()
        && aml.get(pos + 1 + pkg_length(aml, pos + 1).unwrap().1).is_some()
}

/// Decode the first two package elements after the NameOp at `pos` (which
/// points at the PackageOp itself).
fn s5_values(aml: &[u8], pos: usize) -> Option<(u8, u8)> {
    let (len, pl_bytes) = pkg_length(aml, pos + 1)?;
    let _ = len; // the NumElements count is advisory; elements are scanned
    let mut e = pos + 1 + pl_bytes + 1; // past PkgLength and NumElements
    let a = const_value(aml, e)?;
    e += a.1;
    let b = const_value(aml, e)?;
    Some((a.0, b.0))
}

/// The new PM1 CNT value after setting SLP_TYP (bits 12:10) and SLP_EN
/// (bit 13) while preserving everything else (SCI_EN bit 0 and the status
/// bits the caller may want to keep).
pub const fn pm1_sleep_value(current: u16, slp_typ: u8) -> u16 {
    let slp = ((slp_typ & 7) as u16) << 10;
    let en = 1u16 << 13;
    (current & !((7 << 10) | en)) | slp | en
}

/// Read the current value of a PM1 counter block through its GAS.
///
/// # Safety
///
/// The GAS address must be valid: a mapped port for system I/O, a mapped
/// (volatile) register for system memory.
#[cfg(target_arch = "x86_64")]
unsafe fn read_gas(g: &acpi::Gas) -> u16 {
    unsafe {
        match g.space {
            acpi::Gas::SPACE_IO => read_io(g.address as u16, g.bit_width),
            // System memory: a volatile read of the mapped register. The
            // bit offset is assumed 0, as the FADT always provides.
            acpi::Gas::SPACE_MEMORY => read_mem(g.address, g.bit_width),
            // PCI config space or anything unknown: assume zero.
            _ => 0,
        }
    }
}

/// Write a PM1 counter block through its GAS.
///
/// # Safety
///
/// As [`read_gas`].
#[cfg(target_arch = "x86_64")]
unsafe fn write_gas(g: &acpi::Gas, v: u16) {
    unsafe {
        match g.space {
            acpi::Gas::SPACE_IO => write_io(g.address as u16, g.bit_width, v),
            acpi::Gas::SPACE_MEMORY => write_mem(g.address, g.bit_width, v),
            _ => {}
        }
    }
}

/// Switch the machine off through ACPI S5.
///
/// Writes PM1b first, then PM1a; the SLP_EN write to PM1a starts the
/// transition, so this never returns on real hardware — the trailing
/// `cli; hlt` loop is a safety net. Refuses hardware-reduced ACPI (that
/// uses the FADT sleep-control register at X_FADT_WAKE ... the SLP_TYP a
/// register, a different mechanism, out of scope here); on refusal it just
/// halts, so the caller must log the reason beforehand.
///
/// # Safety
///
/// The PM1 counters must be reachable (ports or mapped memory), the caller
/// must have stopped the other CPUs and flushed storage first, and on x86
/// this must run with interrupts either off or about to be.
pub unsafe fn power_off(fadt: &acpi::Fadt, s5: (u8, u8)) -> ! {
    #[cfg(target_arch = "x86_64")]
    {
        // hw_reduced: power-off goes through the FADT sleep-control
        // register, not the PM1 blocks. Out of scope: refuse by halting.
        if !fadt.hw_reduced {
            // SLP_TYPb into PM1b first (no SLP_EN there; only PM1a's
            // SLP_EN write starts the transition).
            if let Some(pm1b) = fadt.pm1b_cnt {
                let cur = unsafe { read_gas(&pm1b) };
                let v = (cur & !(7u16 << 10)) | ((s5.1 & 7) as u16) << 10;
                unsafe { write_gas(&pm1b, v) };
            }
            // Then PM1a with SLP_TYPa and SLP_EN.
            if let Some(pm1a) = fadt.pm1a_cnt {
                let cur = unsafe { read_gas(&pm1a) };
                unsafe { write_gas(&pm1a, pm1_sleep_value(cur, s5.0)) };
            }
        }
        halt_forever()
    }
    // Non-x86: nothing to write; this is only linked on x86 anyway.
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (fadt, s5);
        loop {
            core::hint::spin_loop();
        }
    }
}

/// Disable interrupts and halt until (impossibly) woken.
#[cfg(target_arch = "x86_64")]
fn halt_forever() -> ! {
    loop {
        unsafe {
            core::arch::asm!("cli", "hlt", options(nomem, nostack, preserves_flags));
        }
    }
}

#[cfg(target_arch = "x86_64")]
unsafe fn read_io(port: u16, bit_width: u8) -> u16 {
    match bit_width {
        8 => {
            let r: u8;
            unsafe {
                core::arch::asm!("in al, dx", in("dx") port, out("al") r, options(nomem, nostack, preserves_flags));
            }
            r as u16
        }
        32 => {
            // 32-bit access: the PM1 block is 16 bits; read the low half.
            let r: u32;
            unsafe {
                core::arch::asm!("in eax, dx", in("dx") port, out("eax") r, options(nomem, nostack, preserves_flags));
            }
            r as u16
        }
        _ => {
            let r: u16;
            unsafe {
                core::arch::asm!("in ax, dx", in("dx") port, out("ax") r, options(nomem, nostack, preserves_flags));
            }
            r
        }
    }
}

#[cfg(target_arch = "x86_64")]
unsafe fn write_io(port: u16, bit_width: u8, v: u16) {
    unsafe {
        match bit_width {
            8 => core::arch::asm!(
                "out dx, al", in("dx") port, in("al") (v & 0xFF) as u8,
                options(nomem, nostack, preserves_flags)
            ),
            32 => core::arch::asm!(
                "out dx, eax", in("dx") port, in("eax") v as u32,
                options(nomem, nostack, preserves_flags)
            ),
            _ => core::arch::asm!(
                "out dx, ax", in("dx") port, in("ax") v,
                options(nomem, nostack, preserves_flags)
            ),
        }
    }
}

#[cfg(target_arch = "x86_64")]
unsafe fn read_mem(addr: u64, bit_width: u8) -> u16 {
    unsafe {
        match bit_width {
            8 => core::ptr::read_volatile(addr as *const u8) as u16,
            32 => core::ptr::read_volatile(addr as *const u32) as u16,
            _ => core::ptr::read_volatile(addr as *const u16),
        }
    }
}

#[cfg(target_arch = "x86_64")]
unsafe fn write_mem(addr: u64, bit_width: u8, v: u16) {
    unsafe {
        match bit_width {
            8 => core::ptr::write_volatile(addr as *mut u8, v as u8),
            32 => core::ptr::write_volatile(addr as *mut u32, v as u32),
            _ => core::ptr::write_volatile(addr as *mut u16, v),
        }
    }
}