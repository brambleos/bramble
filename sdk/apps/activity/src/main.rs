use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::time::Instant;

use bramble_draw::ui::mem_size;
use bramble_gui::sys::syscall;
use bramble_gui::ui::{self, Fonts, Rect, circle, line, rounded, text_width};
use bramble_gui::window::{ALT, CMD, Event, Key, Menu, MenuItem, SEAMLESS, Window};
use bramble_gui::{Face, Screen, rgb};

const HISTORY: usize = 90;
const TABS: [&str; 4] = ["CPU", "Memory", "Disk", "Network"];
const SYSTEM: u32 = rgb(235, 72, 66);
const USER: u32 = rgb(48, 128, 255);
const GREEN: u32 = rgb(52, 199, 89);
const AMBER: u32 = rgb(255, 176, 32);
const PURPLE: u32 = rgb(175, 82, 222);
const WHITE: u32 = 0xFFFF_FFFF;
const SAMPLE_MS: u128 = 1000;
#[cfg(target_arch = "aarch64")]
const SYS_KILL: u64 = 129;
#[cfg(target_arch = "x86_64")]
const SYS_KILL: u64 = 62;
#[cfg(target_arch = "aarch64")]
const SYS_STATFS: u64 = 43;
#[cfg(target_arch = "x86_64")]
const SYS_STATFS: u64 = 137;
const QUIT: u32 = 1000;
const FORCE: u32 = 1001;

struct Pal {
    window: u32,
    content: u32,
    toolbar_off: u32,
    divider: u32,
    text: u32,
    dim: u32,
    faint: u32,
    stripe: u32,
    border: u32,
    pick_off: u32,
    track: u32,
}

const LIGHT_PAL: Pal = Pal {
    window: rgb(246, 246, 247),
    content: rgb(255, 255, 255),
    toolbar_off: rgb(250, 250, 250),
    divider: rgb(214, 214, 218),
    text: rgb(29, 29, 31),
    dim: rgb(134, 134, 139),
    faint: rgb(176, 176, 182),
    stripe: rgb(244, 245, 247),
    border: 0x2800_0000,
    pick_off: rgb(208, 208, 212),
    track: rgb(218, 218, 222),
};

const DARK_PAL: Pal = Pal {
    window: rgb(40, 40, 43),
    content: rgb(30, 30, 32),
    toolbar_off: rgb(36, 36, 38),
    divider: rgb(58, 58, 62),
    text: rgb(236, 236, 238),
    dim: rgb(152, 152, 158),
    faint: rgb(96, 96, 102),
    stripe: rgb(37, 37, 40),
    border: 0x30FF_FFFF,
    pick_off: rgb(76, 76, 80),
    track: rgb(78, 78, 84),
};

fn pal() -> &'static Pal {
    if ui::dark() { &DARK_PAL } else { &LIGHT_PAL }
}

struct Columns {
    names: &'static [&'static str],
    widths: &'static [i32],
    text: &'static [usize],
}

impl Columns {
    fn left(&self, i: usize) -> bool {
        i == 0 || self.text.contains(&i)
    }
}

const CPU_COLS: Columns = Columns { names: &["Process Name", "% CPU", "CPU Time", "Kind", "PID", "User"], widths: &[34, 12, 15, 13, 11, 15], text: &[3, 5] };
const MEM_COLS: Columns = Columns { names: &["Process Name", "Memory", "State", "Kind", "PID", "User"], widths: &[34, 15, 12, 13, 11, 15], text: &[2, 3, 5] };
const DISK_COLS: Columns = Columns { names: &["Volume", "Kind", "Capacity", "Used", "Free", "Where"], widths: &[26, 13, 14, 14, 14, 19], text: &[1, 5] };
const NET_COLS: Columns = Columns { names: &["Interface", "Address", "Sent", "Received", "Packets Out", "Packets In"], widths: &[16, 22, 15, 15, 16, 16], text: &[1] };

#[derive(Clone)]
struct Row {
    pid: u32,
    name: String,
    user: String,
    cpu: u64,
    time: u64,
    mem: u64,
    state: char,
    kind: String,
}

struct Volume {
    name: String,
    kind: String,
    path: String,
    total: u64,
    free: u64,
}

struct Link {
    name: String,
    addr: String,
    rx: u64,
    tx: u64,
    rxp: u64,
    txp: u64,
}

#[derive(Default)]
struct Memory {
    total: u64,
    used: u64,
    files: u64,
    free: u64,
    kernel: u64,
    heap: u64,
}

struct Layout {
    tabs: [Rect; 4],
    quit: Rect,
    search: Rect,
    header: Rect,
    table: Rect,
    panel: Rect,
    row_h: i32,
}

