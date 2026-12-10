use std::format;
use std::string::{String, ToString};
use std::vec;
use std::vec::Vec;

use crate::art;
use crate::connect::{self, MountInfo};
use crate::files::{self, EntryKind, date_text};
use crate::{M, picture, prefs, theme, ui};
use crate::gfx::{Face, Rect, Surface, font};
use crate::vfs::{self, Id, Node, Volume};
use crate::{accounts, timer};

const ICON: f32 = 56.0;
const WIDTH: f32 = 340.0;
const LABEL: f32 = 112.0;
const ROW: f32 = 21.0;
const PROBE: usize = 512 << 10;
const THUMB_MAX: u64 = 24 << 20;
const BUDGET_US: u64 = 3_000;
const REFRESH_US: u64 = 1_000_000;
const WHO: [&str; 3] = ["owner", "group", "everyone"];

struct Count {
    todo: Vec<Id>,
    bytes: u64,
    items: u64,
}

pub struct Info {
    pub path: String,
    pub name: String,
    kind: EntryKind,
    node: Option<Node>,
    volume: Option<Volume>,
    share: Option<MountInfo>,
    dims: Option<(u32, u32)>,
    icon: Option<Surface>,
    count: Option<Count>,
    counted: Option<(u64, u64)>,
    uid: u32,
    note: Option<String>,
    targets: Vec<(Rect, usize)>,
    checked: u64,
}

impl Info {
    pub fn new(path: &str, kind: EntryKind, uid: u32) -> Self {
        let mut i = Info {
            path: path.to_string(),
            name: picture::file_name(path).to_string(),
            kind,
            node: None,
            volume: None,
            share: None,
            dims: None,
            icon: None,
            count: None,
            counted: None,
            uid,
            note: None,
            targets: Vec::new(),
            checked: 0,
        };
        if i.name.is_empty() {
            i.name = path.to_string();
        }
        i.load();
        println!("files: info for {path}: {}", i.kind_text());
        if i.share.is_some() {
            let rows: Vec<String> = i.general().iter().map(|(l, v)| format!("{l} {v}")).collect();
            println!("files: info share {}", rows.join(" | "));
        }
        i
    }

    pub fn title(&self) -> String {
        format!("{} Info", self.name)
    }

    pub fn height(&self, m: &M) -> i32 {
        let rows = self.general().len() as f32;
        m.title_h + m.p(16.0 + ICON + 18.0 + 24.0 + rows * ROW + 16.0 + 24.0 + ROW + 4.0 * ROW + 40.0)
    }

    pub fn width(m: &M) -> i32 {
        m.p(WIDTH)
    }

    fn load(&mut self) {
        let path = self.path.clone();
        let found = vfs::with(|fs| {
            let id = fs.resolve(vfs::ROOT, &path).ok()?;
            let node = fs.node(id)?;
            let volume = fs.volumes().into_iter().find(|v| v.path == path);
            Some((id, node, volume))
        })
        .flatten();
        let Some((id, node, volume)) = found else {
            self.node = None;
            self.note = Some("This item no longer exists.".to_string());
            return;
        };
        if volume.is_some() {
            self.kind = EntryKind::Drive;
        }
        self.share = volume.as_ref().filter(|v| v.kind == "smbfs" || v.kind == "nfs").and_then(|v| connect::mount_info(&v.path));
        if node.is_dir() && self.share.is_none() && self.count.is_none() && self.counted.is_none() {
            self.count = Some(Count { todo: vec![id], bytes: 0, items: 0 });
        }
        if self.kind == EntryKind::Image && self.dims.is_none() && !node.is_dir() {
            let mut buf = vec![0u8; PROBE.min(node.len as usize)];
            let n = vfs::with(|fs| fs.read_at(id, 0, &mut buf).unwrap_or(0)).unwrap_or(0);
            self.dims = crate::decoder::probe(&buf[..n]);
        }
        self.node = Some(node);
        self.volume = volume;
    }

    fn kind_text(&self) -> String {
        match self.kind {
            EntryKind::Folder => "Folder".to_string(),
            EntryKind::Drive if self.share.is_some() => if self.share.as_ref().is_some_and(|s| s.smb) { "SMB share" } else { "NFS share" }.to_string(),
            EntryKind::Drive => self.volume.as_ref().map_or("Disk".to_string(), |v| format!("{} disk", v.kind)),
            _ => {
                let ext = self.name.rsplit_once('.').map(|(_, e)| e.to_ascii_uppercase()).filter(|e| !e.is_empty() && e.len() <= 5);
                match (self.kind, ext) {
                    (EntryKind::Image, Some(e)) => format!("{e} image"),
                    (EntryKind::Text, Some(e)) => format!("{e} text document"),
                    (_, Some(e)) if e == "APP" => "Bramble app".to_string(),
                    (_, Some(e)) => format!("{e} file"),
                    (EntryKind::Text, None) => "Text document".to_string(),
                    _ => "Document".to_string(),
                }
            }
        }
    }

