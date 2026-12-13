mod audio;
#[cfg(feature = "pi3")]
pub mod dwc2;
pub mod hid;
mod lan;
#[cfg_attr(feature = "pi3", allow(dead_code))]
pub mod rootwatch;
mod net;
mod storage;
pub mod uac;
#[cfg(not(feature = "pi3"))]
pub mod xhci;
#[cfg(feature = "wyse")]
pub mod xhci_pci;

use alloc::string::String;
use core::fmt;

use crate::sync::Owned;
#[cfg(feature = "wyse")]
use core::sync::atomic::Ordering;

use crate::{input, println, timer};
use storage::Storage;

pub const MAX_DEVICES: usize = 16;
pub const MAX_ENDPOINTS: usize = 5;
const MAX_FUNCTIONS: usize = 3;
const MAX_DEPTH: u8 = 5;
pub(crate) const NONE: u8 = 0xFF;

const ROOT_POLL_US: u64 = 250_000;
const DEBOUNCE_US: u64 = 100_000;
const PIPE_FAILURES: u8 = 3;
const PIPE_BACKOFF_US: u64 = 1_000_000;
const BOOT_SCAN_US: u64 = 4_000_000;

const DESC_DEVICE: u8 = 1;
const DESC_CONFIG: u8 = 2;
const DESC_INTERFACE: u8 = 4;
const DESC_ENDPOINT: u8 = 5;
const DESC_HID: u8 = 0x21;
const DESC_REPORT: u16 = 0x22;
const DESC_HUB: u8 = 0x29;
const DESC_SS_COMPANION: u8 = 0x30;

const CLASS_HID: u8 = 3;
const CLASS_STORAGE: u8 = 8;
const CLASS_HUB: u8 = 9;
const CLASS_CDC: u8 = 2;
const CLASS_CDC_DATA: u8 = 0x0A;
const CLASS_VENDOR: u8 = 0xFF;
const CDC_ECM: u8 = 6;
const CDC_ETHERNET: u8 = 0x0F;
const DESC_CS_INTERFACE: u8 = 0x24;
const STORAGE_SCSI: u8 = 6;
const STORAGE_BULK_ONLY: u8 = 0x50;

const PORT_RESET: u16 = 4;
const PORT_POWER: u16 = 8;
const C_PORT_CONNECTION: u16 = 16;
const C_PORT_ENABLE: u16 = 17;
const C_PORT_SUSPEND: u16 = 18;
const C_PORT_OVER_CURRENT: u16 = 19;
const C_PORT_RESET: u16 = 20;

const PS_CONNECTION: u16 = 1 << 0;
const PS_ENABLE: u16 = 1 << 1;
const PS_LOW_SPEED: u16 = 1 << 9;
const PS_HIGH_SPEED: u16 = 1 << 10;
const PC_CONNECTION: u16 = 1 << 0;
const PC_ENABLE: u16 = 1 << 1;
const PC_SUSPEND: u16 = 1 << 2;
const PC_OVER_CURRENT: u16 = 1 << 3;
const PC_RESET: u16 = 1 << 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Speed {
    Low,
    Full,
    High,
    Super,
}

impl Speed {
    fn name(self) -> &'static str {
        match self {
            Speed::Low => "low speed",
            Speed::Full => "full speed",
            Speed::High => "high speed",
            Speed::Super => "SuperSpeed",
        }
    }

    fn default_mps0(self) -> u16 {
        match self {
            Speed::Low | Speed::Full => 8,
            Speed::High => 64,
            Speed::Super => 512,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Error {
    Timeout,
    Stall,
    #[cfg_attr(not(feature = "pi3"), allow(dead_code))]
    Nak,
    Transfer(u8),
    NoResources,
    Protocol,
    Gone,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Timeout => f.write_str("timed out"),
            Error::Stall => f.write_str("stalled"),
            Error::Nak => f.write_str("no answer"),
            Error::Transfer(code) => write!(f, "transfer error {code}"),
            Error::NoResources => f.write_str("out of controller resources"),
            Error::Protocol => f.write_str("protocol error"),
            Error::Gone => f.write_str("device gone"),
        }
    }
}

#[derive(Clone, Copy)]
pub struct Tt {
    pub hub: u8,
    pub port: u8,
}

#[derive(Clone, Copy)]
pub struct DeviceInfo {
    pub index: u8,
    pub address: u8,
    pub speed: Speed,
    pub mps0: u16,
    pub route: u32,
    pub root_port: u8,
    pub depth: u8,
    pub tt: Option<Tt>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EpKind {
    Interrupt,
    BulkIn,
    BulkOut,
    IsochOut,
    IsochIn,
}

#[derive(Clone, Copy)]
pub struct Endpoint {
    pub number: u8,
    pub mps: u16,
    pub interval: u8,
    pub kind: EpKind,
    pub burst: u8,
}

impl Endpoint {
    const EMPTY: Self = Self { number: 0, mps: 0, interval: 0, kind: EpKind::Interrupt, burst: 0 };
}

#[derive(Clone, Copy)]
#[cfg_attr(feature = "pi3", allow(dead_code))]
pub struct HubParams {
    pub ports: u8,
    pub think_time: u8,
}

#[derive(Clone, Copy, Default)]
pub struct RootPort {
    pub connected: bool,
    pub changed: bool,
    pub sc: Option<u32>,
    pub notes: rootwatch::Notes,
}

#[derive(Clone, Copy)]
pub struct Setup {
    pub request_type: u8,
    pub request: u8,
    pub value: u16,
    pub index: u16,
    pub length: u16,
}

impl Setup {
    pub fn bytes(&self) -> [u8; 8] {
        let v = self.value.to_le_bytes();
        let i = self.index.to_le_bytes();
        let l = self.length.to_le_bytes();
        [self.request_type, self.request, v[0], v[1], i[0], i[1], l[0], l[1]]
    }

    fn get_descriptor(kind: u8, index: u8, length: usize) -> Self {
        Self { request_type: 0x80, request: 6, value: (kind as u16) << 8 | index as u16, index: 0, length: length as u16 }
    }

    fn class_out(request: u8, value: u16, index: u16) -> Self {
        Self { request_type: 0x21, request, value, index, length: 0 }
    }

