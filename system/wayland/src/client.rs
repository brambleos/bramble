use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use crate::draw::Rect;
use crate::surface::{Popup, Surface, Top};
use crate::sys;
use crate::wire::Writer;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Iface {
    Display,
    Registry,
    Callback,
    Compositor,
    Subcompositor,
    Shm,
    Pool,
    Buffer,
    Surface,
    Region,
    Subsurface,
    Output,
    Seat,
    Pointer,
    Keyboard,
    Touch,
    DataManager,
    DataDevice,
    DataSource,
    DataOffer,
    WmBase,
    Positioner,
    XdgSurface,
    Toplevel,
    Popup,
    DecoManager,
    Decoration,
    Viewporter,
    Viewport,
    FracManager,
    Fractional,
    KdeDecoManager,
    KdeDecoration,
}

pub const GLOBALS: [(Iface, &str, u32); 11] = [
    (Iface::Compositor, "wl_compositor", 6),
    (Iface::Subcompositor, "wl_subcompositor", 1),
    (Iface::Shm, "wl_shm", 1),
    (Iface::Output, "wl_output", 4),
    (Iface::Seat, "wl_seat", 8),
    (Iface::DataManager, "wl_data_device_manager", 3),
    (Iface::WmBase, "xdg_wm_base", 5),
    (Iface::DecoManager, "zxdg_decoration_manager_v1", 1),
    (Iface::Viewporter, "wp_viewporter", 1),
    (Iface::FracManager, "wp_fractional_scale_manager_v1", 1),
    // The older server-decoration protocol: GTK 3 does not ask zxdg_decoration_manager_v1, it asks
    // this one, and without it draws a title bar of its own under the desktop's.
    (Iface::KdeDecoManager, "org_kde_kwin_server_decoration_manager", 1),
];

pub struct Pool {
    pub fd: i32,
    pub ptr: Cell<*mut u8>,
    pub size: Cell<usize>,
}

impl Pool {
    pub fn new(fd: i32, size: usize) -> Option<Pool> {
        let ptr = sys::map(fd, size)?;
        Some(Pool { fd, ptr: Cell::new(ptr), size: Cell::new(size) })
    }

    pub fn resize(&self, size: usize) -> bool {
        if size <= self.size.get() {
            return true;
        }
        let Some(ptr) = sys::map(self.fd, size) else { return false };
        sys::unmap(self.ptr.get(), self.size.get());
        self.ptr.set(ptr);
        self.size.set(size);
        true
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        sys::unmap(self.ptr.get(), self.size.get());
        sys::close(self.fd);
    }
}

pub struct Buffer {
    pub pool: Rc<Pool>,
    pub offset: usize,
    pub w: i32,
    pub h: i32,
    pub stride: i32,
    pub alpha: bool,
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Positioner {
    pub size: (i32, i32),
    pub anchor_rect: Rect,
    pub anchor: u32,
    pub gravity: u32,
    pub adjust: u32,
    pub offset: (i32, i32),
}

pub enum Data {
    None,
    Pool(Rc<Pool>),
    Buffer(Buffer),
    Region(Vec<(bool, Rect)>),
    Surface(u32),
    Source(Vec<String>),
    Offer(Rc<Vec<u8>>),
    Positioner(Positioner),
}

pub struct Obj {
    pub iface: Iface,
    pub ver: u32,
    pub data: Data,
}

pub struct Client {
    pub fd: i32,
    /// The pid that connected this socket, as the kernel saw it. A window this client maps
    /// belongs to the program that pid runs in (`bridge.rs` `open_window`, `relay.rs` `open_for`).
    pub pid: u32,
    pub inb: Vec<u8>,
    pub infds: VecDeque<i32>,
    pub outb: Vec<u8>,
    pub outfds: Vec<i32>,
    pub objs: HashMap<u32, Obj>,
    pub surfaces: HashMap<u32, Surface>,
    pub tops: HashMap<u32, Top>,
    pub popups: HashMap<u32, Popup>,
    pub dead: bool,
    pub next_id: u32,
    pub offered: Option<Vec<u8>>,
    pub low: bool,
    pub low_due: bool,
}

impl Client {
    pub fn new(fd: i32, pid: u32) -> Client {
        Client {
            fd,
            pid,
            inb: Vec::new(),
            infds: VecDeque::new(),
            outb: Vec::new(),
            outfds: Vec::new(),
            objs: HashMap::new(),
            surfaces: HashMap::new(),
            tops: HashMap::new(),
            popups: HashMap::new(),
            dead: false,
            next_id: 0xff00_0000,
            offered: None,
            low: false,
            low_due: false,
        }
    }

    pub fn ev(&mut self, id: u32, op: u16) -> Writer<'_> {
        Writer::begin(&mut self.outb, id, op)
    }

    pub fn add(&mut self, id: u32, iface: Iface, ver: u32, data: Data) {
        self.objs.insert(id, Obj { iface, ver, data });
    }

