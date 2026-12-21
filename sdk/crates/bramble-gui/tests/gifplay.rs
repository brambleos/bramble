//! The GIF player, tested against pictures built here out of bytes, so that every
//! pixel on the canvas is one the test chose. Built by hand because nothing in the
//! tree writes the files these tests need: the seed GIF is a still.

use std::borrow::Cow;
use std::time::{Duration, Instant};

use bramble_gui::image::{self, Player, Step};

const BACK: u32 = 0xFF10_2030;
const CLEAR: u32 = 0xFF00_0000;
const RED: u32 = 0xFFEE_1111;
const GREEN: u32 = 0xFF11_DD22;
const BLUE: u32 = 0xFF22_44EE;
const WHITE: u32 = 0xFFFF_FFFF;

/// A palette entry, in the order a GIF stores it and the order it reads back.
type Rgb = (u8, u8, u8);

fn rgb(c: u32) -> Rgb {
    ((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

/// A bit packer, low bits first, the way GIF packs its codes.
struct Bits {
    out: Vec<u8>,
    acc: u32,
    n: u32,
}

impl Bits {
    fn put(&mut self, code: usize, size: u32) {
        self.acc |= (code as u32) << self.n;
        self.n += size;
        while self.n >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }

    fn done(self) -> Vec<u8> {
        let mut out = self.out;
        if self.n > 0 {
            out.push(self.acc as u8);
        }
        out
    }
}

/// LZW data for a run of palette indices, with no compression at all: every index
/// goes out as itself. The code width follows the same rule the reader follows and
/// a clear code goes out before the table fills, which is what makes this a test
/// of the reader's own bookkeeping rather than of a copy of it.
fn lzw(idx: &[u8]) -> Vec<u8> {
    let (mut b, clear) = (Bits { out: Vec::new(), acc: 0, n: 0 }, 1usize << 8);
    let (mut size, mut next, mut fresh) = (9u32, clear + 2, true);
    b.put(clear, size);
    for &i in idx {
        b.put(usize::from(i), size);
        if fresh {
            fresh = false;
            continue;
        }
        next += 1;
        if next == 1 << size && size < 12 {
            size += 1;
        }
        if next >= 4096 {
            b.put(clear, size);
            (size, next, fresh) = (9, clear + 2, true);
        }
    }
    b.put(clear + 1, size);
    b.done()
}

fn blocks(out: &mut Vec<u8>, data: &[u8]) {
    let mut at = 0;
    while at < data.len() {
        let n = (data.len() - at).min(255);
        out.push(n as u8);
        out.extend_from_slice(&data[at..at + n]);
        at += n;
    }
    out.push(0);
}

/// A colour table, padded up to the power of two its header field describes.
fn table(pal: &[Rgb]) -> Vec<u8> {
    let mut t = Vec::new();
    for i in 0..size_of(pal) {
        let (r, g, b) = pal.get(i).copied().unwrap_or((0, 0, 0));
        t.extend_from_slice(&[r, g, b]);
    }
    t
}

fn size_of(pal: &[Rgb]) -> usize {
    let mut n = 2;
    while n < pal.len() {
        n *= 2;
    }
    n
}

fn field(pal: &[Rgb]) -> u8 {
    size_of(pal).trailing_zeros() as u8 - 1
}

/// One frame as a test asks for it. `px` holds the indices in the order they are
/// written, which for an interlaced frame means the interlace order, the way an
/// encoder sends them.
struct Scene<'a> {
    at: (u16, u16),
    size: (u16, u16),
    pal: &'a [Rgb],
    px: Cow<'a, [u8]>,
    delay: u16,
    disposal: u8,
    trans: Option<u8>,
    interlace: bool,
}

impl<'a> Scene<'a> {
    /// A whole-canvas frame in colour `i` of the file's own table, of the kind
    /// most tests need.
    fn flat(w: u16, h: u16, pal: &'a [Rgb], i: u8) -> Scene<'a> {
        Scene {
            at: (0, 0),
            size: (w, h),
            pal,
            px: Cow::Owned(vec![i; usize::from(w) * usize::from(h)]),
            delay: 10,
            disposal: 1,
            trans: None,
            interlace: false,
        }
    }

    /// A frame of the same size as the picture, showing one colour in part of it.
    fn patch(at: (u16, u16), size: (u16, u16), pal: &'a [Rgb], px: &'a [u8]) -> Scene<'a> {
        Scene { at, size, pal, px: Cow::Borrowed(px), ..Scene::flat(size.0, size.1, pal, 0) }
    }
}

/// A GIF file: the header, the ask to loop, and the frames with their control
/// extensions in front of them.
fn file(w: u16, h: u16, gct: &[Rgb], loops: Option<u16>, scenes: &[Scene]) -> Vec<u8> {
    let mut d = Vec::new();
    d.extend_from_slice(b"GIF89a");
    d.extend_from_slice(&w.to_le_bytes());
    d.extend_from_slice(&h.to_le_bytes());
    d.push(if gct.is_empty() { 0 } else { 0x80 | field(gct) });
    d.extend_from_slice(&[0, 0]);
    d.extend_from_slice(&table(gct));
    if let Some(n) = loops {
        d.extend_from_slice(&[0x21, 0xFF, 0x0B]);
        d.extend_from_slice(b"NETSCAPE2.0");
        d.extend_from_slice(&[0x03, 0x01]);
        d.extend_from_slice(&n.to_le_bytes());
        d.push(0);
    }
    for s in scenes {
        d.extend_from_slice(&[0x21, 0xF9, 0x04, u8::from(s.trans.is_some()) | s.disposal << 2]);
        d.extend_from_slice(&s.delay.to_le_bytes());
        d.push(s.trans.unwrap_or(0));
        d.push(0);
        d.push(0x2C);
        d.extend_from_slice(&s.at.0.to_le_bytes());
        d.extend_from_slice(&s.at.1.to_le_bytes());
        d.extend_from_slice(&s.size.0.to_le_bytes());
        d.extend_from_slice(&s.size.1.to_le_bytes());
        let local = !s.pal.is_empty();
        d.push(if s.interlace { 0x40 } else { 0 } | if local { 0x80 | field(s.pal) } else { 0 });
        if local {
            d.extend_from_slice(&table(s.pal));
        }
        d.push(8);
        blocks(&mut d, &lzw(&s.px));
    }
    d.push(0x3B);
    d
}

/// The rows of a picture, in the order an interlaced GIF sends them: every eighth
/// row from the top, then every eighth offset four, then the even rows, then the
/// odd ones.
fn woven(rows: &[Vec<u8>]) -> Vec<u8> {
    let h = rows.len();
    let p = [h.div_ceil(8), (h + 3) / 8, (h + 1) / 4];
    let mut px = Vec::new();
    for i in 0..h {
        let y = if i < p[0] {
            i * 8
        } else if i < p[0] + p[1] {
            (i - p[0]) * 8 + 4
        } else if i < p[0] + p[1] + p[2] {
            (i - p[0] - p[1]) * 4 + 2
        } else {
            (i - p[0] - p[1] - p[2]) * 2 + 1
        };
        px.extend_from_slice(&rows[y]);
    }
    px
}

fn show(p: &Player, w: usize, x: usize, y: usize) -> u32 {
    p.canvas()[y * w + x]
}

fn row(p: &Player, w: usize, y: usize) -> Vec<u32> {
    p.canvas()[y * w..(y + 1) * w].to_vec()
}

fn flat(p: &Player) -> Vec<u32> {
    p.canvas().to_vec()
}

/// Play until the reader stops, or far past where any file built here should have.
fn drain(p: &mut Player, cap: usize) -> Vec<Step> {
    let mut v = Vec::new();
    while let Some(s) = p.play() {
        v.push(s);
        if v.len() == cap {
            break;
        }
    }
    v
}

/// A run of whole-canvas frames, one per colour of the file's own table.
fn strip<'a>(w: u16, h: u16, pal: &'a [Rgb], colours: &[u8]) -> Vec<Scene<'a>> {
    colours.iter().map(|&i| Scene::flat(w, h, pal, i)).collect()
}