    fn port(request: u8, feature: u16, port: u8) -> Self {
        Self { request_type: 0x23, request, value: feature, index: port as u16, length: 0 }
    }
}

pub enum Data<'a> {
    None,
    In(&'a mut [u8]),
    Out(&'a [u8]),
}

impl Data<'_> {
    pub fn len(&self) -> usize {
        match self {
            Data::None => 0,
            Data::In(b) => b.len(),
            Data::Out(b) => b.len(),
        }
    }

    pub fn is_in(&self) -> bool {
        matches!(self, Data::In(_))
    }
}

pub enum Poll {
    Pending,
    Data(usize),
    Failed(Error),
}

pub trait Host {
    fn root_ports(&self) -> u8;
    fn root_port(&mut self, port: u8) -> RootPort;
    fn reset_root_port(&mut self, port: u8) -> Result<Speed, Error>;
    fn address(&mut self, dev: &mut DeviceInfo) -> Result<(), Error>;
    fn control(&mut self, dev: &DeviceInfo, setup: Setup, data: Data) -> Result<usize, Error>;
    fn configure(&mut self, dev: &DeviceInfo, endpoints: &[Endpoint]) -> Result<[u8; MAX_ENDPOINTS], Error>;
    fn set_hub(&mut self, dev: &DeviceInfo, hub: HubParams) -> Result<(), Error>;
    fn poll_pipe(&mut self, pipe: u8, buf: &mut [u8], now: u64) -> Poll;
    fn bulk_start(&mut self, pipe: u8, addr: usize, len: usize) -> Result<(), Error>;
    fn bulk_poll(&mut self, pipe: u8) -> Poll;
    fn bulk_cancel(&mut self, pipe: u8);
    fn bulk_reset(&mut self, pipe: u8);
    fn port_present(&self, port: u8) -> bool;
    fn port_info(&self, _port: u8) -> Option<(u8, u32)> {
        None
    }
    fn release(&mut self, dev: &DeviceInfo);
    fn service(&mut self) -> bool;
    fn next_wake(&self, now: u64) -> Option<u64>;
    fn iso_space(&mut self, _pipe: u8) -> Option<(usize, usize)> {
        None
    }
    fn iso_send(&mut self, _pipe: u8, _data: &[u8]) -> Result<(), Error> {
        Err(Error::NoResources)
    }
    fn iso_stop(&mut self, _pipe: u8) {}
    fn iso_report(&self, _pipe: u8) -> Option<(u32, u32, u32)> {
        None
    }
    fn audio_class2(&self) -> bool {
        false
    }
    fn feedback_start(&mut self, _pipe: u8) -> bool {
        false
    }
    fn feedback_value(&mut self, _pipe: u8) -> Option<([u8; 4], usize, u32)> {
        None
    }
    fn feedback_stop(&mut self, _pipe: u8) {}
    fn iso_limit(&self, _dev: &DeviceInfo) -> Option<usize> {
        None
    }
    /// The interrupt path's registers, for the boot report. Empty unless a host
    /// has interrupters of its own to show.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    fn interrupt_debug(&mut self) -> String {
        String::new()
    }

    /// Drain interrupter `n` because the interrupt that names it arrived, and
    /// say how many events came off its ring and whether one of them completed
    /// an endpoint that polls. The host every Pi uses has one interrupter and no
    /// way to be told to look at it, so the default is that nothing happened.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    fn irq_service(&mut self, _n: u8) -> Option<(u64, bool)> {
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Keyboard,
    Mouse,
}

#[derive(Clone, Copy, Default)]
struct Health {
    failures: u8,
    resume_at: u64,
}

impl Health {
    fn ready(&self, now: u64) -> bool {
        now >= self.resume_at
    }

    fn ok(&mut self) {
        self.failures = 0;
    }

    fn failed(&mut self, now: u64) -> bool {
        self.failures = self.failures.saturating_add(1);
        if self.failures < PIPE_FAILURES {
            return false;
        }
        self.resume_at = now + timer::us_to_ticks(PIPE_BACKOFF_US);
        self.failures == PIPE_FAILURES
    }
}

#[derive(Clone, Copy)]
struct Function {
    kind: Kind,
    interface: u8,
    pipe: u8,
    health: Health,
    last: [u8; 8],
    leds: u8,
    layout: Option<hid::Mouse>,
}

#[derive(Clone, Copy)]
struct Hub {
    ports: u8,
    pipe: u8,
    health: Health,
    pending: u32,
    ready_at: u64,
}

#[derive(Clone, Copy)]
struct Device {
    used: bool,
    info: DeviceInfo,
    parent: u8,
    port: u8,
    vendor: u16,
    product: u16,
    hub: Option<Hub>,
    functions: [Option<Function>; MAX_FUNCTIONS],
    storage: Option<Storage>,
    nic: Option<net::Nic>,
    audio: Option<audio::Audio>,
}

impl Device {
    const EMPTY: Self = Self {
        used: false,
        info: DeviceInfo {
            index: 0,
            address: 0,
            speed: Speed::Full,
            mps0: 8,
            route: 0,
            root_port: 0,
            depth: 0,
            tt: None,
        },
        parent: NONE,
        port: 0,
        vendor: 0,
        product: 0,
        hub: None,
        functions: [None; MAX_FUNCTIONS],
        storage: None,
        nic: None,
        audio: None,
    };
}

struct Path {
    ports: [u8; MAX_DEPTH as usize + 1],
    len: usize,
    bus: u8,
}

impl fmt::Display for Path {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "usb{}-", self.bus)?;
        for (i, p) in self.ports[..self.len].iter().rev().enumerate() {
            if i > 0 {
                f.write_str(".")?;
            }
            write!(f, "{p}")?;
        }
        Ok(())
    }
}

pub struct Bus<H: Host> {
    number: u8,
    host: H,
    devices: [Device; MAX_DEVICES],
    root_pending: u32,
    root_scanned: u32,
    root_gone: u32,
    root_ready: u64,
    next_root_poll: u64,
    last_restart: Option<u64>,
}

impl<H: Host> Bus<H> {
    pub fn new(number: u8, host: H) -> Self {
        Self {
            number,
            host,
            devices: [Device::EMPTY; MAX_DEVICES],
            root_pending: 0,
            root_scanned: 0,
            root_gone: 0,
            root_ready: 0,
            next_root_poll: 0,
            last_restart: None,
        }
    }

    fn path(&self, parent: u8, port: u8) -> Path {
        let mut path = Path { ports: [0; MAX_DEPTH as usize + 1], len: 0, bus: self.number };
        path.ports[0] = port;
        path.len = 1;
        let mut cur = parent;
        while cur != NONE && path.len < path.ports.len() {
            let d = &self.devices[cur as usize];
            path.ports[path.len] = d.port;
            path.len += 1;
            cur = d.parent;
        }
        path
    }

    fn child(&self, parent: u8, port: u8) -> Option<usize> {
        self.devices.iter().position(|d| d.used && d.parent == parent && d.port == port)
    }

    pub fn idle(&self) -> bool {
        self.root_pending == 0
            && self
                .devices
                .iter()
                .all(|d| !d.used || (d.hub.is_none_or(|h| h.pending == 0) && d.storage.is_none_or(|s| !s.probing())))
    }

    pub fn has_input(&self) -> (usize, usize) {
        let mut kinds = (0, 0);
        for f in self.devices.iter().filter(|d| d.used).flat_map(|d| d.functions.iter().flatten()) {
            match f.kind {
                Kind::Keyboard => kinds.0 += 1,
                Kind::Mouse => kinds.1 += 1,
            }
        }
        kinds
    }

    /// Take the events one interrupter holds, from the interrupt that names it.
    ///
    /// No waiting, no scan of the root ports, no transfer submitted: what a
    /// handler may not do is call back into the state machine that owns the
    /// controller, because a keyboard report read here would need a control
    /// transfer for its LEDs and a control transfer waits. It drains the ring,
    /// which sets the pipe's state, and the next `poll` turns that into bytes.
    /// The only thing that makes the handler special rather than a second poll
    /// is that it runs on the core the message named, so the ring is read by the
    /// core it was written for.
    #[cfg(feature = "wyse")]
    pub fn service_interrupter(&mut self, n: u8, core: usize) -> xhci_pci::Served {
        let (events, input) = self.host.irq_service(n).unwrap_or((0, false));
        xhci_pci::Served { core, events, input }
    }

