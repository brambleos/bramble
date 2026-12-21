use super::*;
use std::time::Instant;

#[derive(Clone, Debug, PartialEq)]
struct Span {
    va: u64,
    len: u64,
    kind: u8,
}

impl Area for Span {
    fn va(&self) -> u64 {
        self.va
    }
    fn end(&self) -> u64 {
        self.va + self.len
    }
    fn charged(&self) -> bool {
        self.kind & 1 != 0
    }
    fn joins(&self, next: &Self) -> bool {
        self.end() == next.va && self.kind == next.kind
    }
    fn grow(&mut self, by: u64) {
        self.len += by;
    }
    fn cut(&mut self, at: u64) -> Self {
        let back = Span { va: at, len: self.end() - at, kind: self.kind };
        self.len = at - self.va;
        back
    }
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

const PAGES: usize = 600;

/// The same calls on a table with an entry for each page, which cannot get them wrong.
#[test]
fn the_same_as_a_page_at_a_time() {
    for seed in 1..=40u64 {
        let mut rng = Rng(seed * 0x9E37_79B9_7F4A_7C15);
        let mut a: Areas<Span> = Areas::new(Vec::new());
        let mut pages = [None::<u8>; PAGES];
        for _ in 0..4_000 {
            let kind = rng.below(3) as u8;
            let (at, len) = (rng.below(PAGES as u64 - 1), 1 + rng.below(12));
            let end = (at + len).min(PAGES as u64);
            match rng.below(10) {
                0..=4 => {
                    let lo = [0, 100, 300][rng.below(3) as usize];
                    let hi = if lo == 0 { 300 } else { PAGES as u64 };
                    let want = (lo..hi).find(|&b| b + len <= hi && (b..b + len).all(|p| pages[p as usize].is_none()));
                    assert_eq!(a.fit(lo, hi, len), want, "{len} pages from {lo}");
                    if let Some(b) = want {
                        a.insert(Span { va: b, len, kind }).unwrap();
                        pages[b as usize..(b + len) as usize].fill(Some(kind));
                    }
                }
                5..=7 => {
                    a.carve(at, end);
                    pages[at as usize..end as usize].fill(None);
                }
                8 => {
                    a.split(at).unwrap();
                    a.split(end).unwrap();
                    a.change(at, end, |s| s.kind = kind);
                    pages[at as usize..end as usize].iter_mut().flatten().for_each(|k| *k = kind);
                }
                _ => a = a.try_clone().unwrap(),
            }
            let mut want: Vec<Span> = Vec::new();
            for (p, k) in pages.iter().enumerate() {
                let Some(kind) = *k else { continue };
                match want.last_mut() {
                    Some(s) if s.end() == p as u64 && s.kind == kind => s.len += 1,
                    _ => want.push(Span { va: p as u64, len: 1, kind }),
                }
            }
            assert_eq!(&a[..], &want[..]);
            assert_eq!(a.charged(), pages.iter().flatten().filter(|&&k| k & 1 != 0).count() as u64);
            for p in 0..PAGES as u64 {
                assert_eq!(a.find(p).map(|i| a[i].kind), pages[p as usize]);
            }
        }
    }
}

#[test]
fn a_long_list_is_not_walked() {
    let mut a = Areas::new((0..20_000u64).map(|i| Span { va: i * 3, len: 2, kind: (i % 2) as u8 }).collect());
    a.fit(0, u64::MAX, 17);
    let t = Instant::now();
    for _ in 0..2_000 {
        let at = a.fit(0, u64::MAX, 17).unwrap();
        a.insert(Span { va: at, len: 17, kind: 2 }).unwrap();
        a.carve(at, at + 17);
    }
    let each = t.elapsed().as_nanos() / 2_000;
    eprintln!("a place found, taken and given back among 20000 areas: {each} ns");
    assert!(each < 5_000);
}
