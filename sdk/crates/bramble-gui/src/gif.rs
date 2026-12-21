use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::image::{self, Image, Shrink, buffer};

fn le16(d: &[u8], o: usize) -> usize {
    d.get(o..o + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]) as usize)
}

pub fn probe(d: &[u8]) -> Option<(u32, u32)> {
    if d.len() < 13 {
        return None;
    }
    Some((le16(d, 6) as u32, le16(d, 8) as u32))
}

fn skip(d: &[u8], mut pos: usize) -> Option<usize> {
    loop {
        let n = *d.get(pos)? as usize;
        pos += 1 + n;
        if n == 0 {
            return Some(pos);
        }
    }
}

fn palette(d: &[u8], pos: usize, n: usize, pal: &mut [u32]) -> Option<usize> {
    let body = d.get(pos..pos + 3 * n)?;
    for (p, c) in pal.iter_mut().zip(body.as_chunks::<3>().0) {
        *p = 0xFF00_0000 | (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32;
    }
    Some(pos + 3 * n)
}

struct Codes<'a> {
    d: &'a [u8],
    pos: usize,
    left: usize,
    buf: u32,
    n: u32,
}

impl Codes<'_> {
    fn byte(&mut self) -> Option<u8> {
        while self.left == 0 {
            let n = *self.d.get(self.pos)? as usize;
            self.pos += 1;
            if n == 0 {
                return None;
            }
            self.left = n;
        }
        let b = *self.d.get(self.pos)?;
        self.pos += 1;
        self.left -= 1;
        Some(b)
    }

    fn code(&mut self, size: u32) -> Option<usize> {
        while self.n < size {
            self.buf |= (self.byte()? as u32) << self.n;
            self.n += 8;
        }
        let c = self.buf & ((1 << size) - 1);
        self.buf >>= size;
        self.n -= size;
        Some(c as usize)
    }
}

struct Frame {
    left: usize,
    top: usize,
    fw: usize,
    fh: usize,
    interlace: bool,
    x: usize,
    i: usize,
    row: Vec<u32>,
}

impl Frame {
    fn y(&self) -> usize {
        let (h, i) = (self.fh, self.i);
        let p = [h.div_ceil(8), (h + 3) / 8, (h + 1) / 4];
        if !self.interlace {
            i
        } else if i < p[0] {
            i * 8
        } else if i < p[0] + p[1] {
            (i - p[0]) * 8 + 4
        } else if i < p[0] + p[1] + p[2] {
            (i - p[0] - p[1]) * 4 + 2
        } else {
            (i - p[0] - p[1] - p[2]) * 2 + 1
        }
    }

    /// The row is finished: hand it to whoever reads this image, forget the part
    /// the frame covered, and start the next one.
    fn flush<S: Sink>(&mut self, s: &mut S, w: usize) {
        let y = self.top + self.y();
        s.line(y, &self.row, w, self.interlace);
        let end = (self.left + self.fw).min(w);
        if self.left < end {
            self.row[self.left..end].fill(0);
        }
        self.x = 0;
        self.i += 1;
    }
}

/// Where the finished rows of an image go: `decode` shrinks them into a picture,
/// a player lays one onto the canvas it keeps.
trait Sink {
    fn line(&mut self, y: usize, row: &[u32], w: usize, interlace: bool);
}

struct ToShrink<'a> {
    s: &'a mut Shrink,
}

impl Sink for ToShrink<'_> {
    fn line(&mut self, y: usize, row: &[u32], w: usize, interlace: bool) {
        if interlace {
            for (x, &p) in row.iter().enumerate() {
                self.s.put(x, y, p);
            }
        } else {
            self.s.line(y)[..w].copy_from_slice(&row[..w]);
            self.s.commit(y);
        }
    }
}

/// One row of a frame onto the canvas, over the backdrop already there. A pixel
/// whose index the graphic control extension named as transparent reads back as
/// zero, and zero leaves the canvas alone: which is what transparency means when
/// the picture is laid over a backdrop the app chose.
struct ToCanvas<'a> {
    cv: &'a mut [u32],
    w: usize,
    h: usize,
    /// The frame's own first column, so that a frame covering a strip of the
    /// canvas does not walk the whole width of every row it lands on.
    x0: usize,
}

impl Sink for ToCanvas<'_> {
    fn line(&mut self, y: usize, row: &[u32], w: usize, _interlace: bool) {
        if y >= self.h {
            return;
        }
        let at = y * self.w;
        for x in self.x0.min(w)..w {
            if row[x] != 0 {
                self.cv[at + x] = row[x];
            }
        }
    }
}