    fn list(&self, w: &mut dyn core::fmt::Write) -> bool {
        let mut any = false;
        for d in self.devices.iter().filter(|d| d.used) {
            any = true;
            let path = self.path(d.parent, d.port);
            let ids = Ids(d.vendor, d.product);
            let speed = d.info.speed.name();
            let mut ports = [0u8; 12];
            let kind = if let Some(hub) = d.hub {
                let n = hub.ports;
                let text: &[u8] = if n >= 10 { b"hub, 1x ports" } else { b"hub, x ports" };
                ports[..text.len()].copy_from_slice(text);
                ports[text.len() - 7] = b'0' + n % 10;
                core::str::from_utf8(&ports[..text.len()]).unwrap_or("hub")
            } else if d.storage.is_some() {
                "mass storage"
            } else if d.nic.is_some() {
                "network adapter"
            } else if d.audio.is_some() {
                "audio output"
            } else {
                let mut kinds = d.functions.iter().flatten().map(|f| f.kind);
                match (kinds.next(), kinds.next()) {
                    (Some(_), Some(_)) => "keyboard and mouse",
                    (Some(Kind::Keyboard), None) => "keyboard",
                    (Some(Kind::Mouse), None) => "mouse",
                    _ => "no driver",
                }
            };
            let _ = writeln!(w, "{ids}  {kind:<19} {speed:<11} {path}");
        }
        let mut ports = String::new();
        for port in 1..=self.host.root_ports() {
            let Some((major, sc)) = self.host.port_info(port) else { continue };
            let state = if self.child(NONE, port).is_some() {
                "in use"
            } else if sc & 1 != 0 {
                "device not started"
            } else {
                "empty"
            };
            let link = rootwatch::link(sc);
            ports += &alloc::format!("{}{port} USB {major} {state} ({link}, {sc:08x})", if ports.is_empty() { "" } else { "; " });
        }
        if !ports.is_empty() {
            let _ = writeln!(w, "usb{} root ports: {ports}", self.number);
        }
        any
    }

    pub fn next_wake(&self, now: u64) -> u64 {
        let mut wake = self.next_root_poll.max(now);
        if self.root_pending != 0 {
            wake = wake.min(self.root_ready.max(now));
        }
        for d in self.devices.iter().filter(|d| d.used) {
            if let Some(h) = d.hub.filter(|h| h.pending != 0) {
                wake = wake.min(h.ready_at.max(now));
            }
            if let Some(t) = d.storage.and_then(|s| s.next_wake()) {
                wake = wake.min(t.max(now));
            }
            if let Some(t) = d.audio.and_then(|a| a.next_wake(now)) {
                wake = wake.min(t.max(now));
            }
        }
        if let Some(t) = self.host.next_wake(now) {
            wake = wake.min(t);
        }
        wake
    }

    pub fn poll(&mut self, now: u64) {
        let port_event = self.host.service();
        if port_event || now >= self.next_root_poll {
            self.next_root_poll = now + timer::us_to_ticks(ROOT_POLL_US);
            self.scan_root(now);
        }
        if self.root_pending != 0 && now >= self.root_ready {
            let port = self.root_pending.trailing_zeros() as u8;
            self.root_pending &= !(1 << port);
            self.check_root_port(port, now);
        }
        for i in 0..MAX_DEVICES {
            if self.devices[i].used && self.devices[i].hub.is_some() {
                self.poll_hub(i, now);
            }
        }
        for i in 0..MAX_DEVICES {
            if self.devices[i].used {
                self.poll_functions(i, now);
            }
        }
        for i in 0..MAX_DEVICES {
            if self.devices[i].used && self.devices[i].storage.is_some() {
                self.poll_storage(i, now);
            }
        }
        for i in 0..MAX_DEVICES {
            if self.devices[i].used && self.devices[i].nic.is_some() {
                self.poll_nic(i);
            }
        }
        for i in 0..MAX_DEVICES {
            if self.devices[i].used && self.devices[i].audio.is_some() {
                self.poll_audio(i, now);
            }
        }
    }

    fn scan_root(&mut self, now: u64) {
        for port in 1..=self.host.root_ports() {
            let status = self.host.root_port(port);
            let present = self.child(NONE, port);
            self.note_port(port, &status);
            let first = self.root_scanned & (1 << port) == 0;
            self.root_scanned |= 1 << port;
            if status.changed || status.connected != present.is_some() {
                if let Some(sc) = status.sc
                    && (status.connected || present.is_some() || !first)
                {
                    let path = self.path(NONE, port);
                    let had = present.is_some() || self.root_gone & (1 << port) != 0;
                    match (had, status.connected) {
                        (_, true) => println!("{path}: connected ({})", rootwatch::state(sc)),
                        (true, false) => println!("{path}: connection dropped, {} ({})", rootwatch::dropped(sc), rootwatch::state(sc)),
                        (false, false) => println!("{path}: a device came and went before it could be set up ({})", rootwatch::state(sc)),
                    }
                }
                if let Some(d) = present {
                    self.detach(d);
                }
                self.root_gone &= !(1 << port);
                if status.connected {
                    self.root_pending |= 1 << port;
                    self.root_ready = now + timer::us_to_ticks(DEBOUNCE_US);
                }
            }
        }
    }

    fn check_root_port(&mut self, port: u8, now: u64) {
        let status = self.host.root_port(port);
        self.note_port(port, &status);
        if self.child(NONE, port).is_some() {
            return;
        }
        if !status.connected {
            if let Some(sc) = status.sc {
                println!("{}: the device left before it could be set up ({})", self.path(NONE, port), rootwatch::state(sc));
            }
            return;
        }
        match self.host.reset_root_port(port) {
            Ok(speed) => self.attach(NONE, port, speed, now),
            Err(e) => match self.host.port_info(port) {
                Some((_, sc)) => println!("{}: port reset failed: {e} ({})", self.path(NONE, port), rootwatch::state(sc)),
                None => println!("{}: port reset failed: {e}", self.path(NONE, port)),
            },
        }
    }

    fn note_port(&self, port: u8, status: &RootPort) {
        let (Some(sc), n) = (status.sc, status.notes) else { return };
        if !n.any() {
            return;
        }
        let path = self.path(NONE, port);
        if let Some(active) = n.over_current {
            if active {
                println!("{path}: over-current ({}); the port stays off until it clears", rootwatch::state(sc));
            } else {
                println!("{path}: over-current cleared ({})", rootwatch::state(sc));
            }
        }
        if n.repowered {
            println!("{path}: port power back on after the over-current");
        }
        if n.link_error {
            println!("{path}: the SuperSpeed link could not be configured ({})", rootwatch::state(sc));
        }
        if let Some((tries, delay)) = n.warm {
            let link = rootwatch::link(sc);
            println!("{path}: SuperSpeed link {link} (portsc {sc:08x}), warm reset {tries}; again in {} s if it stays {link}", delay / 1_000_000);
        }
    }

    fn attach(&mut self, parent: u8, port: u8, speed: Speed, now: u64) {
        let path = self.path(parent, port);
        let Some(index) = self.devices.iter().position(|d| !d.used) else {
            println!("{path}: ignored, more than {MAX_DEVICES} devices");
            return;
        };
        let (route, root_port, depth) = if parent == NONE {
            (0, port, 0)
        } else {
            let p = &self.devices[parent as usize].info;
            (p.route | ((port.min(15) as u32) << (4 * p.depth)), p.root_port, p.depth + 1)
        };
        let mut info = DeviceInfo {
            index: index as u8,
            address: 0,
            speed,
            mps0: speed.default_mps0(),
            route,
            root_port,
            depth,
            tt: self.tt_for(parent, port, speed),
        };
        self.devices[index] = Device { used: true, info, parent, port, ..Device::EMPTY };
        if let Err(e) = self.host.address(&mut info) {
            self.devices[index].info = info;
            println!("{path}: {} device did not take an address: {e}{}; enumeration stopped", speed.name(), self.root_state(parent, port));
            return;
        }
        self.devices[index].info = info;
        if let Err(e) = self.configure(index, now) {
            println!("{path}: setting up the device failed: {e}{}; enumeration stopped", self.root_state(parent, port));
        }
    }

