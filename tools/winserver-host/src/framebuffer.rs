#[derive(Clone, Copy, Debug)]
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
}