struct Monitor {
    tab: usize,
    sort: [(usize, bool); 4],
    sel: Option<u32>,
    sel_line: Option<usize>,
    scroll: i32,
    query: String,
    searching: bool,
    active: bool,
    rows: Vec<Row>,
    last_ns: BTreeMap<u32, u64>,
    last: Instant,
    cpu_prev: (u64, u64, u64),
    cores_prev: Vec<(u64, u64)>,
    cores_now: Vec<u64>,
    user_now: u64,
    sys_now: u64,
    user_hist: VecDeque<u64>,
    sys_hist: VecDeque<u64>,
    mem_hist: VecDeque<u64>,
    rx_hist: VecDeque<u64>,
    tx_hist: VecDeque<u64>,
    last_net: Option<(u64, u64)>,
    mem: Memory,
    vols: Vec<Volume>,
    links: Vec<Link>,
    up: u64,
}

fn read(path: &str) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|l| l.strip_prefix(key).and_then(|r| r.strip_prefix(':')).map(str::trim))
}

fn kb(text: &str, key: &str) -> u64 {
    field(text, key).and_then(|v| v.split_whitespace().next()).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) * 1024
}

fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('\\') {
        out.push_str(&rest[..i]);
        match rest.get(i + 1..i + 4).and_then(|o| u8::from_str_radix(o, 8).ok()) {
            Some(b) => {
                out.push(b as char);
                rest = &rest[i + 4..];
            }
            None => {
                out.push('\\');
                rest = &rest[i + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn statfs(path: &str) -> (u64, u64) {
    let mut c = path.as_bytes().to_vec();
    c.push(0);
    let mut buf = [0u8; 120];
    if syscall(SYS_STATFS, c.as_ptr() as u64, buf.as_mut_ptr() as u64, 0, 0) != 0 {
        return (0, 0);
    }
    let at = |o: usize| u64::from_le_bytes(buf[o..o + 8].try_into().unwrap_or([0; 8]));
    (at(16) * at(8), at(24) * at(8))
}

fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f32;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    if u == 0 { format!("{bytes} bytes") } else { format!("{v:.1} {}", UNITS[u]) }
}

/// Memory, in powers of two, the way macOS writes it ("2 GB", "79.8 MB").
/// Disks and network counters use `human`, which counts in powers of ten.
fn rate(bytes: u64) -> String {
    format!("{}/s", human(bytes))
}

fn time_text(cs: u64) -> String {
    let (h, m, s, c) = (cs / 360_000, cs / 6000 % 60, cs / 100 % 60, cs % 100);
    if h > 0 { format!("{h}:{m:02}:{s:02}.{c:02}") } else { format!("{m}:{s:02}.{c:02}") }
}

fn state_text(c: char) -> &'static str {
    match c {
        'R' => "Running",
        'T' => "Stopped",
        'Z' => "Exiting",
        _ => "Sleeping",
    }
}

fn per_cent(per_mille: u64) -> String {
    format!("{}.{}", per_mille / 10, per_mille % 10)
}

fn uptime(s: u64) -> String {
    let (d, h, m) = (s / 86_400, s / 3600 % 24, s / 60 % 60);
    match (d, h) {
        (0, 0) => format!("{m} min"),
        (0, _) => format!("{h} h {m} min"),
        _ => format!("{d} d {h} h"),
    }
}

fn push(q: &mut VecDeque<u64>, v: u64) {
    if q.len() >= HISTORY {
        q.pop_front();
    }
    q.push_back(v);
}

fn cpu_line(l: &str) -> Option<(u64, u64, u64)> {
    let v: Vec<u64> = l.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
    (v.len() >= 4).then(|| (v[0] + v[1], v[2], v[3]))
}

fn processes() -> Vec<(Row, u64)> {
    let Ok(dir) = fs::read_dir("/proc") else { return Vec::new() };
    let mut out = Vec::new();
    for e in dir.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        let status = read(&format!("/proc/{pid}/status"));
        if status.is_empty() {
            continue;
        }
        let ns = read(&format!("/proc/{pid}/schedstat")).split_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0u64);
        let row = Row {
            pid,
            name: field(&status, "Name").unwrap_or("?").to_string(),
            user: field(&status, "User").unwrap_or("?").to_string(),
            cpu: 0,
            time: ns / 10_000_000,
            mem: kb(&status, "VmRSS"),
            state: field(&status, "State").and_then(|s| s.chars().next()).unwrap_or('S'),
            kind: field(&status, "Kind").unwrap_or("Program").to_string(),
        };
        out.push((row, ns));
    }
    out
}

impl Monitor {
    fn new() -> Self {
        let mut m = Monitor {
            tab: 0,
            sort: [(1, true), (1, true), (2, true), (3, true)],
            sel: None,
            sel_line: None,
            scroll: 0,
            query: String::new(),
            searching: false,
            active: true,
            rows: Vec::new(),
            last_ns: BTreeMap::new(),
            last: Instant::now(),
            cpu_prev: (0, 0, 0),
            cores_prev: Vec::new(),
            cores_now: Vec::new(),
            user_now: 0,
            sys_now: 0,
            user_hist: VecDeque::new(),
            sys_hist: VecDeque::new(),
            mem_hist: VecDeque::new(),
            rx_hist: VecDeque::new(),
            tx_hist: VecDeque::new(),
            last_net: None,
            mem: Memory::default(),
            vols: Vec::new(),
            links: Vec::new(),
            up: 0,
        };
        m.take(false);
        m
    }

