use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use super::bond::{self, Bond};
use super::hci::Addr;
use super::host::{Answer, Host, Note, Phase, Prompt};
use super::transport::{self, Port};
use super::{Ask, Info, Seen};
use crate::sha512::Sha512;
use crate::sync::{Owned, SpinLock};
use crate::vfs::{self, Error, Id, Kind, ROOT, Vfs};
use crate::{accounts, initrd, input, println, timer};

const DIR: [&str; 2] = ["Library", "Bluetooth"];
const FILE: &str = "devices";
const MAX_FILE: usize = 16 << 10;
const POLL_BUSY_US: u64 = 1_000;
const POLL_LINK_US: u64 = 4_000;
const POLL_IDLE_US: u64 = 100_000;

static BT: Owned<Option<Bt>> = Owned::new(None);
static FAILURE: SpinLock<Option<String>> = SpinLock::new(None);
static READY: AtomicBool = AtomicBool::new(false);
static POWERED: AtomicBool = AtomicBool::new(false);
static OPEN: AtomicBool = AtomicBool::new(false);

struct Bt {
    host: Host,
    port: Port,
    started: u64,
    unsaved: Vec<u32>,
    lost: usize,
}

fn us(ticks: u64) -> u64 {
    timer::ticks_to_us(ticks)
}

fn seed() -> [u8; 64] {
    let mut h = Sha512::new();
    h.update(&timer::now().to_le_bytes());
    h.update(&crate::net::random().to_le_bytes());
    h.update(&crate::clock::now().to_le_bytes());
    let mut extra = [0u8; 32];
    crate::syscall::getrandom(&mut extra);
    h.update(&extra);
    h.finish()
}

pub fn init() {
    let port = match transport::open() {
        Ok(p) => p,
        Err(e) => {
            println!("bluetooth: {e}");
            println!("bluetooth: no controller");
            *FAILURE.lock() = Some(String::from(e));
            return;
        }
    };
    let patch = initrd::file(&format!("{}{}", initrd::FIRMWARE_DIR, transport::PATCH)).map(<[u8]>::to_vec);
    if patch.is_none() {
        println!("bluetooth: {} is not in the firmware archive; the controller keeps its ROM firmware", transport::PATCH);
    }
    let mut host = Host::new(&seed(), patch);
    let now = us(timer::now());
    host.start(now, transport::SETTLE_US);
    println!("bluetooth: starting the {} on {}", transport::CHIP, transport::PORT);
    if let Some(mut slot) = BT.take() {
        *slot = Some(Bt { host, port, started: now, unsaved: Vec::new(), lost: 0 });
        OPEN.store(true, Ordering::Relaxed);
    }
}

fn with<R>(f: impl FnOnce(&mut Bt) -> R) -> Result<R, String> {
    let mut slot = BT.take().ok_or("the Bluetooth driver is busy")?;
    match slot.as_mut() {
        Some(bt) if bt.host.phase() != Phase::Absent => Ok(f(bt)),
        _ => Err(FAILURE.lock().clone().unwrap_or_else(|| String::from("no Bluetooth controller"))),
    }
}

pub fn poll(now: u64) {
    let Some(mut slot) = BT.take() else { return };
    if let Some(bt) = slot.as_mut() {
        bt.service(now);
    }
}

pub fn has_input() -> bool {
    OPEN.load(Ordering::Relaxed) && transport::has_input()
}

pub fn next_wake(now: u64) -> Option<u64> {
    let slot = BT.take()?;
    let bt = slot.as_ref()?;
    if bt.host.phase() == Phase::Absent {
        return None;
    }
    let t = us(now);
    let mut wake = bt.host.next_wake().map(|w| w.max(t));
    let mut soon = |d: u64| wake = Some(wake.map_or(t + d, |w| w.min(t + d)));
    if bt.port.busy() || matches!(bt.host.phase(), Phase::Starting | Phase::Patching | Phase::Configuring) {
        soon(POLL_BUSY_US);
    } else if bt.port.polled() {
        soon(if bt.host.active() { POLL_LINK_US } else { POLL_IDLE_US });
    }
    wake.map(|w| now + timer::us_to_ticks(w - t))
}

pub fn indicator() -> Option<bool> {
    READY.load(Ordering::Relaxed).then(|| POWERED.load(Ordering::Relaxed))
}