/// The tables an LZW walk fills in as it goes. They are the same size for every
/// image, so a player makes one and keeps it.
struct Sets {
    prefix: Vec<u16>,
    suffix: Vec<u8>,
    lead: Vec<u8>,
    len: Vec<u16>,
    stack: Vec<u8>,
}

impl Sets {
    fn new() -> Result<Sets, &'static str> {
        Ok(Sets {
            prefix: buffer(4096, 0u16)?,
            suffix: buffer(4096, 0u8)?,
            lead: buffer(4096, 0u8)?,
            len: buffer(4096, 0u16)?,
            stack: buffer(4097, 0u8)?,
        })
    }
}

/// The LZW data of one image, from the byte that holds the minimum code size.
/// `rows` is how many rows the reader still wants. The length in the data is not
/// trusted: the walk stops at the last row, at the end of the sub-block chain, or
/// at a code that is not in the table.
fn lzw<S: Sink>(
    d: &[u8],
    pos: usize,
    f: &mut Frame,
    rows: usize,
    pal: &[u32],
    t: &mut Sets,
    s: &mut S,
) -> Result<(), &'static str> {
    let min = *d.get(pos).ok_or("truncated gif")? as u32;
    if !(2..=8).contains(&min) {
        return Err("bad gif data");
    }
    let Sets { prefix, suffix, lead, len, stack } = &mut *t;
    let clear = 1usize << min;
    for i in 0..clear {
        suffix[i] = i as u8;
        lead[i] = i as u8;
        len[i] = 1;
    }
    let mut c = Codes { d, pos: pos + 1, left: 0, buf: 0, n: 0 };
    let (mut size, mut next, mut prev) = (min + 1, clear + 2, None::<usize>);
    while f.i < rows {
        let Some(code) = c.code(size) else { break };
        if code == clear {
            size = min + 1;
            next = clear + 2;
            prev = None;
            continue;
        }
        if code == clear + 1 {
            break;
        }
        let cur = match prev {
            Some(p) if code == next && next < 4096 => {
                prefix[next] = p as u16;
                suffix[next] = lead[p];
                lead[next] = lead[p];
                len[next] = len[p] + 1;
                next += 1;
                code
            }
            Some(p) if code < next => {
                if next < 4096 {
                    prefix[next] = p as u16;
                    suffix[next] = lead[code];
                    lead[next] = lead[p];
                    len[next] = len[p] + 1;
                    next += 1;
                }
                code
            }
            None if code < clear => code,
            _ => break,
        };
        if next == 1 << size && size < 12 {
            size += 1;
        }
        prev = Some(cur);
        let n = (len[cur] as usize).min(4096);
        let mut at = cur;
        for slot in stack[..n].iter_mut().rev() {
            *slot = suffix[at];
            at = prefix[at] as usize;
        }
        for &i in &stack[..n] {
            let x = f.left + f.x;
            if x < f.row.len() {
                f.row[x] = pal[i as usize];
            }
            f.x += 1;
            if f.x == f.fw {
                let w = f.row.len();
                f.flush(s, w);
                if f.i >= rows {
                    return Ok(());
                }
            }
        }
    }
    if f.x > 0 && f.i < rows {
        let w = f.row.len();
        f.flush(s, w);
    }
    Ok(())
}

