//! The wire of Screen Sharing: RFB 3.3 to 3.8 (RFC 6143), and Tight from the public protocol page.
//!
//! Nothing here knows the desktop: bytes from a viewer come out as `Msg`, a picture goes in and
//! comes out as bytes. `tools/rfb-host` runs this same file on the Mac against viewers that other
//! people wrote, which is the only test that finds a misreading of the RFC.
//! Section numbers in the comments are the RFC's.

use std::io::{self, Read, Write};

use jpeg_encoder::{ColorType, Encoder as Jpeg};
use miniz_oxide::deflate::core::{CompressorOxide, TDEFLFlush, compress, create_comp_flags_from_zip_params};

/// x, y, width, height.
pub type Rect = (i32, i32, i32, i32);

pub const RAW: i32 = 0;
pub const HEXTILE: i32 = 5;
pub const TIGHT: i32 = 7;
pub const ZRLE: i32 = 16;
/// Pseudo-encodings (7.8): what a viewer can do besides pictures.
pub const CURSOR: i32 = -239;
pub const DESKTOP_SIZE: i32 = -223;
/// -32 is the lowest JPEG quality a Tight viewer may ask for, -23 the highest. Without one of
/// these it gets no JPEG.
const QUALITY: core::ops::RangeInclusive<i32> = -32..=-23;

/// The most text taken from a viewer's clipboard. More is read past and dropped.
const CUT_MAX: usize = 1 << 20;
/// Low on purpose: the desktop's pictures are flat, and a Goldmont core has to keep up.
const ZLIB_LEVEL: i32 = 2;

// ---------------------------------------------------------------------------
// Login (7.1, 7.2.2)
// ---------------------------------------------------------------------------

fn reason<S: Write>(s: &mut S, why: &str) -> io::Result<()> {
    s.write_all(&(why.len() as u32).to_be_bytes())?;
    s.write_all(why.as_bytes())
}

/// The minor version out of "RFB 003.008\n". A version this server does not know is the next
/// lower one it does (7.1.1); the Mac's own 003.889 is 3.8.
fn minor(v: &[u8; 12]) -> Option<u32> {
    if &v[..4] != b"RFB " || v[7] != b'.' {
        return None;
    }
    let n: u32 = std::str::from_utf8(&v[8..11]).ok()?.parse().ok()?;
    Some(match n {
        0..=6 => 3,
        7 => 7,
        _ => 8,
    })
}

/// From the first byte to the SecurityResult. The server speaks first. `refuse` turns the viewer
/// away before it can try a password, and tells it why. The answer is whether the password was
/// right; an error is a viewer that went away or does not speak RFB.
pub fn login<S: Read + Write>(
    s: &mut S,
    refuse: Option<&str>,
    challenge: &[u8; 16],
    right: impl Fn(&[u8; 16], &[u8; 16]) -> bool,
) -> io::Result<bool> {
    s.write_all(b"RFB 003.008\n")?;
    let mut v = [0u8; 12];
    s.read_exact(&mut v)?;
    let Some(minor) = minor(&v) else {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not an RFB viewer"));
    };
    if let Some(why) = refuse {
        // No security types, then the reason (7.1.2). 3.3 says the same with a U32.
        s.write_all(if minor >= 7 { &[0][..] } else { &[0; 4][..] })?;
        reason(s, why)?;
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "refused"));
    }
    if minor >= 7 {
        s.write_all(&[1, 2])?;
        let mut choice = [0u8; 1];
        s.read_exact(&mut choice)?;
        if choice[0] != 2 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "the viewer chose a login it was not offered"));
        }
    } else {
        s.write_all(&2u32.to_be_bytes())?;
    }
    s.write_all(challenge)?;
    let mut answer = [0u8; 16];
    s.read_exact(&mut answer)?;
    let ok = right(challenge, &answer);
    s.write_all(&u32::from(!ok).to_be_bytes())?;
    if !ok && minor >= 8 {
        reason(s, "The password is wrong.")?;
    }
    Ok(ok)
}

