use std::time::{Instant, SystemTime, UNIX_EPOCH};

use bramble_gui::ui::{self, Fonts, Rect, rounded, text_centered};
use bramble_gui::window::{CTRL, Event, Key, SEAMLESS, Window};
use bramble_gui::{Screen, rgb};

const LEVELS: [(usize, usize, usize, &str); 3] = [(9, 9, 10, "Easy"), (16, 16, 40, "Medium"), (30, 16, 99, "Hard")];
const NUMBER: [u32; 9] = [0, rgb(25, 118, 210), rgb(56, 142, 60), rgb(211, 47, 47), rgb(123, 31, 162), rgb(255, 143, 0), rgb(0, 151, 167), rgb(66, 66, 66), rgb(158, 158, 158)];
const NUMBER_DARK: [u32; 9] = [0, rgb(100, 170, 255), rgb(110, 200, 110), rgb(255, 110, 100), rgb(200, 140, 240), rgb(255, 180, 70), rgb(80, 210, 220), rgb(200, 200, 204), rgb(150, 150, 156)];

struct Pal {
    bg: u32,
    bar: u32,
    hair: u32,
    track: u32,
    seg: u32,
    text: u32,
    open: u32,
    mine: u32,
    tile: (u32, u32),
    tile_pressed: (u32, u32),
    numbers: &'static [u32; 9],
}

const LIGHT: Pal = Pal {
    bg: rgb(232, 234, 238),
    bar: rgb(246, 246, 246),
    hair: rgb(214, 214, 218),
    track: rgb(226, 226, 229),
    seg: rgb(255, 255, 255),
    text: rgb(40, 40, 42),
    open: rgb(250, 250, 252),
    mine: rgb(40, 40, 44),
    tile: (rgb(122, 154, 204), rgb(148, 178, 226)),
    tile_pressed: (rgb(160, 182, 214), rgb(176, 198, 230)),
    numbers: &NUMBER,
};

const DARK: Pal = Pal {
    bg: rgb(30, 30, 32),
    bar: rgb(40, 40, 42),
    hair: rgb(18, 18, 20),
    track: rgb(58, 58, 62),
    seg: rgb(100, 100, 104),
    text: rgb(236, 236, 238),
    open: rgb(54, 54, 58),
    mine: rgb(230, 230, 234),
    tile: (rgb(52, 80, 128), rgb(70, 102, 156)),
    tile_pressed: (rgb(44, 64, 98), rgb(58, 84, 124)),
    numbers: &NUMBER_DARK,
};

fn pal() -> &'static Pal {
    if ui::dark() { &DARK } else { &LIGHT }
}
const CELL: f32 = 26.0;
const BAR: f32 = 44.0;

#[derive(Clone, Copy, PartialEq)]
enum State {
    Ready,
    Playing,
    Won,
    Lost,
}

struct Game {
    w: usize,
    h: usize,
    mines: usize,
    level: usize,
    mine: Vec<bool>,
    open: Vec<bool>,
    flag: Vec<bool>,
    state: State,
    started: Option<Instant>,
    finished: u64,
    boom: Option<usize>,
    rng: u64,
    pressed: Option<usize>,
}

impl Game {
    fn new(level: usize, seed: u64) -> Game {
        let (w, h, mines, _) = LEVELS[level];
        Game { w, h, mines, level, mine: vec![false; w * h], open: vec![false; w * h], flag: vec![false; w * h], state: State::Ready, started: None, finished: 0, boom: None, rng: seed | 1, pressed: None }
    }

