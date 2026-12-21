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
        let raw = ctl("vnc");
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
        println!("settings: screen sharing {} port {} busy {} blocked {}: {}", u8::from(self.on), self.port, u8::from(self.busy), u8::from(self.blocked), self.status);
        true
    }

    fn set(&mut self, on: bool) {
        let port = self.editing.clone().unwrap_or_else(|| self.port.clone());
        self.note = match reply(&ctl(&format!("vnc set {} {}", if on { "on" } else { "off" }, port.trim()))) {
            Reply::Ok(_) | Reply::Pending => {
                self.editing = None;
                None
            }
            Reply::Retry(e) | Reply::Error(e) => {
                println!("settings: screen sharing note: {e}");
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
    pub(super) fn draw_screen(&mut self, g: &mut Group) {
        let m = g.m;
        let admin = self.me.admin;
        let sc = &self.sc;
        let (on, busy, blocked, port) = (sc.on, sc.busy, sc.blocked, sc.port.clone());
        let editing = sc.editing.clone();
        g.heading("Screen Sharing");
        let rects = g.card(2);
        g.label(rects[0], "Screen Sharing", true);
        ui::toggle(g.s, m, ui::toggle_rect(m, rects[0]), on, admin && !busy);
        if admin && !busy {
            self.hits.push((rects[0], Hit::Screen(Act::Switch)));
        }
        let r = rects[1];
        g.label(r, "Port", true);
        if admin {
            let field = Rect::new(r.right() - m.p(12.0) - m.p(80.0), r.y + m.p(5.0), m.p(80.0), r.h - m.p(10.0));
            text_field(g, field, editing.as_deref().unwrap_or(&port), editing.is_some(), false);
            self.hits.push((field, Hit::Screen(Act::Port)));
            if editing.is_some() {
                let ok = button_rect(m, field.x - m.p(8.0), field.y, field.h, "Apply");
                button(g.s, m, ok, "Apply", true);
                self.hits.push((ok, Hit::Screen(Act::Apply)));
            }
        } else {
            g.value(r, &port);
        }
        let sc = &self.sc;
        let dot = match sc.level.as_str() {
            "on" => GREEN,
            "busy" => AMBER,
            "error" => RED,
            _ => GREY,
        };
        let status = sc.status.clone();
        line(g, dot, theme::get().text, &status);
        if on && blocked {
            line(g, AMBER, theme::get().text, &format!("The firewall blocks incoming connections to port {port}. Allow Screen Sharing under Firewall below, or turn the firewall off."));
        }
        if let Some(e) = self.sc.note.clone() {
            Settings::note(g, false, &e);
        }
        g.note(if admin {
            "Lets people on your local network watch and use this computer's screen from a VNC viewer, for example the Screen Sharing app on a Mac. Screen Sharing stays on after a restart. Set the password with `vncpasswd`: it is read from the terminal, never shown, and only its first 8 characters count. The password does not encrypt the connection, so use it only on a network you trust."
        } else {
            "Lets people on your local network watch and use this computer's screen. Only an administrator can change Screen Sharing. It is protected by a password set with `vncpasswd`; only its first 8 characters count and it does not encrypt the connection."
        });
    }

    pub(super) fn log_screen(&mut self, m: &M, lift: i32) {
        let mut spots = String::new();
        for (r, h) in &self.hits {
            let Hit::Screen(a) = h else { continue };
            let (name, x) = match a {
                Act::Switch => ("switch", r.right() - m.p(28.0)),
                Act::Port => ("port", r.x + r.w / 2),
                Act::Apply => ("apply", r.x + r.w / 2),
            };
            spots += &format!("settings: screen sharing {name} at {x} {}\n", r.y + r.h / 2 - lift);
        }
        if spots != self.sc.logged {
            for l in spots.lines() {
                println!("{l}");
            }
            self.sc.logged = spots;
        }
    }
}
