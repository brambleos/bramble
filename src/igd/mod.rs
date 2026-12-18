//! Intel UHD 600/605 (Gemini Lake / Broxton-family) display engine.
//!
//! Phase 1: adopt the mode the firmware already runs and flip it.
//!
//! The GPU is device 0:2:0.  BAR0 (config 0x10, GTTMMADR) is a 16 MB
//! 64-bit memory bar: the first 2 MB are MMIO, the next 6 MB are
//! reserved, and the last 8 MB are the GGTT PTE aperture ("GTTADR will
//! begin at (GTTMMADR + 8 MB) ... The device snoops writes to this
//! region in order to invalidate any cached translations" — Broxton
//! Vol 2b p.457, GTTMMADR_0_2_0_PCI).
//!
//! Everything here is written against the universal-plane display of
//! Broxton (docs/intel-gpu.md); no GT engines, no render context, no
//! mode set.  Host tests drive the pure halves through a fake register
//! window; `regs::Mmio` is the only hardware access and is x86_64-only.
//!
//! Power: every display register touched here lives in PG1/PG2 (the
//! transcoder and plane tables say `Power: PG1`/`PG2`, Kaby Lake
//! Vol 2c Part 2 throughout; Broxton Vol 2b prints the same tags on
//! its PLANE_/DE_ tables).  Broxton's display init requires power
//! well 1 up first (Vol 7 p.26).  Phase 1 adopts firmware state, so
//! the wells are already on; we record which domain a handover read
//! used (see `handover::Scanout::power_domains`) and only enable our
//! own MMIO path when PG1+PG2 are on, so we never touch a powered-down
//! well (reads there return ~0 and writes are lost).  GT forcewake is
//! never taken — the blitter is Phase 4.

pub mod blt;
pub mod cursor;
/// The command's own glue: what the engine needs from a board, and nothing
/// anywhere else in the kernel needs from it.  Built for the Wyse only, and
/// only where there is an x86_64 kernel to put it in — the host checks include
/// this module by path and have no memory to map, no config space and no clock
/// of their own.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
pub mod kern;
pub mod flip;
pub mod ggtt;
/// The parts of the glue that need no board: which runs of graphics entries to take,
/// the order a run gives them back, who owns its pictures and how big a copy may be.
pub mod glue;
pub mod handover;
pub mod interrupts;
pub mod plan;
pub mod probe;
pub mod regs;
pub mod ring;
pub mod trial;

pub use cursor::Cursor;
pub use flip::Flip;
pub use ggtt::Ggtt;
pub use handover::Scanout;
pub use interrupts::Interrupts;
pub use plan::{plan, PlanParams, Rec};
pub use probe::{check_device, gmadr_offset, probe, summary, DeviceCheck, FbGeom, Gmadr};
pub use regs::Mmio;

/// The adopted display: mode and plane state, plus the live handles.
pub struct Display<'a> {
    /// What the firmware left running (docs/intel-gpu.md, Phase 1).
    pub scanout: Scanout,
    /// GGTT aperture alias writer.
    pub gtt: Ggtt,
    /// Plane 1 of the adopted pipe, double-buffered flips.
    pub flip: Flip,
    /// Cursor of the adopted pipe.
    pub cursor: Cursor,
    /// Interrupt enable/ack state for that pipe.
    pub irqs: Interrupts,
    /// MMIO window, kept for the Phase-4 engine work.
    pub regs: regs::Bus<'a>,
}
