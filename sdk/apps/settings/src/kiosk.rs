use bramble_draw::metrics::M;
use bramble_draw::ui::{self, Group, button, button_rect};
use bramble_draw::{Face, Rect, font, theme};
use bramble_gui::window::Key;

use super::{AMBER, CARD, GREEN, GREY, Hit, RED, Reply, Settings, ctl, reply, text_field, value, wipe};

const ARGS_MAX: usize = 1000;
const SECRET_MAX: usize = 128;

#[derive(Clone, PartialEq)]
pub enum Act {
    Switch,
    App,
    PickApp(String),
    User,
    PickUser(String),
    Args,
    Screen,
    Password,
    Apply,
    Cancel,
    Restart,
}

#[derive(Clone, Copy, PartialEq)]
enum Choose {
    App,
    User,
}

#[derive(Clone, Copy, PartialEq)]
enum Field {
    Args,
    Password,
}

#[derive(Clone, PartialEq, Default)]
struct Setup {
    on: bool,
    app: String,
    args: Vec<String>,
    user: String,
    screen: bool,
    sleep: String,
}

#[derive(Default)]
pub struct Pane {
    raw: String,
    saved: Setup,
    draft: Option<Setup>,
    title: String,
    active: bool,
    escaped: String,
    why: String,
    pending: bool,
    apps: Vec<(String, String)>,
    choosing: Option<Choose>,
    editing: Option<Field>,
    args: String,
    password: String,
    note: Option<(bool, String)>,
    logged: String,
}

fn quote(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '"']) { a.to_string() } else { format!("\"{}\"", a.replace('"', "")) }
}

fn join(args: &[String]) -> String {
    args.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" ")
}

fn split(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let (mut quoted, mut any) = (false, false);
    for c in text.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            ' ' if !quoted => {
                if any || !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                }
                any = false;
            }
            c => word.push(c),
        }
    }
    if any || !word.is_empty() {
        out.push(word);
    }
    out
}

impl Pane {
    pub fn refresh(&mut self) -> bool {
        let raw = ctl("kiosk");
        if raw == self.raw {
            return false;
        }
        self.saved = Setup {
            on: value(&raw, "on") == "1",
            app: value(&raw, "app").to_string(),
            args: raw.lines().filter_map(|l| l.strip_prefix("arg\t")).map(String::from).collect(),
            user: value(&raw, "user").to_string(),
            screen: value(&raw, "screen") != "0",
            sleep: value(&raw, "sleep").to_string(),
        };
        self.title = value(&raw, "title").to_string();
        self.active = value(&raw, "active") == "1";
        self.escaped = value(&raw, "escaped").to_string();
        self.why = value(&raw, "why").to_string();
        self.pending = value(&raw, "pending") == "1";
        if self.draft.as_ref() == Some(&self.saved) {
            self.draft = None;
        }
        if self.apps.is_empty() {
            self.apps = ctl("kiosk apps").lines().filter_map(|l| l.strip_prefix("app\t")).filter_map(|l| l.split_once('\t')).map(|(p, t)| (p.to_string(), t.to_string())).collect();
        }
        self.raw = raw;
        let s = &self.saved;
        println!("settings: kiosk on {} app {} user {} screen {} active {} pending {}", u8::from(s.on), if s.app.is_empty() { "none" } else { &s.app }, if s.user.is_empty() { "none" } else { &s.user }, u8::from(s.screen), u8::from(self.active), u8::from(self.pending));
        true
    }

    pub fn leave(&mut self) {
        wipe(std::mem::take(&mut self.password));
        self.draft = None;
        self.editing = None;
        self.choosing = None;
        self.note = None;
    }

    fn current(&self) -> Setup {
        self.draft.clone().unwrap_or_else(|| self.saved.clone())
    }

    fn change(&mut self, f: impl FnOnce(&mut Setup)) {
        let mut d = self.current();
        f(&mut d);
        self.note = None;
        if d == self.saved {
            self.draft = None;
            wipe(std::mem::take(&mut self.password));
            self.editing = None;
            return;
        }
        self.draft = Some(d);
        if self.editing.is_none() {
            self.editing = Some(Field::Password);
        }
    }