    fn rand(&mut self) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }

    fn around(&self, i: usize) -> Vec<usize> {
        let (x, y) = ((i % self.w) as i32, (i / self.w) as i32);
        let mut v = Vec::with_capacity(8);
        for dy in -1..=1 {
            for dx in -1..=1 {
                let (nx, ny) = (x + dx, y + dy);
                if (dx, dy) != (0, 0) && nx >= 0 && ny >= 0 && (nx as usize) < self.w && (ny as usize) < self.h {
                    v.push(ny as usize * self.w + nx as usize);
                }
            }
        }
        v
    }

    fn count(&self, i: usize) -> usize {
        self.around(i).into_iter().filter(|&j| self.mine[j]).count()
    }

    fn lay(&mut self, safe: usize) {
        let keep: Vec<usize> = self.around(safe).into_iter().chain([safe]).collect();
        let mut placed = 0;
        while placed < self.mines {
            let i = (self.rand() % (self.w * self.h) as u64) as usize;
            if !self.mine[i] && !keep.contains(&i) {
                self.mine[i] = true;
                placed += 1;
            }
        }
        self.state = State::Playing;
        self.started = Some(Instant::now());
    }

    fn reveal(&mut self, i: usize) {
        if self.state == State::Ready {
            self.lay(i);
        }
        if self.state != State::Playing || self.flag[i] {
            return;
        }
        if self.open[i] {
            let flags = self.around(i).into_iter().filter(|&j| self.flag[j]).count();
            if flags == self.count(i) {
                for j in self.around(i) {
                    if !self.open[j] && !self.flag[j] {
                        self.open_one(j);
                    }
                }
            }
        } else {
            self.open_one(i);
        }
        self.check();
    }

    fn open_one(&mut self, i: usize) {
        if self.mine[i] {
            self.open[i] = true;
            self.boom = Some(i);
            self.finish(State::Lost);
            return;
        }
        let mut stack = vec![i];
        while let Some(j) = stack.pop() {
            if self.open[j] || self.flag[j] {
                continue;
            }
            self.open[j] = true;
            if self.count(j) == 0 {
                stack.extend(self.around(j));
            }
        }
    }

    fn check(&mut self) {
        if self.state == State::Playing && (0..self.w * self.h).all(|i| self.mine[i] || self.open[i]) {
            for i in 0..self.w * self.h {
                self.flag[i] = self.mine[i];
            }
            self.finish(State::Won);
        }
    }

    fn finish(&mut self, s: State) {
        self.state = s;
        self.finished = self.seconds();
    }

    fn toggle_flag(&mut self, i: usize) {
        if matches!(self.state, State::Ready | State::Playing) && !self.open[i] {
            self.flag[i] = !self.flag[i];
        }
    }

    fn seconds(&self) -> u64 {
        match self.state {
            State::Won | State::Lost => self.finished,
            _ => self.started.map_or(0, |t| t.elapsed().as_secs()).min(999),
        }
    }
}

struct Geometry {
    cell: i32,
    x: i32,
    y: i32,
    bar: i32,
}

fn geometry(win: &Window, g: &Game) -> Geometry {
    let bar = win.px(BAR);
    let pad = win.px(10.0);
    let cell = ((win.screen.w - 2 * pad) / g.w as i32).min((win.screen.h - bar - 2 * pad) / g.h as i32).max(8);
    let x = (win.screen.w - cell * g.w as i32) / 2;
    let y = bar + (win.screen.h - bar - cell * g.h as i32) / 2;
    Geometry { cell, x, y, bar }
}

fn cell_at(win: &Window, g: &Game, x: i32, y: i32) -> Option<usize> {
    let geo = geometry(win, g);
    if x < geo.x || y < geo.y {
        return None;
    }
    let (cx, cy) = (((x - geo.x) / geo.cell) as usize, ((y - geo.y) / geo.cell) as usize);
    (cx < g.w && cy < g.h).then(|| cy * g.w + cx)
}

fn level_buttons(win: &Window) -> Vec<Rect> {
    let bw = win.px(68.0);
    let bh = win.px(24.0);
    let y = (win.px(BAR) - bh) / 2;
    (0..LEVELS.len()).map(|i| Rect::new(win.px(12.0) + i as i32 * bw, y, bw, bh)).collect()
}