#[test]
fn the_first_frame_is_the_picture_the_still_reader_gives() {
    let pal = [rgb(CLEAR), rgb(RED), rgb(GREEN), rgb(BLUE)];
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("built", file(8, 8, &pal, Some(3), &strip(8, 8, &pal, &[1, 2, 3]))),
        ("seed.gif", include_bytes!("seeds/seed.gif").to_vec()),
    ];
    for (name, data) in &cases {
        let still = image::decode(data, 0, 0).unwrap_or_else(|e| panic!("{name}: {e}"));
        let mut p = Player::open(data, BACK).unwrap();
        let step = p.play().unwrap_or_else(|| panic!("{name}: nothing to play"));
        assert_eq!(p.size(), (still.w, still.h), "{name}");
        if *name == "built" {
            assert_eq!((step.x, step.y, step.w, step.h), (0, 0, still.w, still.h), "the first frame here is the whole picture");
        }
        for (i, &got) in p.canvas().iter().enumerate() {
            // The still answers a transparent pixel with nothing, which over the
            // backdrop the app chose is the backdrop.
            let want = if still.px[i] == 0 { BACK } else { still.px[i] };
            assert_eq!(got, want, "{name} pixel {i}");
        }
    }
}

#[test]
fn a_frame_holds_for_its_delay_and_a_rushed_one_for_a_beat() {
    let pal = [rgb(CLEAR), rgb(RED)];
    let scenes = [50u16, 7, 1, 0, 2, 655].map(|delay| Scene { delay, ..Scene::flat(4, 4, &pal, 1) });
    let mut p = Player::open(&file(4, 4, &pal, Some(1), &scenes), BACK).unwrap();
    assert_eq!(drain(&mut p, 9).iter().map(|s| s.ms).collect::<Vec<_>>(), [500, 70, 100, 100, 20, 6550]);
}

