//! The kernel-side [`Host`] for the AML interpreter. Written from ACPI 6.4
//! chapter 05 (5.5.2.4, operation regions and their address spaces) and 20
//! (Table 5.149, the space identifiers).
//!
//! Reads are real: System Memory is mapped uncached with the kernel's own
//! `map_window` and read through the identity address, and System I/O is read
//! with port I/O. A region is only ever touched here through an operation
//! region the table declared, so the reads are confined to memory the firmware
//! named. PCI Config is read from the ECAM window the MCFG named, for the
//! exact device the region's parent named with `_ADR`. Writes are refused in
//! this first version: every write attempt is counted (and later reported by
//! the `acpi` command), never made. Embedded Control and the unmodelled spaces
//! are likewise refused, and refused reads are counted.

use super::{Host, Space};

/// The host the kernel runs the interpreter under. Reads are real, writes are
/// counted and refused.
pub struct KernelHost {
    /// The number of region writes the interpreter attempted; the command
    /// reports the count instead of making them.
    pub writes_refused: u64,
    /// The number of region reads the host refused (no PCI window, or a space
    /// it does not model); the command reports it alongside the write count.
    pub reads_refused: u64,
}

impl KernelHost {
    /// A fresh host with no reads or writes counted.
    pub fn new() -> Self {
        KernelHost {
            writes_refused: 0,
            reads_refused: 0,
        }
    }
}

impl Default for KernelHost {
    fn default() -> Self {
        Self::new()
    }
}

impl Host for KernelHost {
    fn region_read(&mut self, space: Space, addr: u64, out: &mut [u8]) -> bool {
        if out.is_empty() {
            return true;
        }
        match space {
            Space::SystemMemory => {
                // Map the window with the kernel's own function (a no-op when
                // the boot map already carried it) and read it uncached through
                // the identity address, which equals the physical one.
                if !crate::pci_cfg::map_window(addr, out.len() as u64) {
                    return false;
                }
                // Safety: `map_window` just proved this window is mapped,
                // uncached and reachable at both ends. One access of the
                // field's own width, because a device register need not answer
                // to a narrower one.
                unsafe {
                    match out.len() {
                        2 if addr % 2 == 0 => out.copy_from_slice(&(addr as *const u16).read_volatile().to_le_bytes()),
                        4 if addr % 4 == 0 => out.copy_from_slice(&(addr as *const u32).read_volatile().to_le_bytes()),
                        8 if addr % 8 == 0 => out.copy_from_slice(&(addr as *const u64).read_volatile().to_le_bytes()),
                        _ => {
                            for (i, b) in out.iter_mut().enumerate() {
                                *b = (addr as *const u8).add(i).read_volatile();
                            }
                        }
                    }
                }
                true
            }
            Space::SystemIO => {
                // The ports are sixteen bits wide; a region past the end names
                // no port at all.
                if addr + out.len() as u64 > 0x1_0000 {
                    self.reads_refused += 1;
                    return false;
                }
                let port = addr as u16;
                // Safety: an `in` instruction at a port inside a region the
                // table declared, in the field's own width.
                unsafe {
                    match out.len() {
                        2 => out.copy_from_slice(&crate::port::inw(port).to_le_bytes()),
                        4 => out.copy_from_slice(&crate::port::inl(port).to_le_bytes()),
                        _ => {
                            for (i, b) in out.iter_mut().enumerate() {
                                *b = crate::port::inb(port + i as u16);
                            }
                        }
                    }
                }
                true
            }
            Space::PciConfig => {
                // `addr` is packed by the interpreter (`pci_address`): segment,
                // bus, device, function, offset. Only segment 0 has a window.
                if crate::pci_cfg::mcfg_base() == 0 || addr >> 32 != 0 {
                    self.reads_refused += 1;
                    return false;
                }
                let (bus, dev, func) = (
                    (addr >> 20) as u8,
                    (addr >> 15) as u8 & 31,
                    (addr >> 12) as u8 & 7,
                );
                // Config space is read in whole words here; each byte comes
                // from the one that holds it, which keeps any width correct.
                for (i, b) in out.iter_mut().enumerate() {
                    let off = (addr & 0xFFF) as u16 + i as u16;
                    let word = crate::pci_cfg::with_config(|c| c.read32(bus, dev, func, off & 0xFFC));
                    *b = (word >> ((off & 3) as u32 * 8)) as u8;
                }
                true
            }
            // Embedded Control and the unmodelled spaces stay refused; a region
            // declared over them reads nothing, and the refusal is counted.
            _ => {
                self.reads_refused += 1;
                false
            }
        }
    }

    fn region_write(&mut self, _space: Space, _addr: u64, _data: &[u8]) -> bool {
        // Writes are refused in this first version: counted and reported, not
        // made. Every space, every width.
        self.writes_refused += 1;
        false
    }

    fn write_count(&self) -> u64 {
        self.writes_refused
    }

    fn read_count(&self) -> u64 {
        self.reads_refused
    }

    fn timer_ns(&self) -> u64 {
        crate::clock::now_ns()
    }

    fn stall_us(&mut self, us: u64) -> bool {
        crate::timer::delay_us(us);
        true
    }

    // No `sleep_ms`: the command runs on core 0, which must not wait. A method that sleeps ends with an error until
    // evaluations can be put aside and taken up again.
}