    fn take(&mut self, keep: bool) {
        let now = Instant::now();
        let span = now.duration_since(self.last).as_nanos().max(1) as u64;
        self.last = now;
        let list = processes();
        self.rows = list
            .iter()
            .map(|(r, ns)| {
                let d = ns.saturating_sub(self.last_ns.get(&r.pid).copied().unwrap_or(*ns));
                Row { cpu: (d.saturating_mul(1000) / span).min(1000), ..r.clone() }
            })
            .collect();
        self.last_ns = list.iter().map(|(r, ns)| (r.pid, *ns)).collect();
        let stat = read("/proc/stat");
        let mut cores = Vec::new();
        for l in stat.lines() {
            if l.starts_with("cpu ") {
                if let Some((u, s, i)) = cpu_line(l) {
                    let (pu, ps, pi) = self.cpu_prev;
                    let (du, ds, di) = (u.saturating_sub(pu), s.saturating_sub(ps), i.saturating_sub(pi));
                    let total = (du + ds + di).max(1);
                    self.user_now = (du * 1000 / total).min(1000);
                    self.sys_now = (ds * 1000 / total).min(1000 - self.user_now);
                    self.cpu_prev = (u, s, i);
                }
            } else if l.starts_with("cpu")
                && let Some((u, s, i)) = cpu_line(l)
            {
                cores.push((u + s, u + s + i));
            }
        }
        self.cores_now = cores
            .iter()
            .enumerate()
            .map(|(i, &(b, t))| {
                let (pb, pt) = self.cores_prev.get(i).copied().unwrap_or((b, t));
                (b.saturating_sub(pb) * 1000 / t.saturating_sub(pt).max(1)).min(1000)
            })
            .collect();
        self.cores_prev = cores;
        let info = read("/proc/meminfo");
        let total = kb(&info, "MemTotal");
        let (free, files) = (kb(&info, "MemFree"), kb(&info, "Cached"));
        self.mem = Memory { total, used: total.saturating_sub(free + files), files, free, kernel: kb(&info, "KernelImage"), heap: kb(&info, "KernelHeap") };
        self.up = read("/proc/uptime").split(['.', ' ']).next().and_then(|v| v.parse().ok()).unwrap_or(0);
        self.vols = read("/proc/mounts")
            .lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split_whitespace().collect();
                let path = unescape(f.get(1)?);
                let label = f.get(3)?.split(',').find_map(|o| o.strip_prefix("label=")).map(unescape);
                let name = label.unwrap_or_else(|| path.rsplit('/').next().unwrap_or("").to_string());
                let (total, free) = statfs(&path);
                Some(Volume { name, kind: unescape(f.get(2)?), path, total, free })
            })
            .collect();
        let addrs = read("/proc/net/if_inet");
        self.links = read("/proc/net/dev")
            .lines()
            .skip(2)
            .filter_map(|l| {
                let (name, rest) = l.split_once(':')?;
                let v: Vec<u64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
                let name = name.trim().to_string();
                let addr = addrs.lines().find_map(|a| a.strip_prefix(name.as_str()).and_then(|r| r.strip_prefix(' '))).unwrap_or("—").to_string();
                Some(Link { addr, rx: *v.first()?, rxp: *v.get(1)?, tx: *v.get(8)?, txp: *v.get(9)?, name })
            })
            .collect();
        if !keep {
            return;
        }
        push(&mut self.user_hist, self.user_now);
        push(&mut self.sys_hist, self.sys_now);
        push(&mut self.mem_hist, self.mem.used * 1000 / self.mem.total.max(1));
        let (rx, tx) = self.links.iter().fold((0, 0), |a, l| (a.0 + l.rx, a.1 + l.tx));
        let secs = (span / 1000).max(1);
        if let Some((r0, t0)) = self.last_net {
            push(&mut self.rx_hist, rx.saturating_sub(r0) * 1_000_000 / secs);
            push(&mut self.tx_hist, tx.saturating_sub(t0) * 1_000_000 / secs);
        }
        self.last_net = Some((rx, tx));
    }

    fn layout(&self, win: &Window) -> Layout {
        let (w, h) = (win.screen.w, win.screen.h);
        let p = |v: f32| win.px(v);
        let bar = p(40.0);
        let tw = p(76.0);
        let tx = (w - tw * 4) / 2;
        let ty = (bar - p(24.0)) / 2;
        let tabs = core::array::from_fn(|i| Rect::new(tx + tw * i as i32, ty, tw, p(24.0)));
        let quit = Rect::new(p(14.0), ty, p(28.0), p(24.0));
        let sw = p(150.0).min(w / 4);
        let search = Rect::new(w - p(14.0) - sw, ty, sw, p(24.0));
        let panel_h = p(124.0).min(h / 3);
        let row_h = p(22.0);
        let header = Rect::new(0, bar, w, row_h);
        let table = Rect::new(0, bar + row_h, w, (h - panel_h - bar - row_h).max(0));
        let panel = Rect::new(0, h - panel_h, w, panel_h);
        Layout { tabs, quit, search, header, table, panel, row_h }
    }

    fn columns(&self) -> &'static Columns {
        [&CPU_COLS, &MEM_COLS, &DISK_COLS, &NET_COLS][self.tab]
    }

    fn col_x(&self, w: i32) -> Vec<(i32, i32)> {
        let cols = self.columns();
        let total: i32 = cols.widths.iter().sum();
        let mut x = 0;
        cols.widths
            .iter()
            .map(|&cw| {
                let width = w * cw / total;
                let r = (x, width);
                x += width;
                r
            })
            .collect()
    }

    fn visible(&self) -> Vec<Row> {
        let q = self.query.trim().to_lowercase();
        let mut rows: Vec<Row> = self.rows.iter().filter(|r| q.is_empty() || r.name.to_lowercase().contains(&q) || r.pid.to_string() == q).cloned().collect();
        let (col, desc) = self.sort[self.tab];
        rows.sort_by(|a, b| {
            let o = match (self.tab, col) {
                (_, 0) => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                (0, 1) => a.cpu.cmp(&b.cpu).then(a.time.cmp(&b.time)),
                (0, 2) => a.time.cmp(&b.time),
                (1, 1) => a.mem.cmp(&b.mem),
                (1, 2) => a.state.cmp(&b.state),
                (_, 3) => a.kind.cmp(&b.kind),
                (_, 4) => a.pid.cmp(&b.pid),
                (_, 5) => a.user.cmp(&b.user),
                _ => a.pid.cmp(&b.pid),
            };
            if desc { o.reverse() } else { o }
        });
        rows
    }

    fn lines(&self) -> Vec<[String; 6]> {
        match self.tab {
            0 => self.visible().into_iter().map(|r| [r.name, per_cent(r.cpu), time_text(r.time), r.kind, r.pid.to_string(), r.user]).collect(),
            1 => self.visible().into_iter().map(|r| [r.name, mem_size(r.mem), state_text(r.state).to_string(), r.kind, r.pid.to_string(), r.user]).collect(),
            2 => {
                let mut v: Vec<&Volume> = self.vols.iter().collect();
                let (col, desc) = self.sort[2];
                v.sort_by(|a, b| {
                    let o = match col {
                        2 => a.total.cmp(&b.total),
                        3 => (a.total - a.free.min(a.total)).cmp(&(b.total - b.free.min(b.total))),
                        4 => a.free.cmp(&b.free),
                        _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                    };
                    if desc { o.reverse() } else { o }
                });
                v.iter().map(|x| [x.name.clone(), x.kind.clone(), human(x.total), human(x.total.saturating_sub(x.free)), human(x.free), x.path.clone()]).collect()
            }
            _ => self.links.iter().map(|l| [l.name.clone(), l.addr.clone(), human(l.tx), human(l.rx), l.txp.to_string(), l.rxp.to_string()]).collect(),
        }
    }

    fn selected_row(&self) -> Option<&Row> {
        let pid = self.sel?;
        self.rows.iter().find(|r| r.pid == pid)
    }

    fn can_quit(&self) -> bool {
        self.tab < 2 && self.selected_row().is_some_and(|r| r.kind == "App")
    }

    fn quit(&self, force: bool) {
        if let Some(r) = self.selected_row().filter(|_| self.can_quit()) {
            syscall(SYS_KILL, r.pid as u64, if force { 9 } else { 15 }, 0, 0);
        }
    }

    fn max_scroll(&self, l: &Layout) -> i32 {
        (self.lines().len() as i32 * l.row_h - l.table.h).max(0)
    }
}