    fn size_text(&self) -> String {
        let Some(n) = &self.node else { return "--".to_string() };
        if !n.is_dir() {
            return bytes_text(n.len);
        }
        let (bytes, items, more) = match (&self.count, self.counted) {
            (Some(c), _) => (c.bytes, c.items, true),
            (None, Some((b, i))) => (b, i, false),
            (None, None) => return "--".to_string(),
        };
        let what = if items == 1 { "item" } else { "items" };
        if more {
            format!("Calculating… {} for {} {what}", ui::human(bytes), group(items))
        } else {
            format!("{} for {} {what}", bytes_text(bytes), group(items))
        }
    }

    fn share_rows(&self, sh: &MountInfo) -> Vec<(&'static str, String)> {
        let on = |b: bool, yes: &str| if b { yes.to_string() } else { "Off".to_string() };
        let who = if sh.guest {
            "Guest".to_string()
        } else if sh.smb {
            sh.user.clone()
        } else {
            sh.detail.split(", ").find(|p| p.starts_with("AUTH_")).map_or(sh.user.clone(), |p| p.replacen("AUTH_SYS ", "", 1))
        };
        let mut rows = vec![("Kind:", self.kind_text()), ("Server:", sh.url.clone()), ("Protocol:", sh.protocol.clone())];
        if sh.smb {
            rows.push(("Signing:", on(sh.signed, "Signed")));
            rows.push(("Encryption:", on(sh.encrypted, "Encrypted")));
        } else {
            rows.push(("Signing:", "Not used by NFS 3".to_string()));
            rows.push(("Encryption:", "Not used by NFS 3".to_string()));
        }
        rows.push(("Connected as:", who));
        rows.push(("Status:", if sh.online { "Connected".to_string() } else { "Interrupted, reconnecting".to_string() }));
        if let Some(v) = &self.volume {
            rows.push(("Capacity:", ui::human(v.total)));
            rows.push(("Available:", ui::human(v.free)));
            if v.read_only {
                rows.push(("Access:", "Read only".to_string()));
            }
        }
        rows
    }

    fn general(&self) -> Vec<(&'static str, String)> {
        if let Some(sh) = &self.share {
            return self.share_rows(sh);
        }
        let mut rows = vec![("Kind:", self.kind_text()), ("Size:", self.size_text())];
        let parent = self.path.rsplit_once('/').map_or("/", |(p, _)| if p.is_empty() { "/" } else { p });
        rows.push(("Where:", parent.to_string()));
        rows.push(("Modified:", self.node.as_ref().map_or("--".to_string(), |n| date_text(n.mtime))));
        if let Some((w, h)) = self.dims {
            rows.push(("Dimensions:", format!("{w} × {h}")));
        }
        if let Some(v) = &self.volume {
            rows.push(("Capacity:", ui::human(v.total)));
            rows.push(("Available:", ui::human(v.free)));
            rows.push(("Format:", v.kind.to_string()));
            if v.read_only {
                rows.push(("Access:", "Read only".to_string()));
            }
        }
        rows
    }

    fn may_change(&self) -> bool {
        self.node.as_ref().is_some_and(|n| self.uid == 0 || n.uid == self.uid) && self.volume.is_none()
    }

    pub fn tick(&mut self, now: u64, shown: bool) -> bool {
        let mut redraw = false;
        if let Some(c) = &mut self.count {
            let end = now + timer::us_to_ticks(BUDGET_US);
            while timer::now() < end {
                let Some(dir) = c.todo.pop() else { break };
                let kids = vfs::with(|fs| fs.children(dir).unwrap_or_default().into_iter().filter_map(|k| fs.node(k).map(|n| (k, n))).collect::<Vec<_>>()).unwrap_or_default();
                for (k, n) in kids {
                    c.items += 1;
                    if n.is_dir() {
                        c.todo.push(k);
                    } else {
                        c.bytes += n.len;
                    }
                }
            }
            if c.todo.is_empty() {
                self.counted = Some((c.bytes, c.items));
                self.count = None;
                println!("files: info counted {} items in {}", self.counted.map_or(0, |c| c.1), self.path);
            }
            redraw = shown;
        }
        if shown && now >= self.checked {
            self.checked = now + timer::us_to_ticks(REFRESH_US);
            let before = self.node.as_ref().map(|n| (n.mtime, n.len, n.mode, n.uid));
            if self.count.is_none() {
                self.load();
            }
            redraw |= self.node.as_ref().map(|n| (n.mtime, n.len, n.mode, n.uid)) != before;
        }
        redraw
    }

