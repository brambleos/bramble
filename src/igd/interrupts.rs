//! DE pipe interrupts: enable and service, per Kaby Vol 12 p.141-143
//! ("Interrupt Flow" / "Interrupt Service Routine") with the Broxton
//! bit tables (Vol 2b p.159-163).
//!
//! Flow: each category has ISR (raw, RO), IMR (1 = masked), IIR
//! (queued, write-1-clear) and IER (edge/level enable).  "Only
//! enabled interrupts will proceed... All enabled interrupts are then
//! ORed by category... to create a combined interrupt which is then
//! visible in one of the Master Interrupt Control Register pending
//! category bits.  All Pending Interrupts are then ORed... ANDed with
//! the Master Interrupt Enable (Bit 31)..." (Kaby Vol 12 p.141).
//! The Broxton MSI capability hard-wires 64-bit support to 0 and MMC
//! to 000b — one message, one vector (Vol 2b p.139-140,
//! MSCI_64BIT_ADDR_*), so a single handler enters here and demuxes
//! from MASTER_INT_CTL.
//!
//! Service order, verbatim from Kaby Vol 12 p.142-143: disable the
//! master enable, read MASTER_INT_CTL to find pending categories,
//! read each category IIR and clear it by writing ones back, process,
//! then re-enable the master.

use super::handover::Regs;
use super::regs;

/// What the handler is being told about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Events {
    /// Pipe bits as decoded from a DE pipe IIR read.
    pub pipe: u8,
    pub vblank: bool,
    /// Bit set per plane 1..4 whose flip completed.
    pub flip_done: u8,
    pub underrun: bool,
    /// Category-2 (DE port) bits passed through for hotplug, or 0.
    pub port: u32,
}

pub struct Interrupts {
    pub pipe: u8,
}

impl Interrupts {
    /// Enable vblank + plane flip-done on this pipe and route the
    /// category to the single MSI vector.  Four writes, once at
    /// driver init — nothing here runs per frame.
    ///
    /// IER first, IMR second, master last, so no interrupt can fire
    /// against a half-installed mask (Kaby Vol 12 p.141: only bits
    /// both IER-enabled and IMR-unmasked propagate).
    pub fn enable<R: Regs + ?Sized>(&self, r: &mut R, events: u32) {
        let block = regs::de_pipe_int(self.pipe);
        // IMR first, everything else masked including the PRM's
        // "Unused_Int_*" bits (Broxton Vol 2b p.159-160 lists them as
        // implemented-but-unused, so masking is the safe setting),
        // then unmask nothing and enable only the named events.
        r.write(block + regs::DE_INT_IMR, 0xFFFF_FFFF);
        r.write(block + regs::DE_INT_IMR, !events);
        r.write(block + regs::DE_INT_IER, events);
        // Unmask the category at the master and clear any stale
        // latched IIR bit before setting the global enable.
        r.write(regs::MASTER_INT_IIR, regs::pending_bit(self.pipe));
        r.write(regs::MASTER_INT_IMR, !regs::pending_bit(self.pipe));
        r.write(regs::MASTER_INT_IER, regs::pending_bit(self.pipe));
        r.write(regs::MASTER_INT_CTL, regs::MASTER_ENABLE);
    }

    /// Mask this pipe's events again (driver teardown; not used per
    /// frame).
    pub fn disable<R: Regs + ?Sized>(&self, r: &mut R) {
        r.write(regs::de_pipe_int(self.pipe) + regs::DE_INT_IMR, 0xFFFF_FFFF);
    }
}

/// Clear `bits` in one pipe's IIR (write-1-to-clear — IIR is not
/// write-0-to-clear here; the PRM says "clearing... by writing a 1
/// back to the bit", Broxton Vol 2b p.159) and report whether any of
/// them were set.  The read is what the ISR dispatches on, so this is
/// also the "read the IIR associated with the pending interrupt
/// category, record which bits are set" step of Kaby Vol 12 p.142.
pub fn ack_pipe_bits<R: Regs + ?Sized>(r: &mut R, pipe: u8, bits: u32) -> bool {
    let block = regs::de_pipe_int(pipe);
    let seen = r.read(block + regs::DE_INT_IIR) & bits;
    if seen != 0 {
        r.write(block + regs::DE_INT_IIR, seen);
    }
    seen != 0
}

/// Full service pass.  Reads the master once, drains the DE pipe and
/// DE port categories it names, and returns the pipe events found
/// (port bits arrive separately via `port_out` because Broxton can
/// raise hotplug with no pipe interrupt).  Call from the single MSI
/// handler; returns false when nothing graphics was pending, which
/// also handles the spurious/spurious-shared case without a panic.
pub fn service<R: Regs + ?Sized>(r: &mut R, port_out: &mut Option<u32>) -> Option<Events> {
    // Kaby Vol 12 p.142 step 1: disable at the master first so
    // back-to-back edges cannot be missed mid-service.  We are the
    // only vector this device raises (Broxton Vol 2b p.139-140: MSI
    // MMC hard-wired to one message), so unconditional entry is
    // correct even when the pending read comes back empty.
    r.write(regs::MASTER_INT_CTL, 0);
    let master = r.read(regs::MASTER_INT_CTL);
    let pending = master & 0x7FFF_FFFF;
    if pending == 0 {
        r.write(regs::MASTER_INT_CTL, regs::MASTER_ENABLE);
        return None;
    }
    let mut ev = Events {
        pipe: 0xFF,
        vblank: false,
        flip_done: 0,
        underrun: false,
        port: 0,
    };
    for pipe in 0..3u8 {
        if pending & regs::pending_bit(pipe) == 0 {
            continue;
        }
        let block = regs::de_pipe_int(pipe);
        let iir = r.read(block + regs::DE_INT_IIR);
        if iir != 0 {
            r.write(block + regs::DE_INT_IIR, iir); // W1C, read-modify-… no: exact read value
            ev.pipe = pipe;
            ev.vblank |= iir & regs::DE_VBLANK != 0;
            ev.underrun |= iir & regs::DE_UNDERRUN != 0;
            for p in 0..4u8 {
                if iir & (regs::DE_FLIP1 << p) != 0 {
                    ev.flip_done |= 1 << p;
                }
            }
        }
    }
    if pending & regs::DE_PORT_PENDING != 0 {
        let iir = r.read(regs::DE_PORT_INT + regs::DE_INT_IIR);
        if iir != 0 {
            r.write(regs::DE_PORT_INT + regs::DE_INT_IIR, iir);
            ev.port = iir;
            *port_out = Some(iir);
        }
    }
    // Step 5: re-arm the master.
    r.write(regs::MASTER_INT_CTL, regs::MASTER_ENABLE);
    if ev.pipe == 0xFF && ev.port == 0 {
        None
    } else {
        Some(ev)
    }
}