    pub fn alloc(&mut self, iface: Iface, ver: u32, data: Data) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        self.add(id, iface, ver, data);
        id
    }

    pub fn iface(&self, id: u32) -> Option<Iface> {
        self.objs.get(&id).map(|o| o.iface)
    }

    pub fn ver(&self, id: u32) -> u32 {
        self.objs.get(&id).map_or(1, |o| o.ver)
    }

    pub fn surface_of(&self, id: u32) -> Option<u32> {
        match self.objs.get(&id)?.data {
            Data::Surface(s) => Some(s),
            _ => None,
        }
    }

    pub fn all(&self, iface: Iface) -> Vec<(u32, u32)> {
        let mut v: Vec<(u32, u32)> = self.objs.iter().filter(|(_, o)| o.iface == iface).map(|(id, o)| (*id, o.ver)).collect();
        v.sort_unstable();
        v
    }

    pub fn destroyed(&mut self, id: u32) {
        self.objs.remove(&id);
        if id < 0xff00_0000 {
            Writer::begin(&mut self.outb, 1, 1).uint(id);
        }
    }

    /// Asks for a window to be closed, with a ping to learn whether the client is alive. While that ping
    /// is unanswered, asking again changes nothing.
    pub fn ask_close(&mut self, sid: u32, serial: u32, until: u64) {
        let shell = self.objs.iter().find(|(_, o)| o.iface == Iface::WmBase).map(|(id, _)| *id);
        let Some(top) = self.tops.get_mut(&sid) else { return };
        if top.close_at.is_some() {
            return;
        }
        top.close_at = shell.map(|_| (serial, until));
        let obj = top.obj;
        self.ev(obj, 1);
        if let Some(id) = shell {
            self.ev(id, 0).uint(serial);
        }
    }

    pub fn pong(&mut self, serial: u32) {
        for t in self.tops.values_mut().filter(|t| t.close_at.is_some_and(|(s, _)| s == serial)) {
            t.close_at = None;
        }
    }

    pub fn error(&mut self, id: u32, code: u32, msg: &str) {
        println!("wayland: client {} error on object {id}: {msg}", self.fd);
        Writer::begin(&mut self.outb, 1, 0).uint(id).uint(code).string(msg);
        self.dead = true;
    }

    pub fn attach_fd(&mut self, fd: i32) {
        self.outfds.push(fd);
    }

    pub fn flush(&mut self) -> bool {
        while !self.outb.is_empty() {
            let take = self.outfds.len().min(sys::FDS_MAX);
            let n = sys::send(self.fd, &self.outb, &self.outfds[..take]);
            if n == sys::EAGAIN || n == sys::EINTR {
                return false;
            }
            if n <= 0 {
                self.outb.clear();
                self.dead = true;
                break;
            }
            for fd in self.outfds.drain(..take) {
                sys::close(fd);
            }
            self.outb.drain(..n as usize);
        }
        true
    }

    pub fn fill(&mut self) -> bool {
        let mut buf = [0u8; 16384];
        loop {
            let mut fds = Vec::new();
            let n = sys::recv(self.fd, &mut buf, &mut fds);
            self.infds.extend(fds);
            if n == sys::EAGAIN {
                return true;
            }
            if n == sys::EINTR {
                continue;
            }
            if n <= 0 {
                return false;
            }
            self.inb.extend_from_slice(&buf[..n as usize]);
            if (n as usize) < buf.len() {
                return true;
            }
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        for fd in self.infds.drain(..).chain(self.outfds.drain(..)) {
            sys::close(fd);
        }
        sys::close(self.fd);
    }
}

#[cfg(test)]
mod tests {
    use super::{Client, Data, Iface};
    use crate::surface::Top;

    fn client() -> Client {
        let mut c = Client::new(-1, 0);
        c.add(5, Iface::WmBase, 5, Data::None);
        c.tops.insert(9, Top::new(8));
        c
    }

    #[test]
    fn a_close_asks_and_pings() {
        let mut c = client();
        c.ask_close(9, 77, 1000);
        assert_eq!(c.tops[&9].close_at, Some((77, 1000)));
        let want: Vec<u8> = [8u32, 8 << 16 | 1, 5, 12 << 16, 77].iter().flat_map(|w| w.to_le_bytes()).collect();
        assert_eq!(c.outb, want);
        c.ask_close(9, 78, 2000);
        assert_eq!((c.outb.len(), c.tops[&9].close_at), (want.len(), Some((77, 1000))));
    }

    #[test]
    fn a_client_that_answers_may_keep_its_window() {
        let mut c = client();
        c.ask_close(9, 77, 1000);
        c.pong(76);
        assert!(c.tops[&9].close_at.is_some());
        c.pong(77);
        assert!(c.tops[&9].close_at.is_none());
        c.ask_close(9, 78, 2000);
        assert_eq!(c.tops[&9].close_at, Some((78, 2000)));
    }

    #[test]
    fn without_a_shell_object_nothing_is_watched() {
        let mut c = client();
        c.objs.remove(&5);
        c.ask_close(9, 77, 1000);
        assert_eq!((c.tops[&9].close_at, c.outb.len()), (None, 8));
    }
}