fn draw_mine(s: &mut Screen, r: Rect, color: u32) {
    let (cx, cy) = (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0);
    let k = r.w as f32 * 0.22;
    for (dx, dy) in [(1.0, 0.0), (0.0, 1.0), (0.7, 0.7), (0.7, -0.7)] {
        ui::line(s, cx - dx * k * 1.45, cy - dy * k * 1.45, cx + dx * k * 1.45, cy + dy * k * 1.45, (r.w as f32 * 0.08).max(1.0), color);
    }
    ui::circle(s, cx, cy, k, color);
    ui::circle(s, cx - k * 0.35, cy - k * 0.35, k * 0.28, rgb(240, 240, 240));
}

fn draw_flag(s: &mut Screen, r: Rect) {
    let (x, y, w, h) = (r.x as f32, r.y as f32, r.w as f32, r.h as f32);
    let pole = (w * 0.08).max(1.0);
    ui::line(s, x + w * 0.38, y + h * 0.22, x + w * 0.38, y + h * 0.78, pole, rgb(60, 60, 60));
    for i in 0..(h * 0.3) as i32 {
        let t = i as f32 / (h * 0.3);
        let len = w * 0.36 * (1.0 - (t - 0.5).abs() * 2.0).max(0.0);
        s.fill((x + w * 0.38) as i32, (y + h * 0.22 + i as f32) as i32, len as i32, 1, rgb(230, 57, 70));
    }
    s.fill((x + w * 0.24) as i32, (y + h * 0.76) as i32, (w * 0.32) as i32, pole as i32 + 1, rgb(60, 60, 60));
}

fn draw(win: &mut Window, fonts: &mut Fonts, g: &Game) {
    let geo = geometry(win, g);
    let buttons = level_buttons(win);
    let scale = win.scale;
    let (w, h) = (win.screen.w, win.screen.h);
    let s = &mut win.screen;
    let p = pal();
    s.fill(0, 0, w, h, p.bg);
    s.fill(0, 0, w, geo.bar, p.bar);
    s.fill(0, geo.bar - 1, w, 1, p.hair);
    let small = 12.0 * scale;
    if let (Some(a), Some(b)) = (buttons.first(), buttons.last()) {
        rounded(s, Rect::new(a.x, a.y, b.x + b.w - a.x, a.h), 6.0 * scale, p.track);
    }
    for (i, r) in buttons.iter().enumerate() {
        let on = i == g.level;
        if on {
            let k = r.inset(win_px(scale, 2.0));
            rounded(s, Rect::new(k.x, k.y + 1, k.w, k.h), 4.5 * scale, ui::alpha(0, if ui::dark() { 60 } else { 26 }));
            rounded(s, k, 4.5 * scale, p.seg);
        } else if i > 0 && i - 1 != g.level {
            s.fill(r.x, r.y + win_px(scale, 5.0), 1, r.h - win_px(scale, 10.0), p.hair);
        }
        text_centered(s, &mut fonts.regular, *r, small, LEVELS[i].3, p.text);
    }
    let flags = g.flag.iter().filter(|&&f| f).count();
    let left = g.mines as i64 - flags as i64;
    let status = match g.state {
        State::Won => format!("You won in {} s", g.seconds()),
        State::Lost => String::from("Boom! Click a level to play again"),
        _ => format!("{left} mines   {} s", g.seconds()),
    };
    let tw = fonts.bold.measure(12.0 * scale, &status);
    let (a, _) = fonts.regular.metrics(12.0 * scale);
    let color = match g.state {
        State::Won => rgb(40, 150, 70),
        State::Lost => rgb(210, 50, 50),
        _ => p.text,
    };
    s.text(&mut fonts.bold, w - tw - win_px(scale, 12.0), (geo.bar + a) / 2 - 1, 12.0 * scale, &status, color);
    let gap = (scale * 1.5).max(1.0) as i32;
    let size = geo.cell as f32 * 0.6;
    for i in 0..g.w * g.h {
        let r = Rect::new(geo.x + (i % g.w) as i32 * geo.cell, geo.y + (i / g.w) as i32 * geo.cell, geo.cell, geo.cell).inset(gap);
        let radius = geo.cell as f32 * 0.18;
        let lost = g.state == State::Lost;
        if g.open[i] || (lost && g.mine[i]) {
            let fill = if g.boom == Some(i) { rgb(255, 110, 110) } else { p.open };
            rounded(s, r, radius, fill);
            if g.mine[i] {
                draw_mine(s, r, if g.boom == Some(i) { rgb(40, 40, 44) } else { p.mine });
            } else {
                let n = g.count(i);
                if n > 0 {
                    text_centered(s, &mut fonts.bold, r, size, &n.to_string(), p.numbers[n]);
                }
            }
            if lost && g.flag[i] && !g.mine[i] {
                ui::line(s, r.x as f32 + 3.0, r.y as f32 + 3.0, (r.x + r.w) as f32 - 3.0, (r.y + r.h) as f32 - 3.0, 2.0, rgb(220, 50, 50));
            }
        } else {
            let pressed = g.pressed == Some(i) && !g.flag[i];
            let (side, top) = if pressed { p.tile_pressed } else { p.tile };
            rounded(s, r, radius, side);
            rounded(s, Rect::new(r.x, r.y, r.w, r.h - gap.max(2)), radius, top);
            if g.flag[i] {
                draw_flag(s, r);
            }
        }
    }
}

