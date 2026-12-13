use crate::art::{self, Look};
use crate::metrics::M;
use crate::ui::draw_centered;
use crate::{Face, Rect, Surface, rgb, rgba};

pub const BLACK: u32 = rgb(0, 0, 0);
const GREY: u32 = rgb(170, 170, 170);
const WHITE: u32 = rgb(255, 255, 255);

#[derive(Clone, Copy)]
pub struct Splash {
    pub w: i32,
    pub h: i32,
    m: M,
    logo: i32,
    top: i32,
    title: i32,
    status: i32,
    pub bar: Rect,
}

impl Splash {
    pub fn new(w: i32, h: i32) -> Splash {
        let m = M::screen(w, h);
        let logo = m.p(84.0);
        let top = h / 2 - logo;
        let title = top + logo + m.p(44.0);
        let status = title + m.p(26.0);
        let bar = Rect::new((w - m.p(220.0)) / 2, status + m.p(20.0), m.p(220.0), m.p(6.0));
        Splash { w, h, m, logo, top, title, status, bar }
    }

    pub fn logo(&self) -> Rect {
        Rect::new((self.w - self.logo) / 2, self.top, self.logo, self.logo)
    }

    pub fn whole(&self) -> Rect {
        Rect::new(0, self.top, self.w, self.bar.bottom() + self.m.p(4.0) - self.top)
    }

    pub fn changing(&self) -> Rect {
        let y = self.status - self.m.p(18.0);
        Rect::new(0, y, self.w, self.bar.bottom() + self.m.p(4.0) - y)
    }

    pub fn draw(&self, s: &mut Surface, at: (i32, i32), title: &str, status: &str, progress: f32, full: bool) {
        let (dx, dy) = at;
        let clip = s.bounds();
        let cx = self.w / 2 - dx;
        if full {
            s.fill(clip, BLACK);
            art::mark(s, ((self.w - self.logo) / 2 - dx) as f32, (self.top - dy) as f32, self.logo as f32, Look::Mono(WHITE));
            if !title.is_empty() {
                draw_centered(s, cx, self.title - dy, Face::Bold, self.m.f(17.0), title, WHITE, clip);
            }
        }
        s.fill(self.changing().offset(-dx, -dy), BLACK);
        if !status.is_empty() {
            draw_centered(s, cx, self.status - dy, Face::Regular, self.m.small, status, GREY, clip);
        }
        let bar = self.bar.offset(-dx, -dy);
        let round = bar.h as f32 / 2.0;
        s.rounded(bar, round, rgba(255, 255, 255, 60));
        let done = ((bar.w as f32 * progress.clamp(0.0, 1.0)) as i32).clamp(bar.h, bar.w);
        s.rounded(Rect::new(bar.x, bar.y, done, bar.h), round, WHITE);
    }
}