fn fit(face: &Face, size: f32, text: &str, w: i32) -> String {
    let mut t = text.to_string();
    while text_width(face, size, &t) > w && t.chars().count() > 1 {
        t.pop();
    }
    t
}

fn outline(s: &mut Screen, r: Rect, radius: f32, fill: u32, edge: u32) {
    rounded(s, r, radius, edge);
    rounded(s, r.inset(1), (radius - 1.0).max(0.0), fill);
}

fn ring(s: &mut Screen, cx: f32, cy: f32, r: f32, width: f32, color: u32, back: u32) {
    circle(s, cx, cy, r, color);
    circle(s, cx, cy, r - width, back);
}

fn baseline(face: &Face, size: f32, y: i32, h: i32) -> i32 {
    let (asc, desc) = face.metrics(size);
    y + (h + asc - desc) / 2
}

fn draw(win: &mut Window, fonts: &mut Fonts, mon: &Monitor) {
    let l = mon.layout(win);
    let scale = win.scale;
    let px = |v: f32| v * scale;
    let ip = |v: f32| (v * scale + 0.5) as i32;
    let small = px(12.0);
    let (w, h) = (win.screen.w, win.screen.h);
    let s = &mut win.screen;
    s.clear(0, 0, w, h, pal().content);
    let cols = mon.col_x(w);
    let lines = mon.lines();
    let pids: Vec<Option<u32>> = if mon.tab < 2 { mon.visible().iter().map(|r| Some(r.pid)).collect() } else { vec![None; lines.len()] };
    let pad = ip(10.0);
    let first = (mon.scroll / l.row_h).max(0) as usize;
    for (n, row) in lines.iter().enumerate().skip(first) {
        let y = l.table.y + n as i32 * l.row_h - mon.scroll;
        if y > l.table.y + l.table.h {
            break;
        }
        let picked = match pids[n] {
            Some(p) => mon.sel == Some(p),
            None => mon.sel_line == Some(n),
        };
        if picked {
            s.fill(0, y, w, l.row_h, if mon.active { ui::accent() } else { pal().pick_off });
        } else if n % 2 == 1 {
            s.fill(0, y, w, l.row_h, pal().stripe);
        }
        let ink = if picked && mon.active { WHITE } else { pal().text };
        let base = baseline(&fonts.regular, small, y, l.row_h);
        let spec = mon.columns();
        for (i, &(x, cw)) in cols.iter().enumerate() {
            let text = fit(&fonts.regular, small, &row[i], (cw - 2 * pad).max(0));
            let tx = if spec.left(i) { x + pad } else { x + cw - pad - text_width(&fonts.regular, small, &text) };
            s.text(&mut fonts.regular, tx, base, small, &text, ink);
        }
    }
    s.clear(0, 0, w, l.header.y, if mon.active { pal().window } else { pal().toolbar_off });
    s.fill(0, l.header.y - 1, w, 1, pal().divider);
    let q = l.quit;
    let (cx, cy, r) = (q.x as f32 + q.w as f32 / 2.0, q.y as f32 + q.h as f32 / 2.0, px(7.0));
    let ink = if mon.can_quit() { pal().text } else { pal().faint };
    let glass = ui::glass();
    if glass {
        ui::capsule(s, q, px(1.0));
    }
    ring(s, cx, cy, r, px(1.4), ink, if glass { ui::capsule_fill() } else if mon.active { pal().window } else { pal().toolbar_off });
    line(s, cx - r * 0.4, cy - r * 0.4, cx + r * 0.4, cy + r * 0.4, px(1.4), ink);
    line(s, cx + r * 0.4, cy - r * 0.4, cx - r * 0.4, cy + r * 0.4, px(1.4), ink);
    let seg = Rect::new(l.tabs[0].x, l.tabs[0].y, l.tabs[3].x + l.tabs[3].w - l.tabs[0].x, l.tabs[0].h);
    rounded(s, seg, px(6.0), if ui::dark() { 0x1FFF_FFFF } else { 0x1200_0000 });
    for (i, r) in l.tabs.iter().enumerate() {
        if i == mon.tab && glass {
            rounded(s, *r, px(6.0), ui::accent());
        } else if glass {
            // Flat, and nothing between the parts.
        } else if i == mon.tab {
            let k = r.inset(ip(2.0));
            rounded(s, Rect::new(k.x, k.y + 1, k.w, k.h), px(5.0), if ui::dark() { 0x5000_0000 } else { 0x2200_0000 });
            rounded(s, k, px(5.0), if ui::dark() { rgb(100, 100, 104) } else { WHITE });
        } else if i > 0 && i != mon.tab + 1 {
            s.fill(r.x, r.y + ip(6.0), 1, r.h - ip(12.0), pal().divider);
        }
        let tw = text_width(&fonts.regular, small, TABS[i]);
        let base = baseline(&fonts.regular, small, r.y, r.h);
        s.text(&mut fonts.regular, r.x + (r.w - tw) / 2, base, small, TABS[i], if glass && i == mon.tab { WHITE } else { pal().text });
    }
    let sr = l.search;
    outline(s, sr, if glass { sr.h as f32 / 2.0 } else { px(6.0) }, pal().content, if mon.searching { ui::accent() } else { pal().border });
    let (mx, my, mr) = (sr.x as f32 + px(13.0), sr.y as f32 + sr.h as f32 / 2.0 - px(1.0), px(4.5));
    ring(s, mx, my, mr, px(1.3), pal().dim, pal().content);
    line(s, mx + mr * 0.7, my + mr * 0.7, mx + mr * 1.5, my + mr * 1.5, px(1.4), pal().dim);
    let fx = sr.x + ip(24.0);
    let base = baseline(&fonts.regular, small, sr.y, sr.h);
    let caret = |s: &mut Screen, x: i32| s.fill(x, sr.y + ip(5.0), ip(1.2).max(1), sr.h - ip(10.0), ui::accent());
    if mon.query.is_empty() {
        s.text(&mut fonts.regular, fx, base, small, "Search", pal().faint);
        if mon.searching {
            caret(s, fx);
        }
    } else {
        let shown = fit(&fonts.regular, small, &mon.query, sr.w - ip(30.0));
        let end = s.text(&mut fonts.regular, fx, base, small, &shown, pal().text);
        if mon.searching {
            caret(s, end + 1);
        }
    }
    let spec = mon.columns();
    let names = spec.names;
    let (sort_col, sort_desc) = mon.sort[mon.tab];
    s.clear(0, l.header.y, w, l.header.h, pal().window);
    s.fill(0, l.header.y + l.header.h - 1, w, 1, pal().divider);
    let hb = baseline(&fonts.bold, small, l.header.y, l.header.h);
    for (i, &(x, cw)) in cols.iter().enumerate() {
        let lw = text_width(&fonts.bold, small, names[i]);
        let lx = if spec.left(i) { x + pad } else { x + cw - pad - lw };
        s.text(&mut fonts.bold, lx, hb, small, names[i], pal().dim);
        if i == sort_col {
            let ax = if spec.left(i) { lx + lw + ip(6.0) } else { lx - ip(10.0) } as f32;
            let ay = (l.header.y + l.header.h / 2) as f32;
            let d = px(3.0);
            let k = if sort_desc { 1.0 } else { -1.0 };
            line(s, ax - d, ay - k * d / 2.0, ax, ay + k * d / 2.0, px(1.3), pal().dim);
            line(s, ax, ay + k * d / 2.0, ax + d, ay - k * d / 2.0, px(1.3), pal().dim);
        }
        if i > 0 {
            s.fill(x, l.header.y + ip(4.0), 1, l.header.h - ip(8.0), pal().divider);
        }
    }
    panel(s, fonts, mon, &l, px(1.0), small);
}

