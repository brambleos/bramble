//! mdnsd — the responder side of the multicast name service (RFC 6762, RFC 6763).
//!
//! The kernel already carries the browser: it joins the group, asks who is around, and keeps the
// answers in a cache (`src/netfs/browse.rs`). Nothing on the wire answers yet, so this daemon
// does the other half of the conversation. It stands on the same port the browser listens on —
// the two share it, the way the RFC says they must (RFC 6762 5) — joins the group on every
// interface that has an address, and answers the questions the browser asks: what is
// `bramble.local`, what kinds of service it offers, and where each one sits.
//!
//! What it advertises is what is actually listening: the screen, the shell and its files, each
// on the port its daemon saved when it started, each withdrawn again — with the goodbye the RFC
// requires (RFC 6762 10.1) — the moment it stops.
//!
//! The one socket the daemon owns is a raw one, opened with the call the kernel answers for a
// program of this shape, because the sharing flag must be set before the bind and the library
// will not set it there; everything the socket does, the kernel's own sockets do too.

use std::io::{Read, Write};
use std::os::raw::c_void;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::Instant;

use launchd::{client, mdns, sys};

// --------------------------------------------------------------------------- the commands

const TARGET: &str = "system/com.bramble.mdnsd";
/// What `mdnsd status` reads. In /tmp because a service with no more rights than this one has can
/// write there and not in /var/run.
const STATUS_FILE: &str = "/tmp/com.bramble.mdnsd.status";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        None | Some("-D") | Some("--daemon") => match daemon() {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("mdnsd: {e}");
                1
            }
        },
        Some("status") => status(),
        Some("refresh") => refresh(),
        Some(s) => {
            eprintln!("usage: mdnsd [-D|status|refresh]");
            eprintln!("mdnsd: unknown command {s}");
            2
        }
    };
    std::process::exit(code);
}

/// The service, as launchd knows it: its process id, or none.
fn running() -> Result<Option<i32>, String> {
    let r = client::request(&[String::from("print"), String::from(TARGET)])?;
    if r.status != 0 {
        return Ok(None);
    }
    Ok(r.text.lines().find_map(|l| l.trim().strip_prefix("pid = ")?.parse().ok()))
}

/// What the daemon reports: that it runs, and what it claims.
fn status() -> i32 {
    match running() {
        Ok(Some(pid)) => {
            eprintln!("mdnsd: the name service is running (pid {pid})");
            if let Ok(text) = std::fs::read_to_string(STATUS_FILE) {
                for line in text.lines() {
                    eprintln!("  {line}");
                }
            }
            0
        }
        Ok(None) => {
            eprintln!("mdnsd: the name service is not running");
            3
        }
        Err(e) => {
            eprintln!("mdnsd: {e}");
            1
        }
    }
}

/// Ask the running daemon to look at the machine again and announce what it finds.
fn refresh() -> i32 {
    match running() {
        Ok(Some(pid)) => {
            if unsafe { sys::kill(pid, sys::SIGHUP) } == 0 {
                eprintln!("mdnsd: asked to look again");
                0
            } else {
                eprintln!("mdnsd: the daemon at pid {pid} will not take the signal");
                1
            }
        }
        Ok(None) => {
            eprintln!("mdnsd: not running, so there is nothing to ask");
            3
        }
        Err(e) => {
            eprintln!("mdnsd: {e}");
            1
        }
    }
}

// --------------------------------------------------------------------------- the daemon

const PORT: u16 = 5353;
const GROUP4: [u8; 4] = [224, 0, 0, 251];
const SECOND: u64 = 1_000_000;
/// A claim goes quiet for this long and it is gone from the table of what the link has said.
const SEEN_FLOOR: u64 = 30 * SECOND;
const SEEN_MAX: usize = 256;
/// The probes of a name, apart, and the gap after the last one before the name may be used
/// (RFC 6762 8.1).
const PROBE_GAP: u64 = 250_000;
const PROBE_COUNT: u8 = 3;
const USE_AFTER: u64 = 500_000;
/// The two first announcements, apart (RFC 6762 8.3).
const ANNOUNCE_GAP: u64 = 1_000_000;
/// The one a probe that loses its tie keeps before it probes again (RFC 6762 8.2).
const DEFER: u64 = 1_000_000;
/// The shared record waits a random slice of a tenth of a second before it is told (RFC 6762 19).
const DELAY_LO: u64 = 20_000;
const DELAY_HI: u64 = 120_000;
/// The room the read takes, and the datagrams one wake takes in.
const ROOM: usize = mdns::MAX_PACKET + 1024;
const DRAIN: i32 = 64;
/// The look at the machine again: the addresses and the services, when no event comes in.
/// A minute, the slowest the job lets it look: the fast changes come in on the inotify of the
/// service files and on the hang-up signal, and this is the net that catches what they miss.
const VITALS: u64 = 60 * SECOND;
/// The re-look while a service's file has appeared but its listener is not answering yet:
/// the daemon writes the file before the server binds, and this bounds the wait for the proof.
const RECONCILE: u64 = 3 * SECOND;
/// How many looks a service that does not come up is given.
const LOOKS: u32 = 10;
/// Fifteen conflicts from one address in ten seconds is an attack, not a name (RFC 6762 8.4).
const DOS_LIMIT: usize = 15;
/// How many conflicts are remembered, the oldest out first.
const DOS_MAX: usize = 256;
const DOS_WINDOW: u64 = 10 * SECOND;

static TERM: AtomicBool = AtomicBool::new(false);
static HUP: AtomicBool = AtomicBool::new(false);

/// The write end of the pipe that wakes the poll: a signal handler may not ask the kernel
/// for much, but the write of one byte to a pipe is among what it may.
static SIGPIPE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_term(_: i32) {
    TERM.store(true, Ordering::Relaxed);
    unsafe {
        let _ = sys::write(SIGPIPE.load(Ordering::Relaxed), b"\0".as_ptr() as *const c_void, 1);
    }
}
extern "C" fn on_hup(_: i32) {
    HUP.store(true, Ordering::Relaxed);
    unsafe {
        let _ = sys::write(SIGPIPE.load(Ordering::Relaxed), b"\0".as_ptr() as *const c_void, 1);
    }
}

/// The clock of the daemon, in microseconds from its own start, the time every schedule in it
/// keeps.
struct Clock {
    t0: Instant,
}

impl Clock {
    fn new() -> Self {
        Self { t0: Instant::now() }
    }
    fn now(&self) -> u64 {
        self.t0.elapsed().as_micros() as u64
    }
}

/// A number between two, from the machine's own randomness.
fn rand_in(lo: u64, hi: u64) -> u64 {
    let Ok(mut f) = std::fs::File::open("/dev/urandom") else {
        return lo;
    };
    let mut b = [0u8; 8];
    if f.read_exact(&mut b).is_err() {
        return lo;
    }
    lo + (u64::from_le_bytes(b) % (hi - lo))
}

/// The address the way the caller's shape writes a datagram's, a sixteen-byte sockaddr.
fn sockaddr4(ip: [u8; 4], port: u16) -> [u8; 16] {
    let mut a = [0u8; 16];
    a[0..2].copy_from_slice(&2u16.to_le_bytes());
    a[2..4].copy_from_slice(&port.to_be_bytes());
    a[4..8].copy_from_slice(&ip);
    a
}

fn dot4(a: [u8; 4]) -> String {
    format!("{}.{}.{}.{}", a[0], a[1], a[2], a[3])
}

#[derive(Clone, Debug)]
struct Iface {
    name: String,
    v4: [u8; 4],
    prefix: u8,
    /// Whether the multicast goes out of it: a tunnel interface carries the group nowhere
    /// the wire can hear it, so the group is not joined on it and no name is told by it
    //.
    mc: bool,
}

