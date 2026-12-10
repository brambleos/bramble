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

    pub fn scaled(s: f32) -> Self {
        let p = |v: f32| crate::round(v * s);
        Self { s, menu_h: p(24.0), title_h: p(28.0), toolbar_h: p(52.0), radius: 10.0 * s, font: 13.0 * s, small: 11.0 * s, mono: 12.0 * s, icon: p(56.0) }
    }

    pub fn p(&self, v: f32) -> i32 {
        crate::round(v * self.s)
    }

    pub fn f(&self, v: f32) -> f32 {
        v * self.s
    }
}