fn graph(s: &mut Screen, u: f32, r: Rect, series: &[(&VecDeque<u64>, u32)], max: u64, stacked: bool) {
    outline(s, r, 6.0 * u, if ui::dark() { rgb(24, 24, 26) } else { rgb(250, 250, 250) }, pal().divider);
    for k in 1..4 {
        s.fill(r.x + (4.0 * u) as i32, r.y + r.h * k / 4, r.w - (8.0 * u) as i32, 1, ui::alpha(pal().divider, 160));
    }
    let inner = r.inset((4.0 * u) as i32);
    let step = inner.w as f32 / (HISTORY - 1) as f32;
    let max = max.max(1);
    let bottom = (inner.y + inner.h) as f32;
    let mut floor = vec![0.0f32; HISTORY];
    for (q, color) in series {
        let start = HISTORY - q.len();
        let mut prev: Option<(f32, f32)> = None;
        for (i, &v) in q.iter().enumerate() {
            let k = start + i;
            let base = if stacked { floor[k] } else { 0.0 };
            let top = base + v as f32 / max as f32;
            let x = inner.x as f32 + k as f32 * step;
            let y = bottom - inner.h as f32 * top.min(1.0);
            let yb = bottom - inner.h as f32 * base.min(1.0);
            let (bx, bw) = (x as i32, step.max(1.0) as i32 + 1);
            let bx1 = (bx + bw).min(inner.x + inner.w);
            if bx1 > bx {
                s.fill(bx, y as i32, bx1 - bx, (yb - y) as i32, ui::alpha(*color, 90));
            }
            if let Some((px, py)) = prev {
                line(s, px, py, x, y, 1.3 * u, *color);
            }
            prev = Some((x, y));
            if stacked {
                floor[k] = top;
            }
        }
    }
}

