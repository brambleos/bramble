mod board;
mod hat;
mod icons;
mod sheet;
#[cfg(test)]
mod shots;
mod text;

use std::fs;
use std::sync::Arc;

use bramble_draw::metrics::M;
use bramble_draw::{Surface, font, theme, ui};
use bramble_gui::sys::{CLOCK_REALTIME, clock_gettime, monotonic_us};
use bramble_gui::window::{CMD, Event, Key, Menu, MenuItem, NO_TITLE, SEAMLESS, Window};
use glance_data::{Config, Feed, Snapshot};

use board::{Board, Hit, View, Zone};
use sheet::{Action, Sheet};

const FONT_DIR: &str = "/System/Library/Fonts/";
const FONTS: [&str; 4] = ["UI-Regular.ttf", "UI-Bold.ttf", "Mono-Regular.ttf", "Mono-Bold.ttf"];
const MENU_SECONDS: u32 = 1;
const MENU_24H: u32 = 2;
const LONG_PRESS_MS: i64 = 700;
const BUSY_MS: i64 = 250;

fn load_fonts() -> bool {
    let mut sources: Vec<&'static [u8]> = Vec::new();
    for name in FONTS {
        match fs::read(format!("{FONT_DIR}{name}")) {
            Ok(b) => sources.push(Box::leak(b.into_boxed_slice())),
            Err(_) => return false,
        }
    }
    font::install(&sources);
    true
}

fn read_desktop() -> bool {
    let Ok(text) = fs::read_to_string("/proc/bramble/desktop") else { return false };
    let mut changed = false;
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        match k {
            "dark" => changed |= theme::set_dark(v == "1"),
            "style" => changed |= theme::set_style(theme::Style::of((v.trim() == "1") as u8)),
            "accent" => {
                let c = u32::from_str_radix(v, 16).unwrap_or(0x0000_7AFF) | 0xFF00_0000;
                changed |= theme::accent() != c;
                theme::set_accent(c);
            }
            _ => {}
        }
    }
    changed
}

fn now_ms() -> i64 {
    let t = clock_gettime(CLOCK_REALTIME);
    t.tv_sec * 1000 + t.tv_nsec / 1_000_000
}

fn ui_key(k: Key) -> Option<ui::Key> {
    Some(match k {
        Key::Char(c) => ui::Key::Char(c),
        Key::Enter => ui::Key::Enter,
        Key::Back => ui::Key::Back,
        Key::Tab => ui::Key::Tab,
        Key::Esc => ui::Key::Esc,
        _ => return None,
    })
}

struct App {
    feed: Feed,
    config: Config,
    zone: Zone,
    zone_name: Option<String>,
    snap: Arc<Snapshot>,
    generation: u64,
    busy: bool,
    board: Board,
    sheet: Option<Sheet>,
    press: Option<(i32, i32, u64)>,
    minute: i64,
    second: i64,
    /// Whether the window can be seen: out of sight nothing is painted and the slow
    /// timers are the only ones kept, whatever the answer.
    shown: bool,
}

impl App {
    fn new() -> App {
        let config = glance_data::load_config();
        let feed = Feed::start(config.clone());
        let generation = feed.generation();
        let snap = feed.latest();
        let busy = feed.busy();
        let zone_name = config.place.as_ref().map(|p| p.timezone.clone());
        App { feed, zone: Zone::named(zone_name.as_deref()), zone_name, config, snap, generation, busy, board: Board::new(), sheet: None, press: None, minute: -1, second: -1, shown: true }
    }

    fn set_zone(&mut self) {
        let name = self.snap.place.as_ref().or(self.config.place.as_ref()).map(|p| p.timezone.clone());
        if name != self.zone_name {
            self.zone = Zone::named(name.as_deref());
            self.zone_name = name;
        }
    }

    fn poll(&mut self) -> bool {
        let g = self.feed.generation();
        let busy = self.feed.busy();
        let changed = g != self.generation;
        if changed {
            self.generation = g;
            self.snap = self.feed.latest();
            self.set_zone();
        }
        let flip = busy != self.busy;
        self.busy = busy;
        changed || flip
    }

    fn apply(&mut self, cfg: Config) {
        self.config = cfg;
        if let Err(e) = glance_data::save_config(&self.config) {
            eprintln!("glance: settings not saved ({e})");
        }
        self.feed.set_config(self.config.clone());
        self.poll();
        self.set_zone();
    }

    fn open_sheet(&mut self, page: usize) {
        if self.sheet.is_none() {
            self.sheet = Some(Sheet::new(self.config.clone(), page));
            println!("glance: settings opened on {}", sheet::PAGES[page]);
        }
        self.press = None;
    }

