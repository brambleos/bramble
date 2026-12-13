use bramble_draw::splash::{BLACK, Splash};

use super::planes::Layer;
use super::{Desktop, Mode};
use crate::gfx::{Rect, Surface, mix};
use crate::timer;

const FADE_US: u64 = 450_000;
const STEP: u32 = 40;

pub struct Intro {
    image: Surface,
    start: u64,
    alpha: u32,
    frames: u64,
}

impl Intro {
    pub fn new(w: i32, h: i32) -> Intro {
        let look = Splash::new(w, h);
        let mut image = Surface::new(w, h, BLACK);
        look.draw(&mut image, (0, 0), "", "", 1.0, true);
        Intro { image, start: 0, alpha: 255, frames: 0 }
    }

    pub fn alpha(&self) -> u32 {
        self.alpha
    }

    pub fn paint(&self, back: &mut Surface, r: Rect) {
        back.copy_from(&self.image, 0, 0, r);
    }

    pub fn veil(&self, back: &mut Surface, r: Rect) {
        let r = r.intersect(&back.bounds()).intersect(&self.image.bounds());
        if self.alpha == 0 || r.is_empty() {
            return;
        }
        for y in r.y..r.bottom() {
            let row = (y * back.w) as usize;
            let from = (y * self.image.w) as usize;
            for x in r.x as usize..r.right() as usize {
                let d = &mut back.px[row + x];
                *d = mix(*d, self.image.px[from + x], self.alpha);
            }
        }
    }
}

impl Desktop {
    pub(super) fn tick_intro(&mut self, now: u64) {
        let Some(i) = &mut self.intro else { return };
        if !matches!(self.mode, Mode::Login(_)) {
            self.intro = None;
            self.full_damage();
            return;
        }
        if self.frames > 0 && i.start == 0 {
            i.start = now;
            i.frames = self.frames;
            crate::println!("desktop: fading from the boot logo to the login screen");
        }
        if i.start != 0 {
            let spent = timer::ticks_to_us(now.saturating_sub(i.start));
            i.alpha = ((255 * FADE_US.saturating_sub(spent) / FADE_US) as u32).max(i.alpha.saturating_sub(STEP));
            if i.alpha == 0 {
                crate::println!("desktop: the login screen replaced the boot logo in {} ms over {} frames", spent / 1000, self.frames - i.frames);
                self.intro = None;
            }
        }
        if self.floated(Layer::Intro) {
            self.planes_dirty = true;
        } else {
            self.full_damage();
        }
    }
}