fn stats(s: &mut Screen, fonts: &mut Fonts, (u, small): (f32, f32), x: i32, y: i32, w: i32, rows: &[(&str, String, Option<u32>)]) {
    for (i, (label, value, dot)) in rows.iter().enumerate() {
        let by = y + i as i32 * (20.0 * u) as i32;
        let mut lx = x;
        if let Some(c) = dot {
            circle(s, lx as f32 + 4.0 * u, by as f32 - 4.0 * u, 3.5 * u, *c);
            lx += (12.0 * u) as i32;
        }
        s.text(&mut fonts.regular, lx, by, small, label, pal().dim);
        let vw = text_width(&fonts.bold, small, value);
        s.text(&mut fonts.bold, x + w - vw, by, small, value, pal().text);
    }
}

fn panel(s: &mut Screen, fonts: &mut Fonts, mon: &Monitor, l: &Layout, u: f32, small: f32) {
    let p = l.panel;
    let ip = |v: f32| (v * u) as i32;
    s.clear(p.x, p.y, p.w, p.h, pal().window);
    s.fill(0, p.y, p.w, 1, pal().divider);
    let pad = ip(16.0);
    let col = (p.w - 4 * pad) / 3;
    let y0 = p.y + pad + ip(8.0);
    let gx = p.x + pad * 2 + col;
    let gr = Rect::new(gx, p.y + pad + ip(10.0), col, p.h - 2 * pad - ip(10.0));
    let title_y = p.y + pad + ip(2.0);
    let title = |s: &mut Screen, fonts: &mut Fonts, t: &str| s.text(&mut fonts.bold, gx, title_y, small * 0.9, t, pal().dim);
    let m = &mon.mem;
    match mon.tab {
        0 => {
            let idle = 1000u64.saturating_sub(mon.user_now + mon.sys_now);
            stats(s, fonts, (u, small), p.x + pad, y0, col, &[("System:", format!("{}%", per_cent(mon.sys_now)), Some(SYSTEM)), ("User:", format!("{}%", per_cent(mon.user_now)), Some(USER)), ("Idle:", format!("{}%", per_cent(idle)), None)]);
            title(s, fonts, "CPU load");
            graph(s, u, gr, &[(&mon.sys_hist, SYSTEM), (&mon.user_hist, USER)], 1000, true);
            let cores: String = mon.cores_now.iter().map(|c| format!("{}%", c / 10)).collect::<Vec<_>>().join("  ");
            stats(s, fonts, (u, small), gx + col + pad, y0, col, &[("Processes:", mon.rows.len().to_string(), None), ("Cores:", cores, None), ("Up for:", uptime(mon.up), None)]);
        }
        1 => {
            stats(s, fonts, (u, small), p.x + pad, y0, col, &[("Physical Memory:", mem_size(m.total), None), ("Memory Used:", mem_size(m.used), Some(AMBER)), ("Cached Files:", mem_size(m.files), Some(PURPLE)), ("Free:", mem_size(m.free), Some(GREEN))]);
            title(s, fonts, "Memory used");
            graph(s, u, gr, &[(&mon.mem_hist, GREEN)], 1000, false);
            let apps: u64 = mon.rows.iter().filter(|r| r.kind != "Kernel").map(|r| r.mem).sum();
            stats(s, fonts, (u, small), gx + col + pad, y0, col, &[("Kernel:", mem_size(m.kernel), None), ("Kernel Heap:", mem_size(m.heap), None), ("Programs:", mem_size(apps), None)]);
        }
        2 => {
            let total: u64 = mon.vols.iter().map(|x| x.total).sum();
            let free: u64 = mon.vols.iter().map(|x| x.free).sum();
            stats(s, fonts, (u, small), p.x + pad, y0, col, &[("Volumes:", mon.vols.len().to_string(), None), ("Capacity:", human(total), None), ("Used:", human(total.saturating_sub(free)), Some(USER)), ("Free:", human(free), Some(GREEN))]);
            title(s, fonts, "Space used");
            let bar_h = ip(14.0);
            let mut by = gr.y + ip(4.0);
            for x in mon.vols.iter().take(4) {
                let r = Rect::new(gr.x, by + ip(12.0), gr.w, bar_h);
                s.text(&mut fonts.regular, r.x, by + ip(9.0), small * 0.9, &x.name, pal().text);
                rounded(s, r, 4.0 * u, pal().track);
                let used = x.total.saturating_sub(x.free);
                let fw = (r.w as u64 * used / x.total.max(1)) as i32;
                if fw > 0 {
                    rounded(s, Rect::new(r.x, r.y, fw.max(ip(6.0)), r.h), 4.0 * u, USER);
                }
                by += bar_h + ip(16.0);
            }
        }
        _ => {
            let (rp, tp, rb, tb) = mon.links.iter().fold((0, 0, 0, 0), |a, x| (a.0 + x.rxp, a.1 + x.txp, a.2 + x.rx, a.3 + x.tx));
            stats(s, fonts, (u, small), p.x + pad, y0, col, &[("Packets in:", rp.to_string(), None), ("Packets out:", tp.to_string(), None), ("Data received:", human(rb), Some(PURPLE)), ("Data sent:", human(tb), Some(SYSTEM))]);
            title(s, fonts, "Data");
            let max = mon.rx_hist.iter().chain(mon.tx_hist.iter()).copied().max().unwrap_or(1).max(1024);
            graph(s, u, gr, &[(&mon.rx_hist, PURPLE), (&mon.tx_hist, SYSTEM)], max, false);
            let (r_now, t_now) = (mon.rx_hist.back().copied().unwrap_or(0), mon.tx_hist.back().copied().unwrap_or(0));
            stats(s, fonts, (u, small), gx + col + pad, y0, col, &[("Received:", rate(r_now), Some(PURPLE)), ("Sent:", rate(t_now), Some(SYSTEM)), ("Peak:", rate(max), None)]);
        }
    }
}