/// The interfaces with a fourth-family address, the way the kernel lists them; the loopback
/// is not one of them, because a name that goes out the wire does not claim it (RFC 6762 9,
/// 14), and neither is a tunnel: a name that goes out a tunnel is a name the wire does not
/// carry.
fn ifaces() -> Vec<Iface> {
    let Ok(text) = std::fs::read_to_string("/proc/net/if_inet") else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|l| {
            let (name, rest) = l.split_once(' ')?;
            if name == "lo" {
                return None;
            }
            let (ip, prefix) = rest.split_once('/')?;
            let a = ip.split('.').map(|p| p.parse::<u8>()).collect::<Result<Vec<_>, _>>().ok()?;
            let prefix = prefix.parse::<u8>().ok()?;
            (a.len() == 4 && prefix <= 32 && a[0] != 127).then_some(Iface {
                name: name.into(),
                v4: [a[0], a[1], a[2], a[3]],
                prefix,
                mc: !name.starts_with("wg") && !name.starts_with("tun") && !name.starts_with("tap"),
            })
        })
        .collect()
}

/// The names and the types of the records, the key the one-second rate is kept by
/// (RFC 6762 6.2).
fn pairs<'a>(rs: impl IntoIterator<Item = &'a mdns::Record>) -> Vec<(String, u16)> {
    rs.into_iter().map(|r| (r.name.to_ascii_lowercase(), r.rtype)).collect()
}

/// The name the machine goes by: the first label of what the system set for it. `bramble`,
/// `bramble.local` and `bramble.lan` all name the same host, and only the first label goes
/// on the wire (RFC 6763 1); it is made safe for a label and cut to
/// what a label may be (RFC 1035 2.3).
fn read_hostname() -> String {
    let text = std::fs::read_to_string("/etc/hostname").unwrap_or_default();
    let label = text
        .trim()
        .split('.')
        .next()
        .unwrap_or("");
    let label: String = label
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_ascii_lowercase();
    let label = &label.as_bytes()[..label.len().min(63)];
    let label = std::str::from_utf8(label).map(String::from).unwrap_or_default();
    if label.is_empty() {
        String::from("bramble")
    } else {
        label
    }
}

#[derive(Clone, Copy)]
struct Slot {
    kind: &'static str,
    file: &'static str,
    addr: &'static str,
    job: &'static str,
}

/// The services the node can offer, and where each one says what port it took and where its
/// listener stands: the screen, the shell, and the files the shell carries. The job is the
/// one launchd keeps for the service: the word that it runs comes from launchd, not from a
/// trial connection.
const SLOTS: [Slot; 3] = [
    Slot { kind: "_rfb._tcp", file: "/root/.vnc/port", addr: "/root/.vnc/addr", job: "system/com.bramble.vncd" },
    Slot { kind: "_ssh._tcp", file: "/root/.dropbear/port", addr: "/root/.dropbear/addr", job: "system/com.bramble.sshd" },
    Slot { kind: "_sftp-ssh._tcp", file: "/root/.dropbear/port", addr: "/root/.dropbear/addr", job: "system/com.bramble.sshd" },
];

/// The text of each service, length byte and all (RFC 6763 6).
fn txt_of(_i: usize) -> &'static [u8] {
    b"\0"
}

/// The port a service saved when it started, or none.
fn port_of(file: &str) -> Option<u16> {
    let text = std::fs::read_to_string(file).ok()?;
    text.trim().parse().ok().filter(|p| (1..=65535).contains(p))
}

/// The place the service's listener stands, written down by the service itself when it
/// binds: the box's own address means a listener the wire cannot reach, and the name is
/// not told for it. Nothing written means the listener is on the
/// wire, the way it always stood.
fn loopback_of(file: &str) -> bool {
    matches!(std::fs::read_to_string(file).ok().map(|t| t.trim().to_string()),
        Some(a) if a == "127.0.0.1" || a == "::1" || a == "localhost")
}

/// The port of a service that has its file, can be reached from outside, and whose job launchd has.
fn slot_live(slot: &Slot) -> Option<u16> {
    let port = port_of(slot.file)?;
    if loopback_of(slot.addr) {
        return None;
    }
    let r = client::request(&[String::from("print"), String::from(slot.job)]).ok()?;
    (r.status == 0).then_some(port)
}

/// The services launchd is told to keep off, by label: the file of one of these is not a
/// service on the wire, no matter what the file says.
fn disabled_labels() -> Vec<String> {
    let Ok(r) = client::request(&[String::from("print-disabled"), String::from("system")]) else {
        return Vec::new();
    };
    r.text
        .lines()
        .filter_map(|l| {
            let l = l.trim();
            let Some(i) = l.find("=> disabled") else {
                return None;
            };
            let label = l[..i].trim().trim_matches(|c| c == '"' || c == '{' || c == '}' || c == ',');
            (!label.is_empty() && !label.contains(' ')).then(|| label.to_string())
        })
        .collect()
}

/// The name launchd knows the service by.
fn slot_label(s: &Slot) -> &'static str {
    match s.kind {
        "_rfb._tcp" => "com.bramble.vncd",
        _ => "com.bramble.sshd",
    }
}

// --------------------------------------------------------------------------- the state

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    /// Asking whether the name is free (RFC 6762 8).
    Probing,
    /// The name is claimed; the first announcements go (RFC 6762 8.3).
    Announcing,
    /// The name is used and kept, and quiet.
    Settled,
}

/// What another node has said it claims, and when, from where. The value is kept as the
/// bytes of the rdata, the way the tie of the RFC compares them (RFC 6762 8.2), not as a
/// spelling of it, because a spelling is not an ordering of the bytes.
#[derive(Clone)]
struct Seen {
    name: String,
    rtype: u16,
    val: Vec<u8>,
    src: [u8; 4],
    at: u64,
}

/// A reply that waits its slice of a tenth of a second before it goes (RFC 6762 19), or the
/// one-second rate of the records it holds (RFC 6762 6.2). There is one of them per set of
/// records that is owed, not one per question: a multicast reply carries no question (6), so
/// a thousand spellings of the same name owe the same reply, and the set cannot grow.
struct Pending {
    at: u64,
    buf: Vec<u8>,
    recs: Vec<(String, u16)>,
}

/// The state of the name, from its first question to its quiet.
struct State {
    clock: Clock,
    fd: i32,
    ino: i32,
    /// The read end of the pipe that wakes the poll when a signal is handled (or -1 when
    /// the pipe could not be opened, when the wake is after the next deadline instead).
    sigfd: i32,
    /// Whether a trace was asked for (`open_trace`).
    tracing: bool,
    /// What the state file says.
    stated: String,
    /// The moment the daemon began, the floor of the budget a box with no address is given
    /// to get one.
    start: u64,
    watched: Vec<String>,
    base: String,
    label: String,
    v4: Vec<[u8; 4]>,
    /// The same addresses, each with the mark that says whether the multicast goes out of
    /// it: a claim is told by every interface, but the group is joined and the claim goes
    /// out only by the ones the wire can hear.
    v4mc: Vec<([u8; 4], bool)>,
    port: [u16; 3],
    svc: [bool; 3],
    phase: Phase,
    /// The start of the present probe or announce run.
    t0: u64,
    probes: u8,
    anns: u8,
    /// The moment the present probing run hands over: the last probe out, and the quiet after
    /// it.
    handover: u64,
    /// A conflict seen on the present name, from a response that says it is taken.
    name_conflict: bool,
    /// When a lost tie-break makes the node wait before it takes a new name (RFC 6762 8.2.3).
    defer_until: u64,
    /// The interfaces the group is joined on, by name.
    join: Vec<String>,
    seen: Vec<Seen>,
    pending: Vec<Pending>,
    /// The conflicts one address has caused, and when: the count of them in a window, the
    /// one the RFC uses to tell an attack from a name (RFC 6762 8.4).
    dos: Vec<([u8; 4], u64)>,
    last_rescan: u64,
    /// The links the claims stand on, with their prefixes, the test of a same-link sender
    /// (RFC 6762 11).
    links: Vec<([u8; 4], u8)>,
    /// When a record of the node was last told by the multicast: the one-second rate
    /// (RFC 6762 6.2).
    sent: Vec<(String, u16, u64)>,
    /// The last copies the node has put on the group, so a copy of them that comes back
    /// the loopback of the group is not read for a question of somebody else.
    sent_bufs: Vec<Vec<u8>>,
    /// The next look at the addresses and the services, when no event comes in.
    next_vitals: u64,
    /// A short re-look while a service's file has appeared but its listener is not answering
    /// yet: the daemon writes the file before the server binds, and the two are reconciled by
    /// a bounded retry rather than a clock.
    svc_retry: Option<u64>,
    looks: u32,
}

