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

pub static LIGHT: Palette = LIGHT_FLAT;
pub static DARK: Palette = DARK_FLAT;

const LIGHT_FLAT: Palette = Palette {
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

const DARK_FLAT: Palette = Palette {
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

/// The windows of Liquid Glass: white (or near black) to the edge with the
/// toolbar part of the page, borderless grey cards, flat grey controls.
pub static LIGHT_GLASS: Palette = Palette {
    window: rgb(255, 255, 255),
    sidebar: rgb(238, 238, 239),
    sidebar_off: rgb(242, 242, 243),
    toolbar: rgb(255, 255, 255),
    toolbar_off: rgb(255, 255, 255),
    card: rgb(247, 247, 247),
    card_border: 0,
    line: rgb(235, 235, 235),
    divider: rgb(226, 226, 228),
    // Apple's grey for second lines is lighter; this one holds 4.5:1 on a card.
    dim: rgb(108, 108, 113),
    control: rgb(228, 228, 228),
    button: rgb(228, 228, 228),
    button_border: 0,
    title: rgb(255, 255, 255),
    title_off: rgb(255, 255, 255),
    title_text: rgb(38, 38, 40),
    selection_off: rgb(215, 215, 216),
    track: rgb(223, 223, 223),
    ..LIGHT_FLAT
};

pub static DARK_GLASS: Palette = Palette {
    window: rgb(29, 29, 31),
    content: rgb(29, 29, 31),
    sidebar: rgb(36, 37, 42),
    sidebar_off: rgb(36, 37, 42),
    toolbar: rgb(29, 29, 31),
    toolbar_off: rgb(29, 29, 31),
    card: rgb(36, 36, 38),
    card_border: 0,
    line: rgb(46, 46, 48),
    divider: rgb(24, 24, 27),
    control: rgb(52, 52, 54),
    button: rgb(52, 52, 54),
    button_border: 0,
    title: rgb(29, 29, 31),
    title_off: rgb(29, 29, 31),
    selection_off: rgb(66, 67, 71),
    track: rgb(57, 57, 59),
    ..DARK_FLAT
};

static ON: AtomicBool = AtomicBool::new(false);

pub fn get() -> &'static Palette {
    match (glass(), ON.load(Ordering::Relaxed)) {
        (false, false) => &LIGHT,
        (false, true) => &DARK,
        (true, false) => &LIGHT_GLASS,
        (true, true) => &DARK_GLASS,
    }
}

pub fn dark() -> bool {
    ON.load(Ordering::Relaxed)
}

pub fn set_dark(on: bool) -> bool {
    ON.swap(on, Ordering::Relaxed) != on
}

/// Which material the desktop draws. Classic is the flat fill and the thin
/// frost the desktop has always had; Liquid Glass gives the surfaces a blurred
/// copy of what is behind them, a lit rim and an inner shade. The setting lives
/// with the other appearance preferences and reaches apps the same way dark
/// does, through the numbers below.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Style {
    Classic,
    Glass,
}

pub const STYLES: [Style; 2] = [Style::Classic, Style::Glass];

impl Style {
    pub fn id(self) -> u8 {
        match self {
            Style::Classic => 0,
            Style::Glass => 1,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Style::Classic => "classic",
            Style::Glass => "liquid glass",
        }
    }

    pub fn of(id: u8) -> Style {
        if id == 1 { Style::Glass } else { Style::Classic }
    }
}

static STYLE: AtomicU32 = AtomicU32::new(0);

pub fn style() -> Style {
    Style::of(STYLE.load(Ordering::Relaxed) as u8)
}

/// True when the desktop is in Liquid Glass.
pub fn glass() -> bool {
    style() == Style::Glass
}

/// Returns true when this changed the material, so the desktop knows to redraw.
pub fn set_style(s: Style) -> bool {
    let old = style();
    STYLE.store(s.id() as u32, Ordering::Relaxed);
    old != s
}