pub fn decode(d: &[u8], want_w: u32, want_h: u32) -> Result<Image, &'static str> {
    let (w32, h32) = probe(d).ok_or("bad gif header")?;
    image::check(w32, h32)?;
    let (w, h) = (w32 as usize, h32 as usize);
    let mut pal = buffer(256, 0xFF00_0000u32)?;
    let flags = d[10];
    let mut pos = 13;
    if flags & 0x80 != 0 {
        pos = palette(d, pos, 2 << (flags & 7), &mut pal).ok_or("truncated gif")?;
    }
    let mut trans = None;
    loop {
        match d.get(pos) {
            Some(0x21) => {
                if d.get(pos + 1) == Some(&0xF9) && d.get(pos + 2) == Some(&4) {
                    let f = d.get(pos + 3).copied().unwrap_or(0);
                    trans = (f & 1 != 0).then(|| d.get(pos + 6).copied().unwrap_or(0));
                }
                pos = skip(d, pos + 2).ok_or("truncated gif")?;
            }
            Some(0x2C) => break,
            _ => return Err("gif has no image"),
        }
    }
    let packed = *d.get(pos + 9).ok_or("truncated gif")?;
    let mut f = Frame {
        left: le16(d, pos + 1),
        top: le16(d, pos + 3),
        fw: le16(d, pos + 5),
        fh: le16(d, pos + 7),
        interlace: packed & 0x40 != 0,
        x: 0,
        i: 0,
        row: buffer(w, 0)?,
    };
    pos += 10;
    if packed & 0x80 != 0 {
        pos = palette(d, pos, 2 << (packed & 7), &mut pal).ok_or("truncated gif")?;
    }
    if let Some(t) = trans {
        pal[t as usize] = 0;
    }
    let k = image::shift(w32, h32, want_w, want_h);
    let mut s = Shrink::new(w32, h32, k, f.interlace)?;
    let first = f.top.min(h);
    if !f.interlace {
        for y in 0..first {
            s.line(y).fill(0);
            s.commit(y);
        }
    }
    let mut t = Sets::new()?;
    let rows = if f.interlace { f.fh } else { f.fh.min(h.saturating_sub(f.top)) };
    lzw(d, pos, &mut f, rows, &pal, &mut t, &mut ToShrink { s: &mut s })?;
    if !f.interlace {
        let done = first + f.i.min(rows);
        for y in done..h {
            s.line(y).fill(0);
            s.commit(y);
        }
    }
    Ok(s.finish())
}

/// A delay below two hundredths of a second is no delay at all: every player
/// holds such a frame for a beat rather than flashing it and gone.
const FALL: u32 = 10;

/// What `Player::play` drew, and how long it stays up.
#[derive(Clone, Copy, Debug)]
pub struct Step {
    /// The frame's time on the screen, in milliseconds.
    pub ms: u32,
    /// The part of the canvas the frame changed, clipped to the canvas. Nothing
    /// outside it moved, so nothing outside it has to be drawn again.
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// The graphic control extension standing in front of a frame.
#[derive(Clone, Copy, Default)]
struct Gce {
    disposal: u8,
    cs: u32,
    trans: Option<u8>,
}

/// A place on the canvas.
type Rect = (usize, usize, usize, usize);

/// What a player moves while it plays, all of it, so that decoding one frame can
/// hold the file, the canvas and the tables at the same time.
struct Run {
    w: usize,
    h: usize,
    /// What the canvas starts as, and what a frame that disposes to the
    /// background is put back to: the picture's backdrop.
    base: u32,
    cv: Vec<u32>,
    gct: Box<[u32]>,
    pal: Vec<u32>,
    f: Frame,
    t: Sets,
    /// Where the block chain stands, and where it began before the first pass.
    pos: usize,
    first: usize,
    /// Whether the canvas was wiped for a new pass, which is ground an app has
    /// to redraw whole rather than only where the next frame lands.
    wiped: bool,
    gce: Gce,
    /// The canvas as it was under the frame whose disposal may ask for it.
    hold: Vec<u32>,
    held: Rect,
    /// The frame last shown, and how it asked to be cleaned up.
    prev: Rect,
    disposal: u8,
    /// How many times the file asked to play, as read. None never asked.
    looped: Option<u32>,
    /// Passes left to play after this one; -1 plays for ever, 0 stops at the end.
    left: i64,
    played: usize,
    one: bool,
    over: bool,
}

/// An animated GIF, played one frame at a time.
///
/// `decode` builds a whole picture at once, which is what a thumbnail wants and
/// what a picture with eight hundred frames cannot afford. A player keeps the
/// file's bytes instead and decodes from them when a frame comes due, holding one
/// canvas rather than the frames: a minute at ten frames a second is six hundred
/// frames on the screen and one on the heap.
///
/// The canvas is what an app draws — the picture at full size over the backdrop
/// it asked for — and `play` reports which rectangle of it the frame changed, so
/// a frame that touches a corner costs the corner. A GIF has one-bit transparency,
/// which is why the canvas can stay opaque: a transparent pixel shows the
/// backdrop, the same picture `decode` and `Screen::from_image` make of a still.
///
/// Damage is answered by the end of the animation, never by a panic. The canvas
/// keeps the frames that decoded, and a file that stops in the middle of a frame
/// leaves that frame's rows as they arrived, which is what `decode` does with a
/// still whose data runs out. The frame count is not in the header: `one` says
/// whether a second frame follows once the first has been played, so a picture
/// with a single frame costs an app nothing it did not pay before.
pub struct Player {
    d: Box<[u8]>,
    r: Run,
}

impl Player {
    /// Read the header of a GIF and get ready to play it. `base` is what shows
    /// through wherever the picture is transparent and what a frame that disposes
    /// to the background is restored to. The size limits are the ones every
    /// decoder in this module keeps.
    pub fn open(d: &[u8], base: u32) -> Result<Player, &'static str> {
        if !d.starts_with(b"GIF87a") && !d.starts_with(b"GIF89a") {
            return Err("bad gif header");
        }
        let (w32, h32) = probe(d).ok_or("bad gif header")?;
        image::check(w32, h32)?;
        let (w, h) = (w32 as usize, h32 as usize);
        let mut gct = buffer(256, 0xFF00_0000u32)?;
        let flags = d[10];
        let mut pos = 13;
        if flags & 0x80 != 0 {
            pos = palette(d, pos, 2 << (flags & 7), &mut gct).ok_or("truncated gif")?;
        }
        let mut r = Run {
            w,
            h,
            base,
            cv: buffer(w * h, base)?,
            gct: gct.into_boxed_slice(),
            pal: buffer(256, 0xFF00_0000u32)?,
            f: Frame { left: 0, top: 0, fw: 0, fh: 0, interlace: false, x: 0, i: 0, row: Vec::new() },
            t: Sets::new()?,
            pos,
            first: pos,
            wiped: false,
            gce: Gce::default(),
            hold: Vec::new(),
            held: (0, 0, 0, 0),
            prev: (0, 0, 0, 0),
            disposal: 0,
            looped: None,
            left: 0,
            played: 0,
            one: false,
            over: false,
        };
        count(&mut r, d);
        Ok(Player { d: d.into(), r })
    }

