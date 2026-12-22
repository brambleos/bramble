pub mod timer {
    pub fn now() -> u64 {
        bramble_gui::sys::monotonic_us()
    }

    pub fn us_to_ticks(us: u64) -> u64 {
        us
    }

    pub fn ticks_to_us(t: u64) -> u64 {
        t
    }

    pub fn deadline_us(us: u64) -> u64 {
        now().saturating_add(us)
    }
}

pub mod clock {
    pub use bramble_draw::date::{DAY_NAMES, DAYS, MONTH_NAMES, MONTHS, civil};

    pub fn now() -> u64 {
        bramble_gui::sys::now_seconds()
    }
}

pub mod sync {
    pub struct SpinLock<T>(std::sync::Mutex<T>);

    impl<T> SpinLock<T> {
        pub const fn new(v: T) -> Self {
            SpinLock(std::sync::Mutex::new(v))
        }

        pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
            self.0.lock().unwrap_or_else(|e| e.into_inner())
        }
    }
}

pub mod gfx {
    pub use bramble_draw::*;

    pub mod font {
        pub use bramble_draw::font::*;
    }
}

pub mod power {
    pub fn watchdog_pet(_: u64) {}
}

pub mod app {
    const HEADER: usize = 96;
    const MANIFEST_MAX: usize = 128 << 10;

    fn u32_at(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
    }

    pub fn manifest_head(path: &str) -> Option<Vec<u8>> {
        use std::io::Read;
        let mut f = std::fs::File::open(path).ok()?;
        let mut head = vec![0u8; HEADER];
        let n = f.read(&mut head).ok()?;
        if n < HEADER {
            head.truncate(n);
            return Some(head);
        }
        let end = (u32_at(&head, 44) as usize).saturating_add(u32_at(&head, 48) as usize).clamp(HEADER, HEADER + MANIFEST_MAX);
        head.resize(end, 0);
        let mut got = HEADER;
        while got < end {
            match f.read(&mut head[got..]) {
                Ok(0) | Err(_) => break,
                Ok(k) => got += k,
            }
        }
        head.truncate(got);
        Some(head)
    }

    pub fn manifest_value(file: &[u8], key: &str) -> Option<String> {
        if file.len() < HEADER {
            return None;
        }
        let at = u32_at(file, 44) as usize;
        let len = u32_at(file, 48) as usize;
        let text = core::str::from_utf8(file.get(at..at.checked_add(len)?)?).ok()?;
        text.lines().filter_map(|l| l.split_once('=')).find(|(k, _)| k.trim() == key).map(|(_, v)| String::from(v.trim()))
    }

    pub fn group_name(value: &str) -> bool {
        !value.is_empty() && value.chars().count() <= 32 && !value.contains(['|', ';', ',', '=', '\n', '\r'])
    }

    pub fn display_name(file: &[u8], path: &str) -> String {
        if let Some(t) = manifest_value(file, "title").filter(|t| !t.is_empty()) {
            return t;
        }
        let base = path.rsplit('/').next().unwrap_or(path).trim_end_matches(".app");
        let mut c = base.chars();
        match c.next() {
            Some(f) => f.to_uppercase().chain(c).collect(),
            None => String::from("App"),
        }
    }
}

pub mod accounts {
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub struct Account {
        pub name: &'static str,
        pub uid: u32,
        pub gid: u32,
        pub home: &'static str,
        pub admin: bool,
    }