/// Disposal 1 says the frame stays up. 0 is unspecified, and every player leaves
/// that up too, so the two are shown the same way.
#[test]
fn a_frame_left_up_covers_only_its_own_place() {
    let pal = [rgb(CLEAR), rgb(RED), rgb(BLUE)];
    for disposal in [0u8, 1] {
        let d = file(
            8,
            8,
            &pal,
            None,
            &[
                Scene { disposal, ..Scene::flat(8, 8, &pal, 1) },
                Scene { disposal, px: Cow::Borrowed(&[2u8; 32]), ..Scene::patch((4, 0), (4, 8), &pal, &[2u8; 32]) },
            ],
        );
        let mut p = Player::open(&d, BACK).unwrap();
        let a = p.play().unwrap();
        assert_eq!((a.x, a.y, a.w, a.h), (0, 0, 8, 8), "disposal {disposal}");
        assert_eq!(row(&p, 8, 3), vec![RED; 8], "disposal {disposal}");
        let b = p.play().unwrap();
        assert_eq!((b.x, b.y, b.w, b.h), (4, 0, 4, 8), "disposal {disposal}: only the frame's place moved");
        assert_eq!(row(&p, 8, 3), [vec![RED; 4], vec![BLUE; 4]].concat(), "disposal {disposal}");
        assert!(p.over(), "one pass of two frames is an end");
        assert!(p.play().is_none(), "and the reader says so without being asked twice");
    }
}