/// What a sheet of Liquid Glass does to the light behind it and around its
/// edges. The numbers sit with the theme, rather than with the drawing code, so
/// the desktop surfaces and the apps' own chrome mix the same sheet: `body` and
/// `mix` are the tint the backdrop is pulled toward, `lift` the multiplier the
/// blurred backdrop is grown back at - 256 leaves it alone, under darkens it,
/// over brightens it - `rim` and `shade` the lines along the edges, `edge` the
/// hairline around the shape, and `radius` the corners of a plain panel.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Sheet {
    pub body: u32,
    pub mix: u32,
    pub lift: u32,
    pub rim: u32,
    pub shade: u32,
    pub edge: u32,
    pub radius: f32,
    /// How far the colours of the blurred backdrop are pulled from their own grey
    /// before the tint goes over them, 256 leaving them alone. The tint evens out
    /// the brightness, which is what text needs, and would take the colour with it.
    pub vivid: u32,
    pub dark: bool,
}

/// Glass over the wallpaper, or over any backdrop drawn to be frosted. Measured
/// against the panel in fleet/ref/tahoe-apps-view.png: a backdrop of about 15
/// comes out at about 26, a bright one comes down.
///
/// Both were fitted to Apple's own glass drawn over these wallpapers and a grid
/// (out/glass-gaps-2.md): a grey Y behind the sheet comes out at 146 + 0.43 Y in
/// light and 39 + 0.30 Y in dark, and colour keeps about 85 % of its strength.
/// Text therefore reads on any backdrop: the light sheet never falls under 146,
/// the dark one never rises over 116.
pub const GLASS_LIGHT: Sheet = Sheet {
    body: rgb(255, 255, 255),
    mix: 146,
    lift: 256,
    rim: 100,
    shade: 0,
    edge: 62,
    radius: 30.0,
    vivid: 500,
    dark: false,
};

pub const GLASS_DARK: Sheet = Sheet {
    body: rgb(56, 56, 58),
    mix: 178,
    lift: 256,
    rim: 74,
    shade: 0,
    edge: 80,
    radius: 30.0,
    vivid: 740,
    dark: true,
};

/// The glass of a control in a window's toolbar. The page behind it is one flat
/// colour, so the body is opaque and only the edges say glass.
pub fn control_sheet() -> Sheet {
    if dark() {
        Sheet { body: rgb(50, 50, 53), mix: 255, ..GLASS_DARK }
    } else {
        Sheet { mix: 255, rim: 0, edge: 24, ..GLASS_LIGHT }
    }
}

impl Sheet {
    /// The colour of the lit line along the top and the sides. Glass always
    /// gathers light at its edges, so the line is white either way; what the
    /// appearance changes is how much of it is let through.
    pub fn rim_ink(&self) -> u32 {
        rgb(255, 255, 255)
    }

    /// The colour of the soft line inside the bottom edge.
    pub fn shade_ink(&self) -> u32 {
        rgb(0, 0, 0)
    }

    /// The colour of the hairline around the shape, which is what holds a
    /// sheet's silhouette on its backdrop. Dark in both appearances.
    pub fn edge_ink(&self) -> u32 {
        rgb(0, 0, 0)
    }

    pub fn is_dark(&self) -> bool {
        self.dark
    }

    /// The ink as one number, so a cached shape or plate can tell two apart.
    pub fn id(&self) -> u64 {
        let s = if self.is_dark() { 1u64 } else { 2 };
        (s << 63) | (self.mix as u64) << 40 | (self.lift as u64) << 28 | (self.rim as u64) << 20 | (self.shade as u64) << 12 | (self.edge as u64) << 4 | (self.radius.to_bits() as u64 & 15) ^ (self.body as u64).rotate_left(23)
    }
}

/// The sheet for the appearance in use.
pub fn sheet() -> Sheet {
    if dark() { GLASS_DARK } else { GLASS_LIGHT }
}

/// The same sheet with less of its own colour in it, for glass laid over a
/// backdrop the desktop already frosted and dimmed - the Apps view panel.
/// `dim` is how much of the tint is left, in percent.
pub fn sheet_over(dim: u32) -> Sheet {
    let mut i = sheet();
    i.mix = (i.mix * dim / 100).max(8);
    i.lift = 256;
    i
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