fn menus(mon: &Monitor) -> Vec<Menu> {
    let quit = mon.can_quit();
    vec![
        Menu::new("File", vec![MenuItem::new("Quit Process", QUIT).enabled(quit), MenuItem::new("Force Quit Process", FORCE).enabled(quit)]),
        Menu::new("View", (0..4).map(|i| MenuItem::key(TABS[i], (b'1' + i as u8) as char).checked(mon.tab == i)).collect()),
    ]
}

fn click(mon: &mut Monitor, win: &Window, x: i32, y: i32, alt: bool) {
    let l = mon.layout(win);
    mon.searching = l.search.contains(x, y);
    if mon.searching {
        return;
    }
    if let Some(i) = l.tabs.iter().position(|r| r.contains(x, y)) {
        if i != mon.tab {
            mon.tab = i;
            mon.scroll = 0;
            mon.sel_line = None;
        }
    } else if l.quit.contains(x, y) {
        mon.quit(alt);
    } else if l.header.contains(x, y) {
        let cols = mon.col_x(win.screen.w);
        if let Some(i) = cols.iter().position(|&(cx, cw)| x >= cx && x < cx + cw) {
            let (c, d) = mon.sort[mon.tab];
            mon.sort[mon.tab] = if c == i { (i, !d) } else { (i, i != 0) };
        }
    } else if l.table.contains(x, y) {
        let n = ((y - l.table.y + mon.scroll) / l.row_h.max(1)) as usize;
        if mon.tab < 2 {
            mon.sel = mon.visible().get(n).map(|r| r.pid);
        } else {
            mon.sel_line = (n < mon.lines().len()).then_some(n);
        }
    }
}

