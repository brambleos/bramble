use crate::font::GLYPHS;
#[cfg(not(feature = "wyse"))]
use crate::display::{self, Report};
#[cfg(not(feature = "wyse"))]
use crate::mailbox::{self, Request};

const FALLBACK: (u32, u32) = (1280, 720);
const DEPTH: u32 = 32;
const PIXEL_ORDER_BGR: u32 = 0;
const BUS_TO_PHYS: u32 = 0x3FFF_FFFF;

#[derive(Clone, Copy)]
pub struct Framebuffer {
    pub base: usize,
    pub bus: u32,
    pub size: usize,
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub swap_rb: bool,
}

impl Framebuffer {
    pub const EMPTY: Self = Self { base: 0, bus: 0, size: 0, width: 0, height: 0, pitch: 0, swap_rb: false };

    #[cfg(not(feature = "wyse"))]
    pub fn allocate(ram_end: u64) -> (Result<Self, (&'static str, Self)>, Report) {
        let plan = display::plan();
        let hd = plan.firmware.map_or(display::HD, |(w, h)| (w.min(display::HD.0), h.min(display::HD.1)));
        let mut tries = [plan.target, hd, FALLBACK];
        let mut why = None;
        let mut tried = [None; 3];
        let mut last = Err(("the firmware did not answer the framebuffer request", Self::EMPTY));
        for i in 0..tries.len() {
            let (w, h) = tries[i];
            if tries[..i].contains(&(w, h)) {
                continue;
            }
            last = Self::request(w, h, ram_end);
            tried[i] = Some(((w, h), last.as_ref().map_or((0, 0), |fb| (fb.width, fb.height))));
            let fb = match last {
                Ok(fb) => fb,
                Err((reason, _)) => {
                    why.get_or_insert(reason);
                    continue;
                }
            };
            let output = crate::gpu::output_of(&fb);
            if i == 0 {
                if (fb.width, fb.height) != (w, h) {
                    why = Some("the firmware gave another size than asked");
                }
                if let Some((ow, oh)) = output
                    && ow < fb.width
                {
                    why = Some("the firmware runs HDMI below that and would scale the picture down, so the framebuffer follows the HDMI mode");
                    tries[1] = (ow, oh);
                    continue;
                }
            }
            if let Some((ow, _)) = output
                && ow > fb.width
            {
                why.get_or_insert("the firmware runs HDMI above the framebuffer size and scales the picture up");
            }
            return (Ok(fb), Report { plan, got: (fb.width, fb.height), output, why, tried });
        }
        let got = last.as_ref().map_or((0, 0), |fb| (fb.width, fb.height));
        (last, Report { plan, got, output: None, why, tried })
    }

    #[cfg(not(feature = "wyse"))]
    fn request(w: u32, h: u32, ram_end: u64) -> Result<Self, (&'static str, Self)> {
        let mut request = Request::new();
        let physical = request.tag(mailbox::TAG_SET_PHYSICAL_SIZE, &[w, h], 2);
        request.tag(mailbox::TAG_SET_VIRTUAL_SIZE, &[w, h], 2);
        let depth = request.tag(mailbox::TAG_SET_DEPTH, &[DEPTH], 1);
        let order = request.tag(mailbox::TAG_SET_PIXEL_ORDER, &[PIXEL_ORDER_BGR], 1);
        request.tag(mailbox::TAG_SET_VIRTUAL_OFFSET, &[0, 0], 2);
        let buffer = request.tag(mailbox::TAG_ALLOCATE_BUFFER, &[4096], 2);
        let pitch = request.tag(mailbox::TAG_GET_PITCH, &[], 1);
        let fail = |why| (why, Self::EMPTY);
        request.send().map_err(|_| fail("the firmware did not answer the framebuffer request"))?;
        let bus = request.value(buffer, 0).filter(|&b| b != 0).ok_or(fail("the firmware gave no framebuffer"))?;
        let mut fb = Self {
            base: 0,
            bus,
            size: request.value(buffer, 1).unwrap_or(0) as usize,
            width: request.value(physical, 0).unwrap_or(0),
            height: request.value(physical, 1).unwrap_or(0),
            pitch: request.value(pitch, 0).unwrap_or(0),
            swap_rb: request.value(order, 0).is_some_and(|o| o != PIXEL_ORDER_BGR),
        };
        if request.value(depth, 0) != Some(DEPTH) {
            return Err(("the firmware refused 32-bit colour", fb));
        }
        if fb.pitch == 0 && fb.width > 0 {
            fb.pitch = mailbox::pitch().unwrap_or(0);
        }
        let floor = crate::dma::pool_range().1;
        for low in [ram_end, floor] {
            for base in [bus & BUS_TO_PHYS, bus] {
                fb.base = base as usize;
                if fb.fits(low) {
                    return Ok(fb);
                }
            }
        }
        fb.base = (bus & BUS_TO_PHYS) as usize;
        Err(("the firmware's framebuffer does not add up", fb))
    }

    fn fits(&self, ram_end: u64) -> bool {
        let start = self.base as u64;
        let end = start + self.size as u64;
        start != 0
            && self.width > 0
            && self.height > 0
            && self.pitch >= self.width * 4
            && self.size >= self.pitch as usize * self.height as usize
            && start >= ram_end
            && end <= 1 << 32
    }

    pub fn fill(&self, color: u32) {
        for y in 0..self.height {
            let row = self.row(y);
            for x in 0..self.width as usize {
                unsafe { row.add(x).write_volatile(color) };
            }
        }
    }

    pub fn glyph(&self, x: u32, y: u32, ch: u8, scale: u32, fg: u32, bg: u32) {
        let glyph = &GLYPHS[(ch & 0x7f) as usize];
        for (gy, bits) in glyph.iter().enumerate() {
            for sy in 0..scale {
                let row = self.row(y + gy as u32 * scale + sy);
                for gx in 0..8u32 {
                    let color = if (bits >> gx) & 1 != 0 { fg } else { bg };
                    for sx in 0..scale {
                        let px = (x + gx * scale + sx) as usize;
                        unsafe { row.add(px).write_volatile(color) };
                    }
                }
            }
        }
    }

    pub fn pixel(&self, x: u32, y: u32) -> u32 {
        unsafe { self.row(y).add(x as usize).read_volatile() }
    }

    pub fn set_pixel(&self, x: u32, y: u32, color: u32) {
        unsafe { self.row(y).add(x as usize).write_volatile(color) }
    }

    fn row(&self, y: u32) -> *mut u32 {
        (self.base + y as usize * self.pitch as usize) as *mut u32
    }
}
