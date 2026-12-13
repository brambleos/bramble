//! Controller reset state machine.
//!
//! Sequence and timing requirements from the Intel High Definition Audio
//! Specification Rev 1.0a:
//!
//! - GCTL.CRST (spec 3.3.7): writing 0 puts the controller in reset; the
//!   hardware reports 0 in CRST when the sequencing completed. Writing 1
//!   takes the controller out of reset and de-asserts link RST#; the
//!   hardware reports 1 when it is ready to begin operation. All CORB/RIRB
//!   and stream RUN bits must be 0 before CRST is written to 0 for a clean
//!   restart (caller's responsibility).
//! - Link reset exit (spec 5.5.1.2): the controller runs BCLK for at least
//!   100 us before de-asserting RST#; codecs then have at most 25 frame
//!   syncs (20.833 us each at 48 kHz, spec 5.5.3) to request
//!   initialisation, after which the controller assigns each codec the
//!   address equal to its SDI line id (spec 5.5.3.2).
//! - STATESTS (spec 3.3.9): set by the controller when it performs the
//!   address cycle for a codec that came out of reset and requested an
//!   address; write-1-to-clear, and only power-on reset clears it, so the
//!   sequence clears it while the controller is in reset (writes to
//!   STATESTS take effect in reset; spec 3.3.7).
//!
//! The machine is driven by elapsed time from the caller and performs at
//! most one register read per step, so it never spins and never blocks a
//! core. The value returned on success is the codec address mask: one bit
//! per SDI line whose codec completed initialisation, which is also the set
//! of codec addresses present (spec 5.5.3.2).

use crate::hda::regs::{GCTL, STATESTS};
use crate::hda::Regs;

/// Budget for the CRST=0 read-back. The specification gives no bound for
/// the controller's internal sequencing; this is a conservative host-side
/// default.
pub const T_CRST0_US: u64 = 1_000;
/// Budget for the CRST=1 read-back. Must cover the >= 100 us BCLK run the
/// specification requires before RST# de-assertion (spec 5.5.1.2).
pub const T_CRST1_US: u64 = 1_000;
/// Budget for the first codec STATESTS bit. Must cover 100 us BCLK plus 25
/// frame syncs of 20.833 us plus the address frame (spec 5.5.1.2, 5.5.3).
pub const T_STS_US: u64 = 2_000;

/// Phases of the reset sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Write CRST=0. Not started yet.
    Enter,
    /// Waiting for CRST to read back 0.
    WaitCrst0,
    /// Clear STATESTS while the controller is in reset.
    ClearSts,
    /// Write CRST=1.
    Leave,
    /// Waiting for CRST to read back 1.
    WaitCrst1,
    /// Waiting for the first codec STATESTS bit.
    WaitSts,
    /// Sequence completed; the codec address mask is valid.
    Done,
    /// A wait exceeded its budget.
    TimedOut,
}

/// Which wait exceeded its budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timeout {
    Crst0,
    Crst1,
    Sts,
}

/// Outcome of one [`ResetSeq::step`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The machine advanced; call again with the next elapsed time.
    Progress,
    /// The sequence finished; `codecs` is the codec address mask.
    Done { codecs: u16 },
    /// A bounded wait expired.
    TimedOut(Timeout),
}

/// Resumable controller reset sequence.
#[derive(Debug, Clone, Copy)]
pub struct ResetSeq {
    phase: Phase,
    /// Elapsed time (us) recorded when the current phase started.
    since_us: u64,
}

impl ResetSeq {
    /// A fresh sequence, ready to enter reset.
    pub const fn new() -> Self {
        ResetSeq {
            phase: Phase::Enter,
            since_us: 0,
        }
    }

    /// Current phase, for callers that want to report progress.
    pub const fn phase(&self) -> Phase {
        self.phase
    }

    /// Advance the sequence by one step.
    ///
    /// `now_us` is a monotonic microsecond timestamp supplied by the caller;
    /// the machine never reads a clock itself and never loops. Every step
    /// performs at most one register read.
    pub fn step<R: Regs>(&mut self, regs: &mut R, now_us: u64) -> Step {
        match self.phase {
            Phase::Enter => {
                // Read-modify-write keeps any other GCTL bits intact; CRST
                // is the only bit this sequence owns.
                let v = regs.read16(GCTL);
                regs.write16(GCTL, v & !super::regs::GCTL_CRST);
                self.enter(Phase::WaitCrst0, now_us);
                Step::Progress
            }
            Phase::WaitCrst0 => {
                let v = regs.read16(GCTL);
                if v & super::regs::GCTL_CRST == 0 {
                    self.enter(Phase::ClearSts, now_us);
                    Step::Progress
                } else if now_us - self.since_us > T_CRST0_US {
                    self.phase = Phase::TimedOut;
                    Step::TimedOut(Timeout::Crst0)
                } else {
                    Step::Progress
                }
            }
            Phase::ClearSts => {
                // STATESTS is only cleared by power-on reset or write-1;
                // clear any stale bits now so the mask we return reflects
                // this reset only. Writes to STATESTS take effect while the
                // controller is in reset (spec 3.3.7).
                regs.write16(STATESTS, 0x7FFF);
                self.enter(Phase::Leave, now_us);
                Step::Progress
            }
            Phase::Leave => {
                let v = regs.read16(GCTL);
                regs.write16(GCTL, v | super::regs::GCTL_CRST);
                self.enter(Phase::WaitCrst1, now_us);
                Step::Progress
            }
            Phase::WaitCrst1 => {
                let v = regs.read16(GCTL);
                if v & super::regs::GCTL_CRST != 0 {
                    self.enter(Phase::WaitSts, now_us);
                    Step::Progress
                } else if now_us - self.since_us > T_CRST1_US {
                    self.phase = Phase::TimedOut;
                    Step::TimedOut(Timeout::Crst1)
                } else {
                    Step::Progress
                }
            }
            Phase::WaitSts => {
                let v = regs.read16(STATESTS) & 0x7FFF;
                if v != 0 {
                    self.phase = Phase::Done;
                    Step::Done { codecs: v }
                } else if now_us - self.since_us > T_STS_US {
                    self.phase = Phase::TimedOut;
                    Step::TimedOut(Timeout::Sts)
                } else {
                    Step::Progress
                }
            }
            Phase::Done | Phase::TimedOut => Step::Progress,
        }
    }

    fn enter(&mut self, phase: Phase, now_us: u64) {
        self.phase = phase;
        self.since_us = now_us;
    }
}