impl State {
    /// The records the node claims, host and services, in the shape the codec carries.
    fn records(&self) -> Vec<mdns::Record> {
        let host = mdns::Host {
            label: self.label.clone(),
            v4: self.v4.clone(),
            v6: Vec::new(),
        };
        let services: Vec<mdns::Service> = SLOTS
            .iter()
            .enumerate()
            .filter(|(i, _)| self.svc[*i])
            .map(|(i, s)| mdns::Service {
                kind: s.kind,
                port: self.port[i],
                txt: txt_of(i),
            })
            .collect();
        mdns::all_records(&host, &services)
    }

    /// Whether an address is one of the node's own.
    fn mine(&self, a: [u8; 4]) -> bool {
        self.v4.contains(&a)
    }

    /// Whether a record is one the node itself claims, at the value it claims: the loopback
    /// of the group brings those back to the socket, and they are not a conflict.
    fn is_mine(&self, r: &mdns::Record) -> bool {
        self.records()
            .iter()
            .any(|m| m.name == r.name && m.rtype == r.rtype && m.data == r.data)
    }

    /// Whether an address is on one of the links the node stands on: the only sender a
    /// datagram is put back to in unicast (RFC 6762 11).
    fn on_link(&self, a: [u8; 4]) -> bool {
        let ua = u32::from_be_bytes(a);
        self.links.iter().any(|(ip, pfx)| {
            let mask = if *pfx == 0 { 0 } else { u32::MAX << (32 - *pfx) };
            (ua & mask) == (u32::from_be_bytes(*ip) & mask)
        })
    }

    /// The moment the records are allowed to be told again by the multicast: the second no
    /// record goes out twice in (RFC 6762 6.2).
    /// The moment the records may be told again: one second after the latest telling of any
    /// of them (RFC 6762 6.2). Zero, when the rate is not holding any of them.
    fn quiet_until(&self, recs: &[(String, u16)]) -> u64 {
        let now = self.clock.now();
        let mut t = 0;
        for (n, ty, at) in &self.sent {
            if now.saturating_sub(*at) < SECOND && recs.iter().any(|(n2, ty2)| *n2 == *n && *ty2 == *ty) {
                t = t.max(*at + SECOND);
            }
        }
        t
    }

    /// That the records have been told, so the rate of the second is kept (RFC 6762 6.2).
    fn note_sent(&mut self, recs: &[mdns::Record]) {
        self.note_sent_pairs(&pairs(recs.iter()));
    }

    fn note_sent_pairs(&mut self, recs: &[(String, u16)]) {
        let now = self.clock.now();
        for (n, ty) in recs {
            match self.sent.iter_mut().find(|(n2, ty2, _)| *n2 == *n && *ty2 == *ty) {
                Some(s) => s.2 = now,
                None => self.sent.push((n.clone(), *ty, now)),
            }
        }
        self.prune(now);
    }

    /// One transmission to the group, out of every interface the claim stands on and the
    /// wire can hear: a tunnel interface is left out, because the group joined on it goes
    /// nowhere and the claim told by it is not on the wire.
    fn send(&mut self, pkt: &[u8]) {
        // The copy that comes back the loopback of the group is recognized by these.
        self.sent_bufs.push(pkt.to_vec());
        if self.sent_bufs.len() > 8 {
            self.sent_bufs.remove(0);
        }
        let grp = sockaddr4(GROUP4, PORT);
        let out: Vec<&[u8; 4]> = self.v4mc.iter().filter(|(_, m)| *m).map(|(a, _)| a).collect();
        self.trace(|| format!("send {}B via {} iface", pkt.len(), out.len()));
        if out.is_empty() {
            sys::sendto(self.fd, pkt, &grp);
            return;
        }
        for a in out.iter().copied() {
            // An `ip_mreqn`: the group, the interface it leaves by, and no number, so the
            // address names it (RFC 3493 5.1).
            let mut m = [0u8; 12];
            m[0..4].copy_from_slice(&GROUP4);
            m[4..8].copy_from_slice(a);
            unsafe { sys::setsockopt(self.fd, sys::IPPROTO_IP, sys::IP_MULTICAST_IF, m.as_ptr() as *const c_void, 12) };
            sys::sendto(self.fd, pkt, &grp);
        }
    }

    /// A reply to one address, the way a querier that asked for one is answered (RFC 6762
    /// 6.7, 12): straight back to the address and the port the query came from.
    fn reply_to(&mut self, pkt: &[u8], src: [u8; 4], port: u16) {
        let a = sockaddr4(src, port);
        let _ = sys::sendto(self.fd, pkt, &a);
    }

    /// The group joined on every interface the claim stands on, and unjoined on the ones it
    /// no longer does.
    fn sync_joins(&mut self, ifaces: &[Iface]) {
        let mut keep = Vec::new();
        for i in ifaces {
            if !i.mc {
                // The group is not joined on a tunnel interface, and a join made before the
                // filter was there is let go.
                continue;
            }
            if !self.joined(&i.name) {
                let mut m = [0u8; 8];
                m[0..4].copy_from_slice(&GROUP4);
                m[4..8].copy_from_slice(&i.v4);
                let jm = unsafe { sys::setsockopt(self.fd, sys::IPPROTO_IP, sys::IP_ADD_MEMBERSHIP, m.as_ptr() as *const c_void, 8) };
                if jm == 0 {
                    keep.push(i.name.clone());
                }
            } else {
                keep.push(i.name.clone());
            }
        }
        for n in self.joined_names() {
            if !keep.iter().any(|k| k == &n) {
                if let Some(i) = ifaces.iter().find(|i| i.name == n) {
                    let mut m = [0u8; 8];
                    m[0..4].copy_from_slice(&GROUP4);
                    m[4..8].copy_from_slice(&i.v4);
                    let _ = unsafe { sys::setsockopt(self.fd, sys::IPPROTO_IP, sys::IP_DROP_MEMBERSHIP, m.as_ptr() as *const c_void, 8) };
                }
            }
        }
        self.join = keep;
    }

    fn joined(&self, n: &str) -> bool {
        self.join.iter().any(|x| x == n)
    }

    fn joined_names(&self) -> Vec<String> {
        self.join.clone()
    }

    /// The watch on the folders where the services keep their ports.
    fn watch(&mut self, dir: &str) {
        if self.ino < 0 || self.watched.iter().any(|w| w == dir) {
            return;
        }
        let mask = sys::IN_CREATE | sys::IN_DELETE | sys::IN_CLOSE_WRITE | sys::IN_MODIFY;
        if sys::ino_add(self.ino, dir, mask) >= 0 {
            self.watched.push(String::from(dir));
        }
    }