    fn commit_args(&mut self) {
        if self.editing == Some(Field::Args) {
            let args = split(&self.args);
            self.editing = None;
            self.change(|d| d.args = args);
        }
    }

    fn apply(&mut self) {
        self.commit_args();
        let Some(d) = self.draft.clone() else { return };
        let mut req = format!("kiosk set\n{}\non {}\napp {}\nuser {}\nscreen {}\nsleep {}\n", self.password, u8::from(d.on), d.app, d.user, u8::from(d.screen), d.sleep);
        for a in &d.args {
            req.push_str(&format!("arg {a}\n"));
        }
        wipe(std::mem::take(&mut self.password));
        let answer = reply(&ctl(&req));
        wipe(req);
        match answer {
            Reply::Ok(m) => {
                self.draft = None;
                self.editing = None;
                self.choosing = None;
                self.note = Some((true, m));
            }
            Reply::Retry(m) => {
                self.editing = Some(Field::Password);
                self.note = Some((false, m));
            }
            Reply::Error(m) => self.note = Some((false, m)),
            Reply::Pending => {}
        }
        if let Some((good, m)) = &self.note {
            println!("settings: kiosk note ({}): {m}", if *good { "done" } else { "refused" });
        }
        self.refresh();
    }

    pub fn key(&mut self, k: Key) -> bool {
        let Some(field) = self.editing else { return false };
        match (field, k) {
            (_, Key::Esc) if field == Field::Args => self.editing = None,
            (_, Key::Esc) => self.leave(),
            (Field::Args, Key::Enter | Key::Tab) => self.commit_args(),
            (Field::Password, Key::Enter) => self.apply(),
            (Field::Password, Key::Tab) => {
                self.args = join(&self.current().args);
                self.editing = Some(Field::Args);
            }
            (Field::Args, Key::Back) => {
                self.args.pop();
            }
            (Field::Password, Key::Back) => {
                self.password.pop();
            }
            (Field::Args, Key::Char(c)) if !c.is_control() && self.args.len() < ARGS_MAX => self.args.push(c),
            (Field::Password, Key::Char(c)) if (' '..='~').contains(&c) && self.password.len() < SECRET_MAX => self.password.push(c),
            _ => return false,
        }
        true
    }
}

fn line(g: &mut Group, dot: u32, text: &str) {
    let m = g.m;
    let clip = g.s.bounds();
    for (k, l) in ui::wrap(text, Face::Regular, m.small, g.w - m.p(24.0)).iter().enumerate() {
        if k == 0 {
            g.s.circle((g.x + m.p(8.0)) as f32, (g.y + m.p(7.0)) as f32, m.f(4.0), dot);
        }
        font::draw(g.s, (g.x + m.p(18.0)) as f32, g.y + m.p(11.0), Face::Regular, m.small, l, theme::get().text, clip);
        g.y += m.p(15.0);
    }
    g.y += m.p(6.0);
}

fn choices(g: &mut Group, hits: &mut Vec<(Rect, Hit)>, items: Vec<(String, Act)>) {
    let m = g.m;
    let (mut x, gap, h) = (g.x, m.p(8.0), m.p(26.0));
    for (title, act) in items {
        let w = font::measure(Face::Regular, m.font, &title) + m.p(24.0);
        if x + w > g.x + g.w && x > g.x {
            x = g.x;
            g.y += h + gap;
        }
        let r = Rect::new(x, g.y, w, h);
        button(g.s, m, r, &title, false);
        hits.push((r, Hit::Kiosk(act)));
        x += w + gap;
    }
    g.y += h + m.p(14.0);
}