/// Disposal 2 says the frame's place goes back to the backdrop before the next
/// frame is drawn, so a picture that moves leaves no trail behind it.
#[test]
fn a_frame_disposed_to_the_backdrop_leaves_nothing_of_itself() {
    let pal = [rgb(CLEAR), rgb(RED), rgb(BLUE)];
    let d = file(
        8,
        8,
        &pal,
        None,
        &[
            Scene { disposal: 2, ..Scene::flat(8, 8, &pal, 1) },
            Scene { disposal: 1, ..Scene::patch((2, 2), (2, 2), &pal, &[2u8; 4]) },
        ],
    );
    let mut p = Player::open(&d, BACK).unwrap();
    p.play().unwrap();
    assert_eq!(flat(&p), vec![RED; 64]);
    let step = p.play().unwrap();
    assert_eq!((step.x, step.y, step.w, step.h), (0, 0, 8, 8), "the ground put back has to be drawn too: {step:?}");
    for y in 0..8 {
        for x in 0..8 {
            let want = if (2..4).contains(&x) && (2..4).contains(&y) { BLUE } else { BACK };
            assert_eq!(show(&p, 8, x, y), want, "({x},{y})");
        }
    }
}

/// Disposal 3 says put back what was under the frame, not the backdrop.
#[test]
fn a_frame_disposed_to_the_previous_state_gives_it_back() {
    let pal = [rgb(CLEAR), rgb(RED), rgb(GREEN), rgb(BLUE)];
    let d = file(
        8,
        8,
        &pal,
        None,
        &[
            Scene { disposal: 1, ..Scene::flat(8, 8, &pal, 2) },
            Scene { disposal: 3, ..Scene::flat(8, 8, &pal, 1) },
            Scene { disposal: 1, ..Scene::patch((3, 3), (2, 2), &pal, &[3u8; 4]) },
        ],
    );
    let mut p = Player::open(&d, BACK).unwrap();
    p.play().unwrap();
    p.play().unwrap();
    assert_eq!(flat(&p), vec![RED; 64], "the frame that will be undone is up while it is up");
    let step = p.play().unwrap();
    assert_eq!((step.x, step.y, step.w, step.h), (0, 0, 8, 8), "giving the ground back is a redraw: {step:?}");
    for y in 0..8 {
        for x in 0..8 {
            let want = if (3..5).contains(&x) && (3..5).contains(&y) { BLUE } else { GREEN };
            assert_eq!(show(&p, 8, x, y), want, "({x},{y})");
        }
    }
}

/// The transparent index is all the alpha a GIF has. Through it shows whatever the
/// canvas held, which for the first frame is the backdrop the app asked for.
#[test]
fn a_transparent_pixel_shows_what_is_underneath() {
    let pal = [rgb(CLEAR), rgb(RED), rgb(BLUE)];
    let box_at = |x0: usize, y0: usize, i: u8| {
        let mut px = vec![0u8; 64];
        for y in y0..y0 + 2 {
            for x in x0..x0 + 2 {
                px[y * 8 + x] = i;
            }
        }
        px
    };
    let (first, second) = (box_at(1, 1, 1), box_at(5, 5, 2));
    let d = file(
        8,
        8,
        &pal,
        None,
        &[
            Scene { trans: Some(0), ..Scene::patch((0, 0), (8, 8), &pal, &first) },
            Scene { trans: Some(0), ..Scene::patch((0, 0), (8, 8), &pal, &second) },
        ],
    );
    let mut p = Player::open(&d, BACK).unwrap();
    p.play().unwrap();
    assert_eq!(show(&p, 8, 1, 1), RED);
    assert_eq!(show(&p, 8, 0, 0), BACK, "the transparent index is the backdrop, not the palette's black");
    p.play().unwrap();
    assert_eq!(show(&p, 8, 1, 1), RED, "a later frame cannot rub out what it is transparent over");
    assert_eq!(show(&p, 8, 5, 6), BLUE);
    assert_eq!(show(&p, 8, 7, 7), BACK);
}