/// ClientInit and ServerInit (7.3). The viewer's shared flag is read and not obeyed: several
/// viewers may always watch.
pub fn init<S: Read + Write>(s: &mut S, w: u32, h: u32, name: &str) -> io::Result<()> {
    let mut shared = [0u8; 1];
    s.read_exact(&mut shared)?;
    let mut m = Vec::with_capacity(24 + name.len());
    m.extend_from_slice(&(w as u16).to_be_bytes());
    m.extend_from_slice(&(h as u16).to_be_bytes());
    m.extend_from_slice(&NATIVE.wire());
    reason(&mut m, name)?;
    s.write_all(&m)
}

// ---------------------------------------------------------------------------
// Pixels (7.4)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PixelFormat {
    bits: u8,
    depth: u8,
    big: bool,
    max: [u32; 3],
    shift: [u32; 3],
}

/// What the desktop has, and what every viewer starts with: 0x00RRGGBB, little end first.
pub const NATIVE: PixelFormat = PixelFormat { bits: 32, depth: 24, big: false, max: [255; 3], shift: [16, 8, 0] };

impl PixelFormat {
    fn wire(&self) -> [u8; 16] {
        let mut b = [0u8; 16];
        b[0] = self.bits;
        b[1] = self.depth;
        b[2] = u8::from(self.big);
        b[3] = 1;
        for i in 0..3 {
            b[4 + i * 2..6 + i * 2].copy_from_slice(&(self.max[i] as u16).to_be_bytes());
            b[10 + i] = self.shift[i] as u8;
        }
        b
    }

    /// A format from a viewer. Colour maps are refused, and so is a format whose channels do not
    /// fit its own pixel: the shifts below rely on that.
    fn parse(b: &[u8]) -> Option<PixelFormat> {
        let bits = b[0];
        if !matches!(bits, 8 | 16 | 32) || b[3] == 0 {
            return None;
        }
        let mut f = PixelFormat { bits, depth: b[1], big: b[2] != 0, max: [0; 3], shift: [0; 3] };
        for i in 0..3 {
            let max = u32::from(u16::from_be_bytes([b[4 + i * 2], b[5 + i * 2]]));
            let shift = u32::from(b[10 + i]);
            if max == 0 || !(max + 1).is_power_of_two() || shift + max.count_ones() > u32::from(bits) {
                return None;
            }
            f.max[i] = max;
            f.shift[i] = shift;
        }
        Some(f)
    }

    /// 0x00RRGGBB to the viewer's number, each channel to the nearest step.
    #[inline]
    fn value(&self, p: u32) -> u32 {
        let c = [(p >> 16) & 255, (p >> 8) & 255, p & 255];
        if self.max == [255; 3] {
            return c[0] << self.shift[0] | c[1] << self.shift[1] | c[2] << self.shift[2];
        }
        (0..3).fold(0, |v, i| v | ((c[i] * self.max[i] + 127) / 255) << self.shift[i])
    }

    #[inline]
    fn put(&self, p: u32, out: &mut Vec<u8>) {
        let v = self.value(p);
        match (self.bits, self.big) {
            (8, _) => out.push(v as u8),
            (16, false) => out.extend_from_slice(&(v as u16).to_le_bytes()),
            (16, true) => out.extend_from_slice(&(v as u16).to_be_bytes()),
            (_, false) => out.extend_from_slice(&v.to_le_bytes()),
            (_, true) => out.extend_from_slice(&v.to_be_bytes()),
        }
    }