fn key(mon: &mut Monitor, win: &Window, k: Key) -> bool {
    if mon.searching {
        match k {
            Key::Char(c) if mon.query.len() < 40 && !c.is_control() => mon.query.push(c),
            Key::Back => {
                mon.query.pop();
            }
            Key::Esc => {
                mon.query.clear();
                mon.searching = false;
            }
            Key::Enter | Key::Tab => mon.searching = false,
            _ => return false,
        }
        mon.scroll = 0;
        return true;
    }
    let l = mon.layout(win);
    match k {
        Key::Up | Key::Down if mon.tab < 2 => {
            let rows = mon.visible();
            let at = mon.sel.and_then(|p| rows.iter().position(|r| r.pid == p));
            let next = match (at, k) {
                (Some(i), Key::Up) => i.saturating_sub(1),
                (Some(i), _) => (i + 1).min(rows.len().saturating_sub(1)),
                (None, _) => 0,
            };
            mon.sel = rows.get(next).map(|r| r.pid);
            let top = next as i32 * l.row_h;
            if top < mon.scroll {
                mon.scroll = top;
            } else if top + l.row_h > mon.scroll + l.table.h {
                mon.scroll = top + l.row_h - l.table.h;
            }
        }
        Key::Tab => {
            mon.tab = (mon.tab + 1) % TABS.len();
            mon.scroll = 0;
        }
        Key::Char(c @ '1'..='4') => {
            mon.tab = c as usize - '1' as usize;
            mon.scroll = 0;
        }
        Key::Char(c) if c.is_alphanumeric() => {
            mon.searching = true;
            mon.query.push(c);
        }
        _ => return false,
    }
    true
}

fn main() {
    let mut win = match Window::open("Activity Monitor", 760, 512) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("activity: cannot open a window ({e})");
            std::process::exit(1);
        }
    };
    let Some(mut fonts) = Fonts::system() else {
        eprintln!("activity: cannot load the system fonts");
        std::process::exit(1);
    };
    win.set_style(SEAMLESS);
    ui::sync_appearance();
    let mut mon = Monitor::new();
    let mut due = Instant::now();
    // Whether the window can be seen. Out of sight the sample is not taken and the
    // window is not drawn, which is the whole of what a minute hand costs here.
    let mut shown = true;
    draw(&mut win, &mut fonts, &mon);
    win.present();
    let mut dirty = false;
    while win.open {
        win.set_menus(&menus(&mon));
        // -1 is "until something happens", and out of sight nothing is due. The clamp that
        // keeps a shown window from spinning must not swallow it, or the app polls at a
        // millisecond and hidden costs more than visible, which is the reverse of the point.
        let wait = if shown { SAMPLE_MS.saturating_sub(due.elapsed().as_millis()) as i64 } else { -1 };
        let changed = match win.next(if shown { wait.max(1) } else { -1 }).map(Event::shortcut) {
            None if !shown => false,
            None => {
                due = Instant::now();
                mon.take(true);
                ui::sync_appearance();
                true
            }
            Some(Event::Close) => break,
            Some(Event::Resize { .. }) => true,
            Some(Event::Focus(f)) => {
                mon.active = f;
                ui::sync_appearance();
                true
            }
            Some(Event::Shown(on)) => {
                shown = on;
                if on {
                    due = Instant::now();
                    mon.take(true);
                }
                ui::sync_appearance();
                on
            }
            Some(Event::Down { x, y, mods, .. }) => {
                click(&mut mon, &win, x, y, mods & ALT != 0);
                true
            }
            Some(Event::Wheel { dy, .. }) => {
                let l = mon.layout(&win);
                let before = mon.scroll;
                mon.scroll = (mon.scroll - dy * l.row_h * 3).clamp(0, mon.max_scroll(&l));
                mon.scroll != before
            }
            Some(Event::Menu(QUIT)) => {
                mon.quit(false);
                false
            }
            Some(Event::Menu(FORCE)) => {
                mon.quit(true);
                false
            }
            Some(Event::Key { key: Key::Char(c @ '1'..='4'), mods }) if mods & CMD != 0 => {
                mon.tab = c as usize - '1' as usize;
                mon.scroll = 0;
                true
            }
            Some(Event::Key { key: Key::Char('q'), mods }) if mods & CMD != 0 => break,
            Some(Event::Key { key: Key::Char('w'), mods }) if mods & CMD != 0 => break,
            Some(Event::Key { key: k, mods }) if mods & CMD == 0 => key(&mut mon, &win, k),
            _ => false,
        };
        dirty |= changed;
        if dirty && shown && !win.more() {
            draw(&mut win, &mut fonts, &mon);
            win.present();
            dirty = false;
        }
    }
}