    fn leak(s: &str) -> &'static str {
        static SEEN: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(k) = seen.iter().find(|k| **k == s) {
            return k;
        }
        let k: &'static str = Box::leak(s.to_string().into_boxed_str());
        seen.push(k);
        k
    }

    pub fn parse(line: &str) -> Option<Account> {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 4 {
            return None;
        }
        Some(Account { name: leak(f[0]), uid: f[1].parse().ok()?, gid: f[2].parse().ok()?, home: leak(f[3]), admin: f.get(4) == Some(&"1") })
    }

    pub fn list() -> (u64, Vec<Account>) {
        use std::sync::Mutex;
        static CACHE: Mutex<Option<(u64, u64, Vec<Account>)>> = Mutex::new(None);
        let now = crate::timer::now();
        let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, g, v)) = &*c
            && now.saturating_sub(*at) < 500_000
        {
            return (*g, v.clone());
        }
        let text = crate::sys::text(crate::sys::WS_LOGIN, crate::sys::L_ACCOUNTS, [0; 3]).unwrap_or_default();
        let mut lines = text.lines();
        let generation = lines.next().and_then(|g| g.parse().ok()).unwrap_or(0);
        let list: Vec<Account> = lines.filter_map(parse).collect();
        *c = Some((now, generation, list.clone()));
        (generation, list)
    }

    pub fn generation() -> u64 {
        list().0
    }

    pub fn each(mut f: impl FnMut(&Account)) {
        for a in list().1 {
            f(&a);
        }
    }

    pub fn unlock(name: &str, password: &[u8]) -> Result<(), i64> {
        let r = crate::sys::call(crate::sys::WS_LOGIN, [crate::sys::L_UNLOCK, name.as_ptr() as u64, name.len() as u64, password.as_ptr() as u64, password.len() as u64, 0]);
        if r < 0 { Err(r) } else { Ok(()) }
    }

    pub fn login(name: &str, password: &[u8]) -> Result<Account, i64> {
        let r = crate::sys::call(crate::sys::WS_LOGIN, [crate::sys::L_CHECK, name.as_ptr() as u64, name.len() as u64, password.as_ptr() as u64, password.len() as u64, 0]);
        if r < 0 {
            return Err(r);
        }
        current().ok_or(-5)
    }

    pub fn current() -> Option<Account> {
        let text = crate::sys::text(crate::sys::WS_LOGIN, crate::sys::L_USER, [0; 3])?;
        text.lines().next().and_then(parse)
    }

    pub fn logout() {
        crate::sys::call(crate::sys::WS_LOGIN, [crate::sys::L_LOGOUT, 0, 0, 0, 0, 0]);
    }
}

pub mod status {
    use std::sync::Mutex;

    struct Cache {
        at: u64,
        text: String,
    }

    static CACHE: Mutex<Cache> = Mutex::new(Cache { at: 0, text: String::new() });
    const FRESH_US: u64 = 1_000_000;

    pub fn refresh() {
        let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        c.at = 0;
    }

    pub fn lines(kind: &str) -> Vec<Vec<String>> {
        let now = crate::timer::now();
        let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if c.at == 0 || now.saturating_sub(c.at) > FRESH_US {
            c.text = crate::sys::status();
            c.at = now.max(1);
        }
        c.text.lines().filter_map(|l| l.strip_prefix(kind).and_then(|r| r.strip_prefix('\t'))).map(|r| r.split('\t').map(String::from).collect()).collect()
    }

    pub fn first(kind: &str) -> Option<Vec<String>> {
        lines(kind).into_iter().next()
    }

    pub fn act(verb: &str) -> Result<(), String> {
        let r = crate::sys::act(verb);
        refresh();
        r
    }
}

/// The number of connected Screen Sharing viewers, for the mark in the menu
// bar. The kernel rings the window server's bell when the number changes, so
// this is read on wake rather than on a timer of its own.
pub fn vnc_viewers() -> u32 {
    crate::sys::call(crate::sys::WS_HELLO, [crate::sys::H_VNC, 0, 0, 0, 0, 0]) as u32
}

pub mod sound {
    use super::status;

    pub mod synth {
        pub const ALERTS: [&str; 4] = ["Chime", "Ping", "Pop", "Bloom"];
    }

    pub struct Settings {
        pub volume: f32,
        pub muted: bool,
    }

    pub struct Output {
        pub id: u32,
        pub key: String,
        pub name: String,
    }

    pub fn settings() -> Settings {
        let v = status::first("volume").unwrap_or_default();
        Settings { volume: v.first().and_then(|x| x.parse().ok()).unwrap_or(0.0), muted: v.get(1).is_some_and(|m| m == "1") }
    }

