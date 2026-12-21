use std::sync::Mutex;

use bramble_draw::metrics::M;

use crate::check::{self, Buffer, Denied, Entry, Refusal, Throttle};
use crate::framebuffer::Framebuffer;
use crate::{cursor, gpu, shown};

static CURSOR: Mutex<()> = Mutex::new(());

fn bytes(e: &Entry) -> Vec<u8> {
    [e.buffer, e.flags, e.x as u32, e.y as u32, e.w as u32, e.h as u32, e.sx, e.sy].iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn owned() -> Vec<Buffer> {
    vec![check::buffer(1, 0x10_0000, 640, 480, 1).unwrap(), check::buffer(2, 0x80_0000, 64, 64, 2).unwrap(), check::buffer(7, 0x100_0000, 1920, 1080, 7).unwrap()]
}

fn inside(b: &Buffer, p: &check::Placed) -> bool {
    p.addr >= b.base && p.addr + p.len <= b.base + b.bytes()
}

#[test]
fn a_plane_inside_an_owned_buffer_is_placed() {
    let e = Entry { buffer: 1, flags: check::OPAQUE | check::FRESH, x: -5, y: 30, w: 100, h: 50, sx: 10, sy: 20 };
    let p = check::place(&owned(), &e).unwrap();
    assert_eq!(p.addr, 0x10_0000 + 20 * 640 * 4 + 10 * 4);
    assert_eq!(p.len, 49 * 640 * 4 + 100 * 4);
    assert_eq!((p.x, p.y, p.w, p.h, p.stride), (-5, 30, 100, 50, 2560));
    assert!(p.opaque && p.fresh);
    let whole = Entry { buffer: 2, w: 64, h: 64, ..Entry::default() };
    let p = check::place(&owned(), &whole).unwrap();
    assert_eq!(p.addr + p.len, 0x80_0000 + 64 * 64 * 4);
}

#[test]
fn a_buffer_the_server_does_not_own_is_refused() {
    for id in [0, 3, 8, u32::MAX] {
        let e = Entry { buffer: id, w: 10, h: 10, ..Entry::default() };
        assert_eq!(check::place(&owned(), &e), Err(Refusal::NotOwned), "buffer {id}");
    }
    assert_eq!(check::place(&[], &Entry { buffer: 1, w: 1, h: 1, ..Entry::default() }), Err(Refusal::NotOwned));
}

#[test]
fn planes_reaching_past_their_buffer_are_refused() {
    let cases = [
        Entry { buffer: 2, w: 65, h: 1, ..Entry::default() },
        Entry { buffer: 2, w: 1, h: 65, ..Entry::default() },
        Entry { buffer: 2, w: 10, h: 10, sx: 55, ..Entry::default() },
        Entry { buffer: 2, w: 10, h: 10, sy: 55, ..Entry::default() },
        Entry { buffer: 2, w: i32::MAX, h: 1, sx: u32::MAX, ..Entry::default() },
        Entry { buffer: 2, w: 1, h: i32::MAX, sy: u32::MAX, ..Entry::default() },
        Entry { buffer: 1, w: 10, h: 10, x: 20_000, ..Entry::default() },
        Entry { buffer: 1, w: 10, h: 10, y: i32::MIN, ..Entry::default() },
    ];
    for e in cases {
        assert_eq!(check::place(&owned(), &e), Err(Refusal::Outside), "{e:?}");
    }
}

#[test]
fn empty_planes_and_unknown_flags_are_refused() {
    for (w, h) in [(0, 10), (10, 0), (-1, 10), (10, -5)] {
        assert_eq!(check::place(&owned(), &Entry { buffer: 1, w, h, ..Entry::default() }), Err(Refusal::Empty));
    }
    assert_eq!(check::place(&owned(), &Entry { buffer: 1, w: 4, h: 4, flags: 4, ..Entry::default() }), Err(Refusal::Flags));
    assert_eq!(check::place(&owned(), &Entry { buffer: 1, w: 4, h: 4, flags: 1 << 31, ..Entry::default() }), Err(Refusal::Flags));
}

#[test]
fn one_bad_plane_refuses_the_whole_list() {
    let good = Entry { buffer: 1, w: 10, h: 10, ..Entry::default() };
    let bad = Entry { buffer: 9, w: 10, h: 10, ..Entry::default() };
    let mut raw = bytes(&good);
    raw.extend(bytes(&good));
    assert_eq!(check::plan(&owned(), &raw, 2, 15).unwrap().len(), 2);
    raw.extend(bytes(&bad));
    assert_eq!(check::plan(&owned(), &raw, 3, 15), Err(Refusal::NotOwned));
    assert_eq!(check::plan(&owned(), &raw, 4, 15), Err(Refusal::Short));
    assert_eq!(check::plan(&owned(), &raw, 16, 15), Err(Refusal::TooMany));
    assert_eq!(check::plan(&owned(), &raw[..40], 2, 15), Err(Refusal::Short));
    assert_eq!(check::plan(&owned(), &[], 0, 15), Ok(Vec::new()));
}

#[test]
fn random_plane_lists_never_point_outside_owned_memory() {
    let list = owned();
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let mut placed = 0;
    for _ in 0..200_000 {
        let pick = |v: u64, small: u64| if v & 3 == 0 { v >> 2 } else { (v >> 2) % small };
        let e = Entry {
            buffer: (next() % 10) as u32,
            flags: if next() % 8 == 0 { next() as u32 } else { (next() % 4) as u32 },
            x: pick(next(), 3000) as i32 - 1000,
            y: pick(next(), 3000) as i32 - 1000,
            w: pick(next(), 2100) as i32,
            h: pick(next(), 1200) as i32,
            sx: pick(next(), 2100) as u32,
            sy: pick(next(), 1200) as u32,
        };
        if let Ok(p) = check::place(&list, &e) {
            placed += 1;
            let b = list.iter().find(|b| b.id == e.buffer).unwrap();
            assert!(inside(b, &p), "{e:?} -> {p:?}");
            assert_eq!(p.stride, b.stride);
        }
    }
    assert!(placed > 200, "only {placed} lists were valid");
}

#[test]
fn flushes_are_clipped_to_the_screen_and_the_buffer() {
    let b = check::buffer(1, 0, 800, 600, 1).unwrap();
    assert_eq!(check::flush_rect(&b, (640, 480), (0, 0, 640, 480)), Some((0, 0, 640, 480)));
    assert_eq!(check::flush_rect(&b, (640, 480), (-10, -10, 20, 20)), Some((0, 0, 10, 10)));
    assert_eq!(check::flush_rect(&b, (640, 480), (630, 470, 100, 100)), Some((630, 470, 10, 10)));
    assert_eq!(check::flush_rect(&b, (1024, 768), (700, 500, 400, 400)), Some((700, 500, 100, 100)));
    assert_eq!(check::flush_rect(&b, (640, 480), (640, 0, 10, 10)), None);
    assert_eq!(check::flush_rect(&b, (640, 480), (10, 10, 0, 5)), None);
    assert_eq!(check::flush_rect(&b, (640, 480), (10, 10, -5, 5)), None);
    assert_eq!(check::flush_rect(&b, (640, 480), (i32::MAX, i32::MAX, i32::MAX, i32::MAX)), None);
    assert_eq!(check::flush_rect(&b, (640, 480), (i32::MIN, i32::MIN, i32::MAX, i32::MAX)), None);
}

#[test]
fn only_launchd_starting_the_real_server_as_root_grants_the_permission() {
    assert!(check::granted(true, check::PATH, 0));
    assert!(!check::granted(false, check::PATH, 0));
    assert!(!check::granted(true, check::PATH, 501));
    for path in ["/System/Library/CoreServices/windowserver.app/", "/Applications/windowserver.app", "/tmp/windowserver.app", "windowserver.app", "/System/Library/CoreServices/launchd.app", ""] {
        assert!(!check::granted(true, path, 0), "{path}");
    }
}

#[test]
fn one_server_at_a_time() {
    assert_eq!(check::claim(0, false, 40, false), Err(Denied::NotServer));
    assert_eq!(check::claim(40, true, 40, false), Err(Denied::NotServer));
    assert_eq!(check::claim(0, false, 40, true), Ok(40));
    assert_eq!(check::claim(40, true, 40, true), Ok(40));
    assert_eq!(check::claim(40, true, 41, true), Err(Denied::Busy));
    assert_eq!(check::claim(40, false, 41, true), Ok(41));
    assert!(check::allowed(40, 40, true));
    assert!(!check::allowed(40, 40, false));
    assert!(!check::allowed(40, 41, true));
    assert!(!check::allowed(0, 0, true));
    assert!(!check::allowed(0, 41, true));
}

#[test]
fn wrong_passwords_slow_down_and_then_lock_out() {
    let mut t = Throttle::new();
    assert_eq!(t.wait(1_000), 0);
    t.failed(1_000);
    assert_eq!(t.wait(1_000), check::FAIL_DELAY_US);
    assert_eq!(t.wait(1_000 + check::FAIL_DELAY_US), 0);
    for i in 2..check::LOCKOUT_AFTER {
        t.failed(10_000_000 * i as u64);
        assert_eq!(t.wait(10_000_000 * i as u64), check::FAIL_DELAY_US);
    }
    t.failed(100_000_000);
    assert_eq!(t.wait(100_000_000), check::LOCKOUT_US);
    t.failed(200_000_000);
    assert_eq!(t.wait(200_000_000), check::LOCKOUT_US);
    t.passed();
    assert_eq!(t.wait(200_000_000), 0);
    t.failed(300_000_000);
    assert_eq!(t.wait(300_000_000), check::FAIL_DELAY_US);
}

fn desktop_open(scale: f32, area: (i32, i32, i32, i32), w: u32, h: u32) -> (i32, i32) {
    let m = M::scaled(scale);
    let fw = m.p(w as f32).clamp(m.p(120.0), area.2);
    let fh = (m.p(h as f32) + m.title_h).clamp(m.title_h + m.p(60.0), area.3);
    (fw.min(area.2 - m.p(20.0)), fh.min(area.3 - m.p(20.0)))
}

#[test]
fn window_sizes_match_what_the_desktop_gave() {
    for scale in [1.0f32, 1.25, 1.5, 2.0, 2.5] {
        for area in [(0, 24, 1280, 640), (0, 48, 1920, 960), (0, 30, 800, 500)] {
            for w in [1u32, 50, 120, 400, 640, 1279, 4000, 8192] {
                for h in [1u32, 30, 60, 300, 700, 8192] {
                    assert_eq!(check::opened(scale, area, w, h), desktop_open(scale, area, w, h), "{scale} {area:?} {w}x{h}");
                }
            }
        }
    }
    assert_eq!(check::title_h(2.0), M::scaled(2.0).title_h);
}

struct Screen {
    fb: Framebuffer,
    px: &'static mut [u32],
    back: &'static mut [u32],
}

fn back_pixel(x: i32, y: i32) -> u32 {
    0xFF00_0000 | ((x as u32 & 0xFF) << 8) | (y as u32 & 0xFF)
}

fn screen(w: u32, h: u32) -> Screen {
    let px: &'static mut [u32] = Box::leak(vec![0u32; (w * h) as usize].into_boxed_slice());
    let back: &'static mut [u32] = Box::leak((0..w * h).map(|i| back_pixel((i % w) as i32, (i / w) as i32)).collect::<Vec<_>>().into_boxed_slice());
    let fb = Framebuffer { base: px.as_ptr() as usize, bus: 0, size: (w * h * 4) as usize, width: w, height: h, pitch: w * 4, swap_rb: false };
    Screen { fb, px, back }
}

const RED: u32 = 0xFFFF_0000;

fn start(s: &Screen) {
    gpu::set_active(false);
    cursor::start(s.fb, 1.0);
    cursor::set_gain(1.0);
    cursor::set_backing(Some((s.back.as_ptr() as usize, s.fb.width as usize * 4)));
    assert!(cursor::set_image(7, &[RED; 16], 4, 4, (0, 0)));
    cursor::show(true);
}

fn at(s: &Screen, x: i32, y: i32) -> u32 {
    s.px[(y * s.fb.width as i32 + x) as usize]
}

fn drawn_at(s: &Screen, x: i32, y: i32) -> bool {
    (0..4).all(|dy| (0..4).all(|dx| at(s, x + dx, y + dy) == RED))
}

fn restored(s: &Screen, x: i32, y: i32) -> bool {
    (0..4).all(|dy| (0..4).all(|dx| at(s, x + dx, y + dy) == back_pixel(x + dx, y + dy)))
}

#[test]
fn the_software_cursor_follows_the_mouse_and_restores_what_was_under_it() {
    let _g = CURSOR.lock().unwrap_or_else(|e| e.into_inner());
    let s = screen(64, 48);
    start(&s);
    cursor::warp(10, 10);
    assert!(drawn_at(&s, 10, 10));
    let (x, y) = cursor::moved(5, 0);
    let gain = 0.8 + 5.0 * 0.09;
    assert_eq!((x, y), ((10.0 + 5.0 * gain) as i32, 10));
    assert!(drawn_at(&s, x, y));
    assert!(restored(&s, 10, 10) || (10..14).contains(&x));
    assert_eq!(at(&s, 10, 13), back_pixel(10, 13));
    let (x2, y2) = cursor::moved(-1000, -1000);
    assert_eq!((x2, y2), (0, 0));
    assert!(drawn_at(&s, 0, 0));
    assert!(restored(&s, x, y));
    let (x3, y3) = cursor::moved(1000, 1000);
    assert_eq!((x3, y3), (63, 47));
    assert_eq!(at(&s, 63, 47), RED);
    assert!(restored(&s, 0, 0));
    cursor::stop();
}

#[test]
fn a_frame_being_copied_freezes_the_software_cursor_until_it_is_done() {
    let _g = CURSOR.lock().unwrap_or_else(|e| e.into_inner());
    let s = screen(64, 48);
    start(&s);
    cursor::warp(20, 20);
    cursor::begin();
    let (x, y) = cursor::moved(3, 3);
    assert!(drawn_at(&s, 20, 20), "the cursor moved while the frame was being copied");
    cursor::end();
    assert!(drawn_at(&s, x, y));
    assert!(restored(&s, 20, 20) || (x - 20).abs() < 4);
    cursor::show(false);
    assert!(restored(&s, x, y));
    cursor::show(true);
    assert!(drawn_at(&s, x, y));
    cursor::stop();
    assert!(restored(&s, x, y));
}

#[test]
fn with_the_display_engine_the_cursor_is_a_plane_moved_without_drawing() {
    let _g = CURSOR.lock().unwrap_or_else(|e| e.into_inner());
    let s = screen(64, 48);
    start(&s);
    cursor::warp(30, 30);
    gpu::set_active(true);
    cursor::set_backing(None);
    let first = cursor::plane().unwrap();
    assert_eq!((first.x, first.y, first.w, first.h, first.stride), (30, 30, 4, 4, cursor::SIDE as usize * 4));
    gpu::MOVES.lock().unwrap().clear();
    let before: Vec<u32> = s.px.to_vec();
    let (x, y) = cursor::moved(2, -2);
    let moves = gpu::MOVES.lock().unwrap().clone();
    assert_eq!(moves.len(), 1);
    let (plane, from) = moves[0];
    let plane = plane.unwrap();
    assert_eq!((plane.x, plane.y, plane.w, plane.h), (x, y, 4, 4));
    assert_eq!(plane.addr, first.addr);
    assert_eq!(from.map(|r| (r.x, r.y)), Some((30, 30)));
    assert_eq!(s.px.to_vec(), before, "the cursor drew into the framebuffer while the display engine shows it");
    cursor::show(false);
    let hidden = gpu::MOVES.lock().unwrap().last().unwrap().0.unwrap();
    assert_eq!((hidden.w, hidden.h), (1, 1));
    assert!(hidden.addr >= first.addr + (cursor::SIDE as usize * 4) * 4, "the hidden plane must show a transparent pixel");
    assert!(cursor::set_image(8, &[RED; 9], 3, 3, (1, 1)));
    cursor::show(true);
    let shown = gpu::MOVES.lock().unwrap().last().unwrap().0.unwrap();
    assert_eq!((shown.x, shown.y, shown.w, shown.h), (x - 1, y - 1, 3, 3));
    assert_ne!(shown.addr, first.addr, "a new picture goes in the other buffer so the engine never reads a half-written one");
    gpu::set_active(false);
    cursor::stop();
}

#[test]
fn a_new_cursor_picture_skips_the_buffer_the_display_engine_still_reads() {
    let _g = CURSOR.lock().unwrap_or_else(|e| e.into_inner());
    let s = screen(64, 48);
    start(&s);
    gpu::set_active(true);
    cursor::set_backing(None);
    let first = cursor::plane().unwrap().addr;
    assert!(cursor::set_image(8, &[RED; 9], 3, 3, (0, 0)));
    let second = cursor::plane().unwrap().addr;
    assert!(cursor::set_image(9, &[RED; 4], 2, 2, (0, 0)));
    let third = cursor::plane().unwrap().addr;
    assert!(first != second && second != third && third != first);
    gpu::READING.lock().unwrap().push(first);
    assert!(cursor::set_image(10, &[RED; 4], 2, 2, (0, 0)));
    let fourth = cursor::plane().unwrap().addr;
    gpu::READING.lock().unwrap().clear();
    assert_eq!(fourth, second, "the display engine still reads the oldest picture, so the new one goes in the next free buffer");
    gpu::set_active(false);
    cursor::stop();
}

#[test]
fn cursor_pictures_must_fit() {
    let _g = CURSOR.lock().unwrap_or_else(|e| e.into_inner());
    let s = screen(32, 32);
    start(&s);
    let side = cursor::SIDE;
    assert!(!cursor::set_image(20, &vec![RED; (side * side) as usize], side, side, (0, 0)));
    assert!(!cursor::set_image(21, &[RED; 15], 4, 4, (0, 0)));
    assert!(!cursor::set_image(22, &[RED; 4], 0, 4, (0, 0)));
    assert!(cursor::set_image(23, &[RED; 4], 2, 2, (0, 0)));
    cursor::stop();
}

fn shown_pass(rows: &[shown::Row], sent: &mut Vec<(u32, bool)>) -> Vec<(u32, u32, u32)> {
    let mut out = Vec::new();
    shown::changes(rows, sent, &mut out);
    out
}

#[test]
fn shown_sends_once_per_change() {
    // One window, minimised and restored three times over: the answer goes out when
    // it changes and nowhere in between, however many passes the desktop makes.
    let mut sent = Vec::new();
    assert_eq!(shown_pass(&[(7, 21, true)], &mut sent), vec![(7, 21, 1)]);
    for _ in 0..30 {
        assert!(shown_pass(&[(7, 21, true)], &mut sent).is_empty());
    }
    assert_eq!(shown_pass(&[(7, 21, false)], &mut sent), vec![(7, 21, 0)]);
    for _ in 0..30 {
        assert!(shown_pass(&[(7, 21, false)], &mut sent).is_empty());
    }
    assert_eq!(shown_pass(&[(7, 21, true)], &mut sent), vec![(7, 21, 1)]);
}

#[test]
fn shown_answers_every_window_of_an_app_that_has_several() {
    // An app with a window on two tabs: one is hidden with the tab and the other is
    // not, so each gets its own answer and closing the tab changes only one of them.
    let mut sent = Vec::new();
    assert_eq!(shown_pass(&[(3, 40, true), (4, 40, true)], &mut sent), vec![(3, 40, 1), (4, 40, 1)]);
    assert_eq!(shown_pass(&[(3, 40, true), (4, 40, false)], &mut sent), vec![(4, 40, 0)]);
    assert_eq!(shown_pass(&[(3, 40, false), (4, 40, false)], &mut sent), vec![(3, 40, 0)]);
    assert_eq!(shown_pass(&[(3, 40, true), (4, 40, true)], &mut sent), vec![(3, 40, 1), (4, 40, 1)]);
}

#[test]
fn shown_forgets_a_window_that_is_gone_and_answers_its_number_again() {
    // A closed window leaves the table, so a later window that happens to be given the
    // same number is a window nobody has told anything yet.
    let mut sent = Vec::new();
    shown_pass(&[(9, 5, true)], &mut sent);
    shown_pass(&[], &mut sent);
    assert!(sent.is_empty());
    assert_eq!(shown_pass(&[(9, 5, true)], &mut sent), vec![(9, 5, 1)]);
    // And the same number going out to a different process is answered too, rather
    // than going quiet because the desktop last spoke to someone else about it.
    shown_pass(&[(9, 6, true)], &mut sent);
    assert_eq!(sent, vec![(9, true)]);
    assert_eq!(shown_pass(&[(9, 6, false)], &mut sent), vec![(9, 6, 0)]);
}

#[test]
fn shown_is_quiet_while_only_the_front_window_moves() {
    // Raise, move, resize and a click change which window is focused and where it is,
    // and none of them is a reason to tell anybody anything about being seen.
    let mut sent = Vec::new();
    shown_pass(&[(1, 10, true), (2, 11, true)], &mut sent);
    for _ in 0..50 {
        assert!(shown_pass(&[(2, 11, true), (1, 10, true)], &mut sent).is_empty());
    }
}

#[test]
fn shown_survives_hide_hide_others_and_show_all() {
    // The three of them in a row on four windows, with what each leaves sent.
    let win = [(1u32, 10u32), (2, 10), (3, 11), (4, 12)];
    let mut sent = Vec::new();
    let rows = |vis: &[bool]| win.iter().zip(vis).map(|((id, pid), v)| (*id, *pid, *v)).collect::<Vec<shown::Row>>();
    assert_eq!(shown_pass(&rows(&[true; 4]), &mut sent).len(), 4);
    assert_eq!(shown_pass(&rows(&[false, false, false, true]), &mut sent), vec![(1, 10, 0), (2, 10, 0), (3, 11, 0)]); // Hide
    assert_eq!(shown_pass(&rows(&[true, true, true, false]), &mut sent), vec![(1, 10, 1), (2, 10, 1), (3, 11, 1), (4, 12, 0)]); // Show All, then Hide Others
    assert!(shown_pass(&rows(&[true, true, true, false]), &mut sent).is_empty());
    assert_eq!(shown_pass(&rows(&[true, true, true, true]), &mut sent), vec![(4, 12, 1)]);
}

/// What the compare costs on a desktop where nothing changed, which is every frame and
/// every event of a running system, and what a pass with one change costs. It asserts
/// nothing, since a timing assertion would fail on somebody else's machine; read it with
/// `cargo test --release -- --ignored`, which is how these numbers were taken.
#[test]
#[ignore]
fn shown_compare_reports_what_it_costs() {
    let rows: Vec<shown::Row> = (1..=24u32).map(|i| (i, 10 + i % 4, true)).collect();
    let mut sent: Vec<(u32, bool)> = rows.iter().map(|(id, _, _)| (*id, true)).collect();
    let mut out: Vec<(u32, u32, u32)> = Vec::new();
    let n = 200_000;
    let t = std::time::Instant::now();
    for _ in 0..n {
        out.clear();
        shown::changes(&rows, &mut sent, &mut out);
    }
    let quiet = t.elapsed().as_secs_f64() * 1e6 / n as f64;
    let t = std::time::Instant::now();
    for _ in 0..n {
        out.clear();
        sent[7].1 = false;
        shown::changes(&rows, &mut sent, &mut out);
    }
    let moved = t.elapsed().as_secs_f64() * 1e6 / n as f64;
    println!("{quiet:.3} us for 24 windows when nothing changed, {moved:.3} us when one of them turned");
}
