#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Layout {
    Us,
    British,
    BritishApple,
    Polish,
}

pub const LAYOUTS: [Layout; 4] = [Layout::Us, Layout::British, Layout::BritishApple, Layout::Polish];

/// The unshifted character for each of the 53 keyboard usages, in the kernel's
/// usage order (usage = 0x04 + index). Shared by the input path and the VNC
/// server so the two always agree about which key produces which character.
pub const PLAIN: [u8; 53] = *b"abcdefghijklmnopqrstuvwxyz1234567890\r\x1b\x7f\t -=[]\\#;'`,./";

/// The shifted character for each usage, same order as `PLAIN`.
pub const SHIFTED: [u8; 53] = *b"ABCDEFGHIJKLMNOPQRSTUVWXYZ!@#$%^&*()\r\x1b\x7f\t _+{}|~:\"~<>?";

const TYPOGRAPHY: [(u8, char, char); 10] = [
    (0x1E, '¡', '\0'),
    (0x21, '¢', '\0'),
    (0x24, '¶', '\0'),
    (0x25, '•', '°'),
    (0x2D, '–', '—'),
    (0x2E, '\0', '±'),
    (0x2F, '“', '”'),
    (0x30, '‘', '’'),
    (0x33, '…', '\0'),
    (0x38, '÷', '¿'),
];

impl Layout {
    pub fn name(self) -> &'static str {
        match self {
            Layout::Us => "U.S.",
            Layout::British => "British",
            Layout::BritishApple => "British – Apple",
            Layout::Polish => "Polish – Programmers",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Layout::Us => "us",
            Layout::British => "british-pc",
            Layout::BritishApple => "british-apple",
            Layout::Polish => "polish",
        }
    }

    pub fn brief(self) -> &'static str {
        match self {
            Layout::Us => "U.S.",
            Layout::British => "British",
            Layout::BritishApple => "British Apple",
            Layout::Polish => "Polish",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Layout::Us => "US",
            Layout::British | Layout::BritishApple => "GB",
            Layout::Polish => "PL",
        }
    }

    pub fn index(self) -> usize {
        LAYOUTS.iter().position(|l| *l == self).unwrap_or(0)
    }

    pub fn from_index(i: usize) -> Layout {
        LAYOUTS[i.min(LAYOUTS.len() - 1)]
    }

    pub fn from_id(s: &str) -> Option<Layout> {
        let s = s.trim();
        if s.eq_ignore_ascii_case("british") {
            return Some(Layout::BritishApple);
        }
        LAYOUTS.iter().copied().find(|l| l.id().eq_ignore_ascii_case(s))
    }

    pub fn both_alts(self) -> bool {
        matches!(self, Layout::Us | Layout::BritishApple)
    }

    pub fn summary(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Layout::Us => &[("Option-3", "£"), ("Option-Shift-2", "€"), ("Option- and Option-Shift-hyphen", "–  —"), ("Option-[ and Option-]", "“ ” ‘ ’")],
            Layout::British => &[
                ("Shift-2 and Shift-'", "\"  @"),
                ("Shift-3", "£"),
                ("Key next to Return", "#  ~"),
                ("Key next to left Shift", "\\  |"),
                ("Right Alt (AltGr)-4", "€"),
                ("AltGr-A, E, I, O, U", "á é í ó ú"),
            ],
            Layout::BritishApple => &[
                ("Shift-3", "£"),
                ("Option-3", "#"),
                ("Option-2", "€"),
                ("Key above Tab", "§  ±"),
                ("Option- and Option-Shift-hyphen", "–  —"),
                ("Option-[ and Option-]", "“ ” ‘ ’"),
            ],
            Layout::Polish => &[
                ("Right Alt (AltGr)-A, C, E, L, N", "ą ć ę ł ń"),
                ("AltGr-O, S, X, Z", "ó ś ź ż"),
                ("AltGr-Shift-A …", "Ą Ć Ę Ł Ń Ó Ś Ź Ż"),
                ("AltGr-U", "€"),
            ],
        }
    }
}

pub fn letter(usage: u8) -> bool {
    (0x04..=0x1D).contains(&usage)
}

pub fn base(layout: Layout, usage: u8, shift: bool) -> Option<char> {
    let pick = |plain: char, shifted: char| Some(if shift { shifted } else { plain });
    match (layout, usage) {
        (Layout::British, 0x1F) if shift => Some('"'),
        (Layout::British, 0x20) if shift => Some('£'),
        (Layout::British, 0x34) if shift => Some('@'),
        (Layout::British, 0x31 | 0x32) => pick('#', '~'),
        (Layout::British, 0x64) => pick('\\', '|'),
        (Layout::British, 0x35) => pick('`', '¬'),
        (Layout::BritishApple, 0x20) if shift => Some('£'),
        (Layout::BritishApple, 0x31 | 0x32) => pick('\\', '|'),
        (Layout::BritishApple, 0x64) => pick('§', '±'),
        _ => None,
    }
}

pub fn option(layout: Layout, usage: u8, upper: bool) -> Option<char> {
    let case = |lower: char, capital: char| Some(if upper { capital } else { lower });
    let typography = || {
        TYPOGRAPHY.iter().find(|t| t.0 == usage).map(|t| if upper { t.2 } else { t.1 }).filter(|c| *c != '\0')
    };
    match layout {
        Layout::Us => match usage {
            0x20 if !upper => Some('£'),
            0x1F if upper => Some('€'),
            _ => typography(),
        },
        Layout::BritishApple => match usage {
            0x1F if !upper => Some('€'),
            0x20 if !upper => Some('#'),
            _ => typography(),
        },
        Layout::British => match usage {
            0x21 => Some('€'),
            0x35 => Some('¦'),
            0x04 => case('á', 'Á'),
            0x08 => case('é', 'É'),
            0x0C => case('í', 'Í'),
            0x12 => case('ó', 'Ó'),
            0x18 => case('ú', 'Ú'),
            _ => None,
        },
        Layout::Polish => match usage {
            0x04 => case('ą', 'Ą'),
            0x06 => case('ć', 'Ć'),
            0x08 => case('ę', 'Ę'),
            0x0F => case('ł', 'Ł'),
            0x11 => case('ń', 'Ń'),
            0x12 => case('ó', 'Ó'),
            0x16 => case('ś', 'Ś'),
            0x1B => case('ź', 'Ź'),
            0x1D => case('ż', 'Ż'),
            0x18 => Some('€'),
            _ => None,
        },
    }
}