    fn root_state(&self, parent: u8, port: u8) -> String {
        match (parent, self.host.port_info(port)) {
            (NONE, Some((_, sc))) => alloc::format!(" ({})", rootwatch::state(sc)),
            _ => String::new(),
        }
    }

    fn tt_for(&self, parent: u8, port: u8, speed: Speed) -> Option<Tt> {
        if !matches!(speed, Speed::Low | Speed::Full) {
            return None;
        }
        let (mut cur, mut child_port) = (parent, port);
        while cur != NONE {
            let d = &self.devices[cur as usize];
            if d.info.speed == Speed::High {
                return Some(Tt { hub: d.info.address, port: child_port });
            }
            child_port = d.port;
            cur = d.parent;
        }
        None
    }

    fn control(&mut self, index: usize, setup: Setup, data: Data) -> Result<usize, Error> {
        let info = self.devices[index].info;
        self.host.control(&info, setup, data)
    }

    fn configure(&mut self, index: usize, now: u64) -> Result<(), Error> {
        let mut desc = [0u8; 18];
        if self.control(index, Setup::get_descriptor(DESC_DEVICE, 0, 18), Data::In(&mut desc))? < 18 {
            return Err(Error::Protocol);
        }
        let vendor = u16::from_le_bytes([desc[8], desc[9]]);
        let product = u16::from_le_bytes([desc[10], desc[11]]);
        let device_class = desc[4];
        self.devices[index].vendor = vendor;
        self.devices[index].product = product;

        let mut config = [0u8; 1024];
        let mut which = 0;
        let (value, parsed, sound) = loop {
            if self.control(index, Setup::get_descriptor(DESC_CONFIG, which, 9), Data::In(&mut config[..9]))? < 9 {
                return Err(Error::Protocol);
            }
            let total = (u16::from_le_bytes([config[2], config[3]]) as usize).clamp(9, config.len());
            let got = self.control(index, Setup::get_descriptor(DESC_CONFIG, which, total), Data::In(&mut config[..total]))?;
            let mut parsed = parse_config(&config[..got], device_class);
            if parsed.nic.is_none()
                && let (Some(chip), Some((ins, out))) = (lan::chip(vendor, product), parsed.vendor)
            {
                parsed.nic = Some(NicEps { comm: 0, data: 0, alt: 0, mac: 0, ins, out, chip: Some(chip) });
            }
            let sound = uac::parse(&config[..got]);
            let usable = parsed.hub.is_some()
                || parsed.functions.iter().any(Option::is_some)
                || parsed.storage.is_some()
                || parsed.nic.is_some_and(|n| n.ins.is_some() && n.out.is_some())
                || sound.as_ref().is_some_and(|a| if a.version2 { self.host.audio_class2() && !a.candidates().is_empty() } else { a.choose().is_some() });
            if usable || which + 1 >= desc[17].min(4) {
                break (config[5], parsed, sound);
            }
            which += 1;
        };
        let info = self.devices[index].info;
        let path = self.path(self.devices[index].parent, self.devices[index].port);
        let ids = Ids(vendor, product);

        if parsed.hub.is_some() && info.speed == Speed::Super {
            println!("{path}: {ids} SuperSpeed hub; keyboards and mice use its USB 2 half");
            return Ok(());
        }
        if parsed.hub.is_some() && info.depth >= MAX_DEPTH {
            println!("{path}: {ids} hub nested too deep, ignored");
            return Ok(());
        }
        let mut endpoints = [Endpoint::EMPTY; MAX_ENDPOINTS];
        let mut count = 0;
        if let Some(ep) = parsed.hub {
            endpoints[count] = ep;
            count += 1;
        }
        for f in parsed.functions.iter().flatten() {
            endpoints[count] = f.1;
            count += 1;
        }
        let mut storage = parsed.storage.filter(|s| s.ins.is_some() && s.out.is_some());
        if storage.is_some() && info.speed == Speed::Low {
            println!("{path}: {ids} mass storage at low speed is not allowed by USB, ignored");
            storage = None;
        }
        if let Some(s) = storage {
            for ep in [s.ins, s.out].into_iter().flatten() {
                endpoints[count] = ep;
                count += 1;
            }
        }
        let nic = parsed.nic.filter(|n| n.ins.is_some() && n.out.is_some() && storage.is_none());
        if let Some(n) = nic {
            for ep in [n.ins, n.out].into_iter().flatten() {
                endpoints[count] = ep;
                count += 1;
            }
        }
        let sound = match sound {
            Some(a) if storage.is_none() && nic.is_none() && count < MAX_ENDPOINTS => self.audio_plan(index, &a, &path, &ids),
            _ => None,
        };
        let mut feedback_at = None;
        if let Some((_, ep, fb)) = &sound {
            endpoints[count] = *ep;
            count += 1;
            if let Some(fb) = fb
                && count < MAX_ENDPOINTS
            {
                endpoints[count] = *fb;
                feedback_at = Some(count);
                count += 1;
            }
        }
        if count == 0 {
            match parsed.other_storage {
                Some((sub, proto)) => println!(
                    "{path}: {ids} mass storage with subclass {sub:#04x}, protocol {proto:#04x}, no driver (only SCSI bulk-only)"
                ),
                None => println!("{path}: {ids} class {device_class:#04x}, no driver"),
            }
            return Ok(());
        }

        let pipes = self.host.configure(&info, &endpoints[..count])?;
        self.control(index, Setup { request_type: 0, request: 9, value: value as u16, index: 0, length: 0 }, Data::None)?;

        let mut next = 0;
        if parsed.hub.is_some() {
            let pipe = pipes[next];
            next += 1;
            self.setup_hub(index, pipe, now)?;
            println!(
                "{path}: {ids} hub, {} ports, {}",
                self.devices[index].hub.map_or(0, |h| h.ports),
                info.speed.name()
            );
        }
        for (slot, &(kind, _, interface)) in parsed.functions.iter().flatten().enumerate() {
            let pipe = pipes[next];
            next += 1;
            let layout = if kind == Kind::Mouse {
                let len = parsed.report_len.iter().find(|r| r.0 == interface).map_or(0, |r| r.1 as usize);
                self.mouse_layout(index, interface, len)
            } else {
                None
            };
            let protocol = u16::from(layout.is_some());
            let _ = self.control(index, Setup::class_out(0x0B, protocol, interface as u16), Data::None);
            let _ = self.control(index, Setup::class_out(0x0A, 0, interface as u16), Data::None);
            self.devices[index].functions[slot] =
                Some(Function { kind, interface, pipe, health: Health::default(), last: [0; 8], leds: 0xFF, layout });
            let how = match (kind, layout) {
                (Kind::Keyboard, _) => "keyboard",
                (_, Some(l)) if l.wheel.is_some() => "mouse with a wheel",
                (_, Some(_)) => "mouse, no wheel",
                _ => "mouse (boot protocol)",
            };
            println!("{path}: {ids} {how}, {}", info.speed.name());
        }
        if let Some(s) = storage {
            self.setup_storage(index, s, pipes[next], pipes[next + 1], now);
            next += 2;
        }
        if let Some(n) = nic {
            if let Err(e) = self.setup_nic(index, n, pipes[next], pipes[next + 1]) {
                println!("{path}: {ids} network adapter not started: {e:?}");
            }
            next += 2;
        }
        if let Some((a, _, _)) = sound {
            self.setup_audio(index, &a, pipes[next], feedback_at.map_or(NONE, |i| pipes[i]), &path, &ids);
        }
        Ok(())
    }