    pub fn click(&mut self, x: i32, y: i32) -> bool {
        let Some(&(_, who)) = self.targets.iter().find(|(r, _)| r.contains(x, y)) else { return false };
        let Some(n) = &self.node else { return false };
        if !self.may_change() {
            self.note = Some("Only the owner can change the permissions.".to_string());
            return true;
        }
        let shift = 6 - 3 * who as u16;
        let next = match (n.mode >> shift) & 6 {
            6 => 4,
            4 => 0,
            _ => 6,
        };
        let mode = (n.mode & !(6 << shift)) | (next << shift);
        let path = self.path.clone();
        let done = vfs::with(|fs| {
            let id = fs.resolve(vfs::ROOT, &path)?;
            fs.set_mode(id, mode)?;
            Ok::<u16, vfs::Error>(fs.node(id).map_or(0, |n| n.mode))
        })
        .unwrap_or(Err(vfs::Error::Busy));
        self.note = match done {
            Ok(now) if now & 0o777 == mode & 0o777 => {
                println!("files: info set {} of {path} to {:o}", WHO[who], mode & 0o777);
                None
            }
            Ok(_) => Some("This disk keeps the same permissions for every item.".to_string()),
            Err(e) => Some(format!("The permissions couldn't be changed because {}.", files::why(e))),
        };
        self.load();
        true
    }

    pub fn draw(&mut self, s: &mut Surface, m: &M) {
        let pal = theme::get();
        let b = s.bounds();
        s.fill(b, pal.window);
        let pad = m.p(16.0);
        let clip = b;
        let size = m.p(ICON);
        let top = m.title_h + pad;
        if self.icon.is_none() {
            self.icon = Some(self.make_icon(size));
        }
        if let Some(icon) = &self.icon {
            s.blit(icon, pad + (size - icon.w) / 2, top + (size - icon.h) / 2, clip);
        }
        let tx = pad + size + m.p(12.0);
        let tw = b.w - tx - pad;
        let (asc, _) = font::metrics(Face::Bold, m.font);
        let name = ui::ellipsize(Face::Bold, m.font, &self.name, tw);
        font::draw(s, tx as f32, top + m.p(14.0) + asc / 2, Face::Bold, m.font, &name, pal.text, clip);
        let (summary, modified) = match &self.share {
            Some(sh) => (sh.url.clone(), sh.detail.clone()),
            None => (self.size_text(), self.node.as_ref().map_or(String::new(), |n| format!("Modified: {}", date_text(n.mtime)))),
        };
        font::draw(s, tx as f32, top + m.p(32.0) + asc / 2, Face::Regular, m.small, &ui::ellipsize(Face::Regular, m.small, &summary, tw), pal.dim, clip);
        font::draw(s, tx as f32, top + m.p(48.0) + asc / 2, Face::Regular, m.small, &ui::ellipsize(Face::Regular, m.small, &modified, tw), pal.dim, clip);
        let mut y = top + size + m.p(18.0);
        s.fill(Rect::new(pad, y, b.w - 2 * pad, 1), pal.divider);
        y += m.p(8.0);
        heading(s, m, pad, y, "General", clip);
        y += m.p(24.0);
        let lx = pad + m.p(LABEL);
        let vx = lx + m.p(8.0);
        let vw = b.w - vx - pad;
        for (label, value) in self.general() {
            let lw = font::measure(Face::Bold, m.small, label);
            font::draw(s, (lx - lw) as f32, y + asc / 2, Face::Bold, m.small, label, pal.text, clip);
            font::draw(s, vx as f32, y + asc / 2, Face::Regular, m.small, &ui::ellipsize(Face::Regular, m.small, &value, vw), pal.text, clip);
            y += m.p(ROW);
        }
        y += m.p(6.0);
        s.fill(Rect::new(pad, y, b.w - 2 * pad, 1), pal.divider);
        y += m.p(8.0);
        heading(s, m, pad, y, "Sharing & Permissions", clip);
        y += m.p(24.0);
        self.targets.clear();
        let Some(n) = self.node.clone() else {
            self.draw_note(s, m, y, clip);
            return;
        };
        let you = if self.uid == 0 { "You can read and write (administrator)".to_string() } else { format!("You can {}", access_text(&n, self.uid)) };
        font::draw(s, pad as f32, y + asc / 2, Face::Regular, m.small, &you, pal.dim, clip);
        y += m.p(ROW);
        let table = Rect::new(pad, y - m.p(12.0), b.w - 2 * pad, m.p(ROW) * 4 + m.p(4.0));
        s.rounded(table, m.f(6.0), pal.card);
        s.rounded_border(table, m.f(6.0), 1.0, pal.card_border);
        let col = table.x + table.w * 11 / 20;
        let hy = y;
        font::draw(s, (table.x + m.p(10.0)) as f32, hy + asc / 2, Face::Bold, m.small, "Name", pal.dim, clip);
        font::draw(s, (col + m.p(10.0)) as f32, hy + asc / 2, Face::Bold, m.small, "Privilege", pal.dim, clip);
        let names = [owner_name(n.uid), group_name(n.gid), "everyone".to_string()];
        let editable = self.may_change();
        for (who, name) in names.iter().enumerate() {
            let ry = hy + m.p(ROW) * (who as i32 + 1);
            s.fill(Rect::new(table.x, ry - m.p(14.0), table.w, 1), pal.line);
            font::draw(s, (table.x + m.p(10.0)) as f32, ry + asc / 2, Face::Regular, m.small, name, pal.text, clip);
            let bits = (n.mode >> (6 - 3 * who)) & 7;
            let text = privilege(bits);
            let color = if editable { prefs::accent() } else { pal.text };
            let end = font::draw(s, (col + m.p(10.0)) as f32, ry + asc / 2, Face::Regular, m.small, text, color, clip);
            if editable {
                ui::chevron(s, m, end + m.f(8.0), (ry + asc / 2 - m.p(4.0)) as f32, m.f(3.0), 1, color);
            }
            self.targets.push((Rect::new(col, ry - m.p(14.0), table.right() - col, m.p(ROW)), who));
        }
        y = table.bottom() + m.p(18.0);
        let bits = format!("{}{}", if n.is_dir() { 'd' } else { '-' }, mode_text(n.mode));
        font::draw(s, pad as f32, y, Face::Mono, m.small, &bits, pal.dim, clip);
        self.draw_note(s, m, y + m.p(18.0), clip);
    }

