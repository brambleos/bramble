//! Machine restart: a list of reset paths in escalating order.
//!
//! The order costs nothing to try and the later paths are for
//! when the earlier ones failed: the ACPI FADT reset register when
//! the firmware gave one (the designed path), then the 0xCF9
//! reset control register, then the keyboard controller's hard
//! reset, and finally a triple fault — which the architecture
//! guarantees to reset the CPU if everything else did not. Between
//! attempts a bounded spin of the order of 50 ms gives each path
//! time to take effect; that cost is paid only on a failed attempt,
//! which never happens on a healthy machine.

#[cfg(target_arch = "x86_64")]
use crate::arch::x86_64::{cr, port};
#[cfg(target_arch = "x86_64")]
use core::arch::asm;
#[cfg(target_arch = "x86_64")]
use core::hint::spin_loop;

/// The concrete form of an ACPI reset register once its Generic
/// Address Space has been interpreted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcpiTarget {
    /// System memory (space 0): a volatile byte write.
    Mem { addr: u64, value: u8 },
    /// System I/O (space 1): an `outb`.
    Io { port: u16, value: u8 },
    /// PCI configuration (space 2, segment 0, bus 0): written
    /// through the 0xCF8/0xCFC port pair.
    Pci { dev: u16, func: u16, off: u16, value: u8 },
}

/// Interpret the FADT's Generic Address Structure. Space 0 = system
/// memory, 1 = system I/O, 2 = PCI configuration; any other space
/// (3 = embedded controller, 4+ = undefined) is skipped: a byte
/// reset through an EC is not a defined operation here. A zero
/// address is skipped too: a GAS the firmware left blank.
///
/// For PCI the GAS Address follows the "2-PCI Configuration Space"
/// row of ACPI 6.5, Table 5.2 "Address Space Format": bits 63:48
/// are reserved (must be 0), bits 47:32 hold the PCI Device number
/// on bus 0, bits 31:16 the PCI Function number, and bits 15:0 the
/// offset in the configuration space header. There is no bus or
/// segment field - "PCI Configuration space addresses must be
/// confined to devices on PCI Segment Group 0, bus 0" - so the
/// spec's own example, offset 0x23 of Function 2 on device 7 on
/// bus 0, segment 0, is 0x0000_0007_0002_0023. The 0xCF8 path
/// reaches 256 bytes of configuration header, so a non-zero
/// reserved word, device above 31, function above 7, or offset
/// above 0xFF is skipped for the fallbacks to handle.
#[inline]
#[must_use]
pub fn acpi_target(space: u8, address: u64, value: u8) -> Option<AcpiTarget> {
    if address == 0 {
        return None; // an unprogrammed GAS; no platform resets from address 0
    }
    match space {
        0 => Some(AcpiTarget::Mem { addr: address, value }),
        1 if address <= 0xFFFF => Some(AcpiTarget::Io {
            port: address as u16,
            value,
        }),
        // Table 5.2: reserved 63:48 must be 0, device 47:32 (<= 31),
        // function 31:16 (<= 7), offset 15:0 (<= 0xFF, the 0xCF8 path's
        // reach).
        2 if address >> 48 == 0
            && (address >> 32) & 0xFFFF <= 31
            && (address >> 16) & 0xFFFF <= 7
            && address & 0xFFFF <= 0xFF =>
            Some(AcpiTarget::Pci {
                dev: ((address >> 32) & 0xFFFF) as u16,
                func: ((address >> 16) & 0xFFFF) as u16,
                off: (address & 0xFFFF) as u16,
                value,
            }),
        // Space 1 above the 16-bit port window, a PCI register outside
        // those fields, and everything else: no path.
        _ => None,
    }
}

/// The 0xCF8 PCI config address word: enable bit 31, bus 0 in 23:16
/// (zero - the only bus this path reaches), device in 15:11,
/// function in 10:8, and the containing register doubleword in 7:2.
/// The byte lane of `off` is added at 0xCFC by the caller.
#[inline]
#[must_use]
pub fn pci_cfg_word(dev: u16, func: u16, off: u16) -> u32 {
    0x8000_0000 | ((dev as u32) & 0x1F) << 11 | ((func as u32) & 0x07) << 8 | (off as u32) & 0xFC
}