impl Bt {
    fn service(&mut self, now: u64) {
        let t = us(now);
        let mut rx = Vec::new();
        self.port.read(&mut rx);
        if !rx.is_empty() {
            self.host.received(&rx, t);
        }
        self.host.poll(t);
        for p in self.host.take_tx() {
            self.port.write(&p);
        }
        self.port.pump();
        for n in self.host.take_notes() {
            self.note(n, now, t);
        }
        let lost = self.port.lost + self.host.dropped();
        if lost != self.lost {
            println!("bluetooth: {} bytes lost or garbled on the UART", lost - self.lost);
            self.lost = lost;
        }
        if !self.unsaved.is_empty() {
            let owners = core::mem::take(&mut self.unsaved);
            for owner in owners {
                if !save(owner, self.host.bonds()) {
                    self.unsaved.push(owner);
                }
            }
        }
        READY.store(self.host.ready(), Ordering::Relaxed);
        POWERED.store(self.host.powered(), Ordering::Relaxed);
    }

    fn note(&mut self, n: Note, now: u64, t: u64) {
        match n {
            Note::Ready => {
                let (version, maker, sub) = self.host.version;
                println!(
                    "bluetooth: {} ready in {} ms, address {}, HCI {version}, manufacturer {maker:#06x}, build {sub:#06x}{}",
                    transport::CHIP,
                    t.saturating_sub(self.started) / 1000,
                    self.host.addr,
                    if self.host.firmware.is_empty() { String::new() } else { format!(", firmware {}", self.host.firmware) }
                );
            }
            Note::NoController => match self.port.retry() {
                Some(how) => {
                    println!("bluetooth: no answer; retrying with {how}");
                    self.host.start(t, transport::SETTLE_US);
                }
                None => {
                    println!("bluetooth: no controller (nothing answered HCI_Reset on {})", transport::PORT);
                    *FAILURE.lock() = Some(String::from("no Bluetooth controller"));
                }
            },
            Note::Saved(b) => self.remember(b.owner),
            Note::Removed(_, owner) => self.remember(owner),
            Note::Key(usage, down, mods) => input::key(usage, down, mods, now),
            Note::Modifiers(mods) => input::set_modifiers(mods),
            Note::Mouse(b, x, y, w) => input::mouse(b, x, y, w),
            Note::Release => input::release_all(),
            Note::Log(s) => println!("bluetooth: {s}"),
        }
    }

    fn remember(&mut self, owner: u32) {
        if !self.unsaved.contains(&owner) {
            self.unsaved.push(owner);
        }
    }
}

fn child(fs: &Vfs, dir: Id, name: &str) -> Result<Option<Id>, Error> {
    match fs.lookup(dir, name) {
        Ok(id) if fs.is_link(id) => Err(Error::Permission),
        Ok(id) => Ok(Some(id)),
        Err(Error::NotFound) => Ok(None),
        Err(e) => Err(e),
    }
}

fn folder(fs: &Vfs, a: &accounts::Account, make: bool) -> Result<Option<Id>, Error> {
    let mut dir = fs.resolve(ROOT, a.home)?;
    for name in DIR {
        dir = match child(fs, dir, name)? {
            Some(id) if fs.node(id).is_some_and(|n| n.kind == Kind::Dir) => id,
            Some(_) => return Err(Error::NotDirectory),
            None if make => {
                let id = fs.create(dir, name, true, a.uid, a.gid)?;
                fs.set_mode(id, 0o700)?;
                id
            }
            None => return Ok(None),
        };
    }
    Ok(Some(dir))
}

fn save(owner: u32, bonds: &[Bond]) -> bool {
    let Some(a) = accounts::by_uid(owner) else { return true };
    let mine: Vec<Bond> = bonds.iter().filter(|b| b.owner == owner).cloned().collect();
    let text = bond::render(&mine);
    let r = vfs::with(|fs| {
        let dir = folder(fs, &a, true)?.ok_or(Error::NotFound)?;
        let temp = format!("{FILE}.new");
        if let Ok(old) = fs.lookup(dir, &temp) {
            fs.remove(old, false)?;
        }
        let id = fs.create(dir, &temp, false, 0, 0)?;
        fs.set_owner(id, 0, 0)?;
        fs.set_mode(id, 0o600)?;
        fs.write(id, text.as_bytes(), false)?;
        fs.flush(id)?;
        if let Ok(old) = fs.lookup(dir, FILE) {
            fs.remove(old, false)?;
        }
        fs.rename(id, dir, FILE)
    });
    match r {
        Some(Ok(())) => true,
        Some(Err(e)) => {
            println!("bluetooth: could not save {}'s paired devices: {}", a.name, e.text());
            true
        }
        None => false,
    }
}