    fn mouse_layout(&mut self, index: usize, interface: u8, len: usize) -> Option<hid::Mouse> {
        if len == 0 {
            return None;
        }
        let mut desc = [0u8; 512];
        let len = len.min(desc.len());
        let setup = Setup { request_type: 0x81, request: 6, value: DESC_REPORT << 8, index: interface as u16, length: len as u16 };
        let n = self.control(index, setup, Data::In(&mut desc[..len])).ok()?;
        hid::parse_mouse(&desc[..n])
    }

    fn setup_hub(&mut self, index: usize, pipe: u8, now: u64) -> Result<(), Error> {
        let mut desc = [0u8; 16];
        let n = self.control(
            index,
            Setup { request_type: 0xA0, request: 6, value: (DESC_HUB as u16) << 8, index: 0, length: 16 },
            Data::In(&mut desc),
        )?;
        if n < 7 || desc[2] == 0 {
            return Err(Error::Protocol);
        }
        let ports = desc[2].min(15);
        let think_time = ((u16::from_le_bytes([desc[3], desc[4]]) >> 5) & 3) as u8;
        let power_ms = (desc[5] as u64 * 2).max(100);
        let info = self.devices[index].info;
        self.host.set_hub(&info, HubParams { ports, think_time })?;
        for port in 1..=ports {
            self.control(index, Setup::port(3, PORT_POWER, port), Data::None)?;
        }
        let mask = ((1u32 << ports) - 1) << 1;
        self.devices[index].hub =
            Some(Hub { ports, pipe, health: Health::default(), pending: mask, ready_at: now + timer::us_to_ticks(power_ms * 1000) });
        Ok(())
    }

    fn poll_hub(&mut self, index: usize, now: u64) {
        let Some(mut hub) = self.devices[index].hub else { return };
        if hub.pipe != NONE && hub.health.ready(now) {
            let mut bits = [0u8; 4];
            match self.host.poll_pipe(hub.pipe, &mut bits, now) {
                Poll::Data(n) => {
                    let map = u32::from_le_bytes(bits) & if n >= 4 { u32::MAX } else { (1 << (n * 8)) - 1 };
                    let mask = ((1u32 << hub.ports) - 1) << 1;
                    if map & mask != 0 && hub.pending == 0 {
                        hub.ready_at = now;
                    }
                    hub.pending |= map & mask;
                    hub.health.ok();
                }
                Poll::Failed(e) => {
                    if hub.health.failed(now) {
                        let d = &self.devices[index];
                        println!("{}: hub status endpoint {e}; retrying every second", self.path(d.parent, d.port));
                    }
                }
                Poll::Pending => {}
            }
        }
        self.devices[index].hub = Some(hub);
        if hub.pending == 0 || now < hub.ready_at {
            return;
        }
        let port = hub.pending.trailing_zeros() as u8;
        hub.pending &= !(1 << port);
        self.devices[index].hub = Some(hub);
        if let Err(e) = self.check_hub_port(index, port, now) {
            let d = &self.devices[index];
            if d.used {
                println!("{}: hub port {port}: {e}", self.path(d.parent, d.port));
            }
        }
    }

    fn port_status(&mut self, index: usize, port: u8) -> Result<(u16, u16), Error> {
        let mut st = [0u8; 4];
        let n = self.control(
            index,
            Setup { request_type: 0xA3, request: 0, value: 0, index: port as u16, length: 4 },
            Data::In(&mut st),
        )?;
        if n < 4 {
            return Err(Error::Protocol);
        }
        Ok((u16::from_le_bytes([st[0], st[1]]), u16::from_le_bytes([st[2], st[3]])))
    }

    fn check_hub_port(&mut self, index: usize, port: u8, now: u64) -> Result<(), Error> {
        let (status, change) = self.port_status(index, port)?;
        for (bit, feature) in [
            (PC_CONNECTION, C_PORT_CONNECTION),
            (PC_ENABLE, C_PORT_ENABLE),
            (PC_SUSPEND, C_PORT_SUSPEND),
            (PC_OVER_CURRENT, C_PORT_OVER_CURRENT),
            (PC_RESET, C_PORT_RESET),
        ] {
            if change & bit != 0 {
                self.control(index, Setup::port(1, feature, port), Data::None)?;
            }
        }
        if change & PC_OVER_CURRENT != 0 {
            let d = &self.devices[index];
            println!("{}: over-current on hub port {port}", self.path(d.parent, d.port));
            self.control(index, Setup::port(3, PORT_POWER, port), Data::None)?;
        }
        let child = self.child(index as u8, port);
        let connected = status & PS_CONNECTION != 0;
        if let Some(c) = child
            && (!connected || change & PC_CONNECTION != 0)
        {
            self.detach(c);
        }
        if !connected {
            return Ok(());
        }
        if change & PC_CONNECTION != 0 {
            if let Some(mut hub) = self.devices[index].hub {
                hub.pending |= 1 << port;
                hub.ready_at = now + timer::us_to_ticks(DEBOUNCE_US);
                self.devices[index].hub = Some(hub);
            }
            return Ok(());
        }
        if self.child(index as u8, port).is_some() {
            return Ok(());
        }
        let speed = self.reset_hub_port(index, port)?;
        self.attach(index as u8, port, speed, now);
        Ok(())
    }

    fn reset_hub_port(&mut self, index: usize, port: u8) -> Result<Speed, Error> {
        self.control(index, Setup::port(3, PORT_RESET, port), Data::None)?;
        let deadline = timer::deadline_us(500_000);
        let status = loop {
            timer::delay_ms(10);
            let (status, change) = self.port_status(index, port)?;
            if change & PC_RESET != 0 {
                self.control(index, Setup::port(1, C_PORT_RESET, port), Data::None)?;
                break status;
            }
            if timer::now() > deadline {
                return Err(Error::Timeout);
            }
        };
        if status & PS_ENABLE == 0 {
            return Err(Error::Gone);
        }
        timer::delay_ms(10);
        Ok(if status & PS_LOW_SPEED != 0 {
            Speed::Low
        } else if status & PS_HIGH_SPEED != 0 {
            Speed::High
        } else {
            Speed::Full
        })
    }

    fn poll_functions(&mut self, index: usize, now: u64) {
        for slot in 0..MAX_FUNCTIONS {
            let Some(mut f) = self.devices[index].functions[slot] else { continue };
            if f.pipe == NONE || !f.health.ready(now) {
                continue;
            }
            let mut report = [0u8; 64];
            match self.host.poll_pipe(f.pipe, &mut report, now) {
                Poll::Data(n) => {
                    f.health.ok();
                    let report = &report[..n.min(report.len())];
                    match f.kind {
                        Kind::Keyboard => keyboard_report(&mut f, report, now),
                        Kind::Mouse => mouse_report(report, f.layout),
                    }
                }
                Poll::Failed(e) => {
                    if f.health.failed(now) {
                        let d = &self.devices[index];
                        println!("{}: interface {} {e}; retrying every second", self.path(d.parent, d.port), f.interface);
                        if f.kind == Kind::Keyboard {
                            input::release_all();
                        }
                    }
                }
                Poll::Pending => {}
            }
            if f.kind == Kind::Keyboard && f.health.failures == 0 {
                let leds = input::leds();
                if leds != f.leds {
                    f.leds = leds;
                    let setup = Setup { request_type: 0x21, request: 0x09, value: 0x0200, index: f.interface as u16, length: 1 };
                    let _ = self.control(index, setup, Data::Out(&[leds]));
                }
            }
            self.devices[index].functions[slot] = Some(f);
        }
    }