/// One reset attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The FADT reset register: `(space, address, value)` in its
    /// Generic Address Structure encoding, interpreted by
    /// [`acpi_target`]. The register is a byte register at bit
    /// offset 0 (the FADT requires it), so the width and offset
    /// fields do not travel here.
    Acpi { space: u8, address: u64, value: u8 },
    /// The 0xCF9 reset control register: write 0x02, then 0x06,
    /// for a full system reset.
    PcF9,
    /// The keyboard controller: write 0xFE to port 0x64, the
    /// classic hardware reset.
    Keyboard,
    /// Last resort: a zero-limit IDT and an interrupt, so the CPU
    /// triple-faults and resets.
    TripleFault,
}

/// The reset order. With an ACPI register it is first; without one
/// the slots are 0xCF9, keyboard, and the triple fault twice (a
/// triple fault is architecturally guaranteed, so the list cannot
/// run out of a working path).
#[inline]
#[must_use]
pub fn plan(acpi: Option<(u8, u64, u8)>) -> [Step; 4] {
    match acpi {
        Some((space, address, value)) => [
            Step::Acpi { space, address, value },
            Step::PcF9,
            Step::Keyboard,
            Step::TripleFault,
        ],
        None => [Step::PcF9, Step::Keyboard, Step::TripleFault, Step::TripleFault],
    }
}

/// A bounded wait of the order of 50 ms: roughly ten million
/// spin iterations at the part's clock, each a `pause`. Deliberate
/// approximation — no TSC dependency, since this runs before the
/// boot clock exists, and the slack only costs a failed attempt.
#[cfg(target_arch = "x86_64")]
#[inline]
fn wait() {
    for _ in 0..10_000_000 {
        spin_loop();
    }
}

/// Restart the machine. Does not return.
///
/// # Safety
///
/// Kills every core and all device state: the caller must be sure
/// the machine should restart, and must run no shared-state
/// cleanup after calling.
#[cfg(target_arch = "x86_64")]
#[inline]
pub unsafe fn reset(acpi: Option<(u8, u64, u8)>) -> ! {
    unsafe {
        // Interrupts off first: no handler may run across a reset.
        cr::cli();
        for step in plan(acpi) {
            match step {
                Step::Acpi { space, address, value } =>
                    match acpi_target(space, address, value) {
                        Some(AcpiTarget::Mem { addr, value }) => {
                            (addr as *mut u8).write_volatile(value);
                            cr::mfence();
                        }
                        Some(AcpiTarget::Io { port, value }) => port::outb(port, value),
                        Some(AcpiTarget::Pci { dev, func, off, value }) => {
                            port::outl(0xCF8, pci_cfg_word(dev, func, off));
                            port::outb(0xCFC + (off & 3), value);
                        }
                        // Space 3 (embedded controller) and the
                        // rest: skipped, see `acpi_target`.
                        None => {}
                    },
                Step::PcF9 => {
                    port::outb(0xCF9, 0x02);
                    port::outb(0xCF9, 0x06);
                }
                Step::Keyboard => {
                    // Wait, bounded, for the output buffer to empty
                    // (port 0x64 bit 1) before the reset command.
                    for _ in 0..100_000 {
                        if port::inb(0x64) & 0x02 == 0 {
                            break;
                        }
                    }
                    port::outb(0x64, 0xFE);
                }
                Step::TripleFault => {
                    // A zero-limit IDT: the next interrupt is a #GP
                    // with no descriptor to point at; the third
                    // fault in a row resets the CPU.
                    let idt: [u8; 10] = [0; 10];
                    asm!(
                        "lidt [{}]",
                        in(reg) &idt as *const [u8; 10],
                        options(nostack),
                    );
                    asm!("int 0x80", options(nostack));
                }
            }
            // Give this path time to take effect before trying the
            // next; on a healthy machine the reset has already
            // happened and this line is never reached.
            wait();
        }
    }
    loop {
        spin_loop();
    }
}
