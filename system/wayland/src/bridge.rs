use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

use bramble_gui::sys::{syscall, syscall6};

use crate::client::{Buffer, Client, Data, GLOBALS, Iface, Obj, Pool, Positioner};
use crate::draw::{self, Rect, Src};
use crate::keymap::{self, Keymap};
use crate::shared::Shared;
use crate::surface::{self, Pending, Popup, Role, Sub, Surface, Top, join};
use crate::sys;
use crate::wire::Reader;

/// The server-decoration protocol's mode for "the compositor draws it".
const KDE_SERVER: u32 = 2;

const WIN_OPEN: u64 = 1025;
const WIN_PRESENT: u64 = 1026;
const WIN_CLOSE: u64 = 1028;
const WIN_TITLE: u64 = 1029;
const CLIP_SET: u64 = 1030;
const CLIP_GET: u64 = 1031;
const WIN_STYLE: u64 = 1037;
const STYLE_FULL: u64 = 8;
const STYLE_MOVE: u64 = 0x100;
const STYLE_ZOOM: u64 = 0x200;
const STYLE_SIZE: u64 = 0x400;
const TITLE_APP: u64 = 1;
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
/// How long a client asked to close a window may leave a ping unanswered before its window is hidden.
/// One that answers is alive and decides for itself: it may be asking about unsaved work.
const CLOSE_WAIT_MS: u64 = 10_000;
const FRAME_MS: u64 = 16;
const CLIP_MAX: usize = 1 << 20;
const MIMES: [&str; 5] = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "TEXT", "STRING"];

fn show(top: &mut Top, win: u32, px: &[u32], stride: i32, (w, h): (i32, i32), (cw, ch): (i32, i32), damage: Rect) {
    let mut damage = damage;
    if !top.unshared {
        if top.shared.as_ref().is_none_or(|s| !s.fits(cw, ch)) {
            top.shared = None;
            top.shared = Shared::open(win, cw, ch);
        }
        if top.shared.as_mut().is_some_and(|s| s.swap(win, px, stride, (w, h), damage)) {
            return;
        }
        top.shared = None;
        top.unshared = true;
        damage = Rect::new(0, 0, w, h);
    }
    let rect = [damage.x as u32, damage.y as u32, damage.w as u32, damage.h as u32];
    syscall6(WIN_PRESENT, win as u64, px.as_ptr() as u64, w as u64, h as u64, stride as u64, rect.as_ptr() as u64);
}

struct Item {
    sid: u32,
    x: f64,
    y: f64,
    popup: bool,
}

struct Read {
    fd: i32,
    data: Vec<u8>,
    cid: u32,
}

struct Write {
    fd: i32,
    data: Rc<Vec<u8>>,
    at: usize,
}

pub struct Bridge {
    pub listen: i32,
    pub clients: BTreeMap<u32, Client>,
    next_client: u32,
    windows: HashMap<u32, (u32, u32)>,
    serial: u32,
    pub scale: f64,
    pub screen: (i32, i32),
    pub dark: bool,
    keymap: Keymap,
    focus: Option<u32>,
    kb: Option<(u32, u32)>,
    ptr: Option<(u32, u32)>,
    grab: Option<(u32, u32, u32)>,
    dirty: BTreeSet<(u32, u32)>,
    frames: Vec<(u32, u32)>,
    next_frame: u64,
    reads: Vec<Read>,
    writes: Vec<Write>,
    selection: Option<(u32, u32)>,
    epoch: u64,
    pub run: String,
}

fn clipboard() -> Vec<u8> {
    let n = syscall(CLIP_GET, 0, 0, 0, 0);
    if n <= 0 {
        return Vec::new();
    }
    let mut buf = vec![0u8; n as usize];
    let got = syscall(CLIP_GET, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0);
    buf.truncate(got.clamp(0, n) as usize);
    buf
}

