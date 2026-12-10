use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::hci::Addr;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Keyboard,
    Mouse,
    Combo,
    Other,
}

impl Kind {
    pub fn word(self) -> &'static str {
        match self {
            Kind::Keyboard => "keyboard",
            Kind::Mouse => "mouse",
            Kind::Combo => "keyboard+mouse",
            Kind::Other => "device",
        }
    }

    pub fn from_word(s: &str) -> Kind {
        match s {
            "keyboard" => Kind::Keyboard,
            "mouse" => Kind::Mouse,
            "keyboard+mouse" => Kind::Combo,
            _ => Kind::Other,
        }
    }

    pub fn from_class(class: u32) -> Kind {
        if class >> 8 & 0x1F != 0x05 {
            return Kind::Other;
        }
        match class >> 6 & 3 {
            1 => Kind::Keyboard,
            2 => Kind::Mouse,
            3 => Kind::Combo,
            _ => Kind::Other,
        }
    }

    pub fn from_appearance(a: u16) -> Kind {
        match a {
            0x03C1 => Kind::Keyboard,
            0x03C2 | 0x03C5 | 0x03C6 | 0x03C7 => Kind::Mouse,
            0x03C0 | 0x03C3 | 0x03C4 => Kind::Combo,
            _ => Kind::Other,
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Bond {
    pub addr: Addr,
    pub le: bool,
    pub random: bool,
    pub kind: Kind,
    pub key: [u8; 16],
    pub key_type: u8,
    pub ediv: u16,
    pub rand: u64,
    pub irk: Option<[u8; 16]>,
    pub name: String,
    pub owner: u32,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != 2 * N || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

impl Bond {
    pub fn line(&self) -> String {
        let name: String = self.name.chars().filter(|c| !c.is_control()).collect();
        format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            self.addr,
            if self.le { "le" } else { "br" },
            if self.random { "random" } else { "public" },
            self.kind.word(),
            hex(&self.key),
            self.key_type,
            self.ediv,
            self.rand,
            self.irk.map_or(String::from("-"), |k| hex(&k)),
            name
        )
    }

    pub fn parse(line: &str, owner: u32) -> Option<Bond> {
        let f: Vec<&str> = line.trim_end_matches(['\r', '\n']).splitn(10, '\t').collect();
        if f.len() < 9 {
            return None;
        }
        Some(Bond {
            addr: Addr::parse(f[0])?,
            le: match f[1] {
                "le" => true,
                "br" => false,
                _ => return None,
            },
            random: f[2] == "random",
            kind: Kind::from_word(f[3]),
            key: unhex(f[4])?,
            key_type: f[5].parse().ok()?,
            ediv: f[6].parse().ok()?,
            rand: f[7].parse().ok()?,
            irk: if f[8] == "-" { None } else { Some(unhex(f[8])?) },
            name: f.get(9).map_or(String::new(), |s| String::from(*s)),
            owner,
        })
    }
}

pub fn parse_all(text: &str, owner: u32) -> Vec<Bond> {
    text.lines().filter_map(|l| Bond::parse(l, owner)).collect()
}

pub fn render(bonds: &[Bond]) -> String {
    bonds.iter().map(Bond::line).collect()
}
