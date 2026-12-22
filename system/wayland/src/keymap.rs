use std::collections::HashMap;
use std::fmt::Write;

use bramble_draw::keymap::{self, Layout};

const PLAIN: &[u8; 53] = b"abcdefghijklmnopqrstuvwxyz1234567890\r\x1b\x7f\t -=[]\\#;'`,./";
const SHIFTED: &[u8; 53] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ!@#$%^&*()\r\x1b\x7f\t _+{}|~:\"~<>?";
const EVDEV: [u32; 53] = [
    30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 28, 1, 14, 15, 57, 12, 13, 26, 27, 43, 43, 39, 40, 41, 51, 52, 53,
];
const LESS_GREATER: u32 = 86;

pub const SHIFT: u32 = 1;
pub const CONTROL: u32 = 4;
pub const ALT: u32 = 8;
pub const SUPER: u32 = 64;
pub const LEVEL3: u32 = 128;

pub const ESC: u32 = 1;
pub const BACKSPACE: u32 = 14;
pub const TAB: u32 = 15;
pub const ENTER: u32 = 28;
pub const SPACE: u32 = 57;
pub const HOME: u32 = 102;
pub const UP: u32 = 103;
pub const PAGE_UP: u32 = 104;
pub const LEFT: u32 = 105;
pub const RIGHT: u32 = 106;
pub const END: u32 = 107;
pub const DOWN: u32 = 108;
pub const PAGE_DOWN: u32 = 109;
pub const DELETE: u32 = 111;

const NAMED: [(u32, &str); 34] = [
    (1, "Escape"),
    (14, "BackSpace"),
    (28, "Return"),
    (29, "Control_L"),
    (42, "Shift_L"),
    (54, "Shift_R"),
    (56, "Alt_L"),
    (57, "space"),
    (97, "Control_R"),
    (100, "ISO_Level3_Shift"),
    (102, "Home"),
    (103, "Up"),
    (104, "Prior"),
    (105, "Left"),
    (106, "Right"),
    (107, "End"),
    (108, "Down"),
    (109, "Next"),
    (110, "Insert"),
    (111, "Delete"),
    (125, "Super_L"),
    (126, "Super_R"),
    (59, "F1"),
    (60, "F2"),
    (61, "F3"),
    (62, "F4"),
    (63, "F5"),
    (64, "F6"),
    (65, "F7"),
    (66, "F8"),
    (67, "F9"),
    (68, "F10"),
    (87, "F11"),
    (88, "F12"),
];

pub struct Keymap {
    pub layout: Layout,
    pub text: String,
    chars: HashMap<char, (u32, u32)>,
}

fn sym(c: char) -> String {
    format!("U{:04X}", c as u32)
}

impl Keymap {
    pub fn new(layout: Layout) -> Keymap {
        let mut keys: Vec<(u32, [Option<char>; 4])> = Vec::new();
        for (i, &code) in EVDEV.iter().enumerate() {
            let usage = 0x04 + i as u8;
            if matches!(usage, 0x28..=0x2C | 0x32) {
                continue;
            }
            let plain = keymap::base(layout, usage, false).unwrap_or(PLAIN[i] as char);
            let shifted = keymap::base(layout, usage, true).unwrap_or(SHIFTED[i] as char);
            let o = keymap::option(layout, usage, false);
            let os = keymap::option(layout, usage, true);
            keys.push((code, [Some(plain), Some(shifted), o, os]));
        }
        let less = (keymap::base(layout, 0x64, false).unwrap_or('\\'), keymap::base(layout, 0x64, true).unwrap_or('|'));
        keys.push((LESS_GREATER, [Some(less.0), Some(less.1), keymap::option(layout, 0x64, false), keymap::option(layout, 0x64, true)]));
        let mut chars = HashMap::new();
        for level in 0..4 {
            for (code, syms) in &keys {
                if let Some(c) = syms[level] {
                    chars.entry(c).or_insert((*code, level as u32));
                }
            }
        }
        chars.insert(' ', (SPACE, 0));
        let mut t = String::from("xkb_keymap {\nxkb_keycodes \"bramble\" {\n\tminimum = 8;\n\tmaximum = 255;\n");
        let mut codes: Vec<u32> = keys.iter().map(|k| k.0).chain(NAMED.iter().map(|n| n.0)).chain([TAB]).collect();
        codes.sort_unstable();
        codes.dedup();
        for c in &codes {
            let _ = writeln!(t, "\t<I{:03}> = {};", c + 8, c + 8);
        }
        t.push_str("};\nxkb_types \"bramble\" {\n");
        t.push_str("\ttype \"ONE_LEVEL\" { modifiers = none; level_name[Level1] = \"Any\"; };\n");
        t.push_str("\ttype \"TWO_LEVEL\" { modifiers = Shift; map[Shift] = Level2; level_name[Level1] = \"Base\"; level_name[Level2] = \"Shift\"; };\n");
        t.push_str("\ttype \"FOUR_LEVEL\" { modifiers = Shift+Mod5; map[Shift] = Level2; map[Mod5] = Level3; map[Shift+Mod5] = Level4; level_name[Level1] = \"Base\"; level_name[Level2] = \"Shift\"; level_name[Level3] = \"Option\"; level_name[Level4] = \"Shift Option\"; };\n");
        t.push_str("};\nxkb_compatibility \"bramble\" {\n\tinterpret Any + AnyOf(all) { action = SetMods(modifiers = modMapMods, clearLocks); };\n};\n");
        t.push_str("xkb_symbols \"bramble\" {\n");
        for (code, syms) in &keys {
            let four = syms[2].is_some() || syms[3].is_some();
            let names: Vec<String> = syms[..if four { 4 } else { 2 }].iter().map(|s| s.map_or(String::from("NoSymbol"), sym)).collect();
            let _ = writeln!(t, "\tkey <I{:03}> {{ type = \"{}\", [ {} ] }};", code + 8, if four { "FOUR_LEVEL" } else { "TWO_LEVEL" }, names.join(", "));
        }
        let _ = writeln!(t, "\tkey <I{:03}> {{ type = \"TWO_LEVEL\", [ Tab, ISO_Left_Tab ] }};", TAB + 8);
        for (code, name) in NAMED {
            let _ = writeln!(t, "\tkey <I{:03}> {{ type = \"ONE_LEVEL\", [ {name} ] }};", code + 8);
        }
        for (m, list) in [("Shift", &[42u32, 54][..]), ("Control", &[29, 97]), ("Mod1", &[56]), ("Mod4", &[125, 126]), ("Mod5", &[100])] {
            let names: Vec<String> = list.iter().map(|c| format!("<I{:03}>", c + 8)).collect();
            let _ = writeln!(t, "\tmodifier_map {m} {{ {} }};", names.join(", "));
        }
        t.push_str("};\n};\n");
        Keymap { layout, text: t, chars }
    }