impl Settings {
    pub(super) fn kiosk_act(&mut self, a: Act) {
        if !self.me.admin {
            return;
        }
        let me = self.me.name.clone();
        let k = &mut self.kiosk;
        if a != Act::Args && a != Act::Apply {
            k.commit_args();
        }
        match a {
            Act::Switch => {
                k.change(|d| {
                    d.on = !d.on;
                    if d.on && d.user.is_empty() {
                        d.user = me;
                    }
                });
                if k.current().on && k.current().app.is_empty() {
                    k.choosing = Some(Choose::App);
                }
            }
            Act::App => k.choosing = if k.choosing == Some(Choose::App) { None } else { Some(Choose::App) },
            Act::User => k.choosing = if k.choosing == Some(Choose::User) { None } else { Some(Choose::User) },
            Act::PickApp(p) => {
                k.choosing = None;
                k.change(|d| d.app = p);
            }
            Act::PickUser(u) => {
                k.choosing = None;
                k.change(|d| d.user = u);
            }
            Act::Args => {
                if k.editing != Some(Field::Args) {
                    k.args = join(&k.current().args);
                    k.editing = Some(Field::Args);
                }
            }
            Act::Screen => k.change(|d| d.screen = !d.screen),
            Act::Password => k.editing = Some(Field::Password),
            Act::Apply => k.apply(),
            Act::Cancel => k.leave(),
            Act::Restart => {
                println!("settings: kiosk restart");
                if let Reply::Error(e) | Reply::Retry(e) = reply(&ctl("kiosk restart")) {
                    k.note = Some((false, e));
                }
            }
        }
    }