    fn sheet_action(&mut self, a: Action) -> bool {
        match a {
            Action::None => false,
            Action::Redraw => true,
            Action::Close => {
                self.sheet = None;
                println!("glance: settings closed");
                true
            }
            Action::Config => {
                if let Some(cfg) = self.sheet.as_ref().map(|s| s.cfg.clone()) {
                    self.apply(cfg);
                }
                true
            }
        }
    }

    fn wake_ms(&self) -> i64 {
        let ms = now_ms();
        // Out of sight the board is not drawn, so the clock face needs no second to
        // change in, the feed no moment to be asked again, and the sheet no frame of
        // its animation. A minute is the most anything waiting can be harmed by. A
        // finger still down is the one deadline kept, since it has an answer owed.
        let mut wait = if !self.shown {
            60_000
        } else if self.config.seconds && self.sheet.is_none() {
            1000 - ms.rem_euclid(1000)
        } else {
            60_000 - ms.rem_euclid(60_000)
        } + 2;
        if self.shown && self.busy {
            wait = wait.min(BUSY_MS);
        }
        if self.shown {
            if let Some(w) = self.sheet.as_ref().and_then(Sheet::wake_ms) {
                wait = wait.min(w);
            }
        }
        if let Some((_, _, t)) = self.press {
            let left = LONG_PRESS_MS - ((monotonic_us() - t) / 1000) as i64;
            wait = wait.min(left.max(0) + 1);
        }
        wait.max(1)
    }

    fn click(&mut self, x: i32, y: i32) -> bool {
        if let Some(s) = self.sheet.as_mut() {
            let a = s.click(x, y);
            return self.sheet_action(a);
        }
        match self.board.hits.iter().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h) {
            Some(Hit::Settings) => self.open_sheet(1),
            Some(Hit::Place) => self.open_sheet(0),
            Some(Hit::Retry) => {
                self.feed.refresh();
                self.poll();
            }
            None => {
                self.press = Some((x, y, monotonic_us()));
                return false;
            }
        }
        true
    }

    fn held(&mut self) -> bool {
        let Some((_, _, t)) = self.press else { return false };
        if (monotonic_us() - t) / 1000 >= LONG_PRESS_MS as u64 {
            self.open_sheet(1);
            return true;
        }
        false
    }
}

fn menus(app: &App) -> Vec<Menu> {
    vec![
        Menu::new("Glance", vec![MenuItem::key("Settings…", ',')]),
        Menu::new(
            "View",
            vec![
                MenuItem::key("Refresh", 'r'),
                MenuItem::separator(),
                MenuItem::new("Show Seconds", MENU_SECONDS).checked(app.config.seconds),
                MenuItem::new("24-Hour Time", MENU_24H).checked(app.config.clock_24h),
            ],
        ),
    ]
}

enum Paint {
    Nothing,
    Seconds,
    Minute,
    Full,
    Compose,
}

fn render(app: &mut App, s: &mut Surface, what: Paint, scale: f32) -> (Paint, Vec<bramble_draw::Rect>) {
    let now = now_ms().div_euclid(1000);
    let what = if app.sheet.is_some() && !matches!(what, Paint::Nothing) && !matches!(what, Paint::Full) { Paint::Compose } else { what };
    let mut rects: Vec<bramble_draw::Rect> = Vec::new();
    {
        let App { board, snap, config, zone, busy, .. } = app;
        let v = View { snap, config, zone, busy: *busy, now };
        match what {
            Paint::Nothing => {}
            Paint::Full => board.render(s, &v),
            Paint::Compose => {
                if board.wanted(&v) != board.key {
                    board.render(s, &v);
                } else {
                    board.compose(s, &v);
                }
            }
            Paint::Minute => {
                if board.wanted(&v) != board.key {
                    board.render(s, &v);
                } else {
                    rects = board.minute(s, &v).into_iter().filter(|r| !r.is_empty()).collect();
                }
            }
            Paint::Seconds => rects.push(board.second(s, &v)),
        }
    }
    if let Some(sh) = app.sheet.as_mut()
        && !matches!(what, Paint::Nothing)
    {
        sh.draw(s, &M::scaled(scale));
    }
    app.minute = now.div_euclid(60);
    app.second = now;
    (what, rects)
}