    /// Look at the machine again: its addresses, its services, its groups, its watches. What
    /// changed is told: the withdrawn shared record with a goodbye for its old value, and the
    /// changed set announced twice (RFC 6762 8.4).
    fn rescan(&mut self) {
        self.open_trace();
        // A state file that is gone, or a link in its place, is written again.
        if !std::fs::symlink_metadata(STATUS_FILE).is_ok_and(|m| m.is_file()) {
            self.stated.clear();
        }
        let now = self.clock.now();
        self.last_rescan = now;
        self.next_vitals = now + VITALS;
        // The box that has no address yet is given a short look until it gets one: the
        // first address the kernel takes is the one the daemon stands on, and it may be a
        // little while after the daemon starts; two minutes after that the look goes back
        // to the minute.
        if self.v4.is_empty() && now - self.start < 2 * 60 * SECOND {
            self.next_vitals = now + 2 * SECOND;
        }
        // The name the box goes by, read again: the file may have been written since the
        // last look, and a rename is a goodbye of the old name and a fresh asking of the
        // new one, not a silent change on the wire.
        let new_base = read_hostname();
        if new_base != self.base {
            self.trace(|| format!("rescan rename: {} -> {}", self.base, new_base));
            self.base = new_base.clone();
            if new_base != self.label {
                self.goodbye_all();
                self.label = new_base;
                self.name_conflict = false;
                self.start_probing();
            }
            return;
        }
        let old = self.records();
        let ifaces = ifaces();
        self.v4 = ifaces.iter().map(|i| i.v4).collect();
        self.v4mc = ifaces.iter().map(|i| (i.v4, i.mc)).collect();
        self.links = ifaces.iter().map(|i| (i.v4, i.prefix)).collect();
        self.sync_joins(&ifaces);
        let disabled = disabled_labels();
        let mut waiting = false;
        for i in 0..3 {
            let s = &SLOTS[i];
            let on_file = port_of(s.file);
            // The file is read, launchd is asked whether the job stands, and the service's
            // own word of where it stands is read: a service told off by its name, or a
            // listener on the box's own address, is not on the wire.
            let live = slot_live(s).filter(|_| !disabled.iter().any(|d| d == slot_label(s)));
            match (self.svc[i], live) {
                (true, Some(p)) => self.port[i] = p,
                (true, None) => self.svc[i] = false,
                (false, Some(p)) => {
                    self.svc[i] = true;
                    self.port[i] = p;
                }
                (false, None) => {
                    // The file is there but its listener is not answering yet: the daemon
                    // wrote it before the server bound. A bounded re-look reconciles the
                    // two.
                    // A service that was switched off leaves its file too, so this ends.
                    waiting |= on_file.is_some() && !loopback_of(s.addr) && !disabled.iter().any(|d| d == slot_label(s));
                }
            }
        }
        self.looks = if waiting { self.looks + 1 } else { 0 };
        self.svc_retry = (waiting && self.looks <= LOOKS).then(|| self.clock.now() + RECONCILE);
        // The watch stands on the folder a service file is in; the folder that is not there
        // yet is watched where it will appear, its parent, so the daemon hears the folder
        // come to be.
        self.watch("/root");
        for dir in ["/root/.vnc", "/root/.dropbear"] {
            if std::path::Path::new(dir).exists() {
                self.watch(dir);
            }
        }
        let new = self.records();
        if old != new && self.phase == Phase::Settled {
            // Every record that was claimed and is not anymore is told goodbye for the value
            // it wore, shared and unique alike, so the reader's cache forgets it now and not
            // at the end of its time to live (RFC 6762 8.4, 10.1).
            let gone: Vec<mdns::Record> = old
                .iter()
                .filter(|r| !new.iter().any(|x| x.name == r.name && x.rtype == r.rtype && x.data == r.data))
                .cloned()
                .collect();
            if !gone.is_empty() {
                self.send(&mdns::announce(&gone, true));
                self.note_sent(&gone);
            }
            // A name that was not claimed a moment ago must be asked about before it is used,
            // and the asking is the run of probes; a name that has only changed its value is
            // reannounced, its flush bit taking the old value out (RFC 6762 8.1, 8.4).
            if new.iter().any(|r| !old.iter().any(|x| x.name == r.name)) {
                self.start_probing();
            } else {
                self.phase = Phase::Announcing;
                self.t0 = self.clock.now();
                self.anns = 0;
            }
        }
        // While probing or announcing, the next packet of the run carries the new set.
    }