/// A local palette is the frame's own say over what its indices mean.
#[test]
fn a_frame_can_bring_its_own_palette() {
    let gct = [rgb(CLEAR), rgb(RED)];
    let lct = [rgb(CLEAR), rgb(GREEN), rgb(BLUE)];
    let d = file(
        4,
        4,
        &gct,
        None,
        &[
            Scene::flat(4, 4, &[], 1),
            Scene { pal: &lct, ..Scene::patch((0, 0), (4, 4), &lct, &[1u8; 16]) },
            Scene { pal: &lct, ..Scene::patch((0, 0), (4, 4), &lct, &[2u8; 16]) },
        ],
    );
    let mut p = Player::open(&d, BACK).unwrap();
    p.play().unwrap();
    assert_eq!(flat(&p), vec![RED; 16], "the file's own table first");
    p.play().unwrap();
    assert_eq!(flat(&p), vec![GREEN; 16], "then this frame's, over the same index");
    p.play().unwrap();
    assert_eq!(flat(&p), vec![BLUE; 16]);
    assert_eq!(show(&Player::open(&d, WHITE).unwrap(), 4, 0, 0), WHITE, "a backdrop is a backdrop");
}

/// Interlaced rows arrive out of order and must land where they belong, which the
/// still reader already got right: the two are compared.
#[test]
fn an_interlaced_frame_is_woven_back_in_order() {
    let pal: Vec<Rgb> = (0..8u32).map(|i| rgb(0xFF00_0000 | (i + 1) << 4 | (i + 1) << 12 | (i + 1) << 20)).collect();
    for h in [4usize, 8usize] {
        let rows: Vec<Vec<u8>> = (0..h as u8).map(|y| vec![y; 4]).collect();
        for interlace in [false, true] {
            // Sent in order, or in the order an interlaced frame sends its rows.
            let px: Vec<u8> = if interlace { woven(&rows) } else { rows.concat() };
            let d = file(4, h as u16, &pal, None, &[Scene { interlace, px: Cow::Owned(px), ..Scene::flat(4, h as u16, &pal, 0) }]);
            let mut p = Player::open(&d, BACK).unwrap();
            let step = p.play().unwrap();
            assert_eq!((step.x, step.y, step.w, step.h), (0, 0, 4, h as u32), "h {h}, interlace {interlace}");
            for y in 0..h {
                let want = vec![pal[y]; 4].iter().map(|&(r, g, b)| 0xFF00_0000 | (r as u32) << 16 | (g as u32) << 8 | b as u32).collect::<Vec<_>>();
                assert_eq!(row(&p, 4, y), want, "row {y}, h {h}, interlace {interlace}");
            }
            let still = image::decode(&d, 0, 0).unwrap();
            assert_eq!(p.canvas(), &still.px[..], "one frame by two readers, h {h}, interlace {interlace}");
        }
    }
}

#[test]
fn the_loop_count_decides_how_often_it_plays() {
    let pal = [rgb(CLEAR), rgb(RED), rgb(BLUE)];
    for (loops, passes) in [(None, 1), (Some(1u16), 1), (Some(2), 2), (Some(5), 5)] {
        let d = file(8, 8, &pal, loops, &strip(8, 8, &pal, &[1, 2]));
        let mut p = Player::open(&d, BACK).unwrap();
        assert_eq!(p.loops(), loops.map(u32::from), "the count as read, {loops:?}");
        let got = drain(&mut p, 20);
        assert_eq!(got.len(), passes * 2, "{loops:?} plays {passes} times: {got:?}");
        assert!(p.over(), "{loops:?} ends");
    }
    // Zero is not "no times": it is for ever, and the reader keeps agreeing.
    let mut p = Player::open(&file(8, 8, &pal, Some(0), &strip(8, 8, &pal, &[1, 2])), BACK).unwrap();
    assert_eq!(p.loops(), Some(0));
    assert_eq!(drain(&mut p, 400).len(), 400, "for ever means for ever");
    assert!(!p.over());
}