    fn detach(&mut self, index: usize) {
        while let Some(c) = self.devices.iter().position(|d| d.used && d.parent == index as u8) {
            self.detach(c);
        }
        let d = self.devices[index];
        if d.parent == NONE {
            self.root_gone |= 1u32 << d.port.min(31);
        }
        if d.functions.iter().flatten().any(|f| f.kind == Kind::Keyboard) {
            input::release_all();
        }
        if let Some(s) = d.storage {
            s.unregister();
        }
        if let Some(a) = d.audio {
            // The mixer lives in `sound`, which the Wyse build does not compile
            // yet: a USB audio class that cannot be heard still has to let go of
            // its device slot cleanly, so the unregister is what is gated, not
            // the detach.
            #[cfg(not(feature = "wyse"))]
            crate::sound::unregister(a.output);
            #[cfg(feature = "wyse")]
            let _ = a;
        }
        #[cfg(not(feature = "wyse"))]
        crate::sound::forget(&alloc::format!("{}", self.path(d.parent, d.port)));
        self.host.release(&d.info);
        if d.nic.is_some() {
            net::down();
        }
        self.devices[index].used = false;
        self.devices[index].storage = None;
        self.devices[index].nic = None;
        self.devices[index].audio = None;
        if d.vendor != 0 || d.product != 0 {
            println!("{}: {} disconnected", self.path(d.parent, d.port), Ids(d.vendor, d.product));
        } else if d.parent == NONE {
            println!("{}: a device that was not set up yet disconnected", self.path(d.parent, d.port));
        }
    }
}

struct Ids(u16, u16);

impl fmt::Display for Ids {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{:04x}:{:04x}", self.0, self.1)
    }
}

#[derive(Clone, Copy)]
struct StorageEps {
    interface: u8,
    ins: Option<Endpoint>,
    out: Option<Endpoint>,
}

#[derive(Clone, Copy)]
struct NicEps {
    comm: u8,
    data: u8,
    alt: u8,
    mac: u8,
    ins: Option<Endpoint>,
    out: Option<Endpoint>,
    chip: Option<lan::frames::Chip>,
}

struct Parsed {
    nic: Option<NicEps>,
    vendor: Option<(Option<Endpoint>, Option<Endpoint>)>,
    hub: Option<Endpoint>,
    functions: [Option<(Kind, Endpoint, u8)>; MAX_FUNCTIONS],
    storage: Option<StorageEps>,
    other_storage: Option<(u8, u8)>,
    report_len: [(u8, u16); MAX_FUNCTIONS],
}

fn parse_config(config: &[u8], device_class: u8) -> Parsed {
    let mut parsed = Parsed { nic: None, vendor: None, hub: None, functions: [None; MAX_FUNCTIONS], storage: None, other_storage: None, report_len: [(0xFF, 0); MAX_FUNCTIONS] };
    let mut current: Option<(u8, u8, u8, u8)> = None;
    let mut last_bulk: Option<EpKind> = None;
    let mut cdc_data: Option<(u8, u8)> = None;
    let mut at = 0;
    while at + 2 <= config.len() {
        let len = config[at] as usize;
        if len < 2 || at + len > config.len() {
            break;
        }
        let d = &config[at..at + len];
        match d[1] {
            DESC_INTERFACE if len >= 9 => {
                current = (d[3] == 0).then_some((d[2], d[5], d[6], d[7]));
                cdc_data = (d[5] == CLASS_CDC_DATA).then_some((d[2], d[3]));
                if d[5] == CLASS_CDC && d[6] == CDC_ECM {
                    parsed.nic.get_or_insert(NicEps { comm: d[2], data: 0, alt: 0, mac: 0, ins: None, out: None, chip: None });
                }
                last_bulk = None;
                if let Some((_, CLASS_STORAGE, sub, proto)) = current
                    && (sub, proto) != (STORAGE_SCSI, STORAGE_BULK_ONLY)
                {
                    parsed.other_storage.get_or_insert((sub, proto));
                }
            }
            DESC_HID if len >= 9 => {
                if let Some((interface, CLASS_HID, _, _)) = current
                    && let Some(free) = parsed.report_len.iter_mut().find(|r| r.0 == 0xFF)
                {
                    let n = d[5] as usize;
                    if let Some(i) = (0..n).find(|i| 6 + i * 3 + 2 < len && d[6 + i * 3] == DESC_REPORT as u8) {
                        *free = (interface, u16::from_le_bytes([d[7 + i * 3], d[8 + i * 3]]));
                    }
                }
            }
            DESC_CS_INTERFACE if len >= 4 && d[2] == CDC_ETHERNET => {
                if let Some(n) = parsed.nic.as_mut() {
                    n.mac = d[3];
                }
            }
            DESC_ENDPOINT if len >= 7 && d[3] & 3 == 2 && cdc_data.is_some() && parsed.nic.is_some() => {
                let (data, alt) = cdc_data.unwrap_or((0, 0));
                let ep = Endpoint {
                    number: d[2] & 0x0F,
                    mps: u16::from_le_bytes([d[4], d[5]]) & 0x7FF,
                    interval: d[6],
                    kind: if d[2] & 0x80 != 0 { EpKind::BulkIn } else { EpKind::BulkOut },
                    burst: 0,
                };
                if let Some(n) = parsed.nic.as_mut()
                    && (n.ins.is_none() || n.out.is_none())
                {
                    if n.data != data || n.alt != alt {
                        (n.data, n.alt, n.ins, n.out) = (data, alt, None, None);
                    }
                    let slot = if ep.kind == EpKind::BulkIn { &mut n.ins } else { &mut n.out };
                    *slot = Some(ep);
                }
            }
            DESC_ENDPOINT if len >= 7 && d[3] & 3 == 2 && matches!(current, Some((_, CLASS_VENDOR, _, _))) => {
                last_bulk = None;
                let ep = Endpoint {
                    number: d[2] & 0x0F,
                    mps: u16::from_le_bytes([d[4], d[5]]) & 0x7FF,
                    interval: d[6],
                    kind: if d[2] & 0x80 != 0 { EpKind::BulkIn } else { EpKind::BulkOut },
                    burst: 0,
                };
                let v = parsed.vendor.get_or_insert((None, None));
                let slot = if ep.kind == EpKind::BulkIn { &mut v.0 } else { &mut v.1 };
                if slot.is_none() {
                    *slot = Some(ep);
                }
            }
            DESC_ENDPOINT if len >= 7 => {
                last_bulk = None;
                let mut ep = Endpoint {
                    number: d[2] & 0x0F,
                    mps: u16::from_le_bytes([d[4], d[5]]) & 0x7FF,
                    interval: d[6],
                    kind: EpKind::Interrupt,
                    burst: 0,
                };
                if let Some((interface, CLASS_STORAGE, STORAGE_SCSI, STORAGE_BULK_ONLY)) = current
                    && d[3] & 3 == 2
                    && ep.number != 0
                {
                    let s = parsed.storage.get_or_insert(StorageEps { interface, ins: None, out: None });
                    if s.interface == interface {
                        ep.kind = if d[2] & 0x80 != 0 { EpKind::BulkIn } else { EpKind::BulkOut };
                        let slot = if ep.kind == EpKind::BulkIn { &mut s.ins } else { &mut s.out };
                        if slot.is_none() {
                            *slot = Some(ep);
                            last_bulk = Some(ep.kind);
                        }
                    }
                } else if let Some((interface, class, subclass, protocol)) = current
                    && d[2] & 0x80 != 0
                    && d[3] & 3 == 3
                {
                    if (class == CLASS_HUB || device_class == CLASS_HUB) && parsed.hub.is_none() {
                        parsed.hub = Some(ep);
                    } else if class == CLASS_HID && subclass == 1 && (protocol == 1 || protocol == 2) {
                        let kind = if protocol == 1 { Kind::Keyboard } else { Kind::Mouse };
                        if let Some(free) = parsed.functions.iter_mut().find(|f| f.is_none()) {
                            *free = Some((kind, ep, interface));
                        }
                    }
                    current = None;
                }
            }
            DESC_SS_COMPANION if len >= 6 => {
                if let (Some(kind), Some(s)) = (last_bulk, parsed.storage.as_mut()) {
                    let slot = if kind == EpKind::BulkIn { &mut s.ins } else { &mut s.out };
                    if let Some(ep) = slot {
                        ep.burst = d[2].min(15);
                    }
                }
                last_bulk = None;
            }
            _ => {}
        }
        at += len;
    }
    if parsed.hub.is_some() {
        parsed.functions = [None; MAX_FUNCTIONS];
        parsed.storage = None;
    }
    parsed
}

