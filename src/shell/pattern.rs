use alloc::vec;
use alloc::vec::Vec;

pub fn has_glob(s: &str) -> bool {
    s.contains(['*', '?', '['])
}

fn class(p: &[u8], c: u8, fold: bool) -> Option<(bool, usize)> {
    let mut i = 1;
    let negate = matches!(p.get(i), Some(b'!') | Some(b'^'));
    if negate {
        i += 1;
    }
    let mut matched = false;
    let mut first = true;
    while i < p.len() && (first || p[i] != b']') {
        first = false;
        if p[i] == b'['
            && p.get(i + 1) == Some(&b':')
            && let Some(len) = p[i + 2..].windows(2).position(|w| w == b":]")
        {
            let name = &p[i + 2..i + 2 + len];
            let hit = match name {
                b"alpha" => c.is_ascii_alphabetic(),
                b"digit" => c.is_ascii_digit(),
                b"alnum" => c.is_ascii_alphanumeric(),
                b"upper" => c.is_ascii_uppercase() || (fold && c.is_ascii_lowercase()),
                b"lower" => c.is_ascii_lowercase() || (fold && c.is_ascii_uppercase()),
                b"space" => c.is_ascii_whitespace(),
                b"blank" => c == b' ' || c == b'\t',
                b"punct" => c.is_ascii_punctuation(),
                b"xdigit" => c.is_ascii_hexdigit(),
                _ => false,
            };
            matched |= hit;
            i += len + 4;
            continue;
        }
        let lo = p[i];
        let (hi, step) = if p.get(i + 1) == Some(&b'-') && p.get(i + 2).is_some_and(|&h| h != b']') {
            (p[i + 2], 3)
        } else {
            (lo, 1)
        };
        let hit = |x: u8| lo <= x && x <= hi;
        if hit(c) || (fold && (hit(c.to_ascii_lowercase()) || hit(c.to_ascii_uppercase()))) {
            matched = true;
        }
        i += step;
    }
    if i >= p.len() {
        return None;
    }
    Some((matched != negate, i + 1))
}

pub fn glob(pattern: &str, name: &str) -> bool {
    if name.starts_with('.') && !pattern.starts_with('.') {
        return false;
    }
    matches(pattern.as_bytes(), name.as_bytes(), false)
}

pub fn matches(p: &[u8], n: &[u8], fold: bool) -> bool {
    let (mut pi, mut ni) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        let step = match p.get(pi) {
            Some(b'*') => {
                star = Some((pi, ni));
                pi += 1;
                continue;
            }
            Some(b'?') => Some(1),
            Some(b'[') => match class(&p[pi..], n[ni], fold) {
                Some((true, used)) => Some(used),
                Some((false, _)) => None,
                None => (n[ni] == b'[').then_some(1),
            },
            Some(&c) => (c == n[ni] || (fold && c.eq_ignore_ascii_case(&n[ni]))).then_some(1),
            None => None,
        };
        match (step, star) {
            (Some(used), _) => {
                pi += used;
                ni += 1;
            }
            (None, Some((sp, sn))) => {
                pi = sp + 1;
                ni = sn + 1;
                star = Some((sp, sn + 1));
            }
            (None, None) => return false,
        }
    }
    p[pi..].iter().all(|&c| c == b'*')
}

enum Atom {
    Any,
    Byte(u8),
    Class(Vec<u8>),
}

#[derive(Clone, Copy, PartialEq)]
enum Rep {
    One,
    Star,
    Plus,
    Opt,
}

pub struct Regex {
    atoms: Vec<(Atom, Rep)>,
    start: bool,
    end: bool,
    fold: bool,
    fixed: Option<Vec<u8>>,
}

impl Regex {
    pub fn new(pattern: &str, fold: bool, fixed: bool, extended: bool) -> Result<Self, &'static str> {
        let p = pattern.as_bytes();
        let mut re = Self { atoms: Vec::new(), start: false, end: false, fold, fixed: None };
        if fixed {
            re.fixed = Some(p.to_vec());
            return Ok(re);
        }
        let mut i = 0;
        if p.first() == Some(&b'^') {
            re.start = true;
            i = 1;
        }
        while i < p.len() {
            if p[i] == b'$' && i + 1 == p.len() {
                re.end = true;
                break;
            }
            let atom = match p[i] {
                b'.' => {
                    i += 1;
                    Atom::Any
                }
                b'[' => {
                    let (_, used) = class(&p[i..], 0, false).ok_or("unmatched [")?;
                    let atom = Atom::Class(p[i..i + used].to_vec());
                    i += used;
                    atom
                }
                b'\\' => {
                    let c = *p.get(i + 1).ok_or("trailing backslash")?;
                    i += 2;
                    Atom::Byte(c)
                }
                b'(' | b')' | b'|' | b'{' if extended => return Err("groups, | and {} are not supported yet"),
                b'*' | b'+' | b'?' if extended => return Err("nothing to repeat"),
                c => {
                    i += 1;
                    Atom::Byte(c)
                }
            };
            let rep = match (p.get(i), p.get(i + 1), extended) {
                (Some(b'*'), _, _) => Rep::Star,
                (Some(b'+'), _, true) => Rep::Plus,
                (Some(b'?'), _, true) => Rep::Opt,
                (Some(b'\\'), Some(b'+'), false) => Rep::Plus,
                (Some(b'\\'), Some(b'?'), false) => Rep::Opt,
                _ => Rep::One,
            };
            i += match rep {
                Rep::One => 0,
                _ if p[i] == b'\\' => 2,
                _ => 1,
            };
            re.atoms.push((atom, rep));
        }
        Ok(re)
    }

    fn eq(&self, a: u8, b: u8) -> bool {
        a == b || (self.fold && a.eq_ignore_ascii_case(&b))
    }

    fn atom_matches(&self, atom: &Atom, c: u8) -> bool {
        match atom {
            Atom::Any => true,
            Atom::Byte(b) => self.eq(*b, c),
            Atom::Class(p) => class(p, c, self.fold).is_some_and(|(m, _)| m),
        }
    }

    fn add(&self, set: &mut [bool], mut i: usize) {
        while i < set.len() && !set[i] {
            set[i] = true;
            match self.atoms.get(i) {
                Some((_, Rep::Star | Rep::Opt)) => i += 1,
                _ => break,
            }
        }
    }

    pub fn find(&self, t: &[u8]) -> bool {
        if let Some(f) = &self.fixed {
            return f.is_empty() || t.windows(f.len()).any(|w| w.iter().zip(f).all(|(&a, &b)| self.eq(a, b)));
        }
        let n = self.atoms.len();
        let mut cur = vec![false; n + 1];
        let mut next = vec![false; n + 1];
        self.add(&mut cur, 0);
        if cur[n] && !self.end {
            return true;
        }
        for &c in t {
            next.fill(false);
            for (i, (atom, rep)) in self.atoms.iter().enumerate() {
                if cur[i] && self.atom_matches(atom, c) {
                    if matches!(rep, Rep::Star | Rep::Plus) {
                        self.add(&mut next, i);
                    }
                    self.add(&mut next, i + 1);
                }
            }
            if !self.start {
                self.add(&mut next, 0);
            }
            core::mem::swap(&mut cur, &mut next);
            if cur[n] && !self.end {
                return true;
            }
            if !cur.contains(&true) {
                return false;
            }
        }
        cur[n]
    }
}