    /// The new name, once the old one is spoken for: a number at the end, incremented if one
    /// is already there (RFC 6762 9, RFC 6763 Appendix D).
    fn rename(&mut self) {
        let label = self.label.clone();
        let next = match label.rsplit_once('-') {
            Some((head, tail)) if !head.is_empty() && !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) => {
                let n = tail.parse::<u64>().unwrap_or(1) + 1;
                format!("{head}-{n}")
            }
            _ => format!("{label}-2"),
        };
        self.trace(|| format!("rename {label} -> {next}"));
        self.label = next;
    }

    /// The probe for the present claim: the questions and the proposal, as the RFC has them
    /// (RFC 6762 8.1, 8.2).
    fn send_probe(&mut self) {
        let q = mdns::probe_questions(&mdns::Host {
            label: self.label.clone(),
            v4: self.v4.clone(),
            v6: Vec::new(),
        }, &SLOTS
            .iter()
            .enumerate()
            .filter(|(i, _)| self.svc[*i])
            .map(|(i, s)| mdns::Service {
                kind: s.kind,
                port: self.port[i],
                txt: txt_of(i),
            })
            .collect::<Vec<_>>());
        let records = self.records();
        if q.is_empty() && records.is_empty() {
            // Nothing is asked for and nothing is claimed, so there is no probe to be sent: a
            // packet with neither is only noise on the link (RFC 6762 8.1 asks for what the
            // node will claim, and here it claims nothing).
            self.probes += 1;
            self.handover = self.t0 + (PROBE_COUNT as u64 - 1) * PROBE_GAP + USE_AFTER;
            return;
        }
        // The RFC's answer to the attack: fifteen or more conflicts from one address in the
        // last ten seconds, and each further probe of the name waits five seconds before it
        // goes (RFC 6762 8.4). The wait is a slow-down, not a block: no address is shut out
        // for ever, and the probing resumes as soon as the count in the window comes down.
        let now = self.clock.now();
        if self.dos_active(now) {
            self.t0 = now + 5 * SECOND;
            self.handover = self.t0 + (PROBE_COUNT as u64 - 1) * PROBE_GAP + USE_AFTER;
            return;
        }
        self.send(&mdns::probe(&q, &records));
        self.note_sent(&records);
        self.probes += 1;
        self.handover = self.t0 + (PROBE_COUNT as u64 - 1) * PROBE_GAP + USE_AFTER;
    }

    /// The start of a probing run for the present name: the first probe out at once.
    fn start_probing(&mut self) {
        if self.records().is_empty() {
            // Nothing to claim and nothing to ask for, so the run is a settled one of nothing
            // instead of three empty probes and two empty announcements on the link.
            self.trace(|| "start_probing: no records, settle".to_string());
            self.phase = Phase::Settled;
            return;
        }
        self.trace(|| format!("start_probing label={}", self.label));
        self.phase = Phase::Probing;
        self.t0 = self.clock.now();
        self.probes = 0;
        self.anns = 0;
        self.name_conflict = false;
        self.send_probe();
    }

    /// The goodbye for everything the node claims, the one a leaving node owes (RFC 6762
    /// 10.1).
    fn goodbye_all(&mut self) {
        let records = self.records();
        self.trace(|| format!("goodbye_all {} recs", records.len()));
        self.send(&mdns::announce(&records, true));
        self.note_sent(&records);
    }

    /// The next moment something is owed, so the wait of the loop is not longer than it
    /// needs to be.
    fn next_deadline(&self) -> u64 {
        let now = self.clock.now();
        let mut next = now + VITALS;
        if self.next_vitals < next {
            next = self.next_vitals;
        }
        if let Some(r) = self.svc_retry {
            next = next.min(r);
        }
        match self.phase {
            Phase::Probing => {
                // The next probe, where there is one; the RFC sets its floor at 250 ms
                // (RFC 6762 8.1), and a probe sent late is a probe the loop was asleep for.
                if self.probes < PROBE_COUNT {
                    next = next.min(self.t0 + (self.probes as u64) * PROBE_GAP);
                }
                next = next.min(self.handover);
                if self.defer_until > 0 {
                    next = next.min(self.defer_until);
                }
            }
            Phase::Announcing => {
                // Likewise the next announcement, a second apart (RFC 6762 8.3): the loop sleeps
                // to it instead of polling in a spin while it waits.
                if self.anns < 2 {
                    next = next.min(self.t0 + (self.anns as u64) * ANNOUNCE_GAP);
                }
            }
            Phase::Settled => {}
        }
        for p in &self.pending {
            next = next.min(p.at);
        }
        next
    }

    /// The step of the run: whatever the schedule owes now goes.
    fn tick(&mut self) {
        let now = self.clock.now();
        match self.phase {
            Phase::Probing => {
                while self.phase == Phase::Probing && self.probes < PROBE_COUNT && now >= self.t0 + (self.probes as u64) * PROBE_GAP {
                    self.send_probe();
                }
                // The defer of a lost tie: the name is still held, so the wait is run out;
                // when it is over, a new name is taken if the name is still held, the old
                // one kept if it has gone (RFC 6762 8.2.3). The fire is read before the
                // handover step, so the step does not roll the wait out again at the very
                // moment it is to be decided on.
                if self.phase == Phase::Probing && self.defer_until > 0 && now >= self.defer_until {
                    self.defer_until = 0;
                    let held = self.still_held();
                    self.trace(|| format!("defer fire held={} seen={}", held, self.seen.len()));
                    if held {
                        self.goodbye_all();
                        self.rename();
                        self.start_probing();
                    } else {
                        self.name_conflict = false;
                        self.phase = Phase::Announcing;
                        self.t0 = now;
                        self.anns = 0;
                    }
                }
                if self.phase == Phase::Probing && now >= self.handover {
                    self.handover_step();
                }
            }
            Phase::Announcing => {
                if self.records().is_empty() {
                    // Nothing left to announce, so the cycle ends instead of putting two empty
                    // packets on the link; the next claim starts its own cycle.
                    self.phase = Phase::Settled;
                } else {
                    while self.phase == Phase::Announcing && self.anns < 2 && now >= self.t0 + (self.anns as u64) * ANNOUNCE_GAP {
                        let records = self.records();
                        self.send(&mdns::announce(&records, false));
                        self.note_sent(&records);
                        self.anns += 1;
                    }
                    if self.phase == Phase::Announcing && self.anns >= 2 {
                        self.phase = Phase::Settled;
                    }
                }
            }
            Phase::Settled => {}
        }
        // The replies that are owed: the one the rate has let go is sent, the one told again
        // while it waited is put back to the moment it may go (RFC 6762 6.2). A reply that is
        // not yet due is kept, not dropped, until its moment comes.
        let all = std::mem::take(&mut self.pending);
        let mut due = Vec::new();
        for p in all {
            if p.at <= now {
                due.push(p);
            } else {
                self.pending.push(p);
            }
        }
        for mut p in due {
            let t = self.quiet_until(&p.recs);
            if t <= now {
                self.send(&p.buf);
                self.note_sent_pairs(&p.recs);
            } else {
                p.at = t;
                self.pending.push(p);
            }
        }
        self.prune(now);
    }

    /// The hand-over of a probing run: the name is used, or given up for a new one.
    fn handover_step(&mut self) {
        let now = self.clock.now();
        if self.name_conflict {
            if self.still_held() {
                let d = rand_in(5 * SECOND, 10 * SECOND);
                self.trace(|| format!(
                    "handover conflict held defer={}+{}s seen={}",
                    now,
                    d / 1_000_000,
                    self.seen.len()
                ));
                // The name is still held by another: the one who loses the tie waits a random
                // number of seconds before it takes a new one (RFC 6762 8.2.3). The next
                // handover is at the end of that wait, so the step does not fire again while
                // the wait is running and roll it out for ever.
                self.defer_until = now + d;
                self.handover = self.defer_until;
                return;
            }
            // The one it was contended with is gone: the name is free, and it is claimed.
            self.trace(|| format!("handover conflict not-held seen={}", self.seen.len()));
            self.name_conflict = false;
        } else {
            self.trace(|| format!("handover clean seen={}", self.seen.len()));
        }
        self.phase = Phase::Announcing;
        self.t0 = now;
        self.anns = 0;
    }

    /// Whether a claim that is not yet stale holds a value that is the later one, for a name
    /// the node itself holds: the tie of the RFC, read at the moment it decides — at the end
    /// of the re-probe, not when the claim was first seen (RFC 6762 8.2, 9). The values are compared as the bytes the rdata is, the way the tie is
    /// written, not as a spelling of them.
    fn still_held(&self) -> bool {
        let now = self.clock.now();
        let mine = self.records();
        for s in &self.seen {
            if self.mine(s.src) || now.saturating_sub(s.at) >= SEEN_FLOOR {
                continue;
            }
            if mine
                .iter()
                .any(|m| m.name.to_ascii_lowercase() == s.name && m.rtype == s.rtype && m.unique() && mdns::bytes_later(&s.val, &mdns::rdata_bytes(&m.data)))
            {
                return true;
            }
        }
        false
    }

    /// The conflict is counted, for the window the RFC keeps (RFC 6762 8.4).
    fn note_conflict(&mut self, src: [u8; 4], now: u64) {
        if self.dos.len() >= DOS_MAX {
            self.dos.remove(0);
        }
        self.dos.push((src, now));
        self.prune(now);
    }

    /// The window the RFC keeps for the attack, and whether one address is inside it: fifteen
    /// or more conflicts from one address in the last ten seconds (RFC 6762 8.4). It is the
    /// test that slows the probes down, and nothing more: no address is shut out for ever.
    fn dos_active(&self, now: u64) -> bool {
        let mut addrs: Vec<[u8; 4]> = Vec::new();
        for (s, at) in &self.dos {
            if now.saturating_sub(*at) < DOS_WINDOW && !addrs.contains(s) {
                addrs.push(*s);
            }
        }
        addrs.iter().any(|a| {
            self.dos
                .iter()
                .filter(|(s, at2)| *s == *a && now.saturating_sub(*at2) < DOS_WINDOW)
                .count() >= DOS_LIMIT
        })
    }

    fn prune(&mut self, now: u64) {
        self.dos.retain(|(_, at)| now.saturating_sub(*at) < DOS_WINDOW);
        self.seen.retain(|s| now.saturating_sub(s.at) < SEEN_FLOOR);
        self.sent.retain(|(_, _, at)| now.saturating_sub(*at) < SECOND);
        if self.seen.len() > SEEN_MAX {
            let cut = self.seen.len() - SEEN_MAX;
            self.seen.drain(0..cut);
        }
    }

    /// What another node has said it claims: the record kept, the goodbye for it dropped, the
    /// conflict seen.
    fn on_seen(&mut self, p: &mdns::Packet, src: [u8; 4], now: u64) {
        // Only the records for the names this node claims are kept; the rest of the
        // network's traffic is not its business, and it was the keeping of it that made the
        // table grow without a limit (RFC 6762 10).
        let mine = self.records();
        let my_names: Vec<String> = mine.iter().map(|r| r.name.to_ascii_lowercase()).collect();
        for r in p.all() {
            if !my_names.iter().any(|n| *n == r.name.to_ascii_lowercase()) {
                continue;
            }
            if r.ttl == 0 {
                // A goodbye: the claim is withdrawn (RFC 6762 10.1). The proposal a probe
                // carries is a claim not yet made, so it takes nothing back.
                if p.is_response() {
                    self.seen.retain(|s| !(s.name == r.name && s.rtype == r.rtype && s.val == mdns::rdata_bytes(&r.data) && s.src == src));
                }
                continue;
            }
            let val = mdns::rdata_bytes(&r.data);
            match self.seen.iter_mut().find(|s| s.name == r.name && s.rtype == r.rtype && s.val == val && s.src == src) {
                Some(s) => s.at = now,
                None => self.seen.push(Seen {
                    name: r.name.to_ascii_lowercase(),
                    rtype: r.rtype,
                    val,
                    src,
                    at: now,
                }),
            }
        }
    }

    /// What a different claim for one of the node's names does: the tie the RFC keeps, and
    /// the new name when the node is the one that loses it (RFC 6762 9). The claims are the
    /// records the packet has, the proposals it makes, or both.
    fn on_conflict(&mut self, p: &mdns::Packet, src: [u8; 4], now: u64) {
        if self.mine(src) {
            return;
        }
        // The claims are the records the response carries with a time to live, in any of its
        // sections: the answers where a claim is told, the authority where a value is kept,
        // the additional where one rides along. A zero is a withdrawal, and a withdrawal of a
        // claim is not a claim (RFC 6762 10.1).
        let mine = self.records();
        let all: Vec<mdns::Record> = p.all().filter(|r| r.ttl > 0).cloned().collect();
        let c = mdns::conflicts(&mine, &all);
        if c.is_empty() {
            self.trace(|| String::from("resp no-conflict"));
            return;
        }
        self.trace(|| format!(
            "conflict x{} phase={:?}",
            c.len(),
            self.phase
        ));
        // A different value, from a different owner, for a name that is one of mine, is the
        // conflict, whichever of the two is the later one: the node re-probes the name it
        // holds, and the tie is read again at the end of the run — the one with the later
        // value then keeps the name, and the other takes a new one (RFC 6762 9, 8.2). The node is not decided here, at the moment it is seen.
        for (m, t) in &c {
            if t.name == m.name {
                self.note_conflict(src, now);
            }
        }
        self.name_conflict = true;
        match self.phase {
            Phase::Settled | Phase::Announcing => {
                // The name is defended, not given up: a settled node that hears a claim it
                // does not hold goes back to probing the name it already has, and takes a
                // new one only if that probing is lost, in the hand-over that ends the run
                // (RFC 6762 9). A question never does any of this: it is answered, in
                // on_query, and it is not a conflict at all.
                self.name_conflict = true;
                self.phase = Phase::Probing;
                self.t0 = self.clock.now();
                self.probes = 0;
                self.anns = 0;
                self.defer_until = 0;
                self.send_probe();
            }
            Phase::Probing => self.name_conflict = true,
        }
    }

    /// What one query of the packet does: the answer it gets, or the tie it loses, or the
    /// conflict it raises.
    /// The answer to one question of the packet, told the way the RFC asks: to the group, or
    /// straight back to the one who asked when it wanted that (RFC 6762 5.4, 6, 6.7).
    /// The reply to a question for one of the node's names. When the node is the one asked
    /// about a type it does not hold for the name, the reply is the record that says so: the
    /// one that names the next name and carries the mark of the type, not a silence (RFC
    /// 6762 6.1). A probe of the name is answered to the group and at
    /// once; a plain question is answered on the one-second rate, and in unicast when the
    /// one that asked wanted that (RFC 6762 5.4, 6, 6.7).
    fn answer(&mut self, p: &mdns::Packet, q: &mdns::Question, src: [u8; 4], port: u16, now: u64, probe: bool) {
        let mine = self.records();
        let qname = q.name.to_ascii_lowercase();
        let mut answer: Vec<mdns::Record> = match q.qtype {
            mdns::ANY => mine
                .iter()
                .filter(|m| m.name.to_ascii_lowercase() == qname)
                .cloned()
                .collect(),
            t => mine
                .iter()
                .filter(|m| m.name.to_ascii_lowercase() == qname && m.rtype == t)
                .cloned()
                .collect(),
        };
        if answer.is_empty() && !probe && q.qtype != mdns::ANY
            && mine.iter().any(|m| m.name.to_ascii_lowercase() == qname)
        {
            // The type was asked for and is not held: the truth about it is the record that
            // says so, and only for a name the node is the one the question is about (RFC
            // 6762 6.1, 13).
            answer.extend(mdns::nsec(&qname, &mine));
        }
        if answer.is_empty() {
            self.trace(|| format!("answer none {qname} T{} probe={probe}", q.qtype));
            return;
        }
        // The records the one who asked already holds, with at least half of their time to
        // live, are not told again; the ones it does not hold, or holds near their end, are
        // the ones left in. The known are left out, not the whole answer (RFC 6762 7.1).
        let answer: Vec<mdns::Record> = answer
            .into_iter()
            .filter(|a| {
                let an = a.name.to_ascii_lowercase();
                !p.answers.iter().any(|k| {
                    k.name.to_ascii_lowercase() == an && k.rtype == a.rtype && k.data == a.data
                        && (k.ttl as u64) >= (a.ttl as u64) / 2
                })
            })
            .collect();
        if answer.is_empty() {
            self.trace(|| format!("answer known-suppressed {qname} T{} probe={probe}", q.qtype));
            return;
        }
        let x = self.extra(&answer);
        // The probe is the exception: it is asked of the group, and it is answered to the
        // group, never in unicast (RFC 6762 8.2).
        let unicast = !probe && (mdns::qu(q.qclass) || port != PORT);
        // The shared answer goes to the group and repeats no question (RFC 6762 6); the
        // unicast one is the conventional reply, repeating the question and its id, with no
        // authority flag, no cache-flush bit, and a time to live of at most ten seconds
        // (RFC 6762 6.7).
        let buf = if unicast {
            mdns::reply(p.id, Some(q), &answer, &[], &x, true)
        } else {
            mdns::reply(0, None, &answer, &[], &x, false)
        };
        let recs = pairs(answer.iter().chain(x.iter()));
        if unicast {
            // The one that asked in unicast is answered in unicast, and only when it is on a
            // link of the node's own (RFC 6762 5.4, 6.7, 11).
            self.trace(|| format!("answer unicast {}:{} on-link={}", dot4(src), port, self.on_link(src)));
            if self.on_link(src) {
                self.reply_to(&buf, src, port);
            }
            return;
        }
        if probe {
            // The answer to a probe is owed at once, within the 250 ms the RFC allows for
            // it, not on the one-second rate the shared records keep (RFC 6762 6.2, 8.2); it
            // is the one that tells the earlier node the name is taken. It is sent to the
            // group, the way every shared answer is.
            if !self.pending.iter().any(|p| p.recs == recs) {
                self.trace(|| format!("answer probe-now {qname} T{}",
                    answer.iter().map(|r| r.rtype.to_string()).collect::<Vec<_>>().join(",")));
                self.send(&buf);
                self.note_sent_pairs(&recs);
            } else {
                self.trace(|| format!("answer probe-deduped {qname} T{}", q.qtype));
            }
            return;
        }
        // The shared one waits its slice of a tenth of a second (RFC 6762 19), and no
        // multicast reply goes out before the one-second rate of its records is kept
        // (RFC 6762 6.2). A copy of a reply that is already waiting does not go twice.
        let mut at = now;
        if answer.iter().any(|r| !r.unique()) {
            at = at.max(now + DELAY_LO + rand_in(0, DELAY_HI - DELAY_LO));
        }
        at = at.max(self.quiet_until(&recs));
        // The reply is owed once per set of records: a question that asks for records a
        // reply is already waiting with does not make a second one (RFC 6762 6, 7).
        if self.pending.iter().any(|p| p.recs == recs) {
            self.trace(|| format!("answer deduped {qname} T{} at={at} now={now}", q.qtype));
            return;
        }
        if at <= now {
            self.trace(|| format!("answer now {qname} T{} at={at} now={now}", q.qtype));
            self.send(&buf);
            self.note_sent_pairs(&recs);
        } else {
            self.trace(|| format!("answer pending {qname} T{} at={at} now={now} quiet={}", q.qtype, self.quiet_until(&recs)));
            self.pending.push(Pending { at, buf, recs });
        }
    }

    fn on_query(&mut self, p: &mdns::Packet, src: [u8; 4], port: u16, now: u64) {
        let mine = self.records();
        let my_names: Vec<String> = mine.iter().map(|r| r.name.to_ascii_lowercase()).collect();
        for q in &p.questions {
            let qname = q.name.to_ascii_lowercase();
            let unprobed = my_names.iter().any(|n| *n == qname);
            self.trace(|| format!(
                "q {qname} T{} cl={:#06x} unprobed={unprobed} mine-src={} phase={:?} auth={}",
                q.qtype,
                q.qclass,
                self.mine(src),
                self.phase,
                p.authority.len()
            ));
            if self.mine(src) {
                continue;
            }
            let probe = mdns::qu(q.qclass)
                && p.authority.iter().any(|r| r.name.to_ascii_lowercase() == qname);
            if probe && unprobed {
                if self.phase == Phase::Probing {
                    // The asking that proposes a value, for a name the node is asking for:
                    // the tie of the RFC, read on the value each side proposes. The one
                    // with the later value keeps the name and answers, at once, so the
                    // other learns it is taken; the one with the earlier value yields, and
                    // waits before it asks again (RFC 6762 8.2, 9).
                    let mut defer = false;
                    for m in mine.iter().filter(|m| m.name.to_ascii_lowercase() == qname && m.unique()) {
                        let Some(t) = p.authority.iter().find(|t| {
                            t.name.to_ascii_lowercase() == qname && t.rtype == m.rtype
                        }) else {
                            continue;
                        };
                        if t.data != m.data && mdns::rdata_later(&t.data, &m.data) {
                            defer = true;
                        }
                    }
                    if defer {
                        self.note_conflict(src, now);
                        self.name_conflict = true;
                        self.t0 = now + DEFER;
                        self.probes = 0;
                        self.handover = self.t0 + (PROBE_COUNT as u64 - 1) * PROBE_GAP + USE_AFTER;
                        // The node that is the earlier value is yielding the name, so it
                        // does not announce it.
                        self.trace(|| format!("probe defer {qname} phase={:?}", self.phase));
                    } else {
                        // This node holds the same or the later value: the answer to the
                        // asking is the one that tells the other to yield, and it goes at
                        // once, on the 250 ms the RFC allows for the answer to a probe, not
                        // on the one-second rate; to the group, never in unicast (RFC 6762
                        // 6.2, 8.2).
                        self.answer(p, q, src, port, now, true);
                    }
                } else {
                    // A name the node holds, not is asking for, is defended, not given up:
                    // the asking is a question, and a question is never a conflict. The
                    // answer goes at once, on the 250 ms the RFC allows for the answer to a
                    // probe, to the group, for whatever value the one who asks proposes;
                    // it is the answer that tells the asker to yield. A claim with other
                    // data is the fight, and it is the response that starts the re-probe
                    // and, only if that is lost, the new name (RFC 6762 8.2, 9).
                    self.answer(p, q, src, port, now, true);
                }
                continue;
            }
            if !unprobed {
                continue;
            }
            if self.phase == Phase::Probing && !mdns::qu(q.qclass) {
                // A plain question for a name the node is still asking about is not
                // answered (RFC 6762 8.1).
                continue;
            }
            // The name is claimed: a question for it is answered, to the group, or in
            // unicast when the one that asked wanted that (RFC 6762 5.4, 6, 6.7).
            self.trace(|| format!("settled-q {qname} probe=false"));
            self.answer(p, q, src, port, now, false);
        }
    }

    /// What a reader of the answer wants beside it: the addresses behind the pointers, the
    /// pointer's service and text behind the instance (RFC 6762 7, RFC 6763 6).
    fn extra(&self, a: &[mdns::Record]) -> Vec<mdns::Record> {
        let recs = self.records();
        let mut out = Vec::new();
        for r in a {
            let names: Vec<&str> = match &r.data {
                mdns::RData::Ptr(target) => vec![target.as_str()],
                mdns::RData::Srv { target, .. } => vec![target.as_str()],
                _ => vec![],
            };
            for n in names {
                for x in recs.iter().filter(|x| x.name == n && (x.rtype == mdns::A || x.rtype == mdns::SRV || x.rtype == mdns::TXT)) {
                    if !out.iter().any(|y: &mdns::Record| y.name == x.name && y.rtype == x.rtype && y.data == x.data) {
                        out.push(x.clone());
                    }
                }
            }
        }
        out
    }

    /// The datagrams on the port, from whoever sends them.
    fn drain(&mut self) {
        let mut buf = vec![0u8; ROOM];
        for _ in 0..DRAIN {
            let mut addr = [0u8; 16];
            let n = sys::recvfrom(self.fd, &mut buf, &mut addr);
            if n <= 0 {
                break;
            }
            let (src, port) = if addr[0..2] == 2u16.to_le_bytes() {
                (
                    [addr[4], addr[5], addr[6], addr[7]],
                    u16::from_be_bytes([addr[2], addr[3]]),
                )
            } else {
                continue;
            };
            self.on_packet(&buf[..n as usize], src, port);
        }
    }

    /// One datagram, from one address, on the port.
    fn on_packet(&mut self, data: &[u8], src: [u8; 4], port: u16) {
        let now = self.clock.now();
        let Ok(p) = mdns::parse(data) else {
            self.trace(|| format!(
                "drop-parse {}:{} len={} head={:02x?}",
                dot4(src),
                port,
                data.len(),
                &data[..data.len().min(16)]
            ));
            return;
        };
        self.trace(|| format!(
            "pkt {}:{} {} q{} a{} n{} r{}",
            dot4(src),
            port,
            if p.is_response() { "resp" } else { "query" },
            p.questions.len(),
            p.answers.len(),
            p.authority.len(),
            p.additional.len()
        ));
        if self.mine(src) {
            let all: Vec<mdns::Record> = p.all().cloned().collect();
            let own = self.sent_bufs.iter().any(|b| b == data)
                || (p.is_response() && !all.is_empty() && all.iter().all(|r| self.is_mine(r)));
            if own {
                // A copy of what the node has told itself, come back the loopback of the group.
                self.trace(|| String::from("own-skip"));
                return;
            }
        }
        self.on_seen(&p, src, now);
        if p.is_probe() {
            // The asking that proposes a value: the RFC keeps it as the asking, not the
            // collision — it is answered, and the tie is read on the value each side
            // proposes (RFC 6762 8.2).
            self.on_query(&p, src, port, now);
        } else if p.is_response() {
            // A response that claims one of the node's names with a different value is the
            // collision the RFC keeps (RFC 6762 9): the one with the earlier value yields it.
            self.on_conflict(&p, src, now);
        } else {
            // A plain question: it is answered, to the group, or to the one who asked
            // (RFC 6762 5.4, 6).
            self.on_query(&p, src, port, now);
        }
    }

    /// The events of the watch: one rescan for the lot, the way a directory event deserves.
    fn drain_events(&mut self) {
        if self.ino < 0 {
            return;
        }
        let mut buf = [0u8; 4096];
        loop {
            let n = unsafe { sys::read(self.ino, buf.as_mut_ptr() as *mut c_void, buf.len()) };
            if n <= 0 {
                break;
            }
        }
        self.rescan();
    }

    /// A line for the system log, when a trace was asked for; else nothing is even put together.
    fn trace(&self, what: impl FnOnce() -> String) {
        if self.tracing {
            eprintln!("mdnsd: {} {}", self.clock.now(), what());
        }
    }

    /// A trace is asked for with the variable, or with the file, which works on a running service.
    fn open_trace(&mut self) {
        self.tracing = std::env::var_os("BRAMBLE_MDNSD_TRACE").is_some() || std::path::Path::new("/etc/mdnsd-trace").exists();
    }

    /// Leaves the state where `mdnsd status` finds it. Anybody may put a link of that name in /tmp
    /// for root to write through, so the file is always a new one: that never follows a link.
    /// The loop asks for it at every turn; it is written when it says something new.
    fn write_status(&mut self) {
        let mut t = format!("name {}\n", mdns::host_name(&self.label));
        for a in &self.v4 {
            t.push_str(&format!("ipv4 {}\n", dot4(*a)));
        }
        for (i, s) in SLOTS.iter().enumerate() {
            if self.svc[i] {
                t.push_str(&format!("service {} {}\n", s.kind, self.port[i]));
            }
        }
        let phase = match self.phase {
            Phase::Probing => "probing",
            Phase::Announcing => "announcing",
            Phase::Settled => "settled",
        };
        t.push_str(&format!("state {phase}\n"));
        if t == self.stated {
            return;
        }
        let _ = std::fs::remove_file(STATUS_FILE);
        if let Ok(mut f) = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o644).open(STATUS_FILE) {
            let _ = f.write_all(t.as_bytes());
        }
        self.stated = t;
    }

    /// The loop: the schedule steps, the port and the watch are read, the signals answered.
    fn run(&mut self) -> Result<(), String> {
        // The ends the poll waits on, packed tight: the socket always, the watch when the
        // watch stands, the pipe that wakes it on a signal when the pipe is there.
        let mut fds = [
            sys::PollFd { fd: self.fd, events: sys::POLLIN, revents: 0 },
            sys::PollFd { fd: 0, events: 0, revents: 0 },
            sys::PollFd { fd: 0, events: 0, revents: 0 },
        ];
        let mut n = 1usize;
        let ino_idx = if self.ino >= 0 {
            fds[n] = sys::PollFd { fd: self.ino, events: sys::POLLIN, revents: 0 };
            n += 1;
            Some(n - 1)
        } else {
            None
        };
        let sig_idx = if self.sigfd >= 0 {
            fds[n] = sys::PollFd { fd: self.sigfd, events: sys::POLLIN, revents: 0 };
            n += 1;
            Some(n - 1)
        } else {
            None
        };
        loop {
            self.tick();
            let now = self.clock.now();
            let retry_due = self.svc_retry.is_some_and(|r| now >= r);
            if now >= self.next_vitals || retry_due {
                self.rescan();
            }
            self.write_status();
            // The wake of the poll is the byte the signal handler wrote; the deadline is
            // the next thing the schedule owes. A stop asked for while the poll sleeps is
            // answered when the byte is read, not when the next deadline comes.
            let ms = ((self.next_deadline().saturating_sub(now)) / 1000).clamp(1, 300_000) as i32;
            for f in &mut fds {
                f.revents = 0;
            }
            let _ = unsafe { sys::poll(fds.as_mut_ptr(), n as u64, ms) };
            if let Some(i) = sig_idx
                && fds[i].revents & sys::POLLIN != 0
            {
                let mut b = [0u8; 8];
                while unsafe { sys::read(self.sigfd, b.as_mut_ptr() as *mut c_void, b.len()) } > 0 {}
            }
            if fds[0].revents & sys::POLLIN != 0 {
                self.drain();
            }
            if let Some(i) = ino_idx
                && fds[i].revents & sys::POLLIN != 0
            {
                self.looks = 0;
                self.drain_events();
            }
            if HUP.swap(false, Ordering::Relaxed) {
                self.rescan();
            }
            if TERM.swap(false, Ordering::Relaxed) {
                self.goodbye_all();
                break;
            }
        }
        Ok(())
    }
}