    pub(super) fn draw_kiosk(&mut self, g: &mut Group) {
        let m = g.m;
        let admin = self.me.admin;
        let users: Vec<String> = self.users.list.iter().map(|u| u.name.clone()).collect();
        let k = &self.kiosk;
        let d = k.current();
        let title = if d.app.is_empty() {
            "None".to_string()
        } else {
            k.apps.iter().find(|(p, _)| *p == d.app).map(|(_, t)| t.clone()).unwrap_or_else(|| if d.app == k.saved.app && !k.title.is_empty() { k.title.clone() } else { d.app.clone() })
        };
        let (editing, choosing, draft) = (k.editing, k.choosing, k.draft.is_some());
        let args_text = if editing == Some(Field::Args) { k.args.clone() } else { join(&d.args) };
        let secret = k.password.clone();
        g.heading("Kiosk mode");
        g.note("Starts one app full screen when the computer starts, logged in as the user you choose, with no login window, menu bar or Dock.");
        let rects = g.card(5);
        let mut hits = Vec::new();
        g.label(rects[0], "Kiosk mode", true);
        ui::toggle(g.s, m, ui::toggle_rect(m, rects[0]), d.on, admin);
        hits.push((rects[0], Hit::Kiosk(Act::Switch)));
        let row = |g: &mut Group, hits: &mut Vec<(Rect, Hit)>, r: Rect, label: &str, shown: &str, act: Act| {
            g.label(r, label, true);
            if admin {
                let b = button_rect(m, r.right() - m.p(12.0), r.y, r.h, "Choose…");
                button(g.s, m, b, "Choose…", false);
                hits.push((b, Hit::Kiosk(act)));
                g.value(Rect::new(r.x, r.y, b.x + m.p(4.0) - r.x, r.h), shown);
            } else {
                g.value(r, shown);
            }
        };
        row(g, &mut hits, rects[1], "App", &title, Act::App);
        let r = rects[2];
        g.label(r, "Arguments", true);
        if admin {
            let field = Rect::new(r.x + m.p(150.0), r.y + m.p(5.0), r.w - m.p(162.0), r.h - m.p(10.0));
            text_field(g, field, &args_text, editing == Some(Field::Args), false);
            hits.push((field, Hit::Kiosk(Act::Args)));
        } else {
            g.value(r, if args_text.is_empty() { "None" } else { &args_text });
        }
        row(g, &mut hits, rects[3], "Log in as", if d.user.is_empty() { "Nobody" } else { &d.user }, Act::User);
        g.label(rects[4], "Keep the screen on", true);
        ui::toggle(g.s, m, ui::toggle_rect(m, rects[4]), d.screen, admin);
        hits.push((rects[4], Hit::Kiosk(Act::Screen)));
        match choosing {
            Some(Choose::App) if admin => {
                if k.apps.is_empty() {
                    g.note("No apps that kiosk mode can start are installed.");
                } else {
                    let items = k.apps.iter().map(|(p, t)| (t.clone(), Act::PickApp(p.clone()))).collect();
                    choices(g, &mut hits, items);
                }
            }
            Some(Choose::User) if admin => choices(g, &mut hits, users.into_iter().map(|u| (u.clone(), Act::PickUser(u))).collect()),
            _ => {}
        }
        if admin && draft {
            let r = g.card(1)[0];
            g.label(r, "Your password", true);
            let field = Rect::new(r.x + m.p(150.0), r.y + m.p(5.0), r.w - m.p(162.0), r.h - m.p(10.0));
            text_field(g, field, &secret, editing == Some(Field::Password), true);
            hits.push((field, Hit::Kiosk(Act::Password)));
            let row_h = m.p(30.0);
            let ok = button_rect(m, g.x + g.w, g.y, row_h, "Apply");
            let cancel = button_rect(m, ok.x - m.p(8.0), g.y, row_h, "Cancel");
            button(g.s, m, ok, "Apply", true);
            button(g.s, m, cancel, "Cancel", false);
            hits.push((ok, Hit::Kiosk(Act::Apply)));
            hits.push((cancel, Hit::Kiosk(Act::Cancel)));
            g.y += row_h + m.p(10.0);
        }
        wipe(secret);
        let k = &self.kiosk;
        let status = if k.active {
            Some((GREEN, "Kiosk mode is running. Press Control-Option-Command-K and enter an administrator's password to leave it.".to_string()))
        } else if !k.escaped.is_empty() {
            Some((AMBER, format!("{} left kiosk mode until the next start.", k.escaped)))
        } else if !k.why.is_empty() {
            Some((if k.why.contains("cmdline") { AMBER } else { RED }, format!("Kiosk mode did not start this time: {}.", k.why)))
        } else if k.saved.on {
            Some((GREY, "Kiosk mode starts at the next start.".to_string()))
        } else {
            None
        };
        let (pending, note) = (k.pending && !draft, k.note.clone());
        if let Some((dot, text)) = status {
            line(g, dot, &text);
        }
        if let Some((good, text)) = note {
            Settings::note(g, good, &text);
        }
        if admin && pending {
            let row_h = m.p(30.0);
            let b = button_rect(m, g.x + g.w, g.y, row_h, "Restart Now");
            button(g.s, m, b, "Restart Now", true);
            hits.push((b, Hit::Kiosk(Act::Restart)));
            font::draw(g.s, (g.x + m.p(4.0)) as f32, g.y + row_h / 2 + m.p(4.0), Face::Regular, m.small, "Kiosk mode changes take effect when the computer restarts.", theme::get().text, g.s.bounds());
            g.y += row_h + m.p(10.0);
        }
        let out = if admin {
            format!("To get out of kiosk mode: press Control-Option-Command-K for a password prompt, log in over SSH and run kioskctl off, or add kiosk=off to cmdline.txt on the {CARD}.")
        } else {
            "Only an administrator can change kiosk mode.".to_string()
        };
        g.note(&out);
        self.hits.extend(hits);
    }

    pub(super) fn log_kiosk(&mut self, m: &M, lift: i32) {
        let mut spots = String::new();
        for (r, h) in &self.hits {
            let Hit::Kiosk(a) = h else { continue };
            let name = match a {
                Act::Switch => "switch".to_string(),
                Act::Screen => "screen".to_string(),
                Act::App => "app".to_string(),
                Act::User => "user".to_string(),
                Act::Args => "args".to_string(),
                Act::Password => "password".to_string(),
                Act::Apply => "apply".to_string(),
                Act::Cancel => "cancel".to_string(),
                Act::Restart => "restart".to_string(),
                Act::PickApp(p) => format!("pick {}", self.kiosk.apps.iter().find(|(q, _)| q == p).map_or(p.as_str(), |(_, t)| t.as_str())),
                Act::PickUser(u) => format!("pick user {u}"),
            };
            let x = if matches!(a, Act::Switch | Act::Screen) { r.right() - m.p(28.0) } else { r.x + r.w / 2 };
            spots += &format!("settings: kiosk {name} at {x} {}\n", r.y + r.h / 2 - lift);
        }
        if spots != self.kiosk.logged {
            for l in spots.lines() {
                println!("{l}");
            }
            self.kiosk.logged = spots;
        }
    }
}