/// A new pass starts from the backdrop rather than from where the last one left
/// the canvas, so a frame that paints half the picture does not wear the previous
/// pass's other half.
#[test]
fn each_pass_starts_from_the_backdrop() {
    let pal = [rgb(CLEAR), rgb(RED), rgb(BLUE)];
    let d = file(
        8,
        8,
        &pal,
        Some(0),
        &[
            Scene { disposal: 0, ..Scene::patch((0, 0), (4, 8), &pal, &[1u8; 32]) },
            Scene { disposal: 0, ..Scene::patch((4, 0), (4, 8), &pal, &[2u8; 32]) },
        ],
    );
    let mut p = Player::open(&d, BACK).unwrap();
    p.play().unwrap();
    p.play().unwrap();
    assert_eq!(row(&p, 8, 0), [vec![RED; 4], vec![BLUE; 4]].concat(), "both halves filled by the end of a pass");
    let step = p.play().unwrap();
    assert_eq!((step.x, step.y, step.w, step.h), (0, 0, 8, 8), "the wipe is ground an app must redraw: {step:?}");
    assert_eq!(row(&p, 8, 0), [vec![RED; 4], vec![BACK; 4]].concat(), "the next pass starts clean");
}

#[test]
fn a_picture_of_one_frame_is_known_as_soon_as_it_is_shown() {
    let pal = [rgb(CLEAR), rgb(RED)];
    for loops in [None, Some(0u16), Some(4)] {
        let mut p = Player::open(&file(4, 4, &pal, loops, &strip(4, 4, &pal, &[1])), BACK).unwrap();
        assert!(p.play().is_some());
        assert!(p.one(), "{loops:?}: a file with one image in it has one image");
        assert_eq!(p.played(), 1);
    }
    let two = file(4, 4, &pal, None, &strip(4, 4, &pal, &[1, 1]));
    let mut p = Player::open(&two, BACK).unwrap();
    p.play().unwrap();
    assert!(!p.one(), "the second frame is in the file, so it is not a still");
}

/// Nothing a hand-built file can be turned into — cut short at any point, or
/// filled with nonsense — is allowed to panic or to spin. The animation stops; the
/// canvas keeps the frames that did decode.
#[test]
fn a_file_cut_short_stops_at_the_last_good_frame() {
    let pal = [rgb(CLEAR), rgb(RED), rgb(GREEN), rgb(BLUE)];
    let whole = file(
        8,
        8,
        &pal,
        Some(2),
        &[
            Scene { disposal: 2, ..Scene::flat(8, 8, &pal, 1) },
            Scene { trans: Some(0), disposal: 3, ..Scene::patch((2, 2), (4, 4), &pal, &[2u8; 16]) },
            Scene { disposal: 1, ..Scene::flat(8, 8, &pal, 3) },
        ],
    );
    let whole_len = whole.len();
    let good = {
        let mut p = Player::open(&whole, BACK).unwrap();
        drain(&mut p, 40)
    };
    assert_eq!(good.len(), 6, "three frames, twice");
    for cut in 6..whole_len {
        let d = &whole[..cut];
        if let Ok(mut p) = Player::open(d, BACK) {
            let got = drain(&mut p, 40);
            assert!(got.len() <= 6, "a file with three frames showed {} cut to {cut}", got.len());
            assert_eq!(p.canvas().len(), 64, "the canvas is the picture, cut or not");

        }
    }
}