fn load(a: &accounts::Account) -> Vec<Bond> {
    let raw = vfs::with(|fs| -> Result<Vec<u8>, Error> {
        let Some(dir) = folder(fs, a, false)? else { return Ok(Vec::new()) };
        let Some(id) = child(fs, dir, FILE)? else { return Ok(Vec::new()) };
        let n = fs.node(id).ok_or(Error::NotFound)?;
        if n.kind != Kind::File || n.nlink != 1 || n.uid != 0 || n.len as usize > MAX_FILE {
            return Err(Error::Permission);
        }
        fs.read(id)
    });
    match raw {
        Some(Ok(data)) => bond::parse_all(&String::from_utf8_lossy(&data), a.uid),
        Some(Err(e)) => {
            println!("bluetooth: could not read {}'s paired devices: {}", a.name, e.text());
            Vec::new()
        }
        None => Vec::new(),
    }
}

pub fn load_pairings() {
    let mut all = Vec::new();
    for a in accounts::list() {
        all.extend(load(&a));
    }
    let n = all.len();
    let _ = with(|bt| {
        for b in all {
            bt.host.add_bond(b);
        }
    });
    if n > 0 {
        println!("bluetooth: {n} paired device(s)");
    }
}

fn ask(p: &Prompt, name: String) -> Ask {
    match p {
        Prompt::Type(a, code) => Ask::Type(a.to_string(), name, code.clone()),
        Prompt::Enter(a) => Ask::Enter(a.to_string(), name),
        Prompt::Compare(a, v) => Ask::Compare(a.to_string(), name, *v),
    }
}

fn name_of(bt: &Bt, addr: Addr, uid: u32) -> String {
    bt.host.views(uid).into_iter().find(|v| v.addr == addr).map(|v| v.name).filter(|n| !n.is_empty()).unwrap_or_else(|| addr.to_string())
}

pub fn info(uid: u32) -> Result<Info, String> {
    with(|bt| {
        let ready = bt.host.ready();
        let powered = bt.host.powered();
        let state = match bt.host.phase() {
            Phase::Ready if powered => "on",
            Phase::Ready => "off",
            Phase::Patching => "loading firmware",
            _ => "starting",
        };
        let ask = bt.host.prompt().filter(|_| bt.host.attempt_owner() == Some(uid)).map(|p| ask(p, name_of(bt, p.addr(), uid)));
        let message = bt.host.message().filter(|m| bt.host.views(uid).iter().any(|v| v.addr == m.0)).map(|m| format!("{}: {}", name_of(bt, m.0, uid), m.1));
        Info {
            state: String::from(state),
            powered,
            ready,
            controller: format!("{}{}", transport::CHIP, if bt.host.firmware.is_empty() { String::new() } else { format!(" ({})", bt.host.firmware) }),
            address: if ready { bt.host.addr.to_string() } else { String::new() },
            discovering: bt.host.discovering(),
            ask,
            message,
        }
    })
}

pub fn devices(uid: u32) -> Result<Vec<Seen>, String> {
    with(|bt| {
        bt.host
            .views(uid)
            .into_iter()
            .map(|v| Seen { addr: v.addr.to_string(), name: v.name, kind: v.kind.word(), paired: v.paired, connected: v.connected, busy: v.busy, le: v.le, rssi: v.rssi })
            .collect()
    })
}

fn parse(addr: &str) -> Result<Addr, String> {
    Addr::parse(addr).ok_or_else(|| format!("{addr} is not a Bluetooth address"))
}

pub fn set_power(on: bool) -> Result<(), String> {
    with(|bt| {
        if !bt.host.ready() {
            return Err(String::from("Bluetooth is still starting"));
        }
        bt.host.set_power(on);
        println!("bluetooth: turned {}", if on { "on" } else { "off" });
        Ok(())
    })?
}

pub fn discover() -> Result<(), String> {
    with(|bt| bt.host.discover(us(timer::now())))?
}

pub fn connect(addr: &str, uid: u32) -> Result<(), String> {
    let a = parse(addr)?;
    with(|bt| bt.host.connect(a, uid, us(timer::now())))?
}

pub fn disconnect(addr: &str) -> Result<(), String> {
    let a = parse(addr)?;
    with(|bt| bt.host.disconnect(a))
}

pub fn forget(addr: &str, uid: u32) -> Result<(), String> {
    let a = parse(addr)?;
    with(|bt| bt.host.forget(a, uid))?
}

pub fn answer(text: &str, uid: u32) -> Result<(), String> {
    let a = match text.trim() {
        "yes" | "y" | "ok" => Answer::Confirm(true),
        "no" | "n" | "cancel" => Answer::Confirm(false),
        t if !t.is_empty() && t.len() <= 6 && t.bytes().all(|c| c.is_ascii_digit()) => Answer::Passkey(t.parse().unwrap_or(0)),
        _ => return Err(String::from("answer yes, no or the 6-digit passkey")),
    };
    with(|bt| {
        if bt.host.attempt_owner() != Some(uid) {
            return Err(String::from("nothing is waiting for an answer"));
        }
        bt.host.answer(a)
    })?
}