    pub fn outputs() -> (Vec<Output>, Option<u32>) {
        let mut active = None;
        let list = status::lines("output")
            .into_iter()
            .filter(|v| v.len() >= 4)
            .map(|v| {
                let id = v[0].parse().unwrap_or(0);
                if v[3] == "1" {
                    active = Some(id);
                }
                Output { id, key: v[1].clone(), name: v[2].clone() }
            })
            .collect();
        (list, active)
    }

    pub fn set_volume(v: f32) {
        let _ = status::act(&format!("volume {v}"));
    }

    pub fn set_muted(on: bool) {
        let _ = status::act(&format!("mute {}", u8::from(on)));
    }

    pub fn set_output(key: &str) {
        let _ = status::act(&format!("output {key}"));
    }
}

pub mod wifi {
    use super::status;

    pub struct Status {
        pub network: Option<String>,
        pub joining: Option<String>,
        pub rssi: Option<i32>,
    }

    fn opt(v: Option<&String>) -> Option<String> {
        v.filter(|s| !s.is_empty() && *s != "-").cloned()
    }

    pub fn status() -> Result<Status, String> {
        let v = status::first("wifi").ok_or_else(|| String::from("no Wi-Fi"))?;
        if v.first().map(String::as_str) != Some("1") {
            return Err(String::from("no Wi-Fi"));
        }
        Ok(Status { network: opt(v.get(1)), joining: opt(v.get(2)), rssi: opt(v.get(3)).and_then(|r| r.parse().ok()) })
    }

    pub fn disconnect() -> Result<(), String> {
        status::act("wifi off")
    }
}

pub mod net {
    pub struct Interface {
        pub up: bool,
        pub addr: Option<()>,
    }

    pub fn interfaces() -> Vec<Interface> {
        let on = super::status::first("net").is_some_and(|v| v.first().is_some_and(|x| x == "1"));
        vec![Interface { up: on, addr: on.then_some(()) }]
    }
}

pub mod bluetooth {
    use super::status;

    pub struct Device {
        pub addr: String,
        pub name: String,
        pub paired: bool,
        pub connected: bool,
        pub busy: bool,
    }

    pub fn indicator() -> Option<bool> {
        let v = status::first("bt")?;
        match v.first().map(String::as_str) {
            Some("1") => Some(true),
            Some("0") => Some(false),
            _ => None,
        }
    }

    pub fn devices(_uid: u32) -> Result<Vec<Device>, String> {
        Ok(status::lines("btdev")
            .into_iter()
            .filter(|v| v.len() >= 5)
            .map(|v| Device { addr: v[0].clone(), name: v[1].clone(), paired: v[2] == "1", connected: v[3] == "1", busy: v[4] == "1" })
            .collect())
    }

    pub fn set_power(on: bool) -> Result<(), String> {
        status::act(&format!("bluetooth {}", u8::from(on)))
    }

    pub fn connect(addr: &str, _uid: u32) -> Result<(), String> {
        status::act(&format!("connect {addr}"))
    }

    pub fn disconnect(addr: &str) -> Result<(), String> {
        status::act(&format!("disconnect {addr}"))
    }
}

pub mod fan {
    pub fn status() -> Option<(Option<u32>, u32)> {
        let v = super::status::first("fan")?;
        Some((v.first().and_then(|t| t.parse().ok()), v.get(1).and_then(|l| l.parse().ok()).unwrap_or(0)))
    }
}

pub mod health {
    pub fn take_notice() -> Option<(String, String)> {
        let text = crate::sys::text(crate::sys::WS_HELLO, crate::sys::H_STATUS, [1, 0, 0])?;
        let v: Vec<&str> = text.lines().find_map(|l| l.strip_prefix("notice\t"))?.split('\t').collect();
        Some((v.first()?.to_string(), v.get(1).unwrap_or(&"").to_string()))
    }
}

pub mod vfs {
    pub const PACKAGES: &str = "/Packages";

    #[derive(Clone, Debug)]
    pub struct Volume {
        pub id: usize,
        pub path: String,
        pub name: String,
        pub kind: String,
        pub system: bool,
    }

    pub fn generation() -> u64 {
        super::status::first("volgen").and_then(|v| v.first().and_then(|g| g.parse().ok())).unwrap_or(0)
    }