fn pretty(app_id: &str) -> String {
    let app_id = app_id.strip_suffix(".app").unwrap_or(app_id);
    let last = app_id.rsplit(['.', '/']).find(|s| !s.is_empty()).unwrap_or(app_id);
    let mut c = last.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// What to call a program that never said its name (VLC does not): the name it runs under. Read
/// once, when its window opens.
fn program(pid: u32) -> String {
    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
    match pretty(comm.trim()) {
        s if s.is_empty() => String::from("Wayland"),
        s if s == "Vlc" => String::from("VLC"),
        s => s,
    }
}

impl Bridge {
    pub fn new(listen: i32) -> Bridge {
        let mut b = Bridge {
            listen,
            clients: BTreeMap::new(),
            next_client: 1,
            windows: HashMap::new(),
            serial: 0,
            scale: 1.0,
            screen: (1280, 800),
            dark: false,
            keymap: Keymap::new(keymap::layout_from("")),
            focus: None,
            kb: None,
            ptr: None,
            grab: None,
            dirty: BTreeSet::new(),
            frames: Vec::new(),
            next_frame: 0,
            reads: Vec::new(),
            writes: Vec::new(),
            selection: None,
            epoch: sys::now_ms(),
            run: String::new(),
        };
        b.load_desktop();
        b
    }

    pub fn load_desktop(&mut self) {
        let desk = std::fs::read_to_string("/proc/bramble/desktop").unwrap_or_default();
        self.dark = desk.lines().any(|l| l == "dark=1");
        let layout = keymap::layout_from(&desk);
        if layout != self.keymap.layout {
            self.keymap = Keymap::new(layout);
            let cids: Vec<u32> = self.clients.keys().copied().collect();
            for cid in cids {
                let c = self.clients.get_mut(&cid).unwrap();
                for (id, _) in c.all(Iface::Keyboard) {
                    send_keymap(c, id, &self.keymap.text);
                }
            }
        }
        let info = std::fs::read_to_string("/proc/bramble/sysinfo").unwrap_or_default();
        if let Some(l) = info.lines().find_map(|l| l.strip_prefix("display\t")) {
            let mut f = l.split('\t').filter_map(|v| v.trim().parse::<i32>().ok());
            if let (Some(w), Some(h)) = (f.next(), f.next())
                && w > 0
                && h > 0
            {
                self.screen = (w, h);
                if self.windows.is_empty() {
                    let chosen = desk.lines().find_map(|l| l.strip_prefix("scale=")).and_then(|v| v.trim().parse().ok()).unwrap_or(0);
                    self.scale = bramble_draw::metrics::M::chosen_for(w, h, chosen).s as f64;
                }
            }
        }
    }

    fn next_serial(&mut self) -> u32 {
        self.serial = self.serial.wrapping_add(1);
        self.serial
    }

    fn time(&self) -> u32 {
        (sys::now_ms() - self.epoch) as u32
    }

    fn scale_of(&self, cid: u32) -> f64 {
        if self.clients.get(&cid).is_some_and(|c| c.low) { 1.0 } else { self.scale }
    }

    fn screen_of(&self, cid: u32) -> (i32, i32) {
        if self.clients.get(&cid).is_some_and(|c| c.low) { self.low_screen() } else { self.screen }
    }

    fn go_low(&mut self, cid: u32) {
        let screen = self.low_screen();
        let c = self.clients.get_mut(&cid).unwrap();
        if core::mem::take(&mut c.low_due) {
            c.low = true;
            send_scale(c, screen, 1.0);
        }
    }

    fn low_screen(&self) -> (i32, i32) {
        ((self.screen.0 as f64 / self.scale).round() as i32, (self.screen.1 as f64 / self.scale).round() as i32)
    }

    fn bg(&self) -> u32 {
        if self.dark { 0xFF1E_1E1E } else { 0xFFFF_FFFF }
    }

    pub fn accept(&mut self) {
        while let Some(fd) = sys::accept(self.listen) {
            let id = self.next_client;
            self.next_client += 1;
            let mut c = Client::new(fd, sys::peer_pid(fd));
            c.add(1, Iface::Display, 1, Data::None);
            self.clients.insert(id, c);
            println!("wayland: client {id} connected");
        }
    }

    pub fn fds(&self) -> Vec<i32> {
        let mut v = vec![self.listen];
        v.extend(self.clients.values().filter(|c| !c.dead).map(|c| c.fd));
        v.extend(self.reads.iter().map(|r| r.fd));
        v
    }

    pub fn busy(&self) -> bool {
        !self.writes.is_empty() || self.clients.values().any(|c| !c.outb.is_empty())
    }

    pub fn timeout(&self, now: u64) -> i64 {
        let mut t: i64 = -1;
        let mut at = |ms: i64| t = if t < 0 { ms } else { t.min(ms) };
        if !self.frames.is_empty() {
            at(self.next_frame.saturating_sub(now) as i64);
        }
        for c in self.clients.values() {
            for top in c.tops.values() {
                if let Some((_, d)) = top.close_at {
                    at(d.saturating_sub(now) as i64);
                }
            }
        }
        if self.busy() {
            at(10);
        }
        t
    }

    pub fn poll(&mut self) {
        let cids: Vec<u32> = self.clients.iter().filter(|(_, c)| !c.dead).map(|(k, _)| *k).collect();
        let reads: Vec<i32> = self.reads.iter().map(|r| r.fd).collect();
        let fds: Vec<i32> = cids.iter().map(|k| self.clients[k].fd).chain(reads.iter().copied()).collect();
        let ready = sys::ready(&fds);
        for (i, cid) in cids.iter().enumerate() {
            if ready[i] {
                self.read(*cid);
            }
        }
        for (i, fd) in reads.iter().enumerate() {
            if ready[cids.len() + i] {
                self.pull(*fd);
            }
        }
    }

    fn read(&mut self, cid: u32) {
        let Some(c) = self.clients.get_mut(&cid) else { return };
        let ok = c.fill();
        loop {
            let Some(c) = self.clients.get_mut(&cid) else { return };
            if c.dead || c.inb.len() < 8 {
                break;
            }
            let id = u32::from_le_bytes(c.inb[0..4].try_into().unwrap());
            let word = u32::from_le_bytes(c.inb[4..8].try_into().unwrap());
            let size = (word >> 16) as usize;
            if size < 8 || !size.is_multiple_of(4) {
                c.error(1, 1, "bad message size");
                break;
            }
            if c.inb.len() < size {
                break;
            }
            let body: Vec<u8> = c.inb[8..size].to_vec();
            c.inb.drain(..size);
            self.request(cid, id, (word & 0xFFFF) as u16, &body);
        }
        if !ok {
            self.disconnect(cid);
        }
    }

    pub fn flush(&mut self) {
        let mut gone = Vec::new();
        for (cid, c) in self.clients.iter_mut() {
            c.flush();
            if c.dead {
                gone.push(*cid);
            }
        }
        for cid in gone {
            self.disconnect(cid);
        }
    }

    pub fn disconnect(&mut self, cid: u32) {
        let Some(c) = self.clients.get(&cid) else { return };
        let wins: Vec<u32> = c.tops.values().filter_map(|t| t.window).collect();
        for w in wins {
            syscall(WIN_CLOSE, w as u64, 0, 0, 0);
            self.windows.remove(&w);
            if self.focus == Some(w) {
                self.focus = None;
            }
        }
        if self.kb.is_some_and(|k| k.0 == cid) {
            self.kb = None;
        }
        if self.ptr.is_some_and(|k| k.0 == cid) {
            self.ptr = None;
        }
        if self.grab.is_some_and(|k| k.0 == cid) {
            self.grab = None;
        }
        if self.selection.is_some_and(|k| k.0 == cid) {
            self.selection = None;
        }
        self.frames.retain(|f| f.0 != cid);
        self.dirty.retain(|d| d.0 != cid);
        self.reads.retain(|r| {
            if r.cid == cid {
                sys::close(r.fd);
            }
            r.cid != cid
        });
        self.clients.remove(&cid);
        println!("wayland: client {cid} disconnected");
    }

    fn request(&mut self, cid: u32, id: u32, op: u16, body: &[u8]) {
        let Some(c) = self.clients.get(&cid) else { return };
        let Some(iface) = c.iface(id) else { return };
        let mut r = Reader::new(body);
        match iface {
            Iface::Display => self.display(cid, op, &mut r),
            Iface::Registry => self.registry(cid, op, &mut r),
            Iface::Compositor => self.compositor(cid, id, op, &mut r),
            Iface::Region => self.region(cid, id, op, &mut r),
            Iface::Shm => self.shm(cid, id, op, &mut r),
            Iface::Pool => self.pool(cid, id, op, &mut r),
            Iface::Buffer | Iface::Keyboard | Iface::Touch | Iface::Output | Iface::Fractional | Iface::Callback => {
                if op == 0 {
                    self.drop_obj(cid, id);
                }
            }
            Iface::Surface => self.surface(cid, id, op, &mut r),
            Iface::Seat => self.seat(cid, id, op, &mut r),
            Iface::Pointer => self.pointer_req(cid, id, op, &mut r),
            Iface::DataManager => self.data_manager(cid, id, op, &mut r),
            Iface::DataSource => self.data_source(cid, id, op, &mut r),
            Iface::DataDevice => self.data_device(cid, id, op, &mut r),
            Iface::DataOffer => self.data_offer(cid, id, op, &mut r),
            Iface::Subcompositor => self.subcompositor(cid, id, op, &mut r),
            Iface::Subsurface => self.subsurface(cid, id, op, &mut r),
            Iface::WmBase => self.wm_base(cid, id, op, &mut r),
            Iface::Positioner => self.positioner(cid, id, op, &mut r),
            Iface::XdgSurface => self.xdg_surface(cid, id, op, &mut r),
            Iface::Toplevel => self.toplevel(cid, id, op, &mut r),
            Iface::Popup => self.popup(cid, id, op, &mut r),
            Iface::DecoManager | Iface::Viewporter | Iface::FracManager => self.manager(cid, id, iface, op, &mut r),
            Iface::Decoration => self.decoration(cid, id, op),
            Iface::KdeDecoManager | Iface::KdeDecoration => self.kde_decoration(cid, id, iface, op, &mut r),
            Iface::Viewport => self.viewport(cid, id, op, &mut r),
        }
        if r.bad
            && let Some(c) = self.clients.get_mut(&cid)
        {
            c.error(id, 1, "malformed request");
        }
    }

    fn drop_obj(&mut self, cid: u32, id: u32) {
        if let Some(c) = self.clients.get_mut(&cid) {
            c.destroyed(id);
        }
    }

    fn display(&mut self, cid: u32, op: u16, r: &mut Reader) {
        let serial = self.next_serial();
        let c = self.clients.get_mut(&cid).unwrap();
        let new = r.uint();
        match op {
            0 => {
                c.ev(new, 0).uint(serial);
                c.destroyed(new);
            }
            1 => {
                c.add(new, Iface::Registry, 1, Data::None);
                for (i, (_, name, ver)) in GLOBALS.iter().enumerate() {
                    c.ev(new, 0).uint(i as u32 + 1).string(name).uint(*ver);
                }
            }
            _ => {}
        }
    }

    fn registry(&mut self, cid: u32, op: u16, r: &mut Reader) {
        if op != 0 {
            return;
        }
        let name = r.uint();
        let iface = r.string().unwrap_or_default();
        let ver = r.uint();
        let new = r.uint();
        let Some(&(kind, gname, max)) = GLOBALS.get(name.wrapping_sub(1) as usize) else {
            self.clients.get_mut(&cid).unwrap().error(1, 0, "no such global");
            return;
        };
        if iface != gname || ver == 0 || ver > max {
            self.clients.get_mut(&cid).unwrap().error(1, 0, &format!("cannot bind {iface} version {ver}"));
            return;
        }
        let (screen, int_scale) = (self.screen_of(cid), (self.scale_of(cid).round() as i32).max(1));
        let c = self.clients.get_mut(&cid).unwrap();
        c.add(new, kind, ver, Data::None);
        match kind {
            Iface::Shm => {
                c.ev(new, 0).uint(0);
                c.ev(new, 0).uint(1);
            }
            Iface::Output => send_output(c, new, ver, screen, int_scale),
            // default_mode: 0 none, 1 client, 2 server. The desktop draws every title bar.
            Iface::KdeDecoManager => {
                c.ev(new, 0).uint(KDE_SERVER);
            }
            Iface::Seat => {
                c.ev(new, 0).uint(3);
                if ver >= 2 {
                    c.ev(new, 1).string("seat0");
                }
            }
            _ => {}
        }
    }

    fn compositor(&mut self, cid: u32, _id: u32, op: u16, r: &mut Reader) {
        let int_scale = (self.scale_of(cid).round() as i32).max(1);
        let c = self.clients.get_mut(&cid).unwrap();
        let new = r.uint();
        let ver = c.ver(_id);
        match op {
            0 => {
                c.add(new, Iface::Surface, ver, Data::None);
                c.surfaces.insert(new, Surface::new());
                if ver >= 6 {
                    c.ev(new, 2).int(int_scale);
                    c.ev(new, 3).uint(0);
                }
            }
            1 => c.add(new, Iface::Region, 1, Data::Region(Vec::new())),
            _ => {}
        }
    }

    fn region(&mut self, cid: u32, id: u32, op: u16, r: &mut Reader) {
        let c = self.clients.get_mut(&cid).unwrap();
        if op == 0 {
            c.destroyed(id);
            return;
        }
        let rect = Rect::new(r.int(), r.int(), r.int(), r.int());
        if let Some(Obj { data: Data::Region(ops), .. }) = c.objs.get_mut(&id) {
            ops.push((op == 1, rect));
        }
    }

    fn shm(&mut self, cid: u32, id: u32, op: u16, r: &mut Reader) {
        let c = self.clients.get_mut(&cid).unwrap();
        match op {
            0 => {
                let new = r.uint();
                let size = r.int();
                let Some(fd) = c.infds.pop_front() else {
                    c.error(id, 2, "create_pool without a file descriptor");
                    return;
                };
                if size <= 0 {
                    sys::close(fd);
                    c.error(id, 2, "bad pool size");
                    return;
                }
                match Pool::new(fd, size as usize) {
                    Some(p) => c.add(new, Iface::Pool, 1, Data::Pool(Rc::new(p))),
                    None => {
                        sys::close(fd);
                        c.error(id, 2, "the pool could not be mapped");
                    }
                }
            }
            1 => c.destroyed(id),
            _ => {}
        }
    }

    fn pool(&mut self, cid: u32, id: u32, op: u16, r: &mut Reader) {
        let c = self.clients.get_mut(&cid).unwrap();
        let Some(Obj { data: Data::Pool(pool), .. }) = c.objs.get(&id) else { return };
        let pool = pool.clone();
        match op {
            0 => {
                let new = r.uint();
                let (offset, w, h, stride, format) = (r.int(), r.int(), r.int(), r.int(), r.uint());
                if format > 1 {
                    c.error(id, 0, "unsupported format");
                    return;
                }
                let end = offset as i64 + stride as i64 * (h as i64 - 1) + w as i64 * 4;
                if offset < 0 || w <= 0 || h <= 0 || stride < w * 4 || end > pool.size.get() as i64 {
                    c.error(id, 1, "bad buffer size");
                    return;
                }
                c.add(new, Iface::Buffer, 1, Data::Buffer(Buffer { pool, offset: offset as usize, w, h, stride, alpha: format == 0 }));
            }
            1 => c.destroyed(id),
            2 => {
                let size = r.int();
                if size < pool.size.get() as i32 || !pool.resize(size as usize) {
                    c.error(id, 2, "bad pool resize");
                }
            }
            _ => {}
        }
    }

    fn surface(&mut self, cid: u32, id: u32, op: u16, r: &mut Reader) {
        let c = self.clients.get_mut(&cid).unwrap();
        if op == 0 {
            self.destroy_surface(cid, id);
            return;
        }
        if op == 6 {
            self.commit(cid, id);
            return;
        }
        let region = |c: &Client, rid: u32| match c.objs.get(&rid) {
            Some(Obj { data: Data::Region(ops), .. }) => Some(ops.clone()),
            _ => None,
        };
        match op {
            1 => {
                let b = r.uint();
                let _ = (r.int(), r.int());
                let s = c.surfaces.get_mut(&id).unwrap();
                s.pending.attach = Some((b != 0).then_some(b));
            }
            2 | 9 => {
                let d = Rect::new(r.int(), r.int(), r.int(), r.int());
                let d = d.intersect(&Rect::new(0, 0, 1 << 15, 1 << 15));
                let s = c.surfaces.get_mut(&id).unwrap();
                if op == 2 {
                    s.pending.damage = join(s.pending.damage, Some(d));
                } else {
                    s.pending.bdamage = join(s.pending.bdamage, Some(d));
                }
            }
            3 => {
                let cb = r.uint();
                c.add(cb, Iface::Callback, 1, Data::None);
                c.surfaces.get_mut(&id).unwrap().pending.frames.push(cb);
            }
            5 => {
                let rid = r.uint();
                let ops = if rid == 0 { None } else { region(c, rid) };
                c.surfaces.get_mut(&id).unwrap().pending.input = Some(ops);
            }
            8 => {
                let s = r.int();
                if s < 1 {
                    c.error(id, 0, "buffer scale must be positive");
                    return;
                }
                c.surfaces.get_mut(&id).unwrap().pending.scale = Some(s);
            }
            _ => {}
        }
    }

    fn release(c: &mut Client, bid: u32) {
        if c.objs.get(&bid).is_some_and(|o| o.iface == Iface::Buffer) {
            c.ev(bid, 0);
        }
    }

    fn synced(c: &Client, sid: u32) -> bool {
        let mut cur = sid;
        for _ in 0..64 {
            let Some(s) = c.surfaces.get(&cur) else { return false };
            match &s.sub {
                Some(sub) if sub.sync => return true,
                Some(sub) => cur = sub.parent,
                None => return false,
            }
        }
        false
    }

    fn commit(&mut self, cid: u32, sid: u32) {
        let c = self.clients.get_mut(&cid).unwrap();
        let sync = Self::synced(c, sid);
        let s = c.surfaces.get_mut(&sid).unwrap();
        let pending = std::mem::take(&mut s.pending);
        let mut state = s.cached.take().unwrap_or_default();
        let dropped = state.merge(pending);
        if let Some(b) = dropped {
            Self::release(c, b);
        }
        if sync {
            c.surfaces.get_mut(&sid).unwrap().cached = Some(state);
            return;
        }
        self.apply(cid, sid, state);
    }

    fn apply(&mut self, cid: u32, sid: u32, p: Pending) {
        let c = self.clients.get_mut(&cid).unwrap();
        let Client { surfaces, objs, .. } = c;
        let Some(s) = surfaces.get_mut(&sid) else { return };
        let before = (s.size(), s.geometry);
        if let Some(v) = p.scale {
            s.scale = v;
        }
        if let Some(v) = p.src {
            s.src = v;
        }
        if let Some(v) = p.dst {
            s.dst = v;
        }
        if let Some(v) = p.input {
            s.input = v;
        }
        if let Some(g) = p.geometry {
            s.geometry = (g.w > 0 && g.h > 0).then_some(g);
        }
        let mut released = None;
        let mut bad = false;
        match p.attach {
            Some(Some(bid)) => {
                if let Some(Obj { data: Data::Buffer(b), .. }) = objs.get(&bid) {
                    let k = s.scale;
                    let viewed = s.src.is_some() || s.dst.is_some();
                    let from_surface = p.damage.map(|d| Rect::new(d.x * k, d.y * k, d.w * k, d.h * k));
                    let damage = if viewed && p.damage.is_some() { None } else { join(p.bdamage, from_surface) };
                    let damage = if p.damage.is_none() && p.bdamage.is_none() { Some(Rect::default()) } else { damage };
                    bad = !s.copy_from(b, damage);
                    released = Some(bid);
                }
            }
            Some(None) => {
                s.img = Vec::new();
                s.iw = 0;
                s.ih = 0;
            }
            None => {}
        }
        let (w, h) = s.size();
        let full = Rect::new(0, 0, w.ceil() as i32, h.ceil() as i32);
        if (s.size(), s.geometry) != before || p.attach.is_some() {
            let k = 1.0 / s.scale.max(1) as f64;
            let (kx, ky) = match s.dst {
                Some((dw, dh)) => (dw as f64 / s.iw.max(1) as f64, dh as f64 / s.ih.max(1) as f64),
                None => (k, k),
            };
            let d = match (p.damage, p.bdamage) {
                _ if (s.size(), s.geometry) != before || s.src.is_some() => full,
                (a, b) => join(a, b.map(|b| Rect::new((b.x as f64 * kx) as i32, (b.y as f64 * ky) as i32, (b.w as f64 * kx) as i32 + 2, (b.h as f64 * ky) as i32 + 2))).unwrap_or_default(),
            };
            s.dirty = Some(s.dirty.map_or(d, |o| o.union(&d)));
        }
        let kids: Vec<u32> = s.below.iter().chain(s.above.iter()).copied().collect();
        if bad {
            c.error(sid, 2, "the buffer is outside its pool");
            return;
        }
        if let Some(b) = released {
            Self::release(c, b);
        }
        for cb in p.frames {
            self.frames.push((cid, cb));
        }
        let c = self.clients.get_mut(&cid).unwrap();
        let later: Vec<u32> = kids.into_iter().filter(|k| c.surfaces.get(k).is_some_and(|ks| ks.cached.is_some()) && Self::synced(c, *k)).collect();
        for k in later {
            let c = self.clients.get_mut(&cid).unwrap();
            let Some(state) = c.surfaces.get_mut(&k).and_then(|s| s.cached.take()) else { continue };
            self.apply(cid, k, state);
        }
        self.after_commit(cid, sid);
    }

    fn after_commit(&mut self, cid: u32, sid: u32) {
        let Some(c) = self.clients.get(&cid) else { return };
        let Some(s) = c.surfaces.get(&sid) else { return };
        match s.role {
            Role::Top => self.top_commit(cid, sid),
            Role::Popup => self.popup_commit(cid, sid),
            Role::Sub => self.enter_outputs(cid, sid),
            _ => {}
        }
        if let Some(top) = self.root_top(cid, sid) {
            self.dirty.insert((cid, top));
        }
    }

    fn root_top(&self, cid: u32, sid: u32) -> Option<u32> {
        let c = self.clients.get(&cid)?;
        let mut cur = sid;
        for _ in 0..64 {
            let s = c.surfaces.get(&cur)?;
            match (&s.sub, s.role) {
                (Some(sub), _) => cur = sub.parent,
                (None, Role::Top) => return c.tops.contains_key(&cur).then_some(cur),
                (None, Role::Popup) => return c.popups.get(&cur).map(|p| p.top),
                _ => return None,
            }
        }
        None
    }

    fn enter_outputs(&mut self, cid: u32, sid: u32) {
        let c = self.clients.get_mut(&cid).unwrap();
        let Some(s) = c.surfaces.get_mut(&sid) else { return };
        if s.entered || !s.mapped() {
            return;
        }
        s.entered = true;
        for (out, _) in c.all(Iface::Output) {
            c.ev(sid, 0).uint(out);
        }
    }

    fn configure_top(&mut self, cid: u32, sid: u32, size: (i32, i32)) {
        let serial = self.next_serial();
        let c = self.clients.get_mut(&cid).unwrap();
        let Some(top) = c.tops.get_mut(&sid) else { return };
        let size = if size == (0, 0) { size } else { top.clamp(size) };
        top.cfg = size;
        let (obj, states) = (top.obj, top.states());
        let Some(xdg) = c.surfaces.get(&sid).and_then(|s| s.xdg) else { return };
        c.ev(obj, 0).int(size.0).int(size.1).array(&states);
        c.ev(xdg, 0).uint(serial);
        c.surfaces.get_mut(&sid).unwrap().sent = serial;
    }

    fn top_commit(&mut self, cid: u32, sid: u32) {
        let scale = self.scale;
        let bounds = ((self.screen.0 as f64 / scale) as i32, (self.screen.1 as f64 / scale) as i32 - 60);
        let c = self.clients.get_mut(&cid).unwrap();
        let Some(top) = c.tops.get(&sid) else { return };
        let obj = top.obj;
        let s = c.surfaces.get(&sid).unwrap();
        let (mapped, configured, acked, sent) = (s.mapped(), s.configured, s.acked, s.sent);
        if !configured {
            if mapped {
                let xdg = s.xdg.unwrap_or(sid);
                c.error(xdg, 3, "a buffer was attached before the first configure");
                return;
            }
            let ver = c.ver(obj);
            if ver >= 5 {
                c.ev(obj, 3).array(&[2, 3]);
            }
            if ver >= 4 {
                c.ev(obj, 2).int(bounds.0).int(bounds.1);
            }
            c.surfaces.get_mut(&sid).unwrap().configured = true;
            self.configure_top(cid, sid, (0, 0));
            return;
        }
        let (window, hidden) = (top.window, top.hidden);
        match (mapped, window) {
            (true, None) if !hidden => {
                self.open_window(cid, sid);
                self.go_low(cid);
            }
            (false, None) if hidden => {
                c.tops.get_mut(&sid).unwrap().hidden = false;
                c.surfaces.get_mut(&sid).unwrap().configured = false;
            }
            (false, Some(_)) => {
                self.close_window(cid, sid);
                let c = self.clients.get_mut(&cid).unwrap();
                if let Some(s) = c.surfaces.get_mut(&sid) {
                    s.configured = false;
                    s.entered = false;
                }
            }
            (true, Some(win)) => {
                let (lw, lh) = s.window_size();
                let buffer = (s.iw, s.ih);
                let want = ((lw as f64 * scale).round() as i32, (lh as f64 * scale).round() as i32);
                let top = c.tops.get_mut(&sid).unwrap();
                if top.buffer != buffer {
                    top.buffer = buffer;
                    println!("wayland: client {cid} window {win} buffer {}x{} in {}x{} at scale {scale:.2}", buffer.0, buffer.1, top.px.0, top.px.1);
                }
                if acked == sent && want != top.px && top.asked != Some(want) && !top.zoomed && !top.full {
                    top.asked = Some(want);
                    syscall(WIN_STYLE, win as u64, STYLE_SIZE, want.0 as u64, want.1 as u64);
                }
            }
            _ => {}
        }
    }

    fn open_window(&mut self, cid: u32, sid: u32) {
        let scale = self.scale;
        let c = self.clients.get_mut(&cid).unwrap();
        let (lw, lh) = c.surfaces[&sid].window_size();
        let top = c.tops.get_mut(&sid).unwrap();
        let title = if !top.title.is_empty() {
            top.title.clone()
        } else if !top.app_id.is_empty() {
            pretty(&top.app_id)
        } else {
            program(c.pid)
        };
        let owner = c.pid;
        let id = syscall6(WIN_OPEN, title.as_ptr() as u64, title.len() as u64, lw.max(1) as u64, lh.max(1) as u64, 1, owner as u64);
        if id < 0 {
            println!("wayland: client {cid} could not open a window ({id})");
            let obj = top.obj;
            c.ev(obj, 1);
            return;
        }
        let id = id as u32;
        top.window = Some(id);
        top.px = ((lw as f64 * scale).round() as i32, (lh as f64 * scale).round() as i32);
        top.buffer = (0, 0);
        top.asked = None;
        top.close_at = None;
        top.damage = Some(Rect::new(0, 0, top.px.0, top.px.1));
        // The window server passes this over when it knows the program itself.
        let app = if top.app_id.is_empty() { program(owner) } else { pretty(&top.app_id) };
        if !app.is_empty() {
            syscall(WIN_TITLE, id as u64, app.as_ptr() as u64, app.len() as u64, TITLE_APP);
        }
        self.windows.insert(id, (cid, sid));
        println!("wayland: client {cid} window {id} {lw}x{lh} \"{title}\" pid {owner}");
        self.enter_outputs(cid, sid);
    }

    fn close_window(&mut self, cid: u32, sid: u32) {
        self.dismiss(cid, sid);
        let c = self.clients.get_mut(&cid).unwrap();
        let Some(top) = c.tops.get_mut(&sid) else { return };
        let Some(win) = top.window.take() else { return };
        top.activated = false;
        top.close_at = None;
        top.canvas = Vec::new();
        top.shared = None;
        syscall(WIN_CLOSE, win as u64, 0, 0, 0);
        self.windows.remove(&win);
        for s in c.surfaces.values_mut() {
            s.shown = None;
        }
        if self.focus == Some(win) {
            self.focus = None;
            self.set_kb(None);
        }
        if self.ptr.is_some_and(|p| p.0 == cid) {
            self.ptr = None;
        }
        if self.grab.is_some_and(|g| g.0 == cid && g.2 == win) {
            self.grab = None;
        }
        println!("wayland: client {cid} closed window {win}");
    }

    fn destroy_surface(&mut self, cid: u32, sid: u32) {
        let c = self.clients.get_mut(&cid).unwrap();
        let role = c.surfaces.get(&sid).map(|s| s.role);
        if role == Some(Role::Top) && c.tops.contains_key(&sid) {
            self.close_window(cid, sid);
            self.clients.get_mut(&cid).unwrap().tops.remove(&sid);
        }
        if role == Some(Role::Popup) {
            self.unmap_popup(cid, sid);
            self.clients.get_mut(&cid).unwrap().popups.remove(&sid);
        }
        self.detach_sub(cid, sid);
        let c = self.clients.get_mut(&cid).unwrap();
        if let Some(s) = c.surfaces.remove(&sid) {
            for k in s.below.iter().chain(s.above.iter()) {
                if let Some(ks) = c.surfaces.get_mut(k) {
                    ks.sub = None;
                }
            }
            for f in s.pending.frames.iter().chain(s.cached.iter().flat_map(|p| p.frames.iter())) {
                c.objs.remove(f);
            }
        }
        if self.kb == Some((cid, sid)) {
            self.kb = None;
        }
        if self.ptr == Some((cid, sid)) {
            self.ptr = None;
        }
        if self.grab.is_some_and(|g| g.0 == cid && g.1 == sid) {
            self.grab = None;
        }
        self.clients.get_mut(&cid).unwrap().destroyed(sid);
    }

    fn detach_sub(&mut self, cid: u32, sid: u32) {
        let top = self.root_top(cid, sid);
        let c = self.clients.get_mut(&cid).unwrap();
        let Some(sub) = c.surfaces.get_mut(&sid).and_then(|s| s.sub.take()) else { return };
        if let Some(p) = c.surfaces.get_mut(&sub.parent) {
            p.below.retain(|k| *k != sid);
            p.above.retain(|k| *k != sid);
        }
        let shown = c.surfaces.get_mut(&sid).and_then(|s| s.shown.take());
        if let (Some(t), Some(r)) = (top, shown) {
            self.damage(cid, t, r);
        }
    }

    fn damage(&mut self, cid: u32, top: u32, r: Rect) {
        if let Some(t) = self.clients.get_mut(&cid).and_then(|c| c.tops.get_mut(&top)) {
            t.damage = Some(t.damage.map_or(r, |d| d.union(&r)));
            self.dirty.insert((cid, top));
        }
    }

    fn seat(&mut self, cid: u32, id: u32, op: u16, r: &mut Reader) {
        let ver = self.clients[&cid].ver(id);
        let new = if op < 3 { r.uint() } else { 0 };
        match op {
            0 => self.clients.get_mut(&cid).unwrap().add(new, Iface::Pointer, ver, Data::None),
            1 => {
                let text = self.keymap.text.clone();
                let c = self.clients.get_mut(&cid).unwrap();
                c.add(new, Iface::Keyboard, ver, Data::None);
                send_keymap(c, new, &text);
                if ver >= 4 {
                    c.ev(new, 5).int(0).int(500);
                }
                if let Some((kc, ks)) = self.kb
                    && kc == cid
                {
                    let serial = self.next_serial();
                    let c = self.clients.get_mut(&cid).unwrap();
                    c.ev(new, 1).uint(serial).uint(ks).array(&[]);
                    c.ev(new, 4).uint(serial).uint(0).uint(0).uint(0).uint(0);
                }
            }
            2 => self.clients.get_mut(&cid).unwrap().add(new, Iface::Touch, ver, Data::None),
            3 => self.drop_obj(cid, id),
            _ => {}
        }
    }

    fn pointer_req(&mut self, cid: u32, id: u32, op: u16, r: &mut Reader) {
        let c = self.clients.get_mut(&cid).unwrap();
        match op {
            0 => {
                let _serial = r.uint();
                let sid = r.uint();
                if let Some(s) = c.surfaces.get_mut(&sid)
                    && s.role == Role::None
                {
                    s.role = Role::Cursor;
                }
            }
            1 => c.destroyed(id),
            _ => {}
        }
    }

    fn data_manager(&mut self, cid: u32, id: u32, op: u16, r: &mut Reader) {
        let c = self.clients.get_mut(&cid).unwrap();
        let ver = c.ver(id);
        match op {
            0 => {
                let new = r.uint();
                c.add(new, Iface::DataSource, ver, Data::Source(Vec::new()));
            }
            1 => {
                let new = r.uint();
                let _seat = r.uint();
                c.add(new, Iface::DataDevice, ver, Data::None);
                if self.kb.is_some_and(|k| k.0 == cid) {
                    self.offer(cid);
                }
            }
            2 => c.destroyed(id),
            _ => {}
        }
    }

    fn data_source(&mut self, cid: u32, id: u32, op: u16, r: &mut Reader) {
        let c = self.clients.get_mut(&cid).unwrap();
        match op {
            0 => {
                let mime = r.string().unwrap_or_default();
                if let Some(Obj { data: Data::Source(m), .. }) = c.objs.get_mut(&id) {
                    m.push(mime);
                }
            }
            1 => {
                if self.selection == Some((cid, id)) {
                    self.selection = None;
                }
                c.destroyed(id);
            }
            _ => {}
        }
    }

    fn data_device(&mut self, cid: u32, id: u32, op: u16, r: &mut Reader) {
        match op {
            0 => {
                let source = r.uint();
                let c = self.clients.get_mut(&cid).unwrap();
                if source != 0 && c.iface(source) == Some(Iface::DataSource) {
                    c.ev(source, 2);
                }
            }
            1 => {
                let source = r.uint();
                self.set_selection(cid, source);
            }
            2 => self.drop_obj(cid, id),
            _ => {}
        }
    }

    fn data_offer(&mut self, cid: u32, id: u32, op: u16, r: &mut Reader) {
        let c = self.clients.get_mut(&cid).unwrap();
        match op {
            1 => {
                let mime = r.string().unwrap_or_default();
                let Some(fd) = c.infds.pop_front() else {
                    c.error(id, 0, "receive without a file descriptor");
                    return;
                };
                let data = match c.objs.get(&id) {
                    Some(Obj { data: Data::Offer(d), .. }) if MIMES.contains(&mime.as_str()) => d.clone(),
                    _ => Rc::new(Vec::new()),
                };
                sys::nonblock(fd);
                self.writes.push(Write { fd, data, at: 0 });
                self.push_writes();
            }
            2 => c.destroyed(id),
            _ => {}
        }
    }

    fn set_selection(&mut self, cid: u32, source: u32) {
        let c = self.clients.get_mut(&cid).unwrap();
        let mimes = match c.objs.get(&source) {
            Some(Obj { data: Data::Source(m), .. }) => m.clone(),
            _ => return,
        };
        let Some(mime) = MIMES.iter().find(|m| mimes.iter().any(|x| x == *m)) else { return };
        let Some((rd, wr)) = sys::pipe() else { return };
        sys::nonblock(rd);
        c.ev(source, 1).string(mime);
        c.attach_fd(wr);
        if let Some((oc, os)) = self.selection.replace((cid, source))
            && (oc, os) != (cid, source)
            && let Some(old) = self.clients.get_mut(&oc)
            && old.iface(os) == Some(Iface::DataSource)
        {
            old.ev(os, 2);
        }
        self.reads.push(Read { fd: rd, data: Vec::new(), cid });
    }

    fn pull(&mut self, fd: i32) {
        let Some(i) = self.reads.iter().position(|r| r.fd == fd) else { return };
        let mut buf = [0u8; 8192];
        loop {
            let n = sys::read(fd, &mut buf);
            if n == sys::EAGAIN {
                return;
            }
            if n == sys::EINTR {
                continue;
            }
            if n <= 0 {
                break;
            }
            let r = &mut self.reads[i];
            if r.data.len() + n as usize <= CLIP_MAX {
                r.data.extend_from_slice(&buf[..n as usize]);
            }
        }
        let r = self.reads.remove(i);
        sys::close(r.fd);
        syscall(CLIP_SET, r.data.as_ptr() as u64, r.data.len() as u64, 0, 0);
        println!("wayland: client {} copied {} bytes to the clipboard", r.cid, r.data.len());
        if let Some(c) = self.clients.get_mut(&r.cid) {
            c.offered = Some(r.data);
        }
    }

    fn push_writes(&mut self) {
        self.writes.retain_mut(|w| {
            while w.at < w.data.len() {
                let n = sys::write(w.fd, &w.data[w.at..]);
                if n == sys::EAGAIN {
                    return true;
                }
                if n == sys::EINTR {
                    continue;
                }
                if n <= 0 {
                    break;
                }
                w.at += n as usize;
            }
            sys::close(w.fd);
            false
        });
    }

    fn offer(&mut self, cid: u32) {
        let text = clipboard();
        let c = self.clients.get_mut(&cid).unwrap();
        c.offered = Some(text.clone());
        let data = Rc::new(text);
        for (dev, ver) in c.all(Iface::DataDevice) {
            if data.is_empty() {
                c.ev(dev, 5).uint(0);
                continue;
            }
            let oid = c.alloc(Iface::DataOffer, ver, Data::Offer(data.clone()));
            c.ev(dev, 0).uint(oid);
            for m in MIMES {
                c.ev(oid, 0).string(m);
            }
            c.ev(dev, 5).uint(oid);
        }
    }

    fn subcompositor(&mut self, cid: u32, id: u32, op: u16, r: &mut Reader) {
        let c = self.clients.get_mut(&cid).unwrap();
        if op == 0 {
            c.destroyed(id);
            return;
        }
        let (new, sid, parent) = (r.uint(), r.uint(), r.uint());
        let ok = sid != parent && c.surfaces.get(&sid).is_some_and(|s| matches!(s.role, Role::None | Role::Sub) && s.sub.is_none()) && c.surfaces.contains_key(&parent);
        if !ok {
            c.error(id, 0, "bad subsurface");
            return;
        }
        c.add(new, Iface::Subsurface, 1, Data::Surface(sid));
        let s = c.surfaces.get_mut(&sid).unwrap();
        s.role = Role::Sub;
        s.sub = Some(Sub { parent, pos: (0, 0), sync: true });
        c.surfaces.get_mut(&parent).unwrap().above.push(sid);
    }

    fn subsurface(&mut self, cid: u32, id: u32, op: u16, r: &mut Reader) {
        let Some(sid) = self.clients[&cid].surface_of(id) else { return };
        if op == 0 {
            self.detach_sub(cid, sid);
            self.drop_obj(cid, id);
            return;
        }
        let top = self.root_top(cid, sid);
        let c = self.clients.get_mut(&cid).unwrap();
        let Some(parent) = c.surfaces.get(&sid).and_then(|s| s.sub.as_ref()).map(|s| s.parent) else { return };
        match op {
            1 => {
                let pos = (r.int(), r.int());
                if let Some(sub) = c.surfaces.get_mut(&sid).and_then(|s| s.sub.as_mut()) {
                    sub.pos = pos;
                }
            }
            2 | 3 => {
                let sib = r.uint();
                let p = c.surfaces.get_mut(&parent).unwrap();
                p.below.retain(|k| *k != sid);
                p.above.retain(|k| *k != sid);
                if sib == parent {
                    if op == 2 {
                        p.above.insert(0, sid);
                    } else {
                        p.below.push(sid);
                    }
                } else if let Some(i) = p.below.iter().position(|k| *k == sib) {
                    p.below.insert(if op == 2 { i + 1 } else { i }, sid);
                } else if let Some(i) = p.above.iter().position(|k| *k == sib) {
                    p.above.insert(if op == 2 { i + 1 } else { i }, sid);
                } else {
                    p.above.push(sid);
                }
            }
            4 | 5 => {
                if let Some(sub) = c.surfaces.get_mut(&sid).and_then(|s| s.sub.as_mut()) {
                    sub.sync = op == 4;
                }
                if op == 5 && !Self::synced(c, sid) {
                    let state = c.surfaces.get_mut(&sid).and_then(|s| s.cached.take());
                    if let Some(state) = state {
                        self.apply(cid, sid, state);
                    }
                }
            }
            _ => {}
        }
        if let Some(t) = top {
            self.dirty.insert((cid, t));
        }
    }

    fn wm_base(&mut self, cid: u32, id: u32, op: u16, r: &mut Reader) {
        let c = self.clients.get_mut(&cid).unwrap();
        let ver = c.ver(id);
        match op {
            0 => c.destroyed(id),
            1 => {
                let new = r.uint();
                c.add(new, Iface::Positioner, ver, Data::Positioner(Positioner::default()));
            }
            2 => {
                let new = r.uint();
                let sid = r.uint();
                let Some(s) = c.surfaces.get_mut(&sid) else {
                    c.error(id, 0, "no such surface");
                    return;
                };
                if s.xdg.is_some() || !matches!(s.role, Role::None | Role::Top | Role::Popup) {
                    c.error(id, 0, "the surface already has a role");
                    return;
                }
                s.xdg = Some(new);
                c.add(new, Iface::XdgSurface, ver, Data::Surface(sid));
            }
            3 => c.pong(r.uint()),
            _ => {}
        }
    }

    fn positioner(&mut self, cid: u32, id: u32, op: u16, r: &mut Reader) {
        let c = self.clients.get_mut(&cid).unwrap();
        if op == 0 {
            c.destroyed(id);
            return;
        }
        let Some(Obj { data: Data::Positioner(p), .. }) = c.objs.get_mut(&id) else { return };
        match op {
            1 => p.size = (r.int(), r.int()),
            2 => p.anchor_rect = Rect::new(r.int(), r.int(), r.int(), r.int()),
            3 => p.anchor = r.uint(),
            4 => p.gravity = r.uint(),
            5 => p.adjust = r.uint(),
            6 => p.offset = (r.int(), r.int()),
            _ => {}
        }
    }

    fn xdg_surface(&mut self, cid: u32, id: u32, op: u16, r: &mut Reader) {
        let c = self.clients.get_mut(&cid).unwrap();
        let Some(sid) = c.surface_of(id) else { return };
        let ver = c.ver(id);
        match op {
            0 => {
                if let Some(s) = c.surfaces.get_mut(&sid) {
                    s.xdg = None;
                }
                c.destroyed(id);
            }
            1 => {
                let new = r.uint();
                let s = c.surfaces.get_mut(&sid).unwrap();
                s.role = Role::Top;
                s.configured = false;
                c.add(new, Iface::Toplevel, ver, Data::Surface(sid));
                c.tops.insert(sid, Top::new(new));
            }
            2 => {
                let new = r.uint();
                let parent = r.uint();
                let pos = r.uint();
                let positioner = match c.objs.get(&pos) {
                    Some(Obj { data: Data::Positioner(p), .. }) => *p,
                    _ => {
                        c.error(id, 0, "no positioner");
                        return;
                    }
                };
                let psid = c.surface_of(parent).unwrap_or(0);
                let top = if c.tops.contains_key(&psid) { Some(psid) } else { c.popups.get(&psid).map(|p| p.top) };
                let s = c.surfaces.get_mut(&sid).unwrap();
                s.role = Role::Popup;
                s.configured = false;
                c.add(new, Iface::Popup, ver, Data::Surface(sid));
                c.popups.insert(sid, Popup { obj: new, parent: psid, top: top.unwrap_or(0), rect: Rect::default(), grab: false, positioner });
                if top.is_none() {
                    c.ev(new, 1);
                }
            }
            3 => {
                let g = Rect::new(r.int(), r.int(), r.int(), r.int());
                c.surfaces.get_mut(&sid).unwrap().pending.geometry = Some(g);
            }
            4 => {
                let serial = r.uint();
                c.surfaces.get_mut(&sid).unwrap().acked = serial;
            }
            _ => {}
        }
    }

    fn toplevel(&mut self, cid: u32, id: u32, op: u16, r: &mut Reader) {
        let Some(sid) = self.clients[&cid].surface_of(id) else { return };
        if op == 0 {
            self.close_window(cid, sid);
            let c = self.clients.get_mut(&cid).unwrap();
            if let Some(t) = c.tops.remove(&sid)
                && let Some(d) = t.decoration
            {
                c.objs.remove(&d);
            }
            c.destroyed(id);
            return;
        }
        let run = &self.run;
        let c = self.clients.get_mut(&cid).unwrap();
        let Some(top) = c.tops.get_mut(&sid) else { return };
        let win = top.window;
        match op {
            2 => {
                top.title = r.string().unwrap_or_default();
                if let Some(w) = win {
                    syscall(WIN_TITLE, w as u64, top.title.as_ptr() as u64, top.title.len() as u64, 0);
                }
            }
            3 => {
                top.app_id = r.string().unwrap_or_default();
                let app = pretty(&top.app_id);
                if let Some(w) = win
                    && !app.is_empty()
                {
                    syscall(WIN_TITLE, w as u64, app.as_ptr() as u64, app.len() as u64, TITLE_APP);
                }
                if !c.low && !c.low_due && low_res(run, &top.app_id) {
                    println!("wayland: client {cid} ({}) draws at low resolution", top.app_id);
                    c.low_due = true;
                }
            }
            5 => {
                if let Some(w) = win {
                    syscall(WIN_STYLE, w as u64, STYLE_MOVE, 0, 0);
                }
            }
            7 => top.max = (r.int(), r.int()),
            8 => top.min = (r.int(), r.int()),
            9 | 10 => {
                let want = op == 9;
                if let Some(w) = win
                    && top.zoomed != want
                    && !top.full
                {
                    top.zoomed = want;
                    syscall(WIN_STYLE, w as u64, STYLE_ZOOM, 0, 0);
                }
            }
            11 | 12 => {
                let want = op == 11;
                if let Some(w) = win
                    && top.full != want
                {
                    top.full = want;
                    syscall(WIN_STYLE, w as u64, if want { STYLE_FULL } else { 0 }, 0, 0);
                    if top.zoomed != want {
                        top.zoomed = want;
                        syscall(WIN_STYLE, w as u64, STYLE_ZOOM, 0, 0);
                    }
                }
            }
            _ => {}
        }
    }

    fn popup_bounds(&self, c: &Client, psid: u32, top: u32) -> Rect {
        let (ox, oy) = self.popup_origin(c, psid);
        let t = &c.tops[&top];
        let (w, h) = ((t.px.0 as f64 / self.scale) as i32, (t.px.1 as f64 / self.scale) as i32);
        Rect::new(-ox, -oy, w, h)
    }

    fn popup_origin(&self, c: &Client, sid: u32) -> (i32, i32) {
        let mut x = 0;
        let mut y = 0;
        let mut cur = sid;
        for _ in 0..32 {
            let Some(p) = c.popups.get(&cur) else { break };
            x += p.rect.x;
            y += p.rect.y;
            cur = p.parent;
        }
        (x, y)
    }

    fn popup_commit(&mut self, cid: u32, sid: u32) {
        let c = self.clients.get(&cid).unwrap();
        let Some(p) = c.popups.get(&sid) else { return };
        let (top, parent, obj) = (p.top, p.parent, p.obj);
        let open = c.tops.get(&top).is_some_and(|t| t.window.is_some());
        let s = &c.surfaces[&sid];
        let (mapped, configured) = (s.mapped(), s.configured);
        if !open {
            if !configured {
                let c = self.clients.get_mut(&cid).unwrap();
                c.surfaces.get_mut(&sid).unwrap().configured = true;
                c.ev(obj, 1);
            }
            return;
        }
        if !configured {
            let bounds = self.popup_bounds(c, parent, top);
            let rect = surface::position(&p.positioner, bounds);
            let serial = self.next_serial();
            let c = self.clients.get_mut(&cid).unwrap();
            c.popups.get_mut(&sid).unwrap().rect = rect;
            let s = c.surfaces.get_mut(&sid).unwrap();
            s.configured = true;
            s.sent = serial;
            let xdg = s.xdg.unwrap_or(0);
            c.ev(obj, 0).int(rect.x).int(rect.y).int(rect.w).int(rect.h);
            c.ev(xdg, 0).uint(serial);
            return;
        }
        let c = self.clients.get_mut(&cid).unwrap();
        let listed = c.tops[&top].popups.contains(&sid);
        if mapped && !listed {
            c.tops.get_mut(&top).unwrap().popups.push(sid);
            self.enter_outputs(cid, sid);
            if self.focus.is_some_and(|w| self.windows.get(&w) == Some(&(cid, top))) {
                self.refocus();
            }
        } else if !mapped && listed {
            self.unmap_popup(cid, sid);
            if let Some(s) = self.clients.get_mut(&cid).unwrap().surfaces.get_mut(&sid) {
                s.configured = false;
            }
        }
    }

    fn unmap_popup(&mut self, cid: u32, sid: u32) {
        let c = self.clients.get_mut(&cid).unwrap();
        let Some(top) = c.popups.get(&sid).map(|p| p.top) else { return };
        let mut gone = Vec::new();
        if let Some(t) = c.tops.get_mut(&top)
            && let Some(i) = t.popups.iter().position(|p| *p == sid)
        {
            gone = t.popups.split_off(i);
        }
        let mut damage = Rect::default();
        for g in &gone {
            if *g != sid
                && let Some(p) = c.popups.get(g)
            {
                let o = p.obj;
                c.ev(o, 1);
            }
            let mut stack = vec![*g];
            while let Some(k) = stack.pop() {
                if let Some(s) = c.surfaces.get_mut(&k) {
                    if let Some(r) = s.shown.take() {
                        damage = damage.union(&r);
                    }
                    stack.extend(s.below.iter().chain(s.above.iter()));
                }
            }
        }
        self.damage(cid, top, damage);
        if !gone.is_empty() {
            self.refocus();
        }
    }

    fn dismiss(&mut self, cid: u32, top: u32) {
        let Some(first) = self.clients.get(&cid).and_then(|c| c.tops.get(&top)).and_then(|t| t.popups.first().copied()) else { return };
        let obj = self.clients[&cid].popups.get(&first).map(|p| p.obj);
        self.unmap_popup(cid, first);
        if let Some(o) = obj {
            self.clients.get_mut(&cid).unwrap().ev(o, 1);
        }
    }

    fn popup(&mut self, cid: u32, id: u32, op: u16, r: &mut Reader) {
        let Some(sid) = self.clients[&cid].surface_of(id) else { return };
        match op {
            0 => {
                self.unmap_popup(cid, sid);
                let c = self.clients.get_mut(&cid).unwrap();
                c.popups.remove(&sid);
                c.destroyed(id);
            }
            1 => {
                if let Some(p) = self.clients.get_mut(&cid).unwrap().popups.get_mut(&sid) {
                    p.grab = true;
                }
                self.refocus();
            }
            2 => {
                let pos = r.uint();
                let token = r.uint();
                let c = self.clients.get(&cid).unwrap();
                let Some(Obj { data: Data::Positioner(positioner), .. }) = c.objs.get(&pos) else { return };
                let positioner = *positioner;
                let Some(p) = c.popups.get(&sid) else { return };
                let (parent, top) = (p.parent, p.top);
                if !c.tops.contains_key(&top) {
                    return;
                }
                let rect = surface::position(&positioner, self.popup_bounds(c, parent, top));
                let serial = self.next_serial();
                let c = self.clients.get_mut(&cid).unwrap();
                let p = c.popups.get_mut(&sid).unwrap();
                p.positioner = positioner;
                p.rect = rect;
                let ver = c.ver(id);
                if ver >= 3 {
                    c.ev(id, 2).uint(token);
                }
                c.ev(id, 0).int(rect.x).int(rect.y).int(rect.w).int(rect.h);
                if let Some(xdg) = c.surfaces.get(&sid).and_then(|s| s.xdg) {
                    c.ev(xdg, 0).uint(serial);
                }
                c.surfaces.get_mut(&sid).unwrap().sent = serial;
                self.dirty.insert((cid, top));
            }
            _ => {}
        }
    }

    fn manager(&mut self, cid: u32, id: u32, iface: Iface, op: u16, r: &mut Reader) {
        if op == 0 {
            self.drop_obj(cid, id);
            return;
        }
        let new = r.uint();
        let target = r.uint();
        let scale = self.scale_of(cid);
        let c = self.clients.get_mut(&cid).unwrap();
        match iface {
            Iface::DecoManager => {
                let Some(sid) = c.surface_of(target) else { return };
                c.add(new, Iface::Decoration, 1, Data::Surface(sid));
                if let Some(t) = c.tops.get_mut(&sid) {
                    t.decoration = Some(new);
                }
                self.decoration(cid, new, 1);
            }
            Iface::Viewporter => {
                if !c.surfaces.contains_key(&target) {
                    return;
                }
                c.add(new, Iface::Viewport, 1, Data::Surface(target));
                c.surfaces.get_mut(&target).unwrap().viewport = Some(new);
            }
            Iface::FracManager => {
                if !c.surfaces.contains_key(&target) {
                    return;
                }
                c.add(new, Iface::Fractional, 1, Data::Surface(target));
                c.surfaces.get_mut(&target).unwrap().fractional = Some(new);
                c.ev(new, 0).uint((scale * 120.0).round() as u32);
            }
            _ => {}
        }
    }

    fn decoration(&mut self, cid: u32, id: u32, op: u16) {
        if op == 0 {
            self.drop_obj(cid, id);
            return;
        }
        let c = self.clients.get_mut(&cid).unwrap();
        // 1 is client_side and 2 is server_side: the desktop draws every title bar.
        c.ev(id, 0).uint(2);
        let Some(sid) = c.surface_of(id) else { return };
        if c.surfaces.get(&sid).is_some_and(|s| s.configured)
            && let Some(cfg) = c.tops.get(&sid).map(|t| t.cfg)
        {
            self.configure_top(cid, sid, cfg);
        }
    }

    /// org_kde_kwin_server_decoration_manager: `create(id, surface)` is its only request. The
    /// decoration it makes has `release` (0) and `request_mode(mode)` (1), and whatever is asked,
    /// the answer is the `mode` event with server: the desktop draws the title bar and its buttons.
    fn kde_decoration(&mut self, cid: u32, id: u32, iface: Iface, op: u16, r: &mut Reader) {
        let c = self.clients.get_mut(&cid).unwrap();
        match (iface, op) {
            (Iface::KdeDecoManager, 0) => {
                let new = r.uint();
                let target = r.uint();
                if r.bad || !c.surfaces.contains_key(&target) {
                    return;
                }
                c.add(new, Iface::KdeDecoration, 1, Data::Surface(target));
                c.ev(new, 0).uint(KDE_SERVER);
            }
            (Iface::KdeDecoration, 0) => self.drop_obj(cid, id),
            (Iface::KdeDecoration, 1) => {
                let _asked = r.uint();
                c.ev(id, 0).uint(KDE_SERVER);
            }
            _ => {}
        }
    }

    fn viewport(&mut self, cid: u32, id: u32, op: u16, r: &mut Reader) {
        let c = self.clients.get_mut(&cid).unwrap();
        let Some(sid) = c.surface_of(id) else { return };
        let Some(s) = c.surfaces.get_mut(&sid) else {
            c.destroyed(id);
            return;
        };
        match op {
            0 => {
                s.pending.src = Some(None);
                s.pending.dst = Some(None);
                s.viewport = None;
                c.destroyed(id);
            }
            1 => {
                let v = [r.fixed(), r.fixed(), r.fixed(), r.fixed()];
                s.pending.src = Some(if v.iter().all(|x| *x == -1.0) { None } else { Some(v) });
            }
            2 => {
                let d = (r.int(), r.int());
                s.pending.dst = Some(if d == (-1, -1) { None } else { Some(d) });
            }
            _ => {}
        }
    }

    fn items(&self, c: &Client, top_sid: u32) -> Vec<Item> {
        fn tree(c: &Client, sid: u32, x: f64, y: f64, popup: bool, v: &mut Vec<Item>, depth: u32) {
            let Some(s) = c.surfaces.get(&sid) else { return };
            if !s.mapped() || depth > 16 {
                return;
            }
            let kid = |k: &u32| c.surfaces.get(k).and_then(|ks| ks.sub.as_ref()).map(|sub| (*k, sub.pos));
            for (k, pos) in s.below.iter().filter_map(kid) {
                tree(c, k, x + pos.0 as f64, y + pos.1 as f64, popup, v, depth + 1);
            }
            v.push(Item { sid, x, y, popup });
            for (k, pos) in s.above.iter().filter_map(kid) {
                tree(c, k, x + pos.0 as f64, y + pos.1 as f64, popup, v, depth + 1);
            }
        }
        let mut v = Vec::new();
        let Some(s) = c.surfaces.get(&top_sid) else { return v };
        let (gx, gy) = s.origin();
        tree(c, top_sid, -gx as f64, -gy as f64, false, &mut v, 0);
        if let Some(t) = c.tops.get(&top_sid) {
            for p in &t.popups {
                let (ox, oy) = self.popup_origin(c, *p);
                let (gx, gy) = c.surfaces.get(p).map_or((0, 0), |s| s.origin());
                tree(c, *p, (ox - gx) as f64, (oy - gy) as f64, true, &mut v, 0);
            }
        }
        v
    }

    pub fn render(&mut self) {
        let dirty: Vec<(u32, u32)> = std::mem::take(&mut self.dirty).into_iter().collect();
        for (cid, sid) in dirty {
            self.render_one(cid, sid);
        }
    }

    fn render_one(&mut self, cid: u32, top_sid: u32) {
        let scale = self.scale;
        let bg = self.bg();
        let Some(c) = self.clients.get(&cid) else { return };
        let Some(win) = c.tops.get(&top_sid).and_then(|t| t.window) else { return };
        let items = self.items(c, top_sid);
        let c = self.clients.get_mut(&cid).unwrap();
        let top = c.tops.get_mut(&top_sid).unwrap();
        let (cw, ch) = top.px;
        let mut damage = top.damage.take().unwrap_or_default();
        let mut rects = Vec::with_capacity(items.len());
        for it in &items {
            let s = c.surfaces.get_mut(&it.sid).unwrap();
            let (w, h) = s.size();
            let rect = Rect::new((it.x * scale).round() as i32, (it.y * scale).round() as i32, (w * scale).round() as i32, (h * scale).round() as i32);
            if s.shown != Some(rect) {
                damage = damage.union(&rect);
                if let Some(old) = s.shown {
                    damage = damage.union(&old);
                }
                s.shown = Some(rect);
            }
            if let Some(d) = s.dirty.take() {
                let x0 = (d.x as f64 * scale).floor() as i32;
                let y0 = (d.y as f64 * scale).floor() as i32;
                let x1 = ((d.x + d.w) as f64 * scale).ceil() as i32;
                let y1 = ((d.y + d.h) as f64 * scale).ceil() as i32;
                damage = damage.union(&Rect::new(rect.x + x0, rect.y + y0, x1 - x0, y1 - y0).intersect(&rect));
            }
            rects.push(rect);
        }
        let damage = damage.intersect(&Rect::new(0, 0, cw, ch));
        if damage.empty() || cw <= 0 || ch <= 0 {
            return;
        }
        if items.len() == 1 {
            let s = &c.surfaces[&items[0].sid];
            let r = rects[0];
            let exact = s.src.is_none() && r.w == s.iw && r.h == s.ih && r.x <= 0 && r.y <= 0 && !s.alpha;
            if exact {
                let (ox, oy) = (-r.x, -r.y);
                let (w, h) = ((s.iw - ox).min(cw), (s.ih - oy).min(ch));
                if w > 0 && h > 0 {
                    let d = damage.intersect(&Rect::new(0, 0, w, h));
                    let d = if w < cw || h < ch { Rect::new(0, 0, w, h) } else { d };
                    let top = c.tops.get_mut(&top_sid).unwrap();
                    top.canvas = Vec::new();
                    top.composed = false;
                    if !d.empty() {
                        show(top, win, &s.img[(oy * s.iw + ox) as usize..], s.iw, (w, h), (cw, ch), d);
                    }
                    return;
                }
            }
        }
        let top = c.tops.get_mut(&top_sid).unwrap();
        if !top.unshared {
            if top.shared.as_ref().is_none_or(|s| !s.fits(cw, ch)) {
                top.shared = None;
                top.shared = Shared::open(win, cw, ch);
            }
            let surfaces = &c.surfaces;
            let damage = if top.composed { damage } else { Rect::new(0, 0, cw, ch) };
            let drawn = top.shared.as_mut().is_some_and(|sh| {
                sh.render(win, (cw, ch), damage, |buf, r| {
                    draw::fill(buf, cw, ch, r, bg);
                    for (it, rect) in items.iter().zip(&rects) {
                        let s = &surfaces[&it.sid];
                        let src = Src { px: &s.img, w: s.iw, h: s.ih, area: s.area() };
                        draw::blit(buf, cw, ch, *rect, r, &src, s.alpha);
                    }
                })
            });
            top.composed = drawn;
            if drawn {
                top.canvas = Vec::new();
                return;
            }
        }
        let mut canvas = std::mem::take(&mut top.canvas);
        let damage = if canvas.len() != (cw * ch) as usize {
            canvas = vec![bg; (cw * ch) as usize];
            Rect::new(0, 0, cw, ch)
        } else {
            damage
        };
        draw::fill(&mut canvas, cw, ch, damage, bg);
        for (it, rect) in items.iter().zip(&rects) {
            let s = &c.surfaces[&it.sid];
            let src = Src { px: &s.img, w: s.iw, h: s.ih, area: s.area() };
            draw::blit(&mut canvas, cw, ch, *rect, damage, &src, s.alpha);
        }
        let top = c.tops.get_mut(&top_sid).unwrap();
        show(top, win, &canvas, cw, (cw, ch), (cw, ch), damage);
        top.canvas = canvas;
    }

    pub fn tick(&mut self, now: u64) {
        if !self.frames.is_empty() && now >= self.next_frame {
            let time = self.time();
            for (cid, cb) in std::mem::take(&mut self.frames) {
                if let Some(c) = self.clients.get_mut(&cid)
                    && c.iface(cb) == Some(Iface::Callback)
                {
                    c.ev(cb, 0).uint(time);
                    c.destroyed(cb);
                }
            }
            self.next_frame = now + FRAME_MS;
        }
        let mut late = Vec::new();
        for (cid, c) in &self.clients {
            for (sid, t) in &c.tops {
                if let (Some((_, d)), Some(win)) = (t.close_at, t.window)
                    && now >= d
                {
                    late.push((*cid, *sid, win));
                }
            }
        }
        for (cid, sid, win) in late {
            println!("wayland: client {cid} does not answer, so its window {win} is hidden");
            self.close_window(cid, sid);
            if let Some(t) = self.clients.get_mut(&cid).and_then(|c| c.tops.get_mut(&sid)) {
                t.hidden = true;
            }
        }
        self.push_writes();
    }

    pub fn resized(&mut self, win: u32, w: i32, h: i32, scale: f64) {
        if scale > 0.0 && (scale - self.scale).abs() > 0.001 {
            self.set_scale(scale);
        }
        let Some(&(cid, sid)) = self.windows.get(&win) else { return };
        let own = self.scale_of(cid);
        let c = self.clients.get_mut(&cid).unwrap();
        let client = c.surfaces[&sid].window_size();
        let fractional = c.surfaces[&sid].fractional.is_some();
        let top = c.tops.get_mut(&sid).unwrap();
        if top.asked != Some((w, h)) {
            top.asked = None;
        }
        top.px = (w, h);
        top.damage = Some(Rect::new(0, 0, w, h));
        let logical = ((w as f64 / self.scale).round() as i32, (h as f64 / self.scale).round() as i32);
        let logical = if fractional { whole_pixels(logical, own) } else { logical };
        self.dirty.insert((cid, sid));
        if logical != client && logical != top.cfg {
            self.configure_top(cid, sid, logical);
        }
    }

    fn set_scale(&mut self, scale: f64) {
        self.scale = scale;
        let (screen, low) = (self.screen, self.low_screen());
        for c in self.clients.values_mut() {
            if c.low {
                send_scale(c, low, 1.0);
            } else {
                send_scale(c, screen, scale);
            }
        }
    }

    pub fn close_request(&mut self, win: u32) {
        let Some(&(cid, sid)) = self.windows.get(&win) else {
            syscall(WIN_CLOSE, win as u64, 0, 0, 0);
            return;
        };
        let serial = self.next_serial();
        self.clients.get_mut(&cid).unwrap().ask_close(sid, serial, sys::now_ms() + CLOSE_WAIT_MS);
    }

    pub fn zoom_focused(&mut self) {
        if let Some(w) = self.focus
            && let Some(&(cid, sid)) = self.windows.get(&w)
            && let Some(t) = self.clients.get_mut(&cid).and_then(|c| c.tops.get_mut(&sid))
        {
            t.zoomed = !t.zoomed;
            syscall(WIN_STYLE, w as u64, STYLE_ZOOM, 0, 0);
        }
    }

    fn kb_target(&self, win: u32) -> Option<(u32, u32)> {
        let &(cid, sid) = self.windows.get(&win)?;
        let c = self.clients.get(&cid)?;
        let t = c.tops.get(&sid)?;
        let grabbed = t.popups.iter().rev().find(|p| c.popups.get(p).is_some_and(|p| p.grab));
        Some((cid, grabbed.copied().unwrap_or(sid)))
    }

    fn refocus(&mut self) {
        let target = self.focus.and_then(|w| self.kb_target(w));
        self.set_kb(target);
    }

    fn set_kb(&mut self, target: Option<(u32, u32)>) {
        if self.kb == target {
            return;
        }
        if let Some((cid, sid)) = self.kb.take() {
            let serial = self.next_serial();
            if let Some(c) = self.clients.get_mut(&cid)
                && c.surfaces.contains_key(&sid)
            {
                for (k, _) in c.all(Iface::Keyboard) {
                    c.ev(k, 2).uint(serial).uint(sid);
                }
            }
        }
        if let Some((cid, sid)) = target {
            self.offer(cid);
            let serial = self.next_serial();
            let c = self.clients.get_mut(&cid).unwrap();
            for (k, _) in c.all(Iface::Keyboard) {
                c.ev(k, 1).uint(serial).uint(sid).array(&[]);
                c.ev(k, 4).uint(serial).uint(0).uint(0).uint(0).uint(0);
            }
        }
        self.kb = target;
    }

    pub fn focused(&mut self, win: u32, on: bool) {
        let Some(&(cid, sid)) = self.windows.get(&win) else { return };
        if on {
            self.load_desktop();
            self.focus = Some(win);
            self.refocus();
        } else if self.focus == Some(win) {
            self.focus = None;
            self.set_kb(None);
            self.dismiss(cid, sid);
        }
        let c = self.clients.get_mut(&cid).unwrap();
        let top = c.tops.get_mut(&sid).unwrap();
        if top.activated != on {
            top.activated = on;
            let cfg = if top.cfg == (0, 0) { c.surfaces[&sid].window_size() } else { top.cfg };
            self.configure_top(cid, sid, cfg);
        }
    }

    pub fn key(&mut self, win: u32, kind: u32, held: u32, ch: u32) {
        if self.focus != Some(win) {
            self.focus = Some(win);
            self.refocus();
        }
        let Some((cid, sid)) = self.kb else { return };
        let mut got = self.keymap.translate(kind, held, ch);
        if got.is_none() && kind == 0 {
            self.load_desktop();
            got = self.keymap.translate(kind, held, ch);
        }
        let Some((code, mods)) = got else { return };
        let now = clipboard();
        if self.clients.get(&cid).is_some_and(|c| c.offered.as_ref() != Some(&now)) {
            self.offer(cid);
        }
        let time = self.time();
        let serial = self.next_serial();
        let c = self.clients.get_mut(&cid).unwrap();
        if !c.surfaces.contains_key(&sid) {
            return;
        }
        let shift_lock = 0;
        for (k, _) in c.all(Iface::Keyboard) {
            if mods != 0 {
                c.ev(k, 4).uint(serial).uint(mods).uint(0).uint(shift_lock).uint(0);
            }
            c.ev(k, 3).uint(serial).uint(time).uint(code).uint(1);
            c.ev(k, 3).uint(serial).uint(time).uint(code).uint(0);
            if mods != 0 {
                c.ev(k, 4).uint(serial).uint(0).uint(0).uint(0).uint(0);
            }
        }
    }

    fn hit(&self, cid: u32, top: u32, x: f64, y: f64) -> Option<(u32, f64, f64, bool)> {
        let c = self.clients.get(&cid)?;
        let items = self.items(c, top);
        items.iter().rev().find(|it| c.surfaces[&it.sid].accepts(x - it.x, y - it.y)).map(|it| (it.sid, it.x, it.y, it.popup))
    }

    fn origin_of(&self, cid: u32, top: u32, sid: u32) -> Option<(f64, f64)> {
        let c = self.clients.get(&cid)?;
        self.items(c, top).iter().find(|it| it.sid == sid).map(|it| (it.x, it.y))
    }

    fn pointer_events(&mut self, cid: u32, f: impl Fn(&mut Client, u32, u32)) {
        if let Some(c) = self.clients.get_mut(&cid) {
            for (p, ver) in c.all(Iface::Pointer) {
                f(c, p, ver);
                if ver >= 5 {
                    c.ev(p, 5);
                }
            }
        }
    }

    pub fn motion(&mut self, win: u32, px: i32, py: i32) -> Option<(u32, u32, bool)> {
        let &(cid, top) = self.windows.get(&win)?;
        let (x, y) = (px as f64 / self.scale, py as f64 / self.scale);
        let target = match self.grab {
            Some((gc, gs, gw)) if gw == win => self.origin_of(gc, top, gs).map(|(ox, oy)| (gs, ox, oy, false)),
            _ => self.hit(cid, top, x, y),
        };
        let time = self.time();
        let now = target.map(|t| (cid, t.0));
        if now != self.ptr {
            if let Some((oc, os)) = self.ptr.take() {
                let serial = self.next_serial();
                self.pointer_events(oc, |c, p, _| {
                    if c.surfaces.contains_key(&os) {
                        c.ev(p, 1).uint(serial).uint(os);
                    }
                });
            }
            if let Some((sid, ox, oy, _)) = target {
                let serial = self.next_serial();
                self.pointer_events(cid, |c, p, _| {
                    c.ev(p, 0).uint(serial).uint(sid).fixed(x - ox).fixed(y - oy);
                });
            }
            self.ptr = now;
        } else if let Some((_, ox, oy, _)) = target {
            self.pointer_events(cid, |c, p, _| {
                c.ev(p, 2).uint(time).fixed(x - ox).fixed(y - oy);
            });
        }
        target.map(|t| (cid, t.0, t.3))
    }

    pub fn button(&mut self, win: u32, px: i32, py: i32, button: u8, down: bool) {
        let hit = self.motion(win, px, py);
        let Some(&(cid, top)) = self.windows.get(&win) else { return };
        if down {
            let has_grab = self.clients.get(&cid).and_then(|c| c.tops.get(&top)).is_some_and(|t| t.popups.iter().any(|p| self.clients[&cid].popups.get(p).is_some_and(|p| p.grab)));
            if has_grab && !hit.is_some_and(|h| h.2) {
                self.dismiss(cid, top);
                return;
            }
        }
        let Some((_, sid, _)) = hit else { return };
        if down {
            self.grab = Some((cid, sid, win));
        } else {
            self.grab = None;
        }
        let code = if button == 2 { BTN_RIGHT } else { BTN_LEFT };
        let serial = self.next_serial();
        let time = self.time();
        self.pointer_events(cid, |c, p, _| {
            c.ev(p, 3).uint(serial).uint(time).uint(code).uint(u32::from(down));
        });
    }

    pub fn wheel(&mut self, win: u32, px: i32, py: i32, dy: i32) {
        let Some((cid, _, _)) = self.motion(win, px, py) else { return };
        let time = self.time();
        self.pointer_events(cid, |c, p, ver| {
            if ver >= 5 {
                c.ev(p, 6).uint(0);
            }
            if ver >= 8 {
                c.ev(p, 9).uint(0).int(-dy * 120);
            } else if ver >= 5 {
                c.ev(p, 8).uint(0).int(-dy);
            }
            c.ev(p, 4).uint(time).uint(0).fixed(-dy as f64 * 10.0);
        });
    }
}

fn send_keymap(c: &mut Client, id: u32, text: &str) {
    let mut data = text.as_bytes().to_vec();
    data.push(0);
    if let Some(fd) = sys::memfd("keymap", &data) {
        c.ev(id, 0).uint(1).uint(data.len() as u32);
        c.attach_fd(fd);
    }
}

fn whole_pixels((w, h): (i32, i32), scale: f64) -> (i32, i32) {
    let n = ((scale * 120.0).round() as i32).max(1);
    let (mut a, mut b) = (n, 120);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    let step = 120 / a;
    let snap = |v: i32| if v > step { v - v % step } else { v };
    (snap(w), snap(h))
}

fn send_scale(c: &mut Client, screen: (i32, i32), scale: f64) {
    let whole = (scale.round() as i32).max(1);
    for (out, ver) in c.all(Iface::Output) {
        send_output(c, out, ver, screen, whole);
    }
    for (f, _) in c.all(Iface::Fractional) {
        c.ev(f, 0).uint((scale * 120.0).round() as u32);
    }
    for (s, ver) in c.all(Iface::Surface) {
        if ver >= 6 {
            c.ev(s, 2).int(whole);
        }
    }
}

const LOW: &str = "wayland-low";
const SEEN: &str = "wayland-seen";

fn low_res(run: &str, app_id: &str) -> bool {
    if run.is_empty() || app_id.is_empty() || app_id.len() > 200 || app_id.contains(['\n', '\r']) {
        return false;
    }
    let seen = format!("{run}/{SEEN}");
    if !std::fs::read_to_string(&seen).unwrap_or_default().lines().any(|l| l == app_id) {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&seen) {
            let _ = writeln!(f, "{app_id}");
        }
    }
    std::fs::read_to_string(format!("{run}/{LOW}")).unwrap_or_default().lines().any(|l| l == app_id)
}

