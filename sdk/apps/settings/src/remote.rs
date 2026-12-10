use bramble_draw::metrics::M;
use bramble_draw::ui::{self, Group, button, button_rect};
use bramble_draw::{Face, Rect, font, theme};
use bramble_gui::window::Key;

use super::{AMBER, GREEN, GREY, Hit, RED, Reply, Settings, ctl, reply, text_field, value};

const PORT_MAX: usize = 5;

#[derive(Clone, Copy, PartialEq)]
pub enum Act {
    Switch,
    Port,
    Apply,
}

#[derive(Default)]
pub struct Pane {
    raw: String,
    on: bool,
    busy: bool,
    port: String,
    blocked: bool,
    level: String,
    status: String,
    editing: Option<String>,
    note: Option<String>,
    logged: String,
}

impl Pane {
    pub fn busy(&self) -> bool {
        self.busy
    }

    pub fn refresh(&mut self) -> bool {
        let raw = ctl("sshd");
        if raw == self.raw {
            return false;
        }
        self.on = value(&raw, "on") == "1";
        self.busy = value(&raw, "busy") == "1";
        self.port = value(&raw, "port").to_string();
        self.blocked = value(&raw, "blocked") == "1";
        self.level = value(&raw, "level").to_string();
        self.status = value(&raw, "status").to_string();
        self.raw = raw;
        println!("settings: remote login {} port {} busy {} blocked {}: {}", u8::from(self.on), self.port, u8::from(self.busy), u8::from(self.blocked), self.status);
        true
    }

    fn set(&mut self, on: bool) {
        let port = self.editing.clone().unwrap_or_else(|| self.port.clone());
        self.note = match reply(&ctl(&format!("sshd set {} {}", if on { "on" } else { "off" }, port.trim()))) {
            Reply::Ok(_) | Reply::Pending => {
                self.editing = None;
                None
            }
            Reply::Retry(e) | Reply::Error(e) => {
                println!("settings: remote login note: {e}");
                Some(e)
            }
        };
        self.refresh();
    }

    pub fn key(&mut self, k: Key) -> bool {
        let Some(p) = self.editing.as_mut() else { return false };
        match k {
            Key::Enter => self.set(self.on),
            Key::Esc => {
                self.editing = None;
                self.note = None;
            }
            Key::Back => {
                p.pop();
            }
            Key::Char(c) if c.is_ascii_digit() && p.len() < PORT_MAX => p.push(c),
            _ => return false,
        }
        true
    }

    pub fn act(&mut self, a: Act) {
        match a {
            Act::Switch if !self.busy => self.set(!self.on),
            Act::Port if self.editing.is_none() => self.editing = Some(self.port.clone()),
            Act::Apply if self.editing.is_some() => self.set(self.on),
            _ => {}
        }
    }
}

fn line(g: &mut Group, dot: u32, color: u32, text: &str) {
    let m = g.m;
    let clip = g.s.bounds();
    for (k, l) in ui::wrap(text, Face::Regular, m.small, g.w - m.p(24.0)).iter().enumerate() {
        if k == 0 {
            g.s.circle((g.x + m.p(8.0)) as f32, (g.y + m.p(7.0)) as f32, m.f(4.0), dot);
        }
        font::draw(g.s, (g.x + m.p(18.0)) as f32, g.y + m.p(11.0), Face::Regular, m.small, l, color, clip);
        g.y += m.p(15.0);
    }
    g.y += m.p(6.0);
}

impl Settings {
    pub(super) fn draw_remote(&mut self, g: &mut Group) {
        let m = g.m;
        let admin = self.me.admin;
        let rl = &self.rl;
        let (on, busy, blocked, port) = (rl.on, rl.busy, rl.blocked, rl.port.clone());
        let editing = rl.editing.clone();
        g.heading("Remote Login");
        let rects = g.card(2);
        g.label(rects[0], "Remote Login", true);
        ui::toggle(g.s, m, ui::toggle_rect(m, rects[0]), on, admin && !busy);
        if admin && !busy {
            self.hits.push((rects[0], Hit::Remote(Act::Switch)));
        }
        let r = rects[1];
        g.label(r, "Port", true);
        if admin {
            let field = Rect::new(r.right() - m.p(12.0) - m.p(80.0), r.y + m.p(5.0), m.p(80.0), r.h - m.p(10.0));
            text_field(g, field, editing.as_deref().unwrap_or(&port), editing.is_some(), false);
            self.hits.push((field, Hit::Remote(Act::Port)));
            if editing.is_some() {
                let ok = button_rect(m, field.x - m.p(8.0), field.y, field.h, "Apply");
                button(g.s, m, ok, "Apply", true);
                self.hits.push((ok, Hit::Remote(Act::Apply)));
            }
        } else {
            g.value(r, &port);
        }
        let rl = &self.rl;
        let dot = match rl.level.as_str() {
            "on" => GREEN,
            "busy" => AMBER,
            "error" => RED,
            _ => GREY,
        };
        let status = rl.status.clone();
        line(g, dot, theme::get().text, &status);
        if on && blocked {
            line(g, AMBER, theme::get().text, &format!("The firewall blocks incoming connections to port {port}. Allow Remote Login (SSH) under Firewall below, or turn the firewall off."));
        }
        if let Some(e) = self.rl.note.clone() {
            Settings::note(g, false, &e);
        }
        g.note(if admin {
            "Lets people log in to this computer from another one with SSH, with an account's name and password or a key in ~/.ssh/authorized_keys. Remote Login stays on after a restart."
        } else {
            "Lets people log in to this computer from another one with SSH. Only an administrator can change Remote Login."
        });
    }

    pub(super) fn log_remote(&mut self, m: &M, lift: i32) {
        let mut spots = String::new();
        for (r, h) in &self.hits {
            let Hit::Remote(a) = h else { continue };
            let (name, x) = match a {
                Act::Switch => ("switch", r.right() - m.p(28.0)),
                Act::Port => ("port", r.x + r.w / 2),
                Act::Apply => ("apply", r.x + r.w / 2),
            };
            spots += &format!("settings: remote login {name} at {x} {}\n", r.y + r.h / 2 - lift);
        }
        if spots != self.rl.logged {
            for l in spots.lines() {
                println!("{l}");
            }
            self.rl.logged = spots;
        }
    }
}