    /// Which bytes of a 32-bit pixel ZRLE sends (7.7.5, CPIXEL): the three that hold the colour
    /// when one of the four holds none of it, otherwise the whole pixel. The depth a viewer states
    /// is not asked: the Mac's Screen Sharing says 32, means 24 and hangs up on four bytes.
    fn cpixel(&self) -> core::ops::Range<usize> {
        let used = (0..3).fold(0, |v, i| v | self.max[i] << self.shift[i]);
        match self.bits {
            32 if used & 0xff00_0000 == 0 => if self.big { 1..4 } else { 0..3 },
            32 if used & 0xff == 0 => if self.big { 0..3 } else { 1..4 },
            bits => 0..usize::from(bits / 8),
        }
    }

    /// Tight's own short pixel: red, green, blue, but only for this one format.
    fn tight_short(&self) -> bool {
        self.bits == 32 && self.depth == 24 && self.max == [255; 3]
    }

    fn put_tight(&self, p: u32, out: &mut Vec<u8>) {
        if self.tight_short() {
            out.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
        } else {
            self.put(p, out);
        }
    }
}

// ---------------------------------------------------------------------------
// Messages from the viewer (7.5)
// ---------------------------------------------------------------------------

#[derive(PartialEq, Debug)]
pub enum Msg {
    Format(PixelFormat),
    Encodings(Vec<i32>),
    /// The viewer wants a picture. `whole`: it has lost this area and wants all of it; otherwise
    /// only what changed, whenever that is.
    Update { whole: bool, area: Rect },
    Key { down: bool, sym: u32 },
    /// Buttons as RFB numbers them: 1 left, 2 middle, 4 right, 8 and 16 the wheel up and down.
    Pointer { buttons: u8, x: i32, y: i32 },
    /// Latin-1 text.
    Cut(Vec<u8>),
}

#[derive(Default)]
pub struct Reader {
    buf: Vec<u8>,
    at: usize,
    skip: usize,
}

impl Reader {
    pub fn feed(&mut self, mut data: &[u8]) {
        let n = self.skip.min(data.len());
        self.skip -= n;
        data = &data[n..];
        self.buf.drain(..self.at);
        self.at = 0;
        self.buf.extend_from_slice(data);
    }

    /// The next whole message, nothing when more bytes are needed, or why the viewer has to go:
    /// a message that is not understood has no known length, so nothing after it can be read.
    pub fn next(&mut self) -> Result<Option<Msg>, &'static str> {
        loop {
            let b = &self.buf[self.at..];
            let Some(&kind) = b.first() else { return Ok(None) };
            let u16_at = |i: usize| u16::from_be_bytes([b[i], b[i + 1]]);
            let u32_at = |i: usize| u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
            let head = match kind {
                0 => 20,
                2 => 4,
                3 => 10,
                4 => 8,
                5 => 6,
                6 => 8,
                _ => return Err("a message of an unknown kind"),
            };
            if b.len() < head {
                return Ok(None);
            }
            let body = match kind {
                2 => usize::from(u16_at(2)) * 4,
                // A negative length is the extended clipboard, which this server never offers.
                6 => (u32_at(4) as i32).unsigned_abs() as usize,
                _ => 0,
            };
            if kind == 6 && (body > CUT_MAX || (u32_at(4) as i32) < 0) {
                let have = (b.len() - head).min(body);
                self.at += head + have;
                self.skip = body - have;
                continue;
            }
            if b.len() < head + body {
                return Ok(None);
            }
            let m = match kind {
                0 => Msg::Format(PixelFormat::parse(&b[4..20]).ok_or("a pixel format that is not supported")?),
                2 => Msg::Encodings(b[4..4 + body].chunks_exact(4).map(|c| i32::from_be_bytes([c[0], c[1], c[2], c[3]])).collect()),
                3 => Msg::Update {
                    whole: b[1] == 0,
                    area: (i32::from(u16_at(2)), i32::from(u16_at(4)), i32::from(u16_at(6)), i32::from(u16_at(8))),
                },
                4 => Msg::Key { down: b[1] != 0, sym: u32_at(4) },
                5 => Msg::Pointer { buttons: b[1], x: i32::from(u16_at(2)), y: i32::from(u16_at(4)) },
                _ => Msg::Cut(b[8..8 + body].to_vec()),
            };
            self.at += head + body;
            return Ok(Some(m));
        }
    }
}