fn send_output(c: &mut Client, id: u32, ver: u32, (w, h): (i32, i32), scale: i32) {
    c.ev(id, 0).int(0).int(0).int(w * 254 / 960).int(h * 254 / 960).int(0).string("Bramble").string("Display").int(0);
    c.ev(id, 1).uint(3).int(w).int(h).int(60000);
    if ver >= 2 {
        c.ev(id, 3).int(scale);
    }
    if ver >= 4 {
        c.ev(id, 4).string("BRAMBLE-1");
        c.ev(id, 5).string("Bramble display");
    }
    if ver >= 2 {
        c.ev(id, 2);
    }
}

#[cfg(test)]
mod tests {
    use super::{pretty, whole_pixels};

    #[test]
    fn app_names() {
        assert_eq!(pretty("org.codeberg.dnkl.foot"), "Foot");
        assert_eq!(pretty("testsprite2"), "Testsprite2");
        assert_eq!(pretty("testdraw2.app"), "Testdraw2");
        assert_eq!(pretty(""), "");
    }

    #[test]
    fn fractional_sizes() {
        assert_eq!(whole_pixels((1023, 813), 1.25), (1020, 812));
        assert_eq!(whole_pixels((1023, 813), 1.5), (1022, 812));
        assert_eq!(whole_pixels((1023, 813), 2.0), (1023, 813));
        assert_eq!(whole_pixels((3, 2), 1.25), (3, 2));
    }
}