    pub fn volumes() -> Vec<Volume> {
        super::status::lines("vol")
            .into_iter()
            .filter(|v| v.len() >= 5)
            .map(|v| Volume { id: v[0].parse().unwrap_or(0), name: v[1].clone(), path: v[2].clone(), kind: v[3].clone(), system: v[4] == "1" })
            .collect()
    }

    pub fn volume_of(path: &str) -> usize {
        volumes().into_iter().filter(|v| path == v.path || path.starts_with(&format!("{}/", v.path.trim_end_matches('/')))).max_by_key(|v| v.path.len()).map_or(0, |v| v.id)
    }

    pub fn take_pulled() -> Vec<String> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static LAST: AtomicU64 = AtomicU64::new(0);
        let now = crate::timer::now();
        if now.saturating_sub(LAST.load(Ordering::Relaxed)) < 1_000_000 {
            return Vec::new();
        }
        LAST.store(now, Ordering::Relaxed);
        let text = crate::sys::text(crate::sys::WS_HELLO, crate::sys::H_STATUS, [2, 0, 0]).unwrap_or_default();
        text.lines().filter_map(|l| l.strip_prefix("pulled\t")).map(String::from).collect()
    }

    pub fn eject(id: usize) -> Result<(), String> {
        super::status::act(&format!("eject {id}"))
    }

    pub fn human(bytes: u64) -> String {
        const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
        let mut v = bytes as f32;
        let mut u = 0;
        while v >= 1000.0 && u < UNITS.len() - 1 {
            v /= 1000.0;
            u += 1;
        }
        if u == 0 { format!("{bytes} bytes") } else { format!("{v:.1} {}", UNITS[u]) }
    }
}

pub mod input {
    use std::sync::Mutex;

    pub const CTRL: u8 = 0x11;
    pub const SHIFT: u8 = 0x03;
    pub const KEY_UP: u8 = 0x80;
    pub const KEY_DOWN: u8 = 0x81;
    pub const KEY_RIGHT: u8 = 0x82;
    pub const KEY_LEFT: u8 = 0x83;
    pub const KEY_NEXT_TAB: u8 = 0x84;
    pub const KEY_PREV_TAB: u8 = 0x85;
    pub const KEY_SHIFT_DELETE: u8 = 0x86;
    pub const KEY_ALT_DELETE: u8 = 0x87;
    pub const KEY_HIDE_OTHERS: u8 = 0x88;
    pub const KEY_LOCK: u8 = 0x89;
    pub const KEY_PREV_APP: u8 = 0x8A;
    pub const KEY_SHOT_SCREEN: u8 = 0x8B;
    pub const KEY_SHOT_AREA: u8 = 0x8C;
    pub const KEY_SHOT_PANEL: u8 = 0x8D;
    pub const KEY_SHOT_SCREEN_CLIP: u8 = 0x8E;
    pub const KEY_SHOT_AREA_CLIP: u8 = 0x8F;
    pub const KEY_SHOT_PANEL_CLIP: u8 = 0x90;
    pub const KEY_MENUBAR: u8 = 0x91;
    pub const KEY_FORCE_QUIT: u8 = 0x92;

    /// The GUI (Cmd) bits of the modifier byte: left and right.
    pub const GUI: u8 = 0x08 | 0x80;

    const KEY: u8 = 1;
    const SHORTCUT: u8 = 2;
    const MOUSE: u8 = 3;
    const POWER: u8 = 4;
    /// The Cmd (GUI) keys went from held to let go. Kernels older than the
    /// one that invented it never send it, so a desktop must treat its
    /// absence as "the hold will end on its own", which it always does.
    const CMD_RELEASE: u8 = 5;
    const RECORD: usize = 24;

    #[derive(Clone, Copy, Default, Debug)]
    pub struct Mouse {
        pub buttons: u8,
        pub dx: i32,
        pub dy: i32,
        pub wheel: i32,
        pub x: i32,
        pub y: i32,
    }