// ---------------------------------------------------------------------------
// Pictures to the viewer (7.6, 7.7)
// ---------------------------------------------------------------------------

/// One zlib stream. It lives as long as the connection (7.7.6), so it must never be started anew.
struct Zlib(Box<CompressorOxide>);

impl Zlib {
    fn new() -> Zlib {
        Zlib(Box::new(CompressorOxide::new(create_comp_flags_from_zip_params(ZLIB_LEVEL, 15, 0))))
    }

    /// Compress all of `input` and flush to a whole byte, so that the viewer can read it now.
    fn squeeze(&mut self, mut input: &[u8], out: &mut Vec<u8>) {
        loop {
            let at = out.len();
            let room = input.len() / 2 + 1024;
            out.resize(at + room, 0);
            let (_, took, gave) = compress(&mut self.0, input, &mut out[at..], TDEFLFlush::Sync);
            out.truncate(at + gave);
            input = &input[took..];
            if input.is_empty() && gave < room {
                return;
            }
        }
    }
}

/// The colours of one tile, as long as there are few.
struct Palette {
    colours: Vec<u32>,
    slots: Vec<u16>,
    most: usize,
}

impl Palette {
    fn new() -> Palette {
        Palette { colours: Vec::with_capacity(256), slots: vec![0; 1024], most: 0 }
    }

    fn slot(&self, c: u32) -> usize {
        let mut i = (c.wrapping_mul(0x9E37_79B1) >> 22) as usize;
        while self.slots[i] != 0 && self.colours[usize::from(self.slots[i]) - 1] != c {
            i = (i + 1) & 1023;
        }
        i
    }

    /// Count the runs of equal pixels, and collect the colours unless there are more than `most`.
    fn scan(&mut self, px: &[u32], most: usize) -> usize {
        self.colours.clear();
        self.slots.fill(0);
        self.most = most;
        let mut runs = 0;
        let mut last = !px[0];
        for &p in px {
            if p == last {
                continue;
            }
            last = p;
            runs += 1;
            if self.colours.len() <= most {
                let i = self.slot(p);
                if self.slots[i] == 0 {
                    self.colours.push(p);
                    self.slots[i] = self.colours.len() as u16;
                }
            }
        }
        runs
    }

    fn few(&self) -> bool {
        self.colours.len() <= self.most
    }

    fn index(&self, c: u32) -> u8 {
        (self.slots[self.slot(c)] - 1) as u8
    }
}

/// The pointer's picture: 0xAARRGGBB, and the pixel that points.
pub struct Pointer {
    pub w: usize,
    pub h: usize,
    pub hot: (i32, i32),
    pub px: Vec<u32>,
}

pub struct Encoder {
    format: PixelFormat,
    encoding: i32,
    quality: Option<u8>,
    pub cursor: bool,
    pub resize: bool,
    zrle: Option<Zlib>,
    tight: [Option<Zlib>; 2],
    palette: Palette,
    px: Vec<u32>,
    work: Vec<u8>,
}

impl Encoder {
    pub fn new() -> Encoder {
        Encoder {
            format: NATIVE,
            encoding: RAW,
            quality: None,
            cursor: false,
            resize: false,
            zrle: None,
            tight: [None, None],
            palette: Palette::new(),
            px: Vec::new(),
            work: Vec::new(),
        }
    }

    pub fn format(&mut self, f: PixelFormat) {
        self.format = f;
    }

    /// The viewer's list, best first. Raw is always allowed; a number this server does not know is
    /// passed over.
    pub fn encodings(&mut self, list: &[i32]) {
        self.encoding = list.iter().copied().find(|e| matches!(*e, RAW | HEXTILE | TIGHT | ZRLE)).unwrap_or(RAW);
        self.quality = list.iter().copied().find(|e| QUALITY.contains(e)).map(|e| (e - QUALITY.start()) as u8);
        self.cursor = list.contains(&CURSOR);
        self.resize = list.contains(&DESKTOP_SIZE);
    }