fn daemon() -> Result<(), String> {
    // The pipe that wakes the poll when a signal is handled is opened before the handlers
    // are set, so a signal that comes in between the two finds the pipe there already
    //.
    let (sr, sw) = sys::pipe();
    if sr >= 0 {
        // Both ends non-blocking: the wake is one byte, and the drain of it in the loop must
        // run out on an empty pipe, not wait for a signal that is not coming. A blocking end
        // here parks the whole loop on the second read after the first wake (the daemon then
        // answers nothing at all: the socket, the schedule, the second wake alike).
        sys::nonblocking(sr);
        sys::nonblocking(sw);
        SIGPIPE.store(sw, Ordering::Release);
    }
    unsafe {
        sys::signal(sys::SIGHUP, on_hup as *const () as usize);
        sys::signal(sys::SIGTERM, on_term as *const () as usize);
    }
    let clock = Clock::new();
    let fd = sys::socket(sys::AF_INET, sys::SOCK_DGRAM, 0);
    if fd < 0 {
        return Err(String::from("the socket will not open"));
    }
    let one = 1i32;
    let ttl = 255i32;
    unsafe {
        // The three options the port wants: the reuse of the address and of the port, and a
        // time to live of the whole domain for the multicast (RFC 6762 2). Their result is
        // not worth a branch: they are set, or they are not, and the port is what it is.
        sys::setsockopt(fd, sys::SOL_SOCKET, sys::SO_REUSEADDR, &one as *const i32 as *const c_void, 4);
        sys::setsockopt(fd, sys::SOL_SOCKET, sys::SO_REUSEPORT, &one as *const i32 as *const c_void, 4);
        sys::setsockopt(fd, sys::IPPROTO_IP, sys::IP_MULTICAST_TTL, &ttl as *const i32 as *const c_void, 4);
    }
    if sys::sbind(fd, &sockaddr4([0; 4], PORT)) != 0 {
        let e = std::io::Error::last_os_error();
        sys::close_fd(fd);
        return Err(format!("port {PORT} will not take it: {e}"));
    }
    sys::nonblocking(fd);
    let ino = sys::ino_init();
    let mut st = State {
        clock,
        fd,
        ino,
        sigfd: sr,
        tracing: false,
        stated: String::new(),
        start: 0,
        watched: Vec::new(),
        base: read_hostname(),
        label: String::new(),
        v4: Vec::new(),
        v4mc: Vec::new(),
        port: [0; 3],
        svc: [false; 3],
        phase: Phase::Probing,
        t0: 0,
        probes: 0,
        anns: 0,
        handover: 0,
        name_conflict: false,
        defer_until: 0,
        seen: Vec::new(),
        pending: Vec::new(),
        dos: Vec::new(),
        last_rescan: 0,
        join: Vec::new(),
        links: Vec::new(),
        sent: Vec::new(),
        sent_bufs: Vec::new(),
        next_vitals: 0,
        svc_retry: None,
        looks: 0,
    };
    st.label = st.base.clone();
    st.t0 = st.clock.now();
    st.start = st.clock.now();
    st.next_vitals = st.clock.now() + VITALS;
    st.open_trace();
    st.rescan();
    st.start_probing();
    st.run()?;
    sys::close_fd(st.fd);
    if st.ino >= 0 {
        sys::close_fd(st.ino);
    }
    Ok(())
}