    /// The picture as it stands: `size` pixels of XRGB, row by row.
    pub fn canvas(&self) -> &[u32] {
        &self.r.cv
    }

    pub fn size(&self) -> (u32, u32) {
        (self.r.w as u32, self.r.h as u32)
    }

    /// How many frames have been shown.
    pub fn played(&self) -> usize {
        self.r.played
    }

    /// The loop count the file asked for, or None when it never asked and plays
    /// once. Zero is for ever.
    pub fn loops(&self) -> Option<u32> {
        self.r.looped
    }

    /// Nothing is left to show: the file has one frame, the loop count ran out,
    /// or the data gave out. An app that sees this can stop its timer and let go
    /// of the player.
    pub fn over(&self) -> bool {
        self.r.over
    }

    /// True once the first frame has been shown and no second frame follows
    /// anywhere in the file, a loop count included.
    pub fn one(&self) -> bool {
        self.r.one
    }
}

/// Walk the block chain to the next image descriptor, taking in the extensions
/// that stand in front of it. None is the end of the animation.
fn find(r: &mut Run, d: &[u8]) -> Option<usize> {
    loop {
        let pos = r.pos;
        match d.get(pos) {
            Some(0x2C) => return Some(pos),
            Some(0x21) => {
                match d.get(pos + 1) {
                    Some(0xF9) if d.get(pos + 2) == Some(&4) && pos + 7 < d.len() => {
                        let f = d[pos + 3];
                        r.gce = Gce {
                            disposal: (f >> 2) & 7,
                            cs: le16(d, pos + 4) as u32,
                            trans: (f & 1 != 0).then(|| d[pos + 6]),
                        };
                    }
                    Some(0xFF) if r.looped.is_none() => {
                        if let Some(n) = netscape(d, pos) {
                            // The count is how many times the picture plays, and
                            // zero how often it does not stop.
                            r.looped = Some(n);
                            r.left = if n == 0 { -1 } else { i64::from(n) - 1 };
                        }
                    }
                    _ => {}
                }
                match skip(d, pos + 2) {
                    Some(p) => r.pos = p.min(d.len()),
                    None => {
                        r.over = true;
                        return None;
                    }
                }
            }
            Some(0x3B) | None => {
                if !rewind(r) {
                    r.over = true;
                    return None;
                }
            }
            // Anything else is a file that stopped making sense.
            Some(_) => {
                r.over = true;
                return None;
            }
        }
    }
}

/// How many times the file asks to play, read off the blocks in front of the first
/// frame so that `loops` can answer before anything has been shown. Those blocks
/// are read again, along with everything else, when the frames are played.
fn count(r: &mut Run, d: &[u8]) {
    let mut pos = r.first;
    while let Some(&b) = d.get(pos) {
        match b {
            0x21 => {
                if d.get(pos + 1) == Some(&0xFF) {
                    if let Some(n) = netscape(d, pos) {
                        r.looped = Some(n);
                        r.left = if n == 0 { -1 } else { i64::from(n) - 1 };
                        return;
                    }
                }
                pos = match skip(d, pos + 2) {
                    Some(p) => p,
                    None => return,
                };
            }
            // The frames have started; nothing past here is a loop count.
            _ => return,
        }
    }
}

