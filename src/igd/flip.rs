//! Plane-1 double-buffered flip, the whole Phase-1 update path.
//!
//! PLANE_SURF is the arming register: "Writes to this register arm
//! primary registers for this pipe.  A write to this register is
//! considered a flip and can cause a flip done interrupt" (Kaby Vol 2c
//! Pt2 p.607-609, printed for every plane instance; Broxton Vol 2b
//! p.176-182 prints the identical field text for its plane registers).
//! With PLANE_CTL bit 9 clear — which is how handover finds it, since
//! asynchronous MMIO flips are "Not supported with linear memory"
//! (Kaby Pt2 p.567) — the write lands synchronously at the start of
//! the next vertical blank.  One MMIO write per flip, no polling: the
//! completion is the DE pipe flip-done interrupt (Vol 2b p.159, bit
//! 3-6 per plane), so core 0 never spins waiting for the display.
//!
//! The surface address must be inside the 4 GB GGTT space and 4 KB
//! aligned (field is GraphicsAddress[31:12], Kaby Pt2 p.607).

use super::handover::Regs;
use super::regs;

/// Handle to one flippable universal plane.
#[derive(Debug, Clone, Copy)]
pub struct Flip {
    pub pipe: u8,
    pub plane: u8,
    /// Set by `flip`, cleared by `ack_flip_done`.  The PRM requires
    /// a flip-done indication before the surface register is written
    /// again: "Each surface address write must be followed by a wait
    /// for flip done indication before writing the surface address
    /// register again" (Kaby Vol 2c Pt2 p.567).
    pub pending: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlipError {
    /// PLANE_SURF takes bits 31:12 of the GGTT address.
    NotFourKAligned,
    /// The plane we were handed is switched off.
    PlaneDisabled,
    /// PLANE_CTL bit 9 set — an async flip on a linear surface is
    /// not supported (Kaby Pt2 p.567), and we refuse to race it.
    AsyncFlipArmed,
    /// Surface register still has an unacknowledged flip riding.
    PreviousFlipUnacked,
}

impl Flip {
    /// Arm a synchronous flip of `plane` on `pipe` to `ggtt_addr`.
    /// One register write; takes no lock and never waits.
    pub fn flip<R: Regs + ?Sized>(&mut self, r: &mut R, ggtt_addr: u32) -> Result<(), FlipError> {
        if self.pending {
            return Err(FlipError::PreviousFlipUnacked);
        }
        let ctl = r.read(regs::plane_base(self.pipe, self.plane));
        if ctl & regs::PLANE_CTL_ENABLE == 0 {
            return Err(FlipError::PlaneDisabled);
        }
        if ctl & regs::PLANE_CTL_ASYNC != 0 {
            return Err(FlipError::AsyncFlipArmed);
        }
        if ggtt_addr & 0xFFF != 0 {
            return Err(FlipError::NotFourKAligned);
        }
        r.write(
            regs::plane_base(self.pipe, self.plane) + regs::PLANE_SURF_REG,
            regs::plane_surf(ggtt_addr),
        );
        self.pending = true;
        Ok(())
    }

    /// Read back the live address (PLANE_SURFLIVE, RO) — for
    /// diagnostics only; completion must ride the interrupt.
    pub fn live<R: Regs + ?Sized>(&self, r: &mut R) -> u32 {
        r.read(regs::plane_base(self.pipe, self.plane) + regs::PLANE_SURFLIVE_REG) & 0xFFFF_F000
    }

    /// Consume this plane's flip-done bit out of the pipe's IIR and
    /// acknowledge exactly that bit (write-1-to-clear).  Returns true
    /// if this plane's flip-done was set.  The pipe block is
    /// DE_PIPE_INTERRUPT_A/B/C at 44400h/44410h/44420h, IIR at +8
    /// (Broxton Vol 2b p.159; Broxton has no pipe D).
    pub fn ack_flip_done<R: Regs + ?Sized>(&mut self, r: &mut R) -> bool {
        let bit = regs::DE_FLIP1 << (self.plane - 1).min(3) as u32;
        let hit = super::interrupts::ack_pipe_bits(r, self.pipe, bit);
        if hit {
            self.pending = false;
        }
        hit
    }
}