fn paint(win: &mut Window, app: &mut App, what: Paint) {
    if win.screen.w <= 1 || win.screen.h <= 1 {
        return;
    }
    let mut s = Surface { w: win.screen.w, h: win.screen.h, px: std::mem::take(&mut win.screen.px) };
    let started = monotonic_us();
    let (what, rects) = render(app, &mut s, what, win.scale);
    win.screen.px = s.px;
    match what {
        Paint::Nothing => {}
        Paint::Minute | Paint::Seconds if !rects.is_empty() || matches!(what, Paint::Seconds) => {
            for r in rects {
                win.present_rect(r.x, r.y, r.w, r.h);
            }
        }
        Paint::Full => {
            win.present();
            let gear = app.board.hits.iter().find(|(_, h)| *h == Hit::Settings).map_or((0, 0), |(r, _)| (r.x + r.w / 2, r.y + r.h / 2));
            println!("glance: drew {}x{} ({:?}) in {} ms, gear at {} {}", win.screen.w, win.screen.h, app.board.class, (monotonic_us() - started) / 1000, gear.0, gear.1);
        }
        _ => {
            win.present();
        }
    }
}

fn size_arg() -> (i32, i32) {
    let args: Vec<String> = std::env::args().collect();
    args.windows(2)
        .find(|w| w[0] == "--size")
        .and_then(|w| w[1].split_once('x').and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?))))
        .unwrap_or((800, 480))
}

fn main() {
    if std::env::args().any(|a| a == "--hat") {
        hat::run();
    }
    if !load_fonts() {
        eprintln!("glance: cannot load the system fonts");
        std::process::exit(1);
    }
    read_desktop();
    let (w, h) = size_arg();
    let mut win = match Window::open("Glance", w, h) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("glance: cannot open a window ({e})");
            std::process::exit(1);
        }
    };
    win.set_style(SEAMLESS | NO_TITLE);
    let mut app = App::new();
    win.set_menus(&menus(&app));
    println!("glance: opened in window {}", win.id);
    let mut dirty = false;
    while win.open {
        let ev = win.next(app.wake_ms());
        let mut full = false;
        let mut menus_changed = false;
        match ev {
            None => {}
            Some(Event::Close) => break,
            Some(Event::Resize { w, h, scale }) => {
                app.board.resize(w, h, scale);
                full = true;
            }
            Some(Event::Focus(_)) => {
                if read_desktop() && app.sheet.is_some() {
                    full = true;
                }
            }
            Some(Event::Shown(on)) => {
                app.shown = on;
                if on {
                    full = true;
                }
            }
            Some(Event::Down { x, y, button: 1, .. }) => full = app.click(x, y),
            Some(Event::Up { .. }) => app.press = None,
            Some(Event::Move { x, y, held: true }) => {
                if let Some((px, py, _)) = app.press
                    && ((x - px).abs() > 12 || (y - py).abs() > 12)
                {
                    app.press = None;
                }
            }
            Some(e @ Event::Menu(_)) => match (e, e.shortcut()) {
                (Event::Menu(MENU_SECONDS), _) => {
                    let mut c = app.config.clone();
                    c.seconds = !c.seconds;
                    app.apply(c);
                    full = true;
                    menus_changed = true;
                }
                (Event::Menu(MENU_24H), _) => {
                    let mut c = app.config.clone();
                    c.clock_24h = !c.clock_24h;
                    app.apply(c);
                    full = true;
                    menus_changed = true;
                }
                (_, Event::Key { key: Key::Char(','), .. }) => {
                    app.open_sheet(1);
                    full = true;
                }
                (_, Event::Key { key: Key::Char('r'), .. }) => {
                    app.feed.refresh();
                    full = app.poll();
                }
                (_, Event::Key { key: Key::Char('w' | 'q'), mods }) if mods & CMD != 0 => break,
                _ => {}
            },
            Some(Event::Key { key: Key::Char('w' | 'q'), mods }) if mods & CMD != 0 => break,
            Some(Event::Key { key: Key::Char(','), mods }) if mods & CMD != 0 => {
                app.open_sheet(1);
                full = true;
            }
            Some(Event::Key { key, mods }) if mods & CMD == 0 => {
                if let (Some(s), Some(k)) = (app.sheet.as_mut(), ui_key(key)) {
                    let a = s.key(k);
                    full = app.sheet_action(a);
                }
            }
            Some(_) => {}
        }
        if app.sheet.is_none() && app.held() {
            full = true;
        }
        if let Some(s) = app.sheet.as_mut()
            && s.tick()
        {
            full = true;
        }
        dirty |= full | app.poll();
        if dirty && win.more() {
            continue;
        }
        let now = now_ms().div_euclid(1000);
        let what = if !app.shown {
            Paint::Nothing
        } else if dirty {
            Paint::Full
        } else if now.div_euclid(60) != app.minute {
            Paint::Minute
        } else if app.config.seconds && now != app.second {
            Paint::Seconds
        } else {
            Paint::Nothing
        };
        paint(&mut win, &mut app, what);
        if (menus_changed || dirty) && app.shown {
            win.set_menus(&menus(&app));
        }
        dirty = false;
    }
    win.close();
}
