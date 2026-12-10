use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::rgb;

pub struct Palette {
    pub dark: bool,
    pub window: u32,
    pub content: u32,
    pub sidebar: u32,
    pub sidebar_off: u32,
    pub toolbar: u32,
    pub toolbar_off: u32,
    pub card: u32,
    pub card_border: u32,
    pub line: u32,
    pub divider: u32,
    pub text: u32,
    pub dim: u32,
    pub faint: u32,
    pub stripe: u32,
    pub control: u32,
    pub button: u32,
    pub button_border: u32,
    pub field: u32,
    pub menu: u32,
    pub menu_border: u32,
    pub menu_sep: u32,
    pub alert: u32,
    pub title: u32,
    pub title_off: u32,
    pub title_text: u32,
    pub title_text_off: u32,
    pub selection_off: u32,
    pub hover: u32,
    pub edge: u32,
    pub edge_off: u32,
    pub track: u32,
    pub tooltip: u32,
    pub glyph: u32,
    pub fill: u32,
    pub knob_edge: u32,
}

const fn argb(a: u8, r: u8, g: u8, b: u8) -> u32 {
    let k = a as u32;
    k << 24 | ((r as u32 * k + 127) / 255) << 16 | ((g as u32 * k + 127) / 255) << 8 | ((b as u32 * k + 127) / 255)
}

pub static LIGHT: Palette = Palette {
    dark: false,
    window: rgb(246, 246, 247),
    content: rgb(255, 255, 255),
    sidebar: rgb(232, 232, 236),
    sidebar_off: rgb(242, 242, 244),
    toolbar: rgb(246, 246, 247),
    toolbar_off: rgb(250, 250, 250),
    card: rgb(255, 255, 255),
    card_border: argb(22, 0, 0, 0),
    line: rgb(232, 232, 234),
    divider: rgb(214, 214, 218),
    text: rgb(29, 29, 31),
    dim: rgb(134, 134, 139),
    faint: rgb(176, 176, 182),
    stripe: rgb(244, 245, 247),
    control: rgb(226, 226, 230),
    button: rgb(255, 255, 255),
    button_border: argb(40, 0, 0, 0),
    field: rgb(255, 255, 255),
    menu: argb(250, 242, 242, 244),
    menu_border: argb(45, 0, 0, 0),
    menu_sep: rgb(214, 214, 217),
    alert: argb(252, 238, 238, 240),
    title: rgb(234, 234, 236),
    title_off: rgb(246, 246, 247),
    title_text: rgb(77, 77, 80),
    title_text_off: rgb(168, 168, 172),
    selection_off: rgb(208, 208, 212),
    hover: argb(26, 0, 0, 0),
    edge: argb(60, 0, 0, 0),
    edge_off: argb(40, 0, 0, 0),
    track: rgb(218, 218, 222),
    tooltip: argb(240, 236, 236, 238),
    glyph: rgb(80, 80, 84),
    fill: argb(14, 0, 0, 0),
    knob_edge: argb(36, 0, 0, 0),
};

pub static DARK: Palette = Palette {
    dark: true,
    window: rgb(32, 32, 34),
    content: rgb(30, 30, 32),
    sidebar: rgb(46, 46, 50),
    sidebar_off: rgb(40, 40, 42),
    toolbar: rgb(40, 40, 43),
    toolbar_off: rgb(36, 36, 38),
    card: rgb(44, 44, 47),
    card_border: argb(26, 255, 255, 255),
    line: rgb(60, 60, 64),
    divider: rgb(18, 18, 20),
    text: rgb(236, 236, 238),
    dim: rgb(152, 152, 158),
    faint: rgb(96, 96, 102),
    stripe: rgb(37, 37, 40),
    control: rgb(70, 70, 75),
    button: rgb(88, 88, 92),
    button_border: argb(30, 255, 255, 255),
    field: rgb(28, 28, 30),
    menu: argb(250, 44, 44, 48),
    menu_border: argb(50, 255, 255, 255),
    menu_sep: rgb(72, 72, 76),
    alert: argb(252, 48, 48, 52),
    title: rgb(54, 54, 58),
    title_off: rgb(42, 42, 44),
    title_text: rgb(224, 224, 228),
    title_text_off: rgb(122, 122, 128),
    selection_off: rgb(76, 76, 80),
    hover: argb(30, 255, 255, 255),
    edge: argb(90, 0, 0, 0),
    edge_off: argb(70, 0, 0, 0),
    track: rgb(78, 78, 84),
    tooltip: argb(240, 52, 52, 56),
    glyph: rgb(210, 210, 214),
    fill: argb(22, 255, 255, 255),
    knob_edge: argb(60, 0, 0, 0),
};

static ON: AtomicBool = AtomicBool::new(false);

pub fn get() -> &'static Palette {
    if ON.load(Ordering::Relaxed) { &DARK } else { &LIGHT }
}

pub fn dark() -> bool {
    ON.load(Ordering::Relaxed)
}

pub fn set_dark(on: bool) -> bool {
    ON.swap(on, Ordering::Relaxed) != on
}

static ACCENT: AtomicU32 = AtomicU32::new(rgb(0, 122, 255));

pub fn accent() -> u32 {
    ACCENT.load(Ordering::Relaxed)
}

pub fn set_accent(c: u32) {
    ACCENT.store(c, Ordering::Relaxed);
}

pub fn accent_pressed() -> u32 {
    crate::mix(accent(), crate::rgb(0, 0, 0), 46)
}

pub fn accent_hover() -> u32 {
    crate::mix(accent(), crate::rgb(255, 255, 255), 26)
}

pub fn accent_ring() -> u32 {
    crate::with_alpha(accent(), if dark() { 150 } else { 120 })
}