    pub fn name(&self) -> &'static str {
        match self.encoding {
            HEXTILE => "Hextile",
            TIGHT => "Tight",
            ZRLE => "ZRLE",
            _ => "Raw",
        }
    }

    /// One FramebufferUpdate with these parts of `frame` (0x..RRGGBB, `stride` pixels a row), and
    /// the pointer's picture when there is a new one. The rectangles must lie inside the frame.
    pub fn update(&mut self, frame: &[u32], stride: usize, rects: &[Rect], pointer: Option<&Pointer>, out: &mut Vec<u8>) {
        let mut list: Vec<Rect> = Vec::with_capacity(rects.len());
        for &(x, y, w, h) in rects {
            if self.encoding != TIGHT {
                list.push((x, y, w, h));
                continue;
            }
            // Tight: at most 2048 wide, and short enough for its 22-bit lengths.
            for dy in (0..h).step_by(256) {
                for dx in (0..w).step_by(2048) {
                    list.push((x + dx, y + dy, (w - dx).min(2048), (h - dy).min(256)));
                }
            }
        }
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(&((list.len() + usize::from(pointer.is_some())) as u16).to_be_bytes());
        if let Some(p) = pointer {
            self.pointer(p, out);
        }
        let mut px = core::mem::take(&mut self.px);
        for (x, y, w, h) in list {
            px.clear();
            for row in y as usize..(y + h) as usize {
                let at = row * stride + x as usize;
                px.extend(frame[at..at + w as usize].iter().map(|p| p & 0xff_ffff));
            }
            rect(x, y, w, h, self.encoding, out);
            match self.encoding {
                HEXTILE => self.hextile(&px, w as usize, out),
                TIGHT => self.tight(&px, w as usize, h as usize, out),
                ZRLE => self.zrle(&px, w as usize, out),
                _ => px.iter().for_each(|&p| self.format.put(p, out)),
            }
        }
        self.px = px;
    }

    /// The tile at `tx`, `ty` of a picture `w` pixels wide, and the tile's own width.
    fn tile(px: &[u32], w: usize, tx: usize, ty: usize, side: usize, t: &mut Vec<u32>) -> usize {
        let h = px.len() / w;
        let tw = side.min(w - tx);
        t.clear();
        for row in ty..(ty + side).min(h) {
            t.extend_from_slice(&px[row * w + tx..row * w + tx + tw]);
        }
        tw
    }

    fn hextile(&mut self, px: &[u32], w: usize, out: &mut Vec<u8>) {
        let mut t = Vec::with_capacity(256);
        for ty in (0..px.len() / w).step_by(16) {
            for tx in (0..w).step_by(16) {
                let tw = Self::tile(px, w, tx, ty, 16, &mut t);
                let runs = self.palette.scan(&t, 2);
                let pixel = usize::from(self.format.bits / 8);
                if runs == 1 {
                    out.push(2);
                    self.format.put(t[0], out);
                } else if self.palette.few() && runs * 2 < t.len() * pixel {
                    // Two colours: the first is the ground, the other one lies on it in strips.
                    // Any tile says its colours again, because a raw one before it forgets them.
                    out.push(2 | 4 | 8);
                    self.format.put(t[0], out);
                    self.format.put(self.palette.colours[1], out);
                    let count = out.len();
                    out.push(0);
                    let mut n = 0u32;
                    for (y, row) in t.chunks(tw).enumerate() {
                        let mut x = 0;
                        while x < tw {
                            let len = row[x..].iter().take_while(|p| **p != t[0]).count();
                            if len > 0 {
                                out.extend_from_slice(&[(x << 4 | y) as u8, ((len - 1) << 4) as u8]);
                                n += 1;
                            }
                            x += len.max(1);
                        }
                    }
                    out[count] = n as u8;
                } else {
                    out.push(1);
                    t.iter().for_each(|&p| self.format.put(p, out));
                }
            }
        }
    }

    fn zrle(&mut self, px: &[u32], w: usize, out: &mut Vec<u8>) {
        let f = self.format;
        let part = f.cpixel();
        let size = part.len();
        let mut work = core::mem::take(&mut self.work);
        work.clear();
        let mut one = Vec::with_capacity(4);
        let mut put = |p: u32, to: &mut Vec<u8>| {
            one.clear();
            f.put(p, &mut one);
            to.extend_from_slice(&one[part.clone()]);
        };
        let length = |mut n: usize, to: &mut Vec<u8>| {
            n -= 1;
            while n >= 255 {
                to.push(255);
                n -= 255;
            }
            to.push(n as u8);
        };
        let mut t = Vec::with_capacity(64 * 64);
        // Tiles count from the corner of the rectangle, not of the screen.
        for ty in (0..px.len() / w).step_by(64) {
            for tx in (0..w).step_by(64) {
                let tw = Self::tile(px, w, tx, ty, 64, &mut t);
                let runs = self.palette.scan(&t, 16);
                if runs == 1 {
                    work.push(1);
                    put(t[0], &mut work);
                    continue;
                }
                let raw = t.len() * size;
                let plain = runs * (size + 1);
                if self.palette.few() {
                    let n = self.palette.colours.len();
                    let bits = match n {
                        2 => 1,
                        3 | 4 => 2,
                        _ => 4,
                    };
                    let packed = n * size + (tw * bits).div_ceil(8) * (t.len() / tw);
                    let indexed = n * size + runs * 2;
                    if packed.min(indexed) < raw.min(plain) {
                        work.push(if packed <= indexed { n } else { 128 + n } as u8);
                        self.palette.colours.iter().for_each(|&c| put(c, &mut work));
                        if packed <= indexed {
                            for row in t.chunks(tw) {
                                for cell in row.chunks(8 / bits) {
                                    let mut b = 0u8;
                                    for (i, &p) in cell.iter().enumerate() {
                                        b |= self.palette.index(p) << (8 - bits * (i + 1));
                                    }
                                    work.push(b);
                                }
                            }
                        } else {
                            for run in t.chunk_by(|a, b| a == b) {
                                let i = self.palette.index(run[0]);
                                if run.len() == 1 {
                                    work.push(i);
                                } else {
                                    work.push(i | 128);
                                    length(run.len(), &mut work);
                                }
                            }
                        }
                        continue;
                    }
                }
                if plain < raw {
                    work.push(128);
                    for run in t.chunk_by(|a, b| a == b) {
                        put(run[0], &mut work);
                        length(run.len(), &mut work);
                    }
                } else {
                    work.push(0);
                    t.iter().for_each(|&p| put(p, &mut work));
                }
            }
        }
        let at = out.len();
        out.extend_from_slice(&[0; 4]);
        self.zrle.get_or_insert_with(Zlib::new).squeeze(&work, out);
        let n = (out.len() - at - 4) as u32;
        out[at..at + 4].copy_from_slice(&n.to_be_bytes());
        self.work = work;
    }

    /// Tight. The first byte: the kind in the upper half (8 one colour, 9 JPEG, otherwise which
    /// stream, and 4 for "a filter follows"), streams to start anew in the lower half (never).
    fn tight(&mut self, px: &[u32], w: usize, h: usize, out: &mut Vec<u8>) {
        let f = self.format;
        let runs = self.palette.scan(px, 256);
        if runs == 1 {
            out.push(0x80);
            f.put_tight(px[0], out);
            return;
        }
        let few = self.palette.few();
        if let (Some(q), false, true) = (self.quality, few, w >= 16 && h >= 16 && f.bits > 8) {
            if let Some(jpeg) = jpeg(px, w, h, q) {
                out.push(0x90);
                tight_length(jpeg.len(), out);
                out.extend_from_slice(&jpeg);
                return;
            }
        }
        let mut work = core::mem::take(&mut self.work);
        work.clear();
        let stream = usize::from(few && f.bits > 8);
        if stream == 1 {
            let n = self.palette.colours.len();
            out.extend_from_slice(&[0x50, 1, (n - 1) as u8]);
            self.palette.colours.iter().for_each(|&c| f.put_tight(c, out));
            if n == 2 {
                for row in px.chunks(w) {
                    for cell in row.chunks(8) {
                        work.push(cell.iter().enumerate().fold(0, |b, (i, &p)| b | self.palette.index(p) << (7 - i)));
                    }
                }
            } else {
                work.extend(px.iter().map(|&p| self.palette.index(p)));
            }
        } else {
            out.push(0);
            px.iter().for_each(|&p| f.put_tight(p, &mut work));
        }
        // Fewer than 12 bytes go as they are, without a length.
        if work.len() < 12 {
            out.extend_from_slice(&work);
        } else {
            let mut packed = Vec::with_capacity(work.len() / 2 + 1024);
            self.tight[stream].get_or_insert_with(Zlib::new).squeeze(&work, &mut packed);
            tight_length(packed.len(), out);
            out.extend_from_slice(&packed);
        }
        self.work = work;
    }

    /// The Cursor pseudo-encoding (7.8.1): the pixels, then one bit for each that is not
    /// see-through.
    fn pointer(&self, p: &Pointer, out: &mut Vec<u8>) {
        rect(p.hot.0, p.hot.1, p.w as i32, p.h as i32, CURSOR, out);
        p.px.iter().for_each(|&p| self.format.put(p & 0xff_ffff, out));
        for row in p.px.chunks(p.w.max(1)) {
            for cell in row.chunks(8) {
                out.push(cell.iter().enumerate().fold(0, |b, (i, &p)| b | u8::from(p >> 24 >= 128) << (7 - i)));
            }
        }
    }
}

