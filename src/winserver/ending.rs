use alloc::string::String;

use crate::framebuffer::Framebuffer;
use crate::gfx::{Face, Rect, Surface, rgb, rgba};
use crate::println;
use crate::shutdown::Shutdown;
use bramble_draw::art;
use bramble_draw::metrics::M;
use bramble_draw::ui::draw_centered;

const BLACK: u32 = rgb(0, 0, 0);
const GREY: u32 = rgb(170, 170, 170);
const WHITE: u32 = rgb(255, 255, 255);

pub struct Ending {
    fb: Framebuffer,
    back: Surface,
    m: M,
    shown: (String, f32),
}

impl Ending {
    pub fn new(fb: Framebuffer, s: &Shutdown) -> Ending {
        let mut e = Ending { fb, back: Surface::new(fb.width as i32, fb.height as i32, BLACK), m: M::new(fb.height as i32), shown: (String::from(s.status()), s.progress()) };
        e.draw(s, true);
        e
    }

    pub fn update(&mut self, s: &Shutdown) {
        if self.shown.0 != s.status() || self.shown.1 != s.progress() {
            self.shown = (String::from(s.status()), s.progress());
            self.draw(s, false);
        }
    }

    fn draw(&mut self, s: &Shutdown, full: bool) {
        let m = self.m;
        let (w, h) = (self.back.w, self.back.h);
        let logo = m.p(84.0);
        let top = h / 2 - logo;
        let title = top + logo + m.p(44.0);
        let status = title + m.p(26.0);
        let bar = Rect::new((w - m.p(220.0)) / 2, status + m.p(20.0), m.p(220.0), m.p(6.0));
        let area = Rect::new(0, status - m.p(18.0), w, bar.bottom() + m.p(4.0) - (status - m.p(18.0)));
        let back = &mut self.back;
        let clip = back.bounds();
        if full {
            back.fill(clip, BLACK);
            art::mark(back, ((w - logo) / 2) as f32, top as f32, logo as f32, art::Look::Mono(WHITE));
            draw_centered(back, w / 2, title, Face::Bold, m.f(17.0), if s.reboot { "Restarting" } else { "Shutting Down" }, WHITE, clip);
            println!("desktop: shutdown screen bar at {} {} {}x{}", bar.x, bar.y, bar.w, bar.h);
        }
        back.fill(area, BLACK);
        draw_centered(back, w / 2, status, Face::Regular, m.small, s.status(), GREY, clip);
        back.rounded(bar, bar.h as f32 / 2.0, rgba(255, 255, 255, 60));
        let done = ((bar.w as f32 * s.progress()) as i32).clamp(bar.h, bar.w);
        back.rounded(Rect::new(bar.x, bar.y, done, bar.h), bar.h as f32 / 2.0, WHITE);
        self.present(if full { clip } else { area });
    }

    fn present(&self, r: Rect) {
        let r = r.intersect(&self.back.bounds());
        if r.w > 0 && r.h > 0 {
            super::display::blit(self.back.px.as_ptr() as usize, self.back.w as usize * 4, &self.fb, r);
        }
    }
}
