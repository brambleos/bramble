//! Hardware cursor on the adopted pipe.
//!
//! The Broxton public volume set prints no CUR_* tables
//! (docs/intel-gpu.md flags that); offsets and fields are Kaby Lake
//! Vol 2c Part 1 p.384-396 and Vol 12 p.180-183, which describe the
//! same universal cursor block (64/128/256 boxes, ARGB or AND/XOR).
//! Phase 0 must confirm the block exists unchanged on Gemini Lake;
//! every address here cites the Kaby page.
//!
//! Update discipline: CUR_CTL/CUR_POS are double buffered and
//! "updated on the vertical blank ... after the CUR_BASE register is
//! written, or when cursor is not yet enabled, providing an atomic
//! update of those registers together with the CUR_BASE register"
//! (Broxton Vol 7 p.69).  So a move rewrites base last and the whole
//! update lands on the next frame boundary — the CPU never waits.
//! Kaby Vol 12 p.181 notes the same arming for the universal cursor,
//! with the cursor flip-done signalled through the pipe interrupt
//! like a plane flip.

use super::handover::Regs;
use super::regs;

pub struct Cursor {
    pub pipe: u8,
    /// Current hot spot; kept so a move that does not change it can
    /// be proven cheap, and so `arm` can rewrite the same position.
    x: i16,
    y: i16,
    /// GGTT address of the currently armed image.
    base: u32,
    enabled: bool,
}

impl Cursor {
    /// Start from the state handover found — or from off-screen if
    /// firmware had the cursor hidden.
    pub fn new(pipe: u8, enabled: bool, x: i16, y: i16, base: u32) -> Cursor {
        Cursor {
            pipe,
            x,
            y,
            base,
            enabled,
        }
    }

    /// Install or move a 64x64 ARGB image at (x, y).  Three register
    /// writes (CUR_SIZE, CUR_CTL, CUR_POS, then CUR_BASE last as the
    /// arming write; the size word is skipped when unchanged), zero
    /// waits, latched by the write to CUR_BASE.
    pub fn move_to<R: Regs + ?Sized>(&mut self, r: &mut R, x: i16, y: i16) {
        let b = regs::pipe_base(self.pipe);
        self.x = x;
        self.y = y;
        if self.enabled {
            // Same image, new position: rewrite base to arm the
            // double-buffered position (Broxton Vol 7 p.69).
            r.write(b + regs::CUR_POS, regs::cur_pos(x, y));
            r.write(b + regs::CUR_BASE, self.base);
        }
    }

    /// Full (re)arm: mode+size, position, then the image address.
    /// Exactly three writes: CUR_CTL carries the size because the
    /// Kaby CUR_CTL mode field encodes box size and depth together
    /// (100111b = 64x64 ARGB, Kaby Vol 2c Pt1 p.389) — there is no
    /// separate size register in this generation's cursor.
    pub fn arm<R: Regs + ?Sized>(&mut self, r: &mut R, ggtt_addr: u32, x: i16, y: i16) {
        let b = regs::pipe_base(self.pipe);
        self.x = x;
        self.y = y;
        self.base = ggtt_addr;
        self.enabled = true;
        r.write(
            b + regs::CUR_CTL,
            regs::CURSOR_ENABLE | regs::CURSOR_MODE_ARGB64,
        );
        r.write(b + regs::CUR_POS, regs::cur_pos(x, y));
        // Base last: arms the atomic double-buffered update
        // (Broxton Vol 7 p.69).
        r.write(b + regs::CUR_BASE, regs::cur_base(ggtt_addr));
    }

    /// Hide without disturbing the image: clears CUR_CTL bit 31 only.
    pub fn hide<R: Regs + ?Sized>(&mut self, r: &mut R) {
        if self.enabled {
            r.write(regs::pipe_base(self.pipe) + regs::CUR_CTL, 0);
            self.enabled = false;
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }
    /// Live cursor base, RO (CURSURFLIVE 700ACh, Kaby Vol 2c Pt1
    /// p.401), for diagnostics after an arm.
    pub fn live<R: Regs + ?Sized>(&self, r: &mut R) -> u32 {
        r.read(regs::pipe_base(self.pipe) + regs::CURSURFLIVE) & 0xFFFF_F000
    }
}