    pub fn char_key(&self, c: char) -> Option<(u32, u32)> {
        let (code, level) = *self.chars.get(&c)?;
        let mods = match level {
            1 => SHIFT,
            2 => LEVEL3,
            3 => SHIFT | LEVEL3,
            _ => 0,
        };
        Some((code, mods))
    }

    pub fn translate(&self, kind: u32, held: u32, c: u32) -> Option<(u32, u32)> {
        let mut mods = 0;
        if held & 1 != 0 {
            mods |= SHIFT;
        }
        if held & 2 != 0 {
            mods |= CONTROL;
        }
        if held & 4 != 0 {
            mods |= ALT;
        }
        if held & 8 != 0 {
            mods |= SUPER;
        }
        let code = match kind {
            0 => {
                let ch = char::from_u32(c)?;
                if mods & CONTROL != 0 && ch.is_ascii_lowercase() {
                    let (code, _) = self.char_key(ch)?;
                    return Some((code, mods));
                }
                let (code, level) = self.char_key(ch).or_else(|| self.char_key(ch.to_ascii_lowercase()).map(|(k, _)| (k, SHIFT)))?;
                return Some((code, (mods & !(SHIFT | ALT)) | level));
            }
            1 => ENTER,
            2 => BACKSPACE,
            3 => TAB,
            4 => ESC,
            5 => LEFT,
            6 => RIGHT,
            7 => UP,
            8 => DOWN,
            9 => HOME,
            10 => END,
            11 => PAGE_UP,
            12 => PAGE_DOWN,
            13 => DELETE,
            14..=23 => 59 + kind - 14,
            24 | 25 => 87 + kind - 24,
            _ => return None,
        };
        Some((code, mods))
    }
}

pub fn layout_from(text: &str) -> Layout {
    text.lines().find_map(|l| l.strip_prefix("layout=")).and_then(keymap::Layout::from_id).unwrap_or(Layout::Us)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn us_letters_and_symbols() {
        let k = Keymap::new(Layout::Us);
        assert_eq!(k.translate(0, 0, 'a' as u32), Some((30, 0)));
        assert_eq!(k.translate(0, 1, 'A' as u32), Some((30, SHIFT)));
        assert_eq!(k.translate(0, 0, '!' as u32), Some((2, SHIFT)));
        assert_eq!(k.translate(0, 2, 'c' as u32), Some((46, CONTROL)));
        assert_eq!(k.translate(0, 8, 'v' as u32), Some((47, SUPER)));
        assert_eq!(k.translate(0, 0, '£' as u32), Some((4, LEVEL3)));
        assert_eq!(k.translate(0, 0, ' ' as u32), Some((SPACE, 0)));
        assert_eq!(k.translate(1, 0, 13), Some((ENTER, 0)));
        assert_eq!(k.translate(3, 1, 9), Some((TAB, SHIFT)));
        assert_eq!(k.translate(14, 0, 0), Some((59, 0)));
        assert_eq!(k.translate(18, 2, 0), Some((63, CONTROL)));
        assert_eq!(k.translate(24, 0, 0), Some((87, 0)));
        assert_eq!(k.translate(26, 0, 0), None);
        assert!(k.text.contains("<I038> = 38;"));
        assert!(k.text.contains("key <I038> { type = \"TWO_LEVEL\", [ U0061, U0041 ] };"));
    }

    #[test]
    fn polish_and_british() {
        let p = Keymap::new(Layout::Polish);
        assert_eq!(p.translate(0, 0, 'ą' as u32), Some((30, LEVEL3)));
        assert_eq!(p.translate(0, 1, 'Ż' as u32), Some((44, SHIFT | LEVEL3)));
        assert!(p.text.contains("key <I038> { type = \"FOUR_LEVEL\", [ U0061, U0041, U0105, U0104 ] };"));
        let b = Keymap::new(Layout::British);
        assert_eq!(b.translate(0, 1, '@' as u32), Some((40, SHIFT)));
        assert_eq!(b.translate(0, 1, '"' as u32), Some((3, SHIFT)));
        assert_eq!(b.translate(0, 0, '#' as u32), Some((43, 0)));
    }

    #[test]
    fn layout_line() {
        assert_eq!(layout_from("dark=0\nlayout=polish\n"), Layout::Polish);
        assert_eq!(layout_from("dark=0\n"), Layout::Us);
    }
}