/// Mutated real files, driven the same way, because the built ones are too tidy
/// about where a cut falls.
#[test]
fn mutated_pictures_neither_panic_nor_stall() {
    let seed = include_bytes!("seeds/seed.gif");
    let mut state = 0x1234_5678_9ABC_DEF0u64;
    let mut turn = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for round in 0..4000 {
        let mut d = seed.to_vec();
        for _ in 0..1 + turn() as usize % 6 {
            let at = turn() as usize % d.len().max(1);
            match turn() >> 40 & 3 {
                0 if !d.is_empty() => d[at] = at as u8,
                1 if !d.is_empty() => d[at] ^= 1 << (at % 8) as u8,
                2 => d.truncate(at),
                _ => {}
            }
            if d.is_empty() {
                break;
            }
        }
        let started = Instant::now();
        if let Ok(mut p) = Player::open(&d, BACK) {
            drain(&mut p, 400);
        }
        assert!(started.elapsed() < Duration::from_secs(2), "round {round} took {:?}", started.elapsed());
    }
}

#[test]
fn sizes_too_large_or_silly_are_refused() {
    let pal = [rgb(CLEAR), rgb(RED)];
    let d = file(8, 8, &pal, None, &strip(8, 8, &pal, &[1]));
    assert!(Player::open(&d, BACK).is_ok());
    assert!(image::animate(&d, BACK, 8).is_some());
    assert!(image::animate(&d, BACK, 7).is_none(), "a canvas bigger than the window is not offered");
    assert!(image::animate(b"GIF89a", BACK, 4096).is_none(), "a header that stops halfway");
    assert!(image::animate(&[0u8; 40], BACK, 4096).is_none(), "not a GIF at all");
    let mut tall = d.clone();
    tall[8..10].copy_from_slice(&17000u16.to_le_bytes());
    assert!(Player::open(&tall, BACK).is_err(), "over the side limit");
    let mut huge = d.clone();
    huge[6..8].copy_from_slice(&12000u16.to_le_bytes());
    huge[8..10].copy_from_slice(&9000u16.to_le_bytes());
    assert!(Player::open(&huge, BACK).is_err(), "over the pixel limit, whatever the sides say");
    let mut bare = file(8, 8, &[], None, &[Scene::flat(8, 8, &[], 0)]);
    bare[10] = 0;
    assert!(Player::open(&bare, BACK).is_ok(), "a picture with no table of its own is still a picture");
}

#[test]
fn frames_outside_the_canvas_are_skipped_not_fought_over() {
    let pal = [rgb(CLEAR), rgb(RED), rgb(BLUE)];
    let d = file(
        8,
        8,
        &pal,
        None,
        &[
            Scene::flat(8, 8, &pal, 1),
            Scene { at: (20, 20), ..Scene::patch((20, 20), (8, 8), &pal, &[2u8; 64]) },
            Scene { at: (6, 6), ..Scene::patch((6, 6), (8, 8), &pal, &[2u8; 64]) },
        ],
    );
    let mut p = Player::open(&d, BACK).unwrap();
    let got = drain(&mut p, 10);
    assert_eq!(got.len(), 3, "a frame off the edge still takes its turn");
    assert_eq!((got[1].w, got[1].h), (0, 0), "and changes nothing");
    for y in 6..8 {
        for x in 6..8 {
            assert_eq!(show(&p, 8, x, y), BLUE, "({x},{y}) of the frame that was part on");
        }
    }
    assert_eq!(show(&p, 8, 0, 0), RED, "the frame before it is still up");
    assert_eq!(show(&p, 8, 5, 7), RED, "a frame clipped at the edge paints up to the edge and no further");
    assert_eq!(show(&p, 8, 7, 5), RED);
}

/// Loops for ever and has no picture: cut off after the loop count, or closed
/// there. The player ends instead of reading the same blocks without end.
#[test]
fn no_picture_at_all() {
    let mut d = b"GIF89a\x04\x00\x04\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff".to_vec();
    d.extend_from_slice(b"\x21\xff\x0bNETSCAPE2.0\x03\x01\x00\x00\x00");
    for end in [&b""[..], &b"\x3b"[..]] {
        let mut d = d.clone();
        d.extend_from_slice(end);
        let mut p = Player::open(&d, BACK).unwrap();
        assert!(p.play().is_none());
        assert!(p.over());
    }
}
