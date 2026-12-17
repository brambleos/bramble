//! `igd plan`: run the Phase-1 write sequences against a recording window
//! and print each write the first adoption would make, so it can be checked
//! by eye before the first real flip.
//!
//! Nothing here reaches the device: `Rec` reads through to the window it wraps
//! (read-only, for the "old" values) and records every write instead of
//! performing it.  The same sequences `interrupts`, `flip` and `cursor` run on
//! a live window are the ones replayed here, so the preview is exactly what
//! Phase 1 would do.

use super::cursor::Cursor;
use super::flip::Flip;
use super::handover::{self, Regs};
use super::interrupts::Interrupts;
use super::probe::read_scanout;
use super::regs;
use super::regs::Reg;
use alloc::string::String;
use alloc::vec::Vec;

/// A `Regs` window that records every write (with the value it would have
/// overwritten) and performs none: reads pass through to `inner`.
pub struct Rec<'a, R: ?Sized> {
    inner: &'a mut R,
    /// `(offset, old value, new value)` in the order the write sequences issue
    /// them; empty until a write is recorded.
    pub writes: Vec<(Reg, u32, u32)>,
}

impl<'a, R: ?Sized> Rec<'a, R> {
    pub fn new(inner: &'a mut R) -> Self {
        Rec { inner, writes: Vec::new() }
    }
}

impl<R: Regs + ?Sized> Regs for Rec<'_, R> {
    fn read(&mut self, off: Reg) -> u32 {
        self.inner.read(off)
    }
    fn write(&mut self, off: Reg, val: u32) {
        let old = self.inner.read(off);
        self.writes.push((off, old, val));
    }
    // read64 / write64 use the trait defaults, which go through the `read` and
    // `write` above; every Phase-1 write is 32-bit, so nothing extra records.
}

/// The knobs the dry run needs from the caller: where plane 1 would flip to
/// and whether a cursor would be armed.  The interrupt events are the
/// scanout's own (vblank + plane 1 flip-done) unless overridden.
pub struct PlanParams {
    /// The graphics address plane 1 would flip to: the kernel framebuffer's
    /// offset from the GMADR (BAR2) base, the value the IGD's flat space needs
    /// to reach it — not the physical address.  The caller computes it with
    /// `probe::gmadr_offset` and refuses when the framebuffer is outside the
    /// window (the flip would need a GGTT mapping Phase 1 does not do yet).
    pub new_surf: u32,
    /// The cursor's GGTT address; 0 leaves the cursor off.
    pub cursor_base: u32,
    /// The cursor's top-left, in pixels, when `cursor_base` is non-zero.
    pub cursor_pos: (i16, i16),
    /// The DE pipe interrupt events to enable, or `None` for the scanout's own.
    pub events: Option<u32>,
}

/// The writes the first Phase-1 adoption would make, replayed against `rec`.
/// Reads the scanout from `rec` to find the pipe, then runs the interrupt,
/// flip and cursor write sequences through it and prints each recorded write.
/// `inner` (behind `rec`) is only ever read, so nothing reaches the device.
pub fn plan<R: Regs + ?Sized>(
    rec: &mut Rec<R>,
    params: &PlanParams,
    out: &mut impl core::fmt::Write,
) -> core::fmt::Result {
    let Some(scan) = read_scanout(rec) else {
        writeln!(out, "igd plan: no pipe running; nothing to adopt")?;
        return Ok(());
    };
    let pname = ["A", "B", "C"][scan.pipe as usize];
    writeln!(out, "igd plan: pipe {pname} — the writes the first adoption would make (dry run, nothing is written)")?;

    let events = params.events.unwrap_or_else(|| handover::events_for(&scan));
    let irqs = Interrupts { pipe: scan.pipe };
    irqs.enable(rec, events);

    let mut flip = Flip { pipe: scan.pipe, plane: 1, pending: false };
    if let Err(e) = flip.flip(rec, params.new_surf) {
        writeln!(out, "  flip refused: {e:?}")?;
    }

    if params.cursor_base != 0 {
        let mut cur = Cursor::new(scan.pipe, true, params.cursor_pos.0, params.cursor_pos.1, 0);
        cur.arm(rec, params.cursor_base, params.cursor_pos.0, params.cursor_pos.1);
    }

    if rec.writes.is_empty() {
        writeln!(out, "  (no writes recorded)")?;
    }
    for (off, old, new) in &rec.writes {
        let name = name_for(scan.pipe, *off);
        writeln!(out, "  {name} {off:08X}: {old:08X} -> {new:08X}")?;
    }
    Ok(())
}

/// A human name for a register the Phase-1 sequences write, keyed by the
/// adopted pipe; the raw offset when there is no name.
fn name_for(pipe: u8, off: Reg) -> String {
    use alloc::format;
    let pname = match pipe {
        0 => "A",
        1 => "B",
        _ => "C",
    };
    // Fixed-address registers: the master interrupt block and the DE PLL.
    let fixed = match off {
        regs::MASTER_INT_CTL => "MASTER_INT_CTL",
        regs::MASTER_INT_IMR => "MASTER_INT_IMR",
        regs::MASTER_INT_IIR => "MASTER_INT_IIR",
        regs::MASTER_INT_IER => "MASTER_INT_IER",
        regs::DE_PLL_CTL => "DE_PLL_CTL",
        _ => "",
    };
    if !fixed.is_empty() {
        return String::from(fixed);
    }
    match off {
        o if o == regs::de_pipe_int(pipe) + regs::DE_INT_IIR => format!("DE_PIPE_IIR_{pname}"),
        o if o == regs::de_pipe_int(pipe) + regs::DE_INT_IMR => format!("DE_PIPE_IMR_{pname}"),
        o if o == regs::de_pipe_int(pipe) + regs::DE_INT_IER => format!("DE_PIPE_IER_{pname}"),
        o if o == regs::de_pipe_int(pipe) + regs::DE_INT_ISR => format!("DE_PIPE_ISR_{pname}"),
        o if o == regs::plane_base(pipe, 1) + regs::PLANE_SURF_REG => format!("PLANE_SURF_1_{pname}"),
        o if o == regs::plane_base(pipe, 1) => format!("PLANE_CTL_1_{pname}"),
        o if o == regs::pipe_base(pipe) + regs::CUR_CTL => format!("CUR_CTL_{pname}"),
        o if o == regs::pipe_base(pipe) + regs::CUR_POS => format!("CUR_POS_{pname}"),
        o if o == regs::pipe_base(pipe) + regs::CUR_BASE => format!("CUR_BASE_{pname}"),
        o => format!("{o:08X}"),
    }
}