/// Begin another pass over the frames from the first block after the header, with
/// the canvas back where it started. A pass that met no frame is the last one: the
/// next would read the same blocks, and a file that loops for ever and was cut off
/// before its first picture would never be let go of.
fn rewind(r: &mut Run) -> bool {
    if r.left == 0 || r.played == 0 {
        return false;
    }
    if r.left > 0 {
        r.left -= 1;
    }
    let Run { pos, first, gce, disposal, prev, cv, base, held, wiped, .. } = r;
    *pos = *first;
    *gce = Gce::default();
    *disposal = 0;
    *prev = (0, 0, 0, 0);
    *held = (0, 0, 0, 0);
    *wiped = true;
    cv.fill(*base);
    true
}

impl Player {
    /// Show the next frame: put the canvas back the way the last one asked,
    /// decode this one onto it, and say what changed and for how long. None is
    /// the end, and the canvas is then the last good frame.
    pub fn play(&mut self) -> Option<Step> {
        if self.r.over {
            return None;
        }
        // The file on one side, everything that moves on the other, so that
        // decoding can read one and write the other at the same time.
        let Self { d, r } = &mut *self;
        let d: &[u8] = d;
        let at = find(r, d)?;
        let gce = r.gce;
        r.gce = Gce::default();
        // A new pass began behind this frame, so the whole canvas is ground to
        // redraw; otherwise only what the frame itself and the last one's
        // disposal touch.
        let whole = (0, 0, r.w, r.h);
        let mut dirty = union(if core::mem::take(&mut r.wiped) { whole } else { (0, 0, 0, 0) }, dispose(r));
        if d.len() < at + 11 {
            r.over = true;
            return None;
        }
        let packed = d[at + 9];
        let (left, top, fw, fh) = (le16(d, at + 1), le16(d, at + 3), le16(d, at + 5), le16(d, at + 7));
        let interlace = packed & 0x40 != 0;
        let mut data = at + 10;
        let (w, h) = (r.w, r.h);
        r.pal.copy_from_slice(&r.gct);
        if packed & 0x80 != 0 {
            match palette(d, data, 2 << (packed & 7), &mut r.pal) {
                Some(p) => data = p,
                None => {
                    r.over = true;
                    return None;
                }
            }
        }
        if let Some(t) = gce.trans {
            r.pal[t as usize & 255] = 0;
        }
        let rect = clip(left, top, fw, fh, w, h);
        dirty = union(dirty, rect);
        r.played += 1;
        // A frame that lands outside the canvas, or has no room left in it,
        // paints nothing and undoes nothing. Its time still passes.
        if rect.2 > 0 && rect.3 > 0 {
            if gce.disposal == 3 {
                save(r, rect);
            }
            let Run { f, t, cv, pal, .. } = r;
            f.left = left;
            f.top = top;
            f.fw = fw;
            f.fh = fh;
            f.interlace = interlace;
            f.x = 0;
            f.i = 0;
            if f.row.len() != w {
                f.row.clear();
                f.row.resize(w, 0);
            }
            let rows = if interlace { fh } else { fh.min(h - top.min(h)) };
            if lzw(d, data, f, rows, &pal[..], t, &mut ToCanvas { cv, w, h, x0: left.min(w) }).is_err() {
                r.over = true;
                return None;
            }
        }
        match skip(d, data + 1) {
            Some(p) => r.pos = p.min(d.len()),
            None => {
                r.over = true;
                return None;
            }
        }
        if r.played == 1 {
            r.one = !more(r, d);
        }
        // Nothing follows and no pass is left: the frame just shown is the last,
        // so an app need not come back to be told.
        if r.pos >= d.len() || (r.left == 0 && !more(r, d)) {
            r.over = true;
        }
        (r.prev, r.disposal) = (rect, gce.disposal);
        Some(Step {
            ms: if gce.cs < 2 { FALL * 10 } else { gce.cs * 10 },
            x: dirty.0 as u32,
            y: dirty.1 as u32,
            w: dirty.2 as u32,
            h: dirty.3 as u32,
        })
    }
}