    fn draw_note(&self, s: &mut Surface, m: &M, y: i32, clip: Rect) {
        if let Some(note) = &self.note {
            let pad = m.p(16.0);
            font::draw(s, pad as f32, y, Face::Regular, m.small, &ui::ellipsize(Face::Regular, m.small, note, s.w - 2 * pad), theme::get().dim, clip);
        }
    }

    fn make_icon(&self, size: i32) -> Surface {
        if self.kind == EntryKind::Image
            && self.node.as_ref().is_some_and(|n| n.len <= THUMB_MAX)
            && let Ok(t) = picture::load(&self.path, size, size, false)
        {
            return t;
        }
        match self.kind {
            EntryKind::Folder => art::folder_icon(size),
            EntryKind::Drive if self.share.is_some() => art::network_drive_icon(size),
            EntryKind::Drive => art::drive_icon(size, true),
            _ => bramble_draw::fileicons::file_icon(size, &self.path),
        }
    }
}

fn heading(s: &mut Surface, m: &M, x: i32, y: i32, text: &str, clip: Rect) {
    let (asc, _) = font::metrics(Face::Bold, m.font);
    font::draw(s, x as f32, y + asc / 2 + m.p(4.0), Face::Bold, m.font, text, theme::get().text, clip);
}

fn privilege(bits: u16) -> &'static str {
    match bits & 6 {
        6 => "Read & Write",
        4 => "Read only",
        2 => "Write only",
        _ => "No access",
    }
}

fn access_text(n: &Node, uid: u32) -> &'static str {
    let (r, w) = (n.allows(uid, u32::MAX, 4), n.allows(uid, u32::MAX, 2));
    match (r, w) {
        (true, true) => "read and write",
        (true, false) => "only read",
        (false, true) => "only write",
        (false, false) => "not open this item",
    }
}

fn mode_text(mode: u16) -> String {
    let mut out = String::new();
    for shift in [6, 3, 0] {
        let b = (mode >> shift) & 7;
        out.push(if b & 4 != 0 { 'r' } else { '-' });
        out.push(if b & 2 != 0 { 'w' } else { '-' });
        out.push(if b & 1 != 0 { 'x' } else { '-' });
    }
    out
}

fn owner_name(uid: u32) -> String {
    accounts::list().into_iter().find(|a| a.uid == uid).map_or(format!("user {uid}"), |a| {
        if uid == 0 { "system (root)".to_string() } else { format!("{} (Me)", a.name) }
    })
}

fn group_name(gid: u32) -> String {
    if gid == 0 {
        return "wheel".to_string();
    }
    accounts::list().into_iter().find(|a| a.gid == gid).map_or(format!("group {gid}"), |a| a.name.to_string())
}

fn group(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn bytes_text(n: u64) -> String {
    if n < 1000 {
        return format!("{n} bytes");
    }
    format!("{} bytes ({})", group(n), ui::human(n))
}

