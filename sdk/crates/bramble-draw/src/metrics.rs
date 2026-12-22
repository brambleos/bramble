pub const SCALES: [u16; 5] = [100, 125, 150, 175, 200];
pub const HIDPI_WIDTH: i32 = 3000;
pub const HIDPI_SCALES: [u16; 5] = [100, 128, 150, 175, 200];
pub const SCALE_RANGE: core::ops::RangeInclusive<u16> = 100..=300;

pub fn scales_for(w: i32) -> &'static [u16] {
    if w >= HIDPI_WIDTH { &HIDPI_SCALES } else { &SCALES }
}

pub fn offered(percent: u16) -> bool {
    SCALES.contains(&percent) || HIDPI_SCALES.contains(&percent)
}

pub fn auto_scale(w: i32, h: i32) -> f32 {
    if w >= HIDPI_WIDTH { 2.0 } else { (h as f32 / 864.0).clamp(1.0, 2.5) }
}

pub fn looks_like(w: i32, h: i32, s: f32) -> (i32, i32) {
    (crate::round(w as f32 / s), crate::round(h as f32 / s))
}

#[derive(Clone, Copy)]
pub struct M {
    pub s: f32,
    pub menu_h: i32,
    pub title_h: i32,
    pub toolbar_h: i32,
    pub radius: f32,
    pub font: f32,
    pub small: f32,
    pub mono: f32,
    pub icon: i32,
}

impl M {
    pub fn new(h: i32) -> Self {
        Self::scaled((h as f32 / 864.0).clamp(1.0, 2.5))
    }

    pub fn chosen(h: i32, percent: u16) -> Self {
        if SCALE_RANGE.contains(&percent) { Self::scaled(percent as f32 / 100.0) } else { Self::new(h) }
    }

    pub fn screen(w: i32, h: i32) -> Self {
        Self::scaled(auto_scale(w, h))
    }

    pub fn chosen_for(w: i32, h: i32, percent: u16) -> Self {
        if SCALE_RANGE.contains(&percent) { Self::scaled(percent as f32 / 100.0) } else { Self::screen(w, h) }
    }

    pub fn scaled(s: f32) -> Self {
        let p = |v: f32| crate::round(v * s);
        Self { s, menu_h: p(24.0), title_h: p(28.0), toolbar_h: p(52.0), radius: if crate::theme::glass() { 23.0 } else { 10.0 } * s, font: 13.0 * s, small: 11.0 * s, mono: 12.0 * s, icon: p(56.0) }
    }

    pub fn p(&self, v: f32) -> i32 {
        crate::round(v * self.s)
    }

    pub fn f(&self, v: f32) -> f32 {
        v * self.s
    }

    pub fn hairline(&self) -> i32 {
        crate::snap_width(self.s)
    }

    pub fn stroke(&self, v: f32) -> f32 {
        crate::snap_width(v * self.s) as f32
    }

    pub fn radius(&self, v: f32) -> f32 {
        crate::round(v * self.s * 2.0) as f32 / 2.0
    }
}