/// Put the canvas back the way the frame just shown asked. The rectangle it
/// changed, which is what drawing has to cover.
fn dispose(r: &mut Run) -> Rect {
    let (dsp, prev) = (r.disposal, r.prev);
    r.disposal = 0;
    r.prev = (0, 0, 0, 0);
    match dsp {
        2 => {
            fill(r, prev);
            prev
        }
        3 if prev.2 > 0 => {
            let Run { cv, hold, held, w, .. } = r;
            let (x, y, rw, rh) = *held;
            for j in 0..rh {
                let (at, from) = ((y + j) * *w + x, j * rw);
                if at + rw <= cv.len() && from + rw <= hold.len() {
                    cv[at..at + rw].copy_from_slice(&hold[from..from + rw]);
                }
            }
            hold.clear();
            prev
        }
        // 0 is unspecified and 1 says leave it: either way the frame stays up.
        _ => (0, 0, 0, 0),
    }
}

/// Restore a rectangle of the canvas to the backdrop.
fn fill(r: &mut Run, rect: Rect) {
    let Run { cv, w, base, .. } = r;
    for j in 0..rect.3 {
        let at = (rect.1 + j) * *w + rect.0;
        if at + rect.2 <= cv.len() {
            cv[at..at + rect.2].fill(*base);
        }
    }
}

/// Copy the canvas under a frame that may ask to be put back. Bounded by the
/// frame, which is bounded by the canvas, and allocated once and kept after.
fn save(r: &mut Run, rect: Rect) {
    let Run { cv, hold, held, w, .. } = r;
    let (x, y, rw, rh) = rect;
    hold.clear();
    hold.reserve(rw * rh);
    for j in 0..rh {
        let at = (y + j) * *w + x;
        if at + rw <= cv.len() {
            hold.extend_from_slice(&cv[at..at + rw]);
        }
    }
    *held = rect;
}

/// Whether another image descriptor follows, without the reader moving. The blocks
/// in between are stepped over by their own lengths, so this costs what the
/// extensions in front of the next frame cost.
fn more(r: &Run, d: &[u8]) -> bool {
    let mut pos = r.pos;
    while let Some(&b) = d.get(pos) {
        pos = match b {
            0x2C => return true,
            0x3B => return false,
            0x21 => skip(d, pos + 2).unwrap_or(d.len()),
            _ => return false,
        };
        if pos >= d.len() {
            return false;
        }
    }
    false
}

/// The reader for an animated GIF, or None when the file is not a GIF, will not
/// decode, or has a picture bigger than `max` on a side. A player holds a canvas
/// of the whole picture, so an app that cannot show a picture that large has no
/// use for one and asks for the still picture instead.
///
/// ```no_run
/// # use bramble_gui::image;
/// # fn one(bytes: &[u8]) {
/// if let Some(mut play) = image::animate(bytes, 0xFF000000, 4096) {
///     while let Some(step) = play.play() {
///         // draw play.canvas(), then wait step.ms; only step's rectangle moved
///     }
/// }
/// # }
/// ```
pub fn animate(d: &[u8], base: u32, max: u32) -> Option<Player> {
    let (w, h) = probe(d)?;
    if w > max || h > max {
        return None;
    }
    Player::open(d, base).ok()
}

/// The loop count of a NETSCAPE application extension, the only one any encoder
/// uses to say how many times a picture plays.
fn netscape(d: &[u8], pos: usize) -> Option<u32> {
    let b = d.get(pos + 2..pos + 18)?;
    if b[0] == 11 && b[1..9].starts_with(b"NETSCAPE") && matches!(b[9], b'1' | b'2') && b[10] == b'.' && b[12] == 3 && b[13] == 1 {
        Some(le16(d, pos + 16) as u32)
    } else {
        None
    }
}

/// The part of a frame that lands on the canvas.
fn clip(x: usize, y: usize, w: usize, h: usize, cw: usize, ch: usize) -> Rect {
    let (x, y) = (x.min(cw), y.min(ch));
    (x, y, w.min(cw - x), h.min(ch - y))
}

fn union(a: Rect, b: Rect) -> Rect {
    if a.2 == 0 || a.3 == 0 {
        b
    } else if b.2 == 0 || b.3 == 0 {
        a
    } else {
        let (x0, y0) = (a.0.min(b.0), a.1.min(b.1));
        let (x1, y1) = ((a.0 + a.2).max(b.0 + b.2), (a.1 + a.3).max(b.1 + b.3));
        (x0, y0, x1 - x0, y1 - y0)
    }
}