fn rect(x: i32, y: i32, w: i32, h: i32, encoding: i32, out: &mut Vec<u8>) {
    for v in [x, y, w, h] {
        out.extend_from_slice(&(v as u16).to_be_bytes());
    }
    out.extend_from_slice(&encoding.to_be_bytes());
}

/// Seven bits a byte, the low ones first; the third byte has all eight.
fn tight_length(n: usize, out: &mut Vec<u8>) {
    if n < 1 << 7 {
        out.push(n as u8);
    } else if n < 1 << 14 {
        out.extend_from_slice(&[(n & 127) as u8 | 128, (n >> 7) as u8]);
    } else {
        out.extend_from_slice(&[(n & 127) as u8 | 128, (n >> 7 & 127) as u8 | 128, (n >> 14) as u8]);
    }
}

fn jpeg(px: &[u32], w: usize, h: usize, level: u8) -> Option<Vec<u8>> {
    const STEPS: [u8; 10] = [20, 30, 40, 50, 60, 70, 78, 86, 92, 96];
    let rgb: Vec<u8> = px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
    let mut out = Vec::with_capacity(rgb.len() / 8);
    Jpeg::new(&mut out, STEPS[usize::from(level.min(9))]).encode(&rgb, w as u16, h as u16, ColorType::Rgb).ok()?;
    Some(out)
}

/// The screen has another size (7.8.2). Only for a viewer that asked for it, and alone in its
/// update, because what follows is drawn on the new screen.
pub fn resized(w: u32, h: u32, out: &mut Vec<u8>) {
    out.extend_from_slice(&[0, 0, 0, 1]);
    rect(0, 0, w as i32, h as i32, DESKTOP_SIZE, out);
}

/// Text for the viewer's clipboard (7.6.4), Latin-1.
pub fn cut(text: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(&[3, 0, 0, 0]);
    out.extend_from_slice(&(text.len() as u32).to_be_bytes());
    out.extend_from_slice(text);
}
