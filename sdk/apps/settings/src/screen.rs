use bramble_draw::metrics::M;
use bramble_draw::ui::{self, Group, button, button_rect};
use bramble_draw::{Face, Rect, font, theme};
use bramble_gui::window::Key;

use super::{AMBER, GREEN, GREY, Hit, RED, Reply, Settings, SECRET_MAX, ctl, reply, text_field, value, wipe};

const PORT_MAX: usize = 5;
const NOTE_ADMIN: &str = "Lets people on your network watch and use this computer's screen from a VNC viewer. Screen Sharing stays on after a restart. View only keeps the picture going but takes no keys, pointer or clipboard from a viewer; Only through SSH listens on the loopback, so a viewer reaches the computer through an SSH tunnel and nowhere else. Screen Sharing does not encrypt what it sends. Outside your own network, use it through SSH.";
const NOTE_USER: &str = "Lets people on your network watch and use this computer's screen. Only an administrator can change Screen Sharing. Screen Sharing does not encrypt what it sends. Outside your own network, use it through SSH.";

#[derive(Clone, Copy, PartialEq)]
pub enum Act {
    Switch,
    Port,
    Apply,
    /// Open the form that asks for the password twice.
    Password,
    /// The two form fields, by index.
    PassField(usize),
    /// Send the form.
    PassOk,
    PassCancel,
    ViewOnly,
    SshOnly,
    Disconnect,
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
    /// (good, text)
    note: Option<(bool, String)>,
    logged: String,
    has_password: bool,
    view_only: bool,
    ssh_only: bool,
    viewers: u32,
    address: String,
    pass: [String; 2],
    pass_focus: usize,
    pass_open: bool,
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
        self.has_password = value(&raw, "password") == "1";
        self.view_only = value(&raw, "view-only") == "1";
        self.ssh_only = value(&raw, "ssh-only") == "1";
        self.viewers = value(&raw, "viewers").parse().unwrap_or(0);
        self.address = value(&raw, "address").to_string();
        self.raw = raw;
        // The password never passes through here, so there is nothing of it
        // to log.
        println!("settings: screen sharing {} port {} viewers {} busy {} blocked {}: {}", u8::from(self.on), self.port, self.viewers, u8::from(self.busy), u8::from(self.blocked), self.status);
        true
    }

    fn set(&mut self, on: bool) {
        if on && !self.has_password {
            self.note = Some((false, "Set a password first with the Password… button below.".to_string()));
            return;
        }
        let port = self.editing.clone().unwrap_or_else(|| self.port.clone());
        self.note = match reply(&ctl(&format!("vnc set {} {}", if on { "on" } else { "off" }, port.trim()))) {
            Reply::Ok(_) | Reply::Pending => {
                self.editing = None;
                None
            }
            Reply::Retry(e) | Reply::Error(e) => {
                println!("settings: screen sharing note: {e}");
                Some((false, e))
            }
        };
        self.refresh();
    }

    fn set_option(&mut self, name: &str, on: bool) {
        self.note = match reply(&ctl(&format!("vnc option {name} {}", if on { "on" } else { "off" }))) {
            Reply::Ok(_) | Reply::Pending => None,
            Reply::Retry(e) | Reply::Error(e) => Some((false, e)),
        };
        self.refresh();
    }

    fn disconnect(&mut self) {
        let n = self.viewers;
        self.note = match reply(&ctl("vnc disconnect")) {
            Reply::Ok(_) => Some((true, format!("{n} viewer{} disconnected.", if n == 1 { "" } else { "s" }))),
            Reply::Pending => None,
            Reply::Retry(e) | Reply::Error(e) => Some((false, e)),
        };
        self.refresh();
    }

    fn close_pass(&mut self) {
        wipe(std::mem::take(&mut self.pass[0]));
        wipe(std::mem::take(&mut self.pass[1]));
        self.pass_focus = 0;
        self.pass_open = false;
    }

    fn submit_pass(&mut self) {
        let (a, b) = (std::mem::take(&mut self.pass[0]), std::mem::take(&mut self.pass[1]));
        if a.is_empty() {
            wipe(a);
            wipe(b);
            self.note = Some((false, "Choose a password first.".to_string()));
            return;
        }
        if a.len() < 8 {
            wipe(a);
            wipe(b);
            self.note = Some((false, "The password must be at least 8 characters.".to_string()));
            return;
        }
        if a != b {
            wipe(a);
            wipe(b);
            self.note = Some((false, "The two passwords differ; choose again.".to_string()));
            return;
        }
        self.pass_focus = 0;
        self.pass_open = false;
        let req = format!("vncpasswd\n{a}");
        self.note = match reply(&ctl(&req)) {
            Reply::Ok(_) => Some((true, "The Screen Sharing password is set.".to_string())),
            Reply::Pending => None,
            Reply::Retry(e) | Reply::Error(e) => Some((false, e)),
        };
        wipe(req);
        self.refresh();
    }

    pub fn key(&mut self, k: Key) -> bool {
        if self.pass_open {
            match k {
                Key::Enter => self.submit_pass(),
                Key::Esc => {
                    self.close_pass();
                    self.note = None;
                }
                Key::Tab | Key::Down => self.pass_focus = (self.pass_focus + 1) % 2,
                Key::Up => self.pass_focus = (self.pass_focus + 1) % 2,
                Key::Back => {
                    self.pass[self.pass_focus].pop();
                }
                Key::Char(c) if (' '..='~').contains(&c) && self.pass[self.pass_focus].len() < SECRET_MAX => self.pass[self.pass_focus].push(c),
                _ => return false,
            }
            return true;
        }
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
            Act::Port if self.editing.is_none() && !self.pass_open => self.editing = Some(self.port.clone()),
            Act::Apply if self.editing.is_some() => self.set(self.on),
            Act::Password if !self.busy && !self.pass_open && self.editing.is_none() => {
                self.pass_open = true;
                self.pass_focus = 0;
            }
            Act::PassField(i) => self.pass_focus = i,
            Act::PassOk => self.submit_pass(),
            Act::PassCancel => {
                self.close_pass();
                self.note = None;
            }
            Act::ViewOnly if !self.busy => self.set_option("view-only", !self.view_only),
            Act::SshOnly if !self.busy => self.set_option("ssh-only", !self.ssh_only),
            Act::Disconnect if self.viewers > 0 => self.disconnect(),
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
        let r = g.card(1)[0];
        g.label(r, "Screen Sharing", true);
        ui::toggle(g.s, m, ui::toggle_rect(m, r), on, admin && !busy && (on || sc.has_password));
        if admin && !busy {
            self.hits.push((r, Hit::Screen(Act::Switch)));
        }
        let r = g.card(1)[0];
        g.label(r, "Password", true);
        if admin {
            let v = g.value(r, if sc.has_password { "Set" } else { "—" });
            let btn = button_rect(m, v, r.y, r.h, "Password…");
            button(g.s, m, btn, "Password…", false);
            self.hits.push((btn, Hit::Screen(Act::Password)));
        } else {
            g.value(r, if sc.has_password { "Set" } else { "—" });
        }
        let r = g.card(1)[0];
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
        let r = g.card(1)[0];
        g.label(r, "View only", true);
        ui::toggle(g.s, m, ui::toggle_rect(m, r), sc.view_only, admin && !busy);
        if admin && !busy {
            self.hits.push((r, Hit::Screen(Act::ViewOnly)));
        }
        let r = g.card(1)[0];
        g.label(r, "Only through SSH", true);
        ui::toggle(g.s, m, ui::toggle_rect(m, r), sc.ssh_only, admin && !busy);
        if admin && !busy {
            self.hits.push((r, Hit::Screen(Act::SshOnly)));
        }
        let r = g.card(1)[0];
        g.label(r, "Address", true);
        g.value(r, if sc.address.is_empty() { "—" } else { &sc.address });
        let viewers = if sc.viewers == 0 { "none" } else if sc.viewers == 1 { "1 connected" } else { &format!("{} connected", sc.viewers) };
        let r = g.card(1)[0];
        g.label(r, "Viewers", true);
        let v = g.value(r, viewers);
        if admin && sc.viewers > 0 {
            let btn = button_rect(m, v, r.y, r.h, "Disconnect all");
            button(g.s, m, btn, "Disconnect all", false);
            self.hits.push((btn, Hit::Screen(Act::Disconnect)));
        }
        if sc.pass_open {
            let labels = ["New password", "Type it again"];
            let rects = g.card(2);
            for (i, (label, r)) in labels.iter().zip(rects).enumerate() {
                g.label(r, label, true);
                let field = Rect::new(r.x + m.p(150.0), r.y + m.p(5.0), r.w - m.p(162.0), r.h - m.p(10.0));
                text_field(g, field, &sc.pass[i], i == sc.pass_focus, true);
                self.hits.push((field, Hit::Screen(Act::PassField(i))));
            }
            let row_h = m.p(30.0);
            let ok = button_rect(m, g.x + g.w, g.y, row_h, "Set Password");
            let cancel = button_rect(m, ok.x - m.p(8.0), g.y, row_h, "Cancel");
            button(g.s, m, ok, "Set Password", true);
            button(g.s, m, cancel, "Cancel", false);
            self.hits.push((ok, Hit::Screen(Act::PassOk)));
            self.hits.push((cancel, Hit::Screen(Act::PassCancel)));
            g.y += row_h + m.p(10.0);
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
        if let Some((good, e)) = self.sc.note.clone() {
            Settings::note(g, good, &e);
        }
        g.note(if admin { NOTE_ADMIN } else { NOTE_USER });
    }

    pub(super) fn log_screen(&mut self, m: &M, lift: i32) {
        let mut spots = String::new();
        for (r, h) in &self.hits {
            let Hit::Screen(a) = h else { continue };
            let (name, x) = match a {
                Act::Switch => ("switch", r.right() - m.p(28.0)),
                Act::Port => ("port", r.x + r.w / 2),
                Act::Apply => ("apply", r.x + r.w / 2),
                Act::Password => ("password", r.x + r.w / 2),
                Act::PassField(_) => ("passfield", r.x + r.w / 2),
                Act::PassOk => ("passok", r.x + r.w / 2),
                Act::PassCancel => ("passcancel", r.x + r.w / 2),
                Act::ViewOnly => ("viewonly", r.right() - m.p(28.0)),
                Act::SshOnly => ("sshonly", r.right() - m.p(28.0)),
                Act::Disconnect => ("disconnect", r.x + r.w / 2),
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