    #[derive(Clone, Copy, Debug)]
    pub enum Item {
        Key(u8),
        /// The shortcut's byte and the modifiers that were held for it: the
        /// byte folds away a Shift that the map cannot carry on a symbol, so
        /// the modifiers are along to give it back.
        Shortcut(u8, u8),
        Power,
        Mouse(Mouse),
        /// Both Cmd keys are up. It arrives, in order with the surrounding
        /// keys, when the last of them was let go, and not when one of a pair
        /// held was let go.
        CmdRelease,
    }

    struct State {
        mods: u8,
    }

    static STATE: Mutex<State> = Mutex::new(State { mods: 0 });

    fn state() -> std::sync::MutexGuard<'static, State> {
        STATE.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Every event that has come, each with the modifiers that were held for it.
    pub fn fetch(out: &mut Vec<(u8, Item)>) {
        let mut buf = vec![0u8; 16 << 10];
        let n = crate::sys::call(crate::sys::WS_INPUT, [0, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0]);
        if n <= 0 {
            return;
        }
        for r in buf[..n as usize * RECORD].as_chunks::<RECORD>().0 {
            let v = |i: usize| i32::from_le_bytes([r[4 + i * 4], r[5 + i * 4], r[6 + i * 4], r[7 + i * 4]]);
            let item = match r[0] {
                KEY => Item::Key(r[1]),
                SHORTCUT => Item::Shortcut(r[1], r[2]),
                POWER => Item::Power,
                MOUSE => Item::Mouse(Mouse { buttons: r[1], dx: v(0), dy: v(1), wheel: v(2), x: v(3), y: v(4) }),
                CMD_RELEASE => Item::CmdRelease,
                _ => continue,
            };
            out.push((r[2], item));
        }
    }

    /// The modifiers of the event that is being handled.
    pub fn hold(mods: u8) {
        state().mods = mods;
    }

    pub fn modifiers() -> u8 {
        state().mods
    }
}

pub mod shell {
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Action {
        None,
        Reboot,
        PowerOff,
    }

    pub mod proc {
        pub const EV_RESIZE: u32 = 1;
        pub const EV_CLOSE: u32 = 2;
        pub const EV_MOVE: u32 = 3;
        pub const EV_DOWN: u32 = 4;
        pub const EV_UP: u32 = 5;
        pub const EV_WHEEL: u32 = 6;
        pub const EV_KEY: u32 = 7;
        pub const EV_FOCUS: u32 = 8;
        pub const EV_OPEN: u32 = 9;
        pub const EV_MENU: u32 = 10;
        pub const EV_DROP: u32 = 11;
        /// A window can be seen (1) or cannot (0): not the same question as EV_FOCUS,
        /// which is only whether this window is the one in front. Sent once each time
        /// the answer changes, from the desktop's own pass over the windows.
        pub const EV_SHOWN: u32 = 12;

        pub const M_PROC: u32 = 1;
        pub const M_EXIT: u32 = 2;
        pub const M_OPEN: u32 = 3;
        pub const M_CLOSE: u32 = 4;
        pub const M_TITLE: u32 = 5;
        pub const M_APP: u32 = 6;
        pub const M_STYLE: u32 = 7;
        pub const M_SIZE: u32 = 8;
        pub const M_SURFACE: u32 = 9;
        pub const M_SWAP: u32 = 10;
        pub const M_MENUS: u32 = 11;
        pub const M_DRAG: u32 = 12;
        pub const M_ACCEPT: u32 = 13;
        pub const M_URL: u32 = 14;
        pub const M_FAILED: u32 = 15;
        pub const M_RESET: u32 = 16;

        #[derive(Clone, Copy, Default, Debug)]
        pub struct Event {
            pub kind: u32,
            pub window: u32,
            pub x: i32,
            pub y: i32,
            pub a: u32,
            pub b: u32,
            pub c: u32,
            pub d: i32,
        }

        #[derive(Clone, Debug)]
        pub struct MenuItem {
            pub label: String,
            pub keys: String,
            pub id: u32,
            pub enabled: bool,
            pub check: bool,
        }

        #[derive(Clone, Debug)]
        pub struct Menu {
            pub title: String,
            pub items: Vec<MenuItem>,
        }
    }
}
