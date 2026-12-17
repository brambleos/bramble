#[allow(unused_imports)] // re-exports the bramble_draw font API for `gfx::font::*` consumers
pub use bramble_draw::font::*;

static UI_REGULAR: &[u8] = include_bytes!("../../assets/fonts/ui-regular.ttf");
static UI_BOLD: &[u8] = include_bytes!("../../assets/fonts/ui-bold.ttf");
static MONO_REGULAR: &[u8] = include_bytes!("../../assets/fonts/mono-regular.ttf");
static MONO_BOLD: &[u8] = include_bytes!("../../assets/fonts/mono-bold.ttf");
static JET_REGULAR: &[u8] = include_bytes!("../../assets/fonts/jetbrains-regular.ttf");
static JET_BOLD: &[u8] = include_bytes!("../../assets/fonts/jetbrains-bold.ttf");
static FIRA_REGULAR: &[u8] = include_bytes!("../../assets/fonts/fira-regular.ttf");
static FIRA_BOLD: &[u8] = include_bytes!("../../assets/fonts/fira-bold.ttf");
static COURIER_REGULAR: &[u8] = include_bytes!("../../assets/fonts/courier-regular.ttf");
static COURIER_BOLD: &[u8] = include_bytes!("../../assets/fonts/courier-bold.ttf");

pub fn files() -> [(&'static str, &'static [u8]); 10] {
    [
        ("UI-Regular.ttf", UI_REGULAR),
        ("UI-Bold.ttf", UI_BOLD),
        ("Mono-Regular.ttf", MONO_REGULAR),
        ("Mono-Bold.ttf", MONO_BOLD),
        ("JetBrainsMono-Regular.ttf", JET_REGULAR),
        ("JetBrainsMono-Bold.ttf", JET_BOLD),
        ("FiraMono-Regular.ttf", FIRA_REGULAR),
        ("FiraMono-Bold.ttf", FIRA_BOLD),
        ("CourierPrime-Regular.ttf", COURIER_REGULAR),
        ("CourierPrime-Bold.ttf", COURIER_BOLD),
    ]
}

pub fn install() {
    bramble_draw::font::install(&[UI_REGULAR, UI_BOLD, MONO_REGULAR, MONO_BOLD]);
}