fn keyboard_report(f: &mut Function, report: &[u8], now: u64) {
    if report.len() < 3 || report[2..].contains(&1) {
        return;
    }
    let mods = report[0];
    input::set_modifiers(mods);
    let keys = &report[2..report.len().min(8)];
    let old = f.last;
    for &k in &old[2..] {
        if k >= 4 && !keys.contains(&k) {
            input::key(k, false, mods, now);
        }
    }
    for &k in keys {
        if k >= 4 && !old[2..].contains(&k) {
            input::key(k, true, mods, now);
        }
    }
    f.last = [0; 8];
    f.last[..report.len().min(8)].copy_from_slice(&report[..report.len().min(8)]);
}

fn mouse_report(report: &[u8], layout: Option<hid::Mouse>) {
    if let Some(l) = layout {
        if let Some((buttons, dx, dy, wheel)) = l.read(report) {
            input::mouse(buttons, dx, dy, wheel);
        }
        return;
    }
    if report.len() < 3 {
        return;
    }
    let wheel = report.get(3).map_or(0, |&w| w as i8 as i32);
    input::mouse(report[0], report[1] as i8 as i32, report[2] as i8 as i32, wheel);
}

#[cfg(feature = "pi3")]
type Controller = dwc2::Dwc2;
#[cfg(not(feature = "pi3"))]
type Controller = xhci::Xhci;

const MAX_BUSES: usize = 2;
static BUSES: Owned<[Option<Bus<Controller>>; MAX_BUSES]> = Owned::new([None, None]);

#[cfg(feature = "pi3")]
fn controllers(found: &mut [Option<Controller>; MAX_BUSES]) {
    match dwc2::Dwc2::new(crate::board::USB_BASE) {
        Ok(hc) => found[0] = Some(hc),
        Err(e) => {
            println!("usb: DWC2 controller not started: {e}");
            crate::print!("usb: DWC2 registers:");
            for (name, value) in dwc2::Dwc2::registers(crate::board::USB_BASE) {
                crate::print!(" {name} {value:08x}");
            }
            println!();
        }
    }
}

#[cfg(feature = "pi4")]
fn controllers(found: &mut [Option<Controller>; MAX_BUSES]) {
    match crate::pcie::start_vl805() {
        Ok(base) => match xhci::Xhci::new(base, 0) {
            Ok(hc) => found[0] = Some(hc),
            Err(e) => println!("usb: VL805 xHCI not started: {e}"),
        },
        Err(e) => println!("usb: PCIe not started: {e}"),
    }
}

#[cfg(feature = "pi5")]
fn controllers(found: &mut [Option<Controller>; MAX_BUSES]) {
    let offset = match crate::pcie::rp1_dma_offset() {
        Ok(offset) => offset,
        Err(e) => {
            println!("usb: RP1 not reachable: {e}");
            return;
        }
    };
    for (i, &base) in crate::board::XHCI_BASES.iter().enumerate() {
        match xhci::Xhci::new(base, offset) {
            Ok(hc) => found[i] = Some(hc),
            Err(e) => println!("usb: RP1 xHCI {i} not started: {e}"),
        }
    }
}

/// The Wyse build's xHCI controllers are ordinary PCI functions (class 0x0C0330,
/// Gemini Lake 8086:31a8), so the front end in `xhci_pci` takes them from the
/// table the PCI step scanned: it claims each one, which is what sets memory
/// decode and bus master enable and disables INTx, and hands the window and the
/// messages to the driver. One controller per bus slot, in scan order.
#[cfg(feature = "wyse")]
fn controllers(found: &mut [Option<Controller>; MAX_BUSES]) {
    xhci_pci::attach_all(found);
}

/// Bring up the Wyse's controllers and everything under them.
///
/// One line in `devices::init`, after `pci::init` - which has scanned the table
/// and mapped the BARs - and before anything reads a keyboard. `init` is the same
/// function the Pi runs: the port scan, the enumeration, the same seconds of boot
/// work on the core that boots, and it ends. Nothing on the running path waits.
#[cfg(feature = "wyse")]
pub fn init_pci() {
    init();
    report();
}

/// What the bus layer came up with, once, at boot: the input devices by kind,
/// every block device with its capacity and its partition table, and what the
/// interrupt path actually did on each controller.
///
/// The block lines cover every device in the registry, not just USB's, and are
/// prefixed `block:` rather than `usb:` because a disk found by the SATA or eMMC
/// driver must not be credited to this one. The interrupt line is the proof that
/// the messages arrived: a controller that enumerated over interrupts and reports
/// zero took its events from a poll, which is the thing this step exists to stop.
#[cfg(feature = "wyse")]
fn report() {
    use crate::block;
    let (keyboards, mice) = input_devices();
    println!("input: {keyboards} keyboard(s), {mice} mouse/mice, serial console");
    for info in block::list() {
        println!(
            "block: {} {}, {} blocks of {} bytes, {}{}",
            info.name,
            info.model,
            info.blocks,
            info.block_size,
            block::size_text(info.bytes() as u128),
            if info.removable { ", removable" } else { "" }
        );
        let Some(handle) = block::open(info.id) else {
            println!("block: {} cannot be opened for its partition table", info.name);
            continue;
        };
        for p in crate::fs::part::scan(&handle) {
            println!(
                "block: {}{} {} at {} for {} blocks ({})",
                info.name,
                p.index,
                match p.kind {
                    crate::fs::part::PartKind::Efi => "esp",
                    crate::fs::part::PartKind::Fat => "fat",
                    crate::fs::part::PartKind::Exfat => "exfat",
                    crate::fs::part::PartKind::Ntfs => "ntfs",
                    crate::fs::part::PartKind::Ext => "ext",
                    crate::fs::part::PartKind::Linux => "linux",
                    crate::fs::part::PartKind::Other => "other",
                },
                p.start,
                p.blocks,
                p.name.unwrap_or_else(|| alloc::string::String::from("-"))
            );
        }
    }
    for bus in 0..MAX_BUSES {
        if let Some((interrupts, events, skipped, cores)) = interrupt_report(bus) {
            let mut mask = String::new();
            for core in 0..32 {
                if cores >> core & 1 != 0 {
                    if !mask.is_empty() {
                        mask.push(' ');
                    }
                    mask.push_str(&alloc::format!("{core}"));
                }
            }
            println!(
                "usb{bus}: {interrupts} interrupt(s), {events} event(s) drained by them, {skipped} found the controller elsewhere, cores {}",
                if mask.is_empty() { "-" } else { &mask }
            );
            if let Some(text) = interrupt_debug(bus) {
                for line in text.lines() {
                    println!("usb{bus}: {line}");
                }
            }
        }
    }
}

