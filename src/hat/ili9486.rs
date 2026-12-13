pub const WIDTH: u16 = 480;
pub const HEIGHT: u16 = 320;

pub const SLPOUT: u8 = 0x11;
pub const NORON: u8 = 0x13;
pub const INVOFF: u8 = 0x20;
pub const INVON: u8 = 0x21;
pub const DISPON: u8 = 0x29;
pub const CASET: u8 = 0x2A;
pub const PASET: u8 = 0x2B;
pub const RAMWR: u8 = 0x2C;
pub const MADCTL: u8 = 0x36;
pub const COLMOD: u8 = 0x3A;

pub const MY: u8 = 0x80;
pub const MX: u8 = 0x40;
pub const MV: u8 = 0x20;
pub const BGR: u8 = 0x08;
pub const PIXEL_16: u8 = 0x55;

pub const MODE_ORIENT: u8 = 0x03;
pub const MODE_BGR: u8 = 0x04;
pub const MODE_INVERT: u8 = 0x08;
pub const MODE_DEFAULT: u8 = MODE_BGR;

pub const RESET_LOW_US: u64 = 20;
pub const RESET_WAIT_US: u64 = 120_000;
pub const SLEEP_OUT_US: u64 = 120_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Word {
    Cmd(u16),
    Data(u16),
}

impl Word {
    pub fn dc(self) -> bool {
        matches!(self, Word::Data(_))
    }

    pub fn bits(self) -> u16 {
        match self {
            Word::Cmd(v) | Word::Data(v) => v,
        }
    }
}

pub const fn cmd(c: u8) -> Word {
    Word::Cmd(c as u16)
}

pub const fn data(d: u8) -> Word {
    Word::Data(d as u16)
}

pub fn madctl(mode: u8) -> u8 {
    let orient = match mode & MODE_ORIENT {
        0 => MV,
        1 => MV | MX | MY,
        2 => MV | MX,
        _ => MV | MY,
    };
    orient | if mode & MODE_BGR != 0 { BGR } else { 0 }
}

pub const PWCTRL3: u8 = 0xC2;
pub const VMCTRL: u8 = 0xC5;
pub const PGAMCTRL: u8 = 0xE0;
pub const NGAMCTRL: u8 = 0xE1;
pub const GAMMA_POSITIVE: [u8; 15] = [0x0F, 0x1F, 0x1C, 0x0C, 0x0F, 0x08, 0x48, 0x98, 0x37, 0x0A, 0x13, 0x04, 0x11, 0x0D, 0x00];
pub const GAMMA_NEGATIVE: [u8; 15] = [0x0F, 0x32, 0x2E, 0x0B, 0x0D, 0x05, 0x47, 0x75, 0x37, 0x06, 0x10, 0x03, 0x24, 0x20, 0x00];

pub fn setup(mode: u8) -> [Word; 6] {
    [cmd(COLMOD), data(PIXEL_16), cmd(MADCTL), data(madctl(mode)), cmd(if mode & MODE_INVERT != 0 { INVON } else { INVOFF }), cmd(NORON)]
}

pub fn tone() -> [Word; 40] {
    let mut out = [cmd(NORON); 40];
    out[0] = cmd(PWCTRL3);
    out[1] = data(0x44);
    out[2] = cmd(VMCTRL);
    for w in &mut out[3..7] {
        *w = data(0x00);
    }
    out[7] = cmd(PGAMCTRL);
    for (w, &v) in out[8..23].iter_mut().zip(GAMMA_POSITIVE.iter()) {
        *w = data(v);
    }
    out[23] = cmd(NGAMCTRL);
    for (w, &v) in out[24..39].iter_mut().zip(GAMMA_NEGATIVE.iter()) {
        *w = data(v);
    }
    out
}

pub fn window(x: u16, y: u16, w: u16, h: u16) -> [Word; 11] {
    let (x1, y1) = (x + w - 1, y + h - 1);
    [
        cmd(CASET),
        data((x >> 8) as u8),
        data(x as u8),
        data((x1 >> 8) as u8),
        data(x1 as u8),
        cmd(PASET),
        data((y >> 8) as u8),
        data(y as u8),
        data((y1 >> 8) as u8),
        data(y1 as u8),
        cmd(RAMWR),
    ]
}

#[inline(always)]
pub fn rgb565(px: u32) -> u16 {
    (((px >> 8) & 0xF800) | ((px >> 5) & 0x07E0) | ((px >> 3) & 0x001F)) as u16
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

pub fn clip(x: i64, y: i64, w: i64, h: i64) -> Option<Rect> {
    let (x0, y0) = (x.max(0), y.max(0));
    let (x1, y1) = ((x.saturating_add(w)).min(WIDTH as i64), (y.saturating_add(h)).min(HEIGHT as i64));
    (x1 > x0 && y1 > y0).then(|| Rect { x: x0 as u16, y: y0 as u16, w: (x1 - x0) as u16, h: (y1 - y0) as u16 })
}

pub fn rows_within(w: u16, budget: u32) -> u16 {
    (budget / w.max(1) as u32).clamp(1, HEIGHT as u32) as u16
}

pub const BARS: [u32; 8] = [0xFFFFFF, 0xFFFF00, 0x00FFFF, 0x00FF00, 0xFF00FF, 0xFF0000, 0x0000FF, 0x000000];

pub fn test_pixel(x: u16, y: u16) -> u16 {
    if x < 40 && y < 40 {
        return 0x0000;
    }
    if y >= HEIGHT - 40 {
        let v = (x as u32 * 255 / (WIDTH as u32 - 1)) & 0xFF;
        return rgb565(v << 16 | v << 8 | v);
    }
    rgb565(BARS[(x as usize * BARS.len()) / WIDTH as usize])
}