fn win_px(scale: f32, points: f32) -> i32 {
    (points * scale + 0.5) as i32
}

fn seed() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0x9E37_79B9_7F4A_7C15, |d| d.as_nanos() as u64 ^ 0x9E37_79B9_7F4A_7C15)
}

fn size_for(level: usize) -> (i32, i32) {
    let (w, h, _, _) = LEVELS[level];
    ((w as f32 * CELL + 20.0).max(380.0) as i32, (h as f32 * CELL + BAR + 20.0) as i32)
}

fn main() {
    let mut g = Game::new(0, seed());
    let (w, h) = size_for(0);
    let mut win = match Window::open("Mines", w, h) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("mines: cannot open a window ({e}); run it from the desktop");
            std::process::exit(1);
        }
    };
    let Some(mut fonts) = Fonts::system() else {
        eprintln!("mines: cannot load the system fonts");
        std::process::exit(1);
    };
    win.set_style(SEAMLESS);
    ui::sync_appearance();
    let mut shown_secs = 0;
    let mut dirty = false;
    while win.open {
        let timeout = if g.state == State::Playing { 250 } else { 2000 };
        let e = win.next(timeout);
        let redraw = match e {
            None => {
                let s = g.seconds();
                if s == shown_secs && !ui::sync_appearance() {
                    continue;
                }
                shown_secs = s;
                true
            }
            Some(Event::Resize { .. }) => true,
            Some(Event::Close) => break,
            Some(Event::Down { x, y, button, mods, .. }) => {
                if y < win.px(BAR) {
                    if let Some(l) = level_buttons(&win).iter().position(|r| r.contains(x, y)) {
                        g = Game::new(l, seed());
                    }
                    true
                } else if let Some(i) = cell_at(&win, &g, x, y) {
                    if button == 2 || mods & CTRL != 0 {
                        g.toggle_flag(i);
                    } else {
                        g.pressed = Some(i);
                    }
                    true
                } else {
                    false
                }
            }
            Some(Event::Up { x, y, button: 1, .. }) => {
                let was = g.pressed.take();
                if let (Some(a), Some(b)) = (was, cell_at(&win, &g, x, y))
                    && a == b
                {
                    g.reveal(a);
                }
                was.is_some()
            }
            Some(Event::Key { key: Key::Char('n'), .. }) | Some(Event::Key { key: Key::Esc, .. }) => {
                g = Game::new(g.level, seed());
                true
            }
            Some(Event::Key { key: Key::Char(c @ '1'..='3'), .. }) => {
                g = Game::new(c as usize - '1' as usize, seed());
                true
            }
            _ => false,
        };
        dirty |= redraw;
        if dirty && win.open && !win.more() {
            draw(&mut win, &mut fonts, &g);
            win.present();
            dirty = false;
        }
    }
}