/// Take the events one xHCI interrupter holds, from the interrupt whose message
/// names it, on the core that message names.
///
/// `None` means the controller is in use on another core, which is the handler's
/// cue to leave the events where they are: the interrupter's pending bit stays
/// set, and the core holding the controller drains every interrupter it has
/// before it returns, so a skipped interrupt costs one poll and loses nothing. A
/// handler that waited here would be a core waiting on another core with
/// interrupts off, and this kernel's whole case for existing is that core 0 never
/// waits.
#[cfg(feature = "wyse")]
pub fn service_interrupter(bus: usize, interrupter: u8) -> Option<xhci_pci::Served> {
    let mut buses = BUSES.take()?;
    let bus = buses.get_mut(bus)?.as_mut()?;
    Some(bus.service_interrupter(interrupter, crate::cpu::core_id()))
}

/// What the interrupt path has done on one controller since boot: interrupts
/// taken, events drained by them, interrupts that found the controller held
/// elsewhere, and the mask of cores that answered. For the boot report and for
/// `usb io` in the shell, because a controller whose first number stays at zero
/// is one that is still being polled, and one whose second number is zero has a
/// message that never arrived.
#[cfg(feature = "wyse")]
pub fn interrupt_report(bus: usize) -> Option<(u64, u64, u64, u32)> {
    // The guard is taken and dropped without touching the controller: this says
    // only whether there is a controller in that slot at all.
    let buses = BUSES.take()?;
    if buses.get(bus)?.as_ref().is_none() {
        return None;
    }
    drop(buses);
    Some(xhci_pci::interrupts(bus))
}

/// The interrupters a controller routes slots to, so a report can say how many of
/// them have a message behind them.
/// The interrupt path's registers for one controller, for the boot report.
#[cfg(feature = "wyse")]
pub fn interrupt_debug(bus: usize) -> Option<String> {
    let mut buses = BUSES.take()?;
    let text = buses.get_mut(bus)?.as_mut()?.host.interrupt_debug();
    (!text.is_empty()).then_some(text)
}

#[cfg(feature = "wyse")]
pub fn interrupters(bus: usize) -> Option<u8> {
    Some(BUSES.take()?.get(bus)?.as_ref()?.host.interrupters())
}

#[cfg(feature = "virt")]
fn controllers(found: &mut [Option<Controller>; MAX_BUSES]) {
    match crate::pcie::find_xhci() {
        Some(base) => match xhci::Xhci::new(base, 0) {
            Ok(hc) => found[0] = Some(hc),
            Err(e) => println!("usb: xHCI not started: {e}"),
        },
        None => println!("usb: no xHCI controller on PCIe"),
    }
}

pub fn init() {
    let Some(mut buses) = BUSES.take() else { return };
    let mut found = [None, None];
    controllers(&mut found);
    for (i, hc) in found.into_iter().enumerate() {
        if let Some(hc) = hc {
            buses[i] = Some(Bus::new(i as u8, hc));
        }
    }
    let deadline = timer::deadline_us(BOOT_SCAN_US);
    loop {
        let now = timer::now();
        for bus in buses.iter_mut().flatten() {
            bus.poll(now);
        }
        if buses.iter().flatten().all(|b| b.idle()) || timer::now() > deadline {
            break;
        }
        timer::delay_us(1000);
    }
}

/// One pass over every bus, from the shell's run loop.
///
/// On a board whose controllers interrupt, this returns on a single atomic load
/// when no interrupt has arrived since the last pass and nothing of its own is
/// due: the mask the handler sets is the announcement that there is something to
/// take, and the deadline below is the timer that says a pass is due however
/// quiet the controller is. A controller with no message behind it never sets the
/// mask, so its own `next_wake` cadence still runs it, and the Pi's DWC2 - one
/// interrupter, no way to be told to look - keeps the pass it has always had.
///
/// What the saving is not: the dispatch of what an interrupt brought is still a
/// call of the bus state machine on this core, under this lock. The interrupt
/// takes the events off the ring on the core their message named; choosing which
/// device that event belongs to, reading its pipe and handing the bytes to the
/// tty is the part that has never moved off the core that runs the loop. So the
/// remaining cost of a keystroke is the wake, the lock, and the pass; what is gone
/// is the pass that would have happened anyway four milliseconds later with
/// nothing in the queue.
pub fn poll(now: u64) {
    #[cfg(feature = "wyse")]
    if xhci::WORK.load(Ordering::Relaxed) != 0 || now >= NEXT_POLL.load(Ordering::Relaxed) {
        poll_buses(now);
    }
    #[cfg(not(feature = "wyse"))]
    poll_buses(now);
}

/// Every bus, once, and the next time one of them needs a sight of this core even
/// if no interrupt says so - the deadline behind the idle return above.
#[cfg(feature = "wyse")]
fn poll_buses(now: u64) {
    // The mask is taken and not examined. Which interrupter flagged is not worth
    // branching on here: this pass drains every ring of every bus anyway, so the
    // only thing the bits decide is whether to come here at all, and taking them
    // before the pass is what keeps an interrupt that arrives mid-pass from being
    // answered by a pass that already finished.
    let _work = xhci::take_work();
    let Some(mut buses) = BUSES.take() else { return };
    let mut next = u64::MAX;
    for bus in buses.iter_mut().flatten() {
        bus.poll(now);
        next = next.min(bus.next_wake(now));
    }
    NEXT_POLL.store(now.max(next), Ordering::Relaxed);
}

/// When a controller that interrupts will next be looked at with nothing having
/// arrived: the earliest deadline the buses gave at the last pass.
#[cfg(feature = "wyse")]
static NEXT_POLL: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

#[cfg(not(feature = "wyse"))]
fn poll_buses(now: u64) {
    if let Some(mut buses) = BUSES.take() {
        for bus in buses.iter_mut().flatten() {
            bus.poll(now);
        }
    }
}

pub fn poll_input(now: u64) {
    if let Some(mut buses) = BUSES.take() {
        for bus in buses.iter_mut().flatten() {
            bus.poll_input(now);
        }
    }
}

pub fn next_wake(now: u64) -> u64 {
    let fallback = now + timer::us_to_ticks(ROOT_POLL_US);
    BUSES.take().map_or(fallback, |buses| buses.iter().flatten().map(|b| b.next_wake(now)).fold(fallback, u64::min))
}

pub fn list(w: &mut dyn core::fmt::Write) {
    let Some(buses) = BUSES.take() else { return };
    if buses.iter().all(Option::is_none) {
        let _ = writeln!(w, "no USB controller is running");
        return;
    }
    let mut any = false;
    for bus in buses.iter().flatten() {
        any |= bus.list(w);
    }
    if !any {
        let _ = writeln!(w, "no USB devices");
    }
}

pub fn input_devices() -> (usize, usize) {
    BUSES.take().map_or((0, 0), |buses| {
        buses.iter().flatten().map(|b| b.has_input()).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1))
    })
}
