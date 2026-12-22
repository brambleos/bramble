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

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

/// A DMA-able buffer for the class drivers (storage, net), on every board: the
/// Wyse takes it from the identity-mapped kernel heap (see `xhci::Kernel`),
/// every Pi from the DMA pool, as before. It lives here rather than in `xhci`
/// because the Pi 3's controller is the DWC2 and has no `xhci` module - the
/// direct `super::xhci::buffer` calls broke `make BOARD=pi3`.
pub(crate) fn dma_buffer(size: usize, align: usize) -> Option<usize> {
    #[cfg(feature = "wyse")]
    {
        xhci::buffer(size, align)
    }
    #[cfg(not(feature = "wyse"))]
    {
        crate::dma::alloc(size, align)
    }
}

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

/// How often the root ports are looked at when nothing says otherwise.
const ROOT_POLL_US: u64 = 250_000;
/// The deadline behind a port that should have come up and has not. A pass looks
/// at the root ports when a port-change interrupt says so, and this interval is
/// the backstop when nothing says so. There is a third, and it is the only one
/// that does not trust what it saw last time: a port that reads connected with
/// nothing on it is looked at again at this cadence whatever the change bits
/// claim, because a change bit taken by the pass before the scan was armed is
/// gone, and a boot that waits for it to come back waits forever. This is the
/// reason a boot that missed the one announcement still enumerates, in a hundred
/// milliseconds or so rather than never.
const ENUM_WATCH_US: u64 = 250_000;
const DEBOUNCE_US: u64 = 100_000;
/// How many times the watchdog retries a connected port that never enumerates
/// before it leaves the port alone until a real change. Each failed try prints
/// its reason once, so the screen keeps the evidence instead of scrolling it away.
const WATCH_TRIES: u8 = 3;
/// How long after a failed enumeration a root port is tried again. A stick that
/// was not ready when the boot looked at it is a stick, not a broken port, and
/// `init` no longer waits for it: the entry is freed, the port stays powered, and
/// the run loop gives it another go at this cadence, quietly. The first attempt is
/// the one that is reported.
const ENUM_RETRY_US: u64 = 1_000_000;
const PIPE_FAILURES: u8 = 3;
const PIPE_BACKOFF_US: u64 = 1_000_000;
/// How long a root-port reset may stay in flight before the port is given up
/// on. The port's own Port Status Change Event is what normally finishes a
/// reset; this only bounds a completion that never came, as the synchronous
/// reset's `wait` did.
const RESET_TIMEOUT_US: u64 = 500_000;
/// How long one asynchronous set-up step may stay in flight: a control
/// transfer on the enumeration path, or a controller command. The transfer's
/// own event is what normally finishes a step, and this only bounds a
/// completion that never came. No core waits in it, so it can be generous: USB
/// 2.0 section 9.2.6.4 lets a device take 500 ms to the first data packet.
const STEP_TIMEOUT_US: u64 = 1_000_000;
/// The same for the command steps (Enable Slot, Address Device, Configure
/// Endpoint), which the synchronous path bounds with its command timeout.
const SETUP_CMD_TIMEOUT_US: u64 = 2_000_000;
/// The settle the synchronous path spends in `delay_ms` between Address
/// Device completing and the device's first control transfer.
const ADDRESS_SETTLE_US: u64 = 2_000;
/// How long `init` may keep looking for devices before it gives up and lets the
/// boot continue. A board with a polled controller needs the whole of it: the Pi's
/// DWC2 only says a port changed when it is asked, and a keyboard's first
/// enumeration is a chain of transfers. A board whose controller interrupts is
/// told, so what bounds this is the slowest device that might answer, and the
/// budget is a backstop rather than a wait: the scan leaves as soon as every bus
/// says it has nothing in flight.
#[cfg(feature = "wyse")]
const BOOT_SCAN_US: u64 = 300_000;
#[cfg(not(feature = "wyse"))]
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
const PS_RESET: u16 = 1 << 4;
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

    /// Whether this host starts and finishes root-port resets itself: the reset
    /// is written to the port in one register write and the port's own Port
    /// Status Change Event (xHCI 1.2 section 4.19) finishes it, so no core waits
    /// in the reset and several ports reset at once. A host that leaves this
    /// false keeps the synchronous `reset_root_port`, done one port at a time.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    fn async_reset(&self) -> bool {
        false
    }

    /// Write a root-port reset without waiting for it. `Ok(Some(speed))` says
    /// the port was already enabled and needs no reset at all - a USB 3 port a
    /// warm reset finished earlier; `Ok(None)` says the reset is in flight and
    /// `reset_root_port_poll` finishes it. The default is never called: a host
    /// with `async_reset` false is asked only through `reset_root_port`.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    fn reset_root_port_start(&mut self, _port: u8) -> Result<Option<Speed>, Error> {
        Err(Error::Protocol)
    }

    /// Ask a reset started earlier whether its event has arrived. `None` is
    /// still in flight; `Some` is the answer the synchronous reset would have
    /// given, speed or error.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    fn reset_root_port_poll(&mut self, _port: u8) -> Option<Result<Speed, Error>> {
        None
    }

    /// Whether this host runs device set-up as asynchronous steps: every
    /// control transfer and controller command on the enumeration path is
    /// submitted and the host's own completion events finish it, so no core
    /// waits in a transfer and several devices set up at once. A host that
    /// leaves this false keeps the synchronous `address`/`control`/`configure`
    /// path, one device at a time.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    fn async_setup(&self) -> bool {
        false
    }

    /// Submit Enable Slot for a device that holds no slot yet. The answer
    /// comes from `slot_result`, which fills `dev.address` with the slot id.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    fn slot_start(&mut self, _dev: &mut DeviceInfo) -> Result<(), Error> {
        Err(Error::Protocol)
    }

    /// The Enable Slot submitted earlier: `Some` is its answer, `None` still
    /// in flight.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    fn slot_result(&mut self, _dev: &mut DeviceInfo) -> Option<Result<(), Error>> {
        None
    }

    /// Submit Address Device for a device that holds a slot. One device at a
    /// time across the bus, and the host's input context is busy with it:
    /// the caller keeps every other command step off until the answer comes.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    fn address_start(&mut self, _dev: &mut DeviceInfo) -> Result<(), Error> {
        Err(Error::Protocol)
    }

    /// The Address Device submitted earlier.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    fn address_result(&mut self, _dev: &mut DeviceInfo) -> Option<Result<(), Error>> {
        None
    }

    /// Give an Enable Slot command up after its deadline.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    fn slot_abort(&mut self, _dev: &DeviceInfo) {}

    /// Give an Address Device command up after its deadline.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    fn address_abort(&mut self, _dev: &DeviceInfo) {}

    /// Submit one control transfer of device set-up without waiting for it.
    /// `in_len > 0` asks for an IN of that many bytes, delivered by
    /// `setup_control_result` into the buffer it is asked with.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    fn setup_control_start(&mut self, _dev: &DeviceInfo, _setup: Setup, _in_len: usize) -> Result<(), Error> {
        Err(Error::Protocol)
    }

    /// The control transfer submitted earlier: `Some(Ok(bytes))` with what the
    /// device actually sent, `Some(Err)` its answer was an error, `None` still
    /// in flight.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    fn setup_control_result(&mut self, _dev: &DeviceInfo, _buf: &mut [u8]) -> Option<Result<usize, Error>> {
        None
    }

    /// Give a set-up control transfer up after its deadline: recover the
    /// endpoint the same way the synchronous timeout does.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    fn setup_control_abort(&mut self, _dev: &DeviceInfo) {}

    /// Submit Configure Endpoint. The pipe numbers are the host's own and are
    /// known at submit time; the answer comes from `config_ep_result`.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    fn config_ep_start(&mut self, _dev: &DeviceInfo, _endpoints: &[Endpoint]) -> Result<[u8; MAX_ENDPOINTS], Error> {
        Err(Error::Protocol)
    }

    /// The Configure Endpoint submitted earlier.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    fn config_ep_result(&mut self, _dev: &DeviceInfo) -> Option<Result<(), Error>> {
        None
    }

    /// Give a Configure Endpoint command up after its deadline, releasing the
    /// pipes it opened.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    fn config_ep_abort(&mut self, _dev: &DeviceInfo) {}

    /// Submit the hub's SetHub (a Configure Endpoint for the TT), the same
    /// shape as `config_ep_start`.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    fn set_hub_start(&mut self, _dev: &DeviceInfo, _hub: HubParams) -> Result<(), Error> {
        Err(Error::Protocol)
    }

    /// The SetHub submitted earlier.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    fn set_hub_result(&mut self, _dev: &DeviceInfo) -> Option<Result<(), Error>> {
        None
    }

    /// Give a SetHub command up after its deadline.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    fn set_hub_abort(&mut self, _dev: &DeviceInfo) {}

    /// Submit Evaluate Context for ep0's maximum packet size, once the first
    /// eight bytes of the device descriptor have said what it is (xHCI 1.2
    /// section 4.6.7; USB 2.0 section 9.6.1, bMaxPacketSize0). Holds the input
    /// context like Address Device.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    fn mps0_start(&mut self, _dev: &DeviceInfo, _mps: u16) -> Result<(), Error> {
        Err(Error::Protocol)
    }

    /// The Evaluate Context submitted earlier.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    fn mps0_result(&mut self, _dev: &DeviceInfo) -> Option<Result<(), Error>> {
        None
    }

    /// Give an Evaluate Context command up after its deadline.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    fn mps0_abort(&mut self, _dev: &DeviceInfo) {}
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
    /// Whether this host has been told to interrupt rather than be polled. A
    /// board that leaves it false keeps the boot scan; a board that sets it hands
    /// the scan to the run loop, because it can be told when there is news.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    fn interrupts_live(&self) -> bool {
        false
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
    /// An absolute device's last position, for the delta conversion;
    /// (i32::MIN, i32::MIN) until the first report arrives.
    last_xy: (i32, i32),
}

#[derive(Clone, Copy)]
struct Hub {
    ports: u8,
    pipe: u8,
    health: Health,
    pending: u32,
    ready_at: u64,
    /// Hub ports with a reset in flight (bit per port), and when each must
    /// have finished by. The completion arrives as the hub's own status
    /// change for that port, through the status pipe already being polled;
    /// the deadline only bounds a hub that never reports.
    reset_ports: u16,
    reset_deadline: [u64; 16],
    /// Ports whose deadline passed once: the port itself has been asked, and
    /// the next deadline is the last.
    reset_late: u16,
    /// Set-ups that failed on each port since something was last plugged in.
    tries: [u8; 16],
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
    /// When each pending root port's debounce is up, so several ports wait and
    /// start at once rather than one shared deadline letting them through one
    /// at a time.
    root_ready_at: [u64; 32],
    /// Root ports with a reset in flight, and when each began, for the reset
    /// line's cost and the timeout behind a completion that never came.
    root_resetting: u32,
    root_reset_began: [u64; 32],
    /// Ports whose device connected but did not enumerate, and when to try again.
    /// See `ENUM_RETRY_US`.
    root_failed: u32,
    retry_at: u64,
    next_root_poll: u64,
    /// When a connected-but-unclaimed root port is looked at again whatever the
    /// change bits say. See `ENUM_WATCH_US`.
    enum_due: u64,
    /// Ports the watchdog has already spoken about, so it says it once.
    watch_said: u32,
    /// Watchdog retries per root port since the port last really changed.
    watch_tries: [u8; 32],
    /// Ports the watchdog has given up on until they change (replug). Without
    /// this a device that never enumerates is retried every 250 ms for ever, and
    /// on the real Wyse (14 Dec) the console scrolled two lines a cycle and the
    /// login prompt never showed.
    watch_gave_up: u32,
    /// Asynchronous set-up state, one per device slot: the phases from Enable
    /// Slot to the driver set-up, each finished by the host's own completion
    /// events. `None` for every device that is not setting up.
    setups: [Option<SetupState>; MAX_DEVICES],
    /// The device whose command step holds the host's input context (Address
    /// Device, Configure Endpoint, SetHub all write it). One at a time; every
    /// other command step waits for it to come back.
    input_busy: Option<usize>,
    last_restart: Option<u64>,
}

/// Where a set-up control transfer's answer goes.
#[derive(Clone, Copy)]
enum Dest {
    /// The device descriptor's first eight bytes, which hold bMaxPacketSize0.
    Head,
    /// The 18-byte device descriptor.
    Desc,
    /// The configuration descriptor buffer.
    Config,
    /// The 16-byte hub descriptor.
    HubDesc,
    /// A HID report descriptor.
    Report,
}

/// One step of asynchronous set-up: a control transfer or a controller
/// command, submitted and finished by events. `Ctrl` covers every control
/// transfer of the enumeration (descriptor fetches, SET_CONFIG, the hub's
/// class requests); `in_len > 0` is an IN of that many bytes, delivered into
/// the buffer `dest` names. `required` says an error fails the set-up, the
/// way the synchronous path's `?` did; otherwise the answer is taken as it
/// comes, like the ignored class requests.
#[derive(Clone, Copy)]
enum Step {
    Ctrl { setup: Setup, in_len: usize, dest: Option<Dest>, required: bool, slot: usize },
    ConfigEp,
    SetHub { ports: u8, think_time: u8 },
    /// Evaluate Context with ep0's real maximum packet size.
    Mps0 { mps: u16 },
    /// Install one HID function and print its line: the moment the
    /// synchronous path installed it, after its two class requests.
    InstallFn { slot: usize },
    /// The driver set-up: storage, nic, audio, then the state is dropped.
    Finish,
}

/// The answer a step brought the caller: a new step is in flight (whose
/// completion may already be waiting), one is genuinely outstanding, or the
/// set-up is over.
enum Advance {
    Submitted,
    Waiting,
    Done,
}

#[derive(Clone, Copy, PartialEq)]
enum SetupPhase {
    /// Enable Slot in flight.
    SlotReq,
    /// Address Device in flight; holds the input context.
    AddressReq,
    /// Addressed, settling before the first control transfer.
    Settle,
    /// Working through `steps`.
    Step,
}

/// Everything one device's set-up needs to survive between passes: the phase,
/// the remaining steps, and the buffers the descriptor answers land in.
/// Named `SetupState` because `Setup` is the setup packet.
struct SetupState {
    phase: SetupPhase,
    steps: Vec<Step>,
    pc: usize,
    deadline: u64,
    /// The step wants the input context, which another device holds.
    deferred: bool,
    address_ready_at: u64,
    desc: [u8; 18],
    config: Box<[u8; 1024]>,
    hub_desc: [u8; 16],
    report: Box<[u8; 512]>,
    /// The configuration index being read, when the first choice has no
    /// driver in it.
    which: u8,
    device_class: u8,
    parsed: Option<Parsed>,
    value: u8,
    endpoints: [Endpoint; MAX_ENDPOINTS],
    pipes: [u8; MAX_ENDPOINTS],
    /// The next function slot to program, and the next hub port to power.
    fn_i: usize,
    port_i: u8,
    hub_ports: u8,
    hub_think: u8,
    hub_power_ms: u64,
    hub_present: bool,
    /// How many endpoints the plan filled, and where the audio feedback pipe
    /// sits among them.
    count: usize,
    feedback_at: usize,
    storage_plan: Option<StorageEps>,
    nic_plan: Option<NicEps>,
    sound_plan: Option<(audio::Plan, Endpoint, Option<Endpoint>)>,
    layouts: [Option<hid::Mouse>; MAX_FUNCTIONS],
}

impl SetupState {
    fn new(now: u64) -> Self {
        Self {
            phase: SetupPhase::SlotReq,
            steps: Vec::new(),
            pc: 0,
            deadline: now + timer::us_to_ticks(SETUP_CMD_TIMEOUT_US),
            deferred: false,
            address_ready_at: 0,
            desc: [0; 18],
            config: Box::new([0; 1024]),
            hub_desc: [0; 16],
            report: Box::new([0; 512]),
            which: 0,
            device_class: 0,
            parsed: None,
            value: 0,
            endpoints: [Endpoint::EMPTY; MAX_ENDPOINTS],
            pipes: [NONE; MAX_ENDPOINTS],
            fn_i: 0,
            port_i: 0,
            hub_ports: 0,
            hub_think: 0,
            hub_power_ms: 0,
            hub_present: false,
            count: 0,
            feedback_at: NONE as usize,
            storage_plan: None,
            nic_plan: None,
            sound_plan: None,
            layouts: [None; MAX_FUNCTIONS],
        }
    }

    fn push(&mut self, step: Step) {
        self.steps.push(step);
    }

    /// The buffer a completed control transfer's answer lands in.
    fn dest_buffer(&mut self, dest: Option<Dest>) -> &mut [u8] {
        match dest {
            Some(Dest::Head) => &mut self.desc[..8],
            Some(Dest::Desc) => &mut self.desc[..],
            Some(Dest::Config) => &mut self.config[..],
            Some(Dest::HubDesc) => &mut self.hub_desc[..],
            Some(Dest::Report) => &mut self.report[..],
            None => &mut [],
        }
    }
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
            root_ready_at: [0; 32],
            root_resetting: 0,
            root_reset_began: [0; 32],
            root_failed: 0,
            retry_at: 0,
            next_root_poll: 0,
            enum_due: 0,
            watch_said: 0,
            watch_tries: [0; 32],
            watch_gave_up: 0,
            setups: [None, None, None, None, None, None, None, None, None, None, None, None, None, None, None, None],
            input_busy: None,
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

    /// Whether the first look at this bus is over: every root port has been read,
    /// and nothing is in flight on one. A bus that has settled and has nothing on
    /// it has nowhere to go without news, so the run loop may skip its passes; a
    /// bus that has not settled must be looked at on every pass, because the pass
    /// it misses is a whole interval of enumeration.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    pub fn settled(&self) -> bool {
        let ports = self.host.root_ports();
        ports == 0
            || (self.root_scanned >> 1) == (1 << ports) - 1
                && self.root_pending == 0
                && self.root_resetting == 0
                && self.setups.iter().all(Option::is_none)
    }

    pub fn idle(&self) -> bool {
        self.root_pending == 0
            && self.root_resetting == 0
            && self.setups.iter().all(Option::is_none)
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
        let mut wake = self.next_root_poll.max(now).min(self.enum_due.max(now));
        for port in 0..32 {
            let bit = 1u32 << port;
            if self.root_pending & bit != 0 {
                wake = wake.min(self.root_ready_at[port].max(now));
            }
            if self.root_resetting & bit != 0 {
                // The port's own event is the wake that matters; this deadline
                // is the backstop that fails a reset whose completion never
                // came, so a lost message costs one timeout, not a stuck port.
                let deadline = self.root_reset_began[port] + timer::us_to_ticks(RESET_TIMEOUT_US);
                wake = wake.min(deadline.max(now));
            }
        }
        for setup in self.setups.iter().flatten() {
            match setup.phase {
                SetupPhase::Settle => wake = wake.min(setup.address_ready_at.max(now)),
                _ => wake = wake.min(setup.deadline.max(now)),
            }
        }
        for d in self.devices.iter().filter(|d| d.used) {
            if let Some(h) = d.hub.filter(|h| h.pending != 0) {
                wake = wake.min(h.ready_at.max(now));
            }
            if let Some(h) = d.hub {
                // A port already queued for a look is woken by `ready_at`.
                let mut resetting = h.reset_ports & !(h.pending as u16);
                while resetting != 0 {
                    let bit = resetting.trailing_zeros();
                    resetting &= !(1 << bit);
                    wake = wake.min(h.reset_deadline[bit as usize].max(now));
                }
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
        // Nothing is owed a look once a device is on the bus or an attempt is in
        // flight, so the watchdog starts again from now; it only ever speaks while
        // the bus has nothing at all on it.
        if self.root_pending != 0 || self.devices.iter().any(|d| d.used) {
            self.enum_due = now + timer::us_to_ticks(ENUM_WATCH_US);
        }
        // Due pending ports. A host that resets asynchronously starts every
        // port whose debounce is up in this pass, so the resets overlap in the
        // controller and each finishes on its own event; a synchronous host
        // takes one port per pass, as it always did.
        if self.root_pending != 0 {
            let mut pending = self.root_pending;
            let mut started = 0;
            while pending != 0 {
                let port = pending.trailing_zeros() as u8;
                pending &= !(1 << port);
                if now < self.root_ready_at[port as usize] {
                    continue;
                }
                if self.host.async_reset() {
                    self.root_pending &= !(1 << port);
                    self.start_root_port(port, now);
                } else if started == 0 {
                    started = 1;
                    self.root_pending &= !(1 << port);
                    self.check_root_port(port, now);
                }
            }
        }
        // Resets finishing, each on the Port Status Change Event its port
        // raised. One device is set up per pass per port as its reset lands;
        // nothing here waits for a port that is still resetting.
        if self.root_resetting != 0 {
            let mut resetting = self.root_resetting;
            while resetting != 0 {
                let port = resetting.trailing_zeros() as u8;
                resetting &= !(1 << port);
                let began = self.root_reset_began[port as usize];
                let answer = match self.host.reset_root_port_poll(port) {
                    Some(answer) => Some(answer),
                    None if timer::ticks_to_us(now.saturating_sub(began)) >= RESET_TIMEOUT_US => {
                        Some(Err(Error::Timeout))
                    }
                    None => None,
                };
                if let Some(answer) = answer {
                    self.root_resetting &= !(1 << port);
                    self.finish_root_port(port, answer, began, now);
                }
            }
        }
        // Device set-up advancing, one step per pass per device, each finished
        // by the transfer-completion or command-completion event it asked for.
        self.poll_setups(now);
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
            let bit = 1u32 << port;
            if self.root_resetting & bit != 0 {
                // Mid-reset: the port's own event finishes it, and nothing the
                // scan could do here helps. Reading the port must not turn into
                // a second "connected" line or a second reset.
                continue;
            }
            // A port whose device failed to enumerate reads as present-and-unclaimed
            // from here on, which is the same shape as a fresh connection, so the
            // retry rides the same path. It waits for the backoff, and it says
            // nothing: the first attempt printed the line, and a stick that lives
            // behind a flaky contact would otherwise print `connected` once a
            // second forever.
            let retrying = self.root_failed & (1 << port) != 0;
            // The watchdog. A port that is powered and connected and has no device
            // on it, and has sat like that for a whole interval, is looked at again
            // whether or not anything claims to have changed and whatever the
            // backoff on a failed attempt said - the attempt that would have
            // printed something is the one that never happened.
            if status.changed || present.is_some() {
                // A real change, or a device that made it: the watchdog starts over.
                self.watch_said &= !bit;
                self.watch_gave_up &= !bit;
                if let Some(t) = self.watch_tries.get_mut(port as usize) {
                    *t = 0;
                }
            }
            if self.watch_gave_up & bit != 0 {
                // Given up on, and nothing has changed since: the failed-attempt
                // retry below would otherwise go on once a second for ever.
                continue;
            }
            // A port in the enumeration queue or mid-reset is not stalled, it
            // is waiting its turn: counting it made the watchdog report every
            // port behind a slow one, then give up on ports that came up a
            // moment later.
            let waiting = (self.root_pending | self.root_resetting) & bit != 0;
            let stalled = status.connected && present.is_none() && !waiting && now >= self.enum_due;
            if stalled {
                let tries = self.watch_tries.get_mut(port as usize).map(|t| {
                    *t = t.saturating_add(1);
                    *t
                });
                if tries.is_some_and(|t| t > WATCH_TRIES) {
                    self.watch_gave_up |= bit;
                    let sc = status.sc.unwrap_or(0);
                    println!(
                        "{}: not set up after {WATCH_TRIES} tries ({}); left alone until it is unplugged or replugged",
                        self.path(NONE, port),
                        rootwatch::state(sc)
                    );
                    continue;
                }
            }
            let due = !retrying || now >= self.retry_at || stalled;
            if stalled && (self.watch_said & (1 << port)) == 0 && (retrying || !status.changed) {
                self.watch_said |= 1 << port;
                println!("{}: connected and nothing came of it, looking again", self.path(NONE, port));
            }
            if due && (status.changed || status.connected != present.is_some() || stalled) {
                if let Some(sc) = status.sc
                    && (status.connected || present.is_some() || !first)
                    && !retrying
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
                self.root_failed &= !(1 << port);
                if status.connected {
                    self.root_pending |= 1 << port;
                    // A port found connected on its first look has nothing to
                    // debounce: the device was plugged in before this controller
                    // was started, and the settle time it needed it has already
                    // had. The wait is for a change seen while running, where the
                    // contacts really do chatter.
                    self.root_ready_at[port as usize] =
                        if first { now } else { now + timer::us_to_ticks(DEBOUNCE_US) };
                }
            }
        }
    }

    /// A device that connected and would not enumerate. The port keeps its device
    /// (nothing is unplugged and no power is cycled, because the usual reason is
    /// that the device was still coming up) and the entry it briefly held is
    /// freed, so the next attempt starts from the beginning and the slot the host
    /// gave it comes back.
    fn enum_failed(&mut self, parent: u8, port: u8, index: usize, now: u64) {
        if self.devices[index].info.address != 0 {
            let info = self.devices[index].info;
            self.host.release(&info);
        }
        self.devices[index] = Device::EMPTY;
        self.setups[index] = None;
        if self.input_busy == Some(index) {
            self.input_busy = None;
        }
        if parent == NONE {
            self.root_failed |= 1 << port;
            self.retry_at = now + timer::us_to_ticks(ENUM_RETRY_US);
        } else if self.host.async_setup()
            && let Some(hub) = self.devices[parent as usize].hub.as_mut()
            && hub.tries[port as usize & 15] < WATCH_TRIES
        {
            // Behind a hub nothing else looks at the port again: a hub reports
            // changes, and a device that failed to answer is not one.
            hub.tries[port as usize & 15] += 1;
            hub.pending |= 1 << port;
            hub.ready_at = timer::now() + timer::us_to_ticks(ENUM_RETRY_US);
        }
    }

    // ---- asynchronous set-up ---------------------------------------------
    //
    // Device set-up as steps, each submitted and finished by the host's own
    // completion events. The phases a device walks: Enable Slot, Address
    // Device (one at a time across the bus, holding the host's input
    // context), a two-millisecond settle, then the step queue the
    // descriptors fill in as they arrive: device descriptor, configuration
    // descriptor, Configure Endpoint, SET_CONFIG, the hub's descriptor and
    // port power, each HID function's report descriptor and protocol
    // requests, and finally the driver set-up. No core waits anywhere in
    // this; the waits of the synchronous path are now deadlines.
    //
    // A deadline is counted from the submission (`timer::now()`), never from
    // the pass's own `now`: one pass can mount a card or print to a slow
    // screen, and a deadline counted from its start may already be over by the
    // next look, which fails a device that had no time to answer.

    fn poll_setups(&mut self, now: u64) {
        for index in 0..MAX_DEVICES {
            if !self.devices[index].used {
                self.setups[index] = None;
                continue;
            }
            let Some(mut s) = self.setups[index].take() else { continue };
            let parent = self.devices[index].parent;
            let port = self.devices[index].port;
            let mut finished = false;
            match s.phase {
                SetupPhase::SlotReq => {
                    if self.input_busy.is_some() {
                        // Address Device needs the input context another
                        // device holds. The slot answer stays where it is -
                        // asking for it now would spend it - and the holder's
                        // own deadline bounds the wait.
                        s.deadline = u64::MAX;
                    } else {
                        match self.host.slot_result(&mut self.devices[index].info) {
                            Some(Ok(())) => {
                                match self.host.address_start(&mut self.devices[index].info) {
                                    Ok(()) => {
                                                s.phase = SetupPhase::AddressReq;
                                        s.deadline = timer::now() + timer::us_to_ticks(SETUP_CMD_TIMEOUT_US);
                                        self.input_busy = Some(index);
                                    }
                                    Err(e) => {
                                        self.setup_address_failed(index, parent, port, e, now, &mut finished);
                                    }
                                }
                            }
                            Some(Err(e)) => {
                                self.setup_address_failed(index, parent, port, e, now, &mut finished);
                            }
                            None => {
                                if now >= s.deadline {
                                    self.host.slot_abort(&self.devices[index].info);
                                    self.setup_address_failed(index, parent, port, Error::Timeout, now, &mut finished);
                                }
                            }
                        }
                    }
                }
                SetupPhase::AddressReq => {
                    match self.host.address_result(&mut self.devices[index].info) {
                        Some(Ok(())) => {
                            self.input_busy = None;
                            s.phase = SetupPhase::Settle;
                            s.address_ready_at = timer::now() + timer::us_to_ticks(ADDRESS_SETTLE_US);
                        }
                        Some(Err(e)) => {
                            self.input_busy = None;
                            self.setup_address_failed(index, parent, port, e, now, &mut finished);
                        }
                        None => {
                            if now >= s.deadline {
                                self.host.address_abort(&self.devices[index].info);
                                self.input_busy = None;
                                self.setup_address_failed(index, parent, port, Error::Timeout, now, &mut finished);
                            }
                        }
                    }
                }
                SetupPhase::Settle => {
                    if now >= s.address_ready_at {
                        // Eight bytes first, as the synchronous `address` does:
                        // ep0 was addressed with the speed's default packet
                        // size (8 for low and full speed), and a full-speed
                        // device whose bMaxPacketSize0 is 64 answers a longer
                        // read in one packet the controller calls babble - the
                        // endpoint halts and no status stage ever completes.
                        // Eight bytes fit one packet of any size.
                        s.phase = SetupPhase::Step;
                        s.push(Step::Ctrl {
                            setup: Setup::get_descriptor(DESC_DEVICE, 0, 8),
                            in_len: 8,
                            dest: Some(Dest::Head),
                            required: true,
                            slot: 0,
                        });
                        self.begin_step(index, parent, port, &mut s, now, &mut finished);
                    }
                }
                SetupPhase::Step => {
                    // A controller that answers within the pass (QEMU does)
                    // may have several steps already answerable; a bounded
                    // handful per pass keeps the pass bounded whatever the
                    // device does.
            for _ in 0..8 {
                if finished || !self.devices[index].used {
                    break;
                }
                match self.poll_step(index, parent, port, &mut s, now, &mut finished) {
                    Advance::Submitted => {}
                    Advance::Waiting | Advance::Done => break,
                }
            }
                }
            }
            if !finished && self.devices[index].used {
                self.setups[index] = Some(s);
            }
        }
    }

    fn setup_address_failed(&mut self, index: usize, parent: u8, port: u8, e: Error, now: u64, finished: &mut bool) {
        let d = self.devices[index];
        println!(
            "{}: {} device did not take an address: {e}{}; enumeration stopped",
            self.path(parent, port),
            d.info.speed.name(),
            self.root_state(parent, port)
        );
        self.enum_failed(parent, port, index, now);
        *finished = true;
    }

    fn setup_step_failed(&mut self, index: usize, parent: u8, port: u8, e: Error, now: u64, finished: &mut bool) {
        println!(
            "{}: setting up the device failed: {e}{}; enumeration stopped",
            self.path(parent, port),
            self.root_state(parent, port)
        );
        self.enum_failed(parent, port, index, now);
        *finished = true;
    }

    /// Check the current step for its completion, and on one, queue what the
    /// answer makes next and submit it.
    fn poll_step(&mut self, index: usize, parent: u8, port: u8, s: &mut SetupState, now: u64, finished: &mut bool) -> Advance {
        if s.deferred {
            // The step wants the input context another device holds: try it
            // again, and keep waiting if the context is still out.
            return self.begin_step(index, parent, port, s, now, finished);
        }
        if s.pc >= s.steps.len() {
            // The queue always ends in Finish, which drops the state itself;
            // a queue that somehow ran dry is a device set up with nothing.
            *finished = true;
            return Advance::Done;
        }
        let info = self.devices[index].info;
        match s.steps[s.pc] {
            Step::Ctrl { setup, in_len, dest, required, slot } => {
                let buffer = s.dest_buffer(dest);
                match self.host.setup_control_result(&info, buffer) {
                    Some(Ok(got)) => {
                        s.pc += 1;
                        self.ctrl_done(index, parent, port, s, setup, in_len, dest, required, slot, got, now, finished);
                        if *finished {
                            Advance::Done
                        } else {
                            self.begin_step(index, parent, port, s, now, finished)
                        }
                    }
                    Some(Err(e)) => {
                        if required {
                            self.setup_step_failed(index, parent, port, e, now, finished);
                            Advance::Done
                        } else {
                            self.step_refused(index, parent, port, s, now, finished)
                        }
                    }
                    None if !s.deferred && now >= s.deadline => {
                        self.host.setup_control_abort(&info);
                        if required {
                            self.setup_step_failed(index, parent, port, Error::Timeout, now, finished);
                            Advance::Done
                        } else {
                            // A request the device may ignore (SET_IDLE, a
                            // report descriptor): no answer counts as a
                            // refusal, and what is already set up stays.
                            self.step_refused(index, parent, port, s, now, finished)
                        }
                    }
                    None => Advance::Waiting,
                }
            }
            Step::ConfigEp => match self.host.config_ep_result(&info) {
                Some(Ok(())) => {
                    if self.input_busy == Some(index) {
                        self.input_busy = None;
                    }
                    s.pc += 1;
                    s.push(Step::Ctrl {
                        setup: Setup { request_type: 0, request: 9, value: s.value as u16, index: 0, length: 0 },
                        in_len: 0,
                        dest: None,
                        required: true,
                        slot: 0,
                    });
                    self.begin_step(index, parent, port, s, now, finished)
                }
                Some(Err(e)) => {
                    if self.input_busy == Some(index) {
                        self.input_busy = None;
                    }
                    self.setup_step_failed(index, parent, port, e, now, finished);
                    Advance::Done
                }
                None if !s.deferred && now >= s.deadline => {
                    self.host.config_ep_abort(&info);
                    if self.input_busy == Some(index) {
                        self.input_busy = None;
                    }
                    self.setup_step_failed(index, parent, port, Error::Timeout, now, finished);
                    Advance::Done
                }
                None => Advance::Waiting,
            },
            Step::SetHub { .. } => match self.host.set_hub_result(&info) {
                Some(Ok(())) => {
                    if self.input_busy == Some(index) {
                        self.input_busy = None;
                    }
                    s.pc += 1;
                    s.port_i = 1;
                    s.push(Step::Ctrl { setup: Setup::port(3, PORT_POWER, 1), in_len: 0, dest: None, required: true, slot: 0 });
                    self.begin_step(index, parent, port, s, now, finished)
                }
                Some(Err(e)) => {
                    if self.input_busy == Some(index) {
                        self.input_busy = None;
                    }
                    self.setup_step_failed(index, parent, port, e, now, finished);
                    Advance::Done
                }
                None if !s.deferred && now >= s.deadline => {
                    self.host.set_hub_abort(&info);
                    if self.input_busy == Some(index) {
                        self.input_busy = None;
                    }
                    self.setup_step_failed(index, parent, port, Error::Timeout, now, finished);
                    Advance::Done
                }
                None => Advance::Waiting,
            },
            Step::Mps0 { mps } => match self.host.mps0_result(&info) {
                Some(Ok(())) => {
                    if self.input_busy == Some(index) {
                        self.input_busy = None;
                    }
                    self.devices[index].info.mps0 = mps;
                    s.pc += 1;
                    s.push(Step::Ctrl {
                        setup: Setup::get_descriptor(DESC_DEVICE, 0, 18),
                        in_len: 18,
                        dest: Some(Dest::Desc),
                        required: true,
                        slot: 0,
                    });
                    self.begin_step(index, parent, port, s, now, finished)
                }
                Some(Err(e)) => {
                    if self.input_busy == Some(index) {
                        self.input_busy = None;
                    }
                    self.setup_step_failed(index, parent, port, e, now, finished);
                    Advance::Done
                }
                None if !s.deferred && now >= s.deadline => {
                    self.host.mps0_abort(&info);
                    if self.input_busy == Some(index) {
                        self.input_busy = None;
                    }
                    self.setup_step_failed(index, parent, port, Error::Timeout, now, finished);
                    Advance::Done
                }
                None => Advance::Waiting,
            },
            // Immediate steps never sit in the queue at poll time: begin_step
            // runs them the moment they are reached.
            Step::InstallFn { .. } | Step::Finish => Advance::Waiting,
        }
    }

    /// An optional step the device refused or never answered: go on without it.
    /// A report descriptor that did not come reads as an empty one, so a boot
    /// mouse falls back to the boot protocol and anything else is skipped; the
    /// functions after it still get their turn.
    fn step_refused(&mut self, index: usize, parent: u8, port: u8, s: &mut SetupState, now: u64, finished: &mut bool) -> Advance {
        let step = s.steps[s.pc];
        s.pc += 1;
        if let Step::Ctrl { setup, in_len, dest: dest @ Some(Dest::Report), required, slot } = step {
            self.ctrl_done(index, parent, port, s, setup, in_len, dest, required, slot, 0, now, finished);
        }
        self.begin_step(index, parent, port, s, now, finished)
    }

    /// Submit the step at `pc`, running the immediate ones (function install,
    /// driver set-up) in place. `Waiting` says a step is in flight;
    /// `Advanced` never returns from here, the caller loops on poll_step.
    fn begin_step(&mut self, index: usize, parent: u8, port: u8, s: &mut SetupState, now: u64, finished: &mut bool) -> Advance {
        loop {
            if *finished {
                return Advance::Done;
            }
            if s.pc >= s.steps.len() {
                *finished = true;
                return Advance::Done;
            }
            let info = self.devices[index].info;
            match s.steps[s.pc] {
                Step::InstallFn { slot } => {
                    self.install_function(index, s, slot, now);
                    s.pc += 1;
                    self.queue_fn(index, s, now, finished);
                }
                Step::Finish => {
                    self.finish_setup(index, parent, port, s, now, finished);
                    return Advance::Done;
                }
                Step::Ctrl { setup, in_len, required, .. } => {
                    if s.deferred {
                        if self.input_busy.is_some() {
                            return Advance::Waiting;
                        }
                        s.deferred = false;
                    }
                    match self.host.setup_control_start(&info, setup, in_len) {
                        Ok(()) => {
                            s.deadline = timer::now() + timer::us_to_ticks(STEP_TIMEOUT_US);
                            return Advance::Submitted;
                        }
                        Err(e) => {
                            if required {
                                self.setup_step_failed(index, parent, port, e, now, finished);
                                return Advance::Done;
                            }
                            s.pc += 1;
                        }
                    }
                }
                Step::ConfigEp => {
                    if self.input_busy.is_some() {
                        s.deferred = true;
                        return Advance::Waiting;
                    }
                    match self.host.config_ep_start(&info, &s.endpoints[..s.count]) {
                        Ok(pipes) => {
                            s.pipes = pipes;
                            self.input_busy = Some(index);
                            s.deferred = false;
                            s.deadline = timer::now() + timer::us_to_ticks(SETUP_CMD_TIMEOUT_US);
                            return Advance::Submitted;
                        }
                        Err(e) => {
                            self.setup_step_failed(index, parent, port, e, now, finished);
                            return Advance::Done;
                        }
                    }
                }
                Step::SetHub { ports, think_time } => {
                    if self.input_busy.is_some() {
                        s.deferred = true;
                        return Advance::Waiting;
                    }
                    match self.host.set_hub_start(&info, HubParams { ports, think_time }) {
                        Ok(()) => {
                            self.input_busy = Some(index);
                            s.deferred = false;
                            s.deadline = timer::now() + timer::us_to_ticks(SETUP_CMD_TIMEOUT_US);
                            return Advance::Submitted;
                        }
                        Err(e) => {
                            self.setup_step_failed(index, parent, port, e, now, finished);
                            return Advance::Done;
                        }
                    }
                }
                Step::Mps0 { mps } => {
                    if self.input_busy.is_some() {
                        s.deferred = true;
                        return Advance::Waiting;
                    }
                    match self.host.mps0_start(&info, mps) {
                        Ok(()) => {
                            self.input_busy = Some(index);
                            s.deferred = false;
                            s.deadline = timer::now() + timer::us_to_ticks(SETUP_CMD_TIMEOUT_US);
                            return Advance::Submitted;
                        }
                        Err(e) => {
                            self.setup_step_failed(index, parent, port, e, now, finished);
                            return Advance::Done;
                        }
                    }
                }
            }
        }
    }

    /// What a completed control transfer makes next, by what it was for.
    #[allow(clippy::too_many_arguments)]
    fn ctrl_done(&mut self, index: usize, parent: u8, port: u8, s: &mut SetupState, setup: Setup, in_len: usize, dest: Option<Dest>, _required: bool, slot: usize, got: usize, now: u64, finished: &mut bool) {
        match dest {
            Some(Dest::Head) => {
                if got < 8 {
                    self.setup_step_failed(index, parent, port, Error::Protocol, now, finished);
                    return;
                }
                let info = self.devices[index].info;
                let head = s.desc[7];
                let mps = if info.speed == Speed::Super { 1u16 << head.min(9) } else { head as u16 };
                if !matches!(mps, 8 | 16 | 32 | 64 | 512) {
                    self.setup_step_failed(index, parent, port, Error::Protocol, now, finished);
                    return;
                }
                if mps != info.mps0 {
                    s.push(Step::Mps0 { mps });
                } else {
                    s.push(Step::Ctrl {
                        setup: Setup::get_descriptor(DESC_DEVICE, 0, 18),
                        in_len: 18,
                        dest: Some(Dest::Desc),
                        required: true,
                        slot: 0,
                    });
                }
            }
            Some(Dest::Desc) => {
                if got < 18 {
                    self.setup_step_failed(index, parent, port, Error::Protocol, now, finished);
                    return;
                }
                let desc = s.desc;
                let vendor = u16::from_le_bytes([desc[8], desc[9]]);
                let product = u16::from_le_bytes([desc[10], desc[11]]);
                s.device_class = desc[4];
                self.devices[index].vendor = vendor;
                self.devices[index].product = product;
                s.push(Step::Ctrl {
                    setup: Setup::get_descriptor(DESC_CONFIG, 0, 9),
                    in_len: 9,
                    dest: Some(Dest::Config),
                    required: true,
                    slot: 0,
                });
            }
            Some(Dest::Config) => {
                if got < 9 {
                    self.setup_step_failed(index, parent, port, Error::Protocol, now, finished);
                    return;
                }
                let total = (u16::from_le_bytes([s.config[2], s.config[3]]) as usize).clamp(9, s.config.len());
                if in_len == 9 {
                    s.push(Step::Ctrl {
                        setup: Setup::get_descriptor(DESC_CONFIG, s.which, total),
                        in_len: total,
                        dest: Some(Dest::Config),
                        required: true,
                        slot: 0,
                    });
                    return;
                }
                self.config_planned(index, parent, port, s, got, now, finished);
            }
            Some(Dest::HubDesc) => {
                if got < 7 || s.hub_desc[2] == 0 {
                    self.setup_step_failed(index, parent, port, Error::Protocol, now, finished);
                    return;
                }
                let desc = s.hub_desc;
                let ports = desc[2].min(15);
                s.hub_ports = ports;
                s.hub_think = ((u16::from_le_bytes([desc[3], desc[4]]) >> 5) & 3) as u8;
                s.hub_power_ms = (desc[5] as u64 * 2).max(100);
                s.push(Step::SetHub { ports, think_time: s.hub_think });
            }
            Some(Dest::Report) => {
                let layout = hid::parse_mouse(&s.report[..got]);
                s.layouts[slot] = layout;
                s.fn_i += 1;
                let (boot, kind, interface) = match s.parsed.as_ref().map(|p| {
                    (
                        p.boot_iface.get(slot).copied().unwrap_or(true),
                        p.functions[slot].map(|f| f.0),
                        p.functions[slot].map(|f| f.2),
                    )
                }) {
                    Some((boot, kind, interface)) => (boot, kind, interface),
                    None => (true, None, None),
                };
                let interface = interface.unwrap_or(0);
                if kind == Some(Kind::Mouse) && layout.is_none() && !boot {
                    // A HID interface whose report descriptor has no mouse
                    // in it (media keys, a headset's buttons): not a mouse,
                    // leave the slot free instead of eating its reports, and
                    // go on to the next function.
                    self.queue_fn(index, s, now, finished);
                    return;
                }
                let protocol = u16::from(layout.is_some());
                s.push(Step::Ctrl { setup: Setup::class_out(0x0B, protocol, interface as u16), in_len: 0, dest: None, required: false, slot: 0 });
                s.push(Step::Ctrl { setup: Setup::class_out(0x0A, 0, interface as u16), in_len: 0, dest: None, required: false, slot: 0 });
                s.push(Step::InstallFn { slot });
            }
            None => match (setup.request_type, setup.request) {
                // SET_CONFIG answered: the hub's descriptor comes first, then
                // the functions.
                (0, 9) => {
                    if s.hub_present {
                        s.push(Step::Ctrl {
                            setup: Setup { request_type: 0xA0, request: 6, value: (DESC_HUB as u16) << 8, index: 0, length: 16 },
                            in_len: 16,
                            dest: Some(Dest::HubDesc),
                            required: true,
                            slot: 0,
                        });
                    } else {
                        self.queue_fn(index, s, now, finished);
                    }
                }
                // A hub port powered: the next one, or the hub is done and
                // the functions follow.
                (0x23, 3) => {
                    let finished_port = setup.index as u8;
                    if finished_port < s.hub_ports {
                        s.push(Step::Ctrl { setup: Setup::port(3, PORT_POWER, finished_port + 1), in_len: 0, dest: None, required: true, slot: 0 });
                    } else {
                        self.devices[index].hub = Some(Hub {
                            ports: s.hub_ports,
                            pipe: s.pipes[0],
                            health: Health::default(),
                            pending: ((1u32 << s.hub_ports) - 1) << 1,
                            ready_at: timer::now() + timer::us_to_ticks(s.hub_power_ms * 1000),
                            reset_ports: 0,
                            reset_deadline: [0; 16],
                            reset_late: 0,
                            tries: [0; 16],
                        });
                        println!(
                            "{}: {} hub, {} ports, {}",
                            self.path(parent, port),
                            Ids(self.devices[index].vendor, self.devices[index].product),
                            s.hub_ports,
                            self.devices[index].info.speed.name()
                        );
                        self.queue_fn(index, s, now, finished);
                    }
                }
                // The ignored class requests (SET_PROTOCOL, SET_IDLE): their
                // answers were never looked at.
                _ => {}
            },
        }
    }

    /// The configuration descriptor is in: decide what this device is, plan
    /// its endpoints, and hand the plan to Configure Endpoint.
    #[allow(clippy::too_many_arguments)]
    fn config_planned(&mut self, index: usize, parent: u8, port: u8, s: &mut SetupState, got: usize, _now: u64, finished: &mut bool) {
        let vendor = self.devices[index].vendor;
        let product = self.devices[index].product;
        let device_class = s.device_class;
        let mut parsed = parse_config(&s.config[..got], device_class);
        if parsed.nic.is_none()
            && let (Some(chip), Some((ins, out))) = (lan::chip(vendor, product), parsed.vendor)
        {
            parsed.nic = Some(NicEps { comm: 0, data: 0, alt: 0, mac: 0, ins, out, chip: Some(chip) });
        }
        let sound = uac::parse(&s.config[..got]);
        let usable = parsed.hub.is_some()
            || parsed.functions.iter().any(Option::is_some)
            || parsed.storage.is_some()
            || parsed.nic.is_some_and(|n| n.ins.is_some() && n.out.is_some())
            || sound.as_ref().is_some_and(|a| if a.version2 { self.host.audio_class2() && !a.candidates().is_empty() } else { a.choose().is_some() });
        if !usable && s.which + 1 < s.desc[17].min(4) {
            s.which += 1;
            s.push(Step::Ctrl {
                setup: Setup::get_descriptor(DESC_CONFIG, s.which, 9),
                in_len: 9,
                dest: Some(Dest::Config),
                required: true,
                slot: 0,
            });
            return;
        }
        s.value = s.config[5];
        let info = self.devices[index].info;
        let path = self.path(parent, port);
        let ids = Ids(vendor, product);
        if parsed.hub.is_some() && info.speed == Speed::Super {
            println!("{path}: {ids} SuperSpeed hub; keyboards and mice use its USB 2 half");
            *finished = true;
            return;
        }
        if parsed.hub.is_some() && info.depth >= MAX_DEPTH {
            println!("{path}: {ids} hub nested too deep, ignored");
            *finished = true;
            return;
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
        let mut storage = parsed.storage.filter(|st| st.ins.is_some() && st.out.is_some());
        if storage.is_some() && info.speed == Speed::Low {
            println!("{path}: {ids} mass storage at low speed is not allowed by USB, ignored");
            storage = None;
        }
        if let Some(st) = storage {
            for ep in [st.ins, st.out].into_iter().flatten() {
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
        let mut feedback_at = NONE as usize;
        if let Some((_, ep, fb)) = &sound {
            endpoints[count] = *ep;
            count += 1;
            if let Some(fb) = fb
                && count < MAX_ENDPOINTS
            {
                endpoints[count] = *fb;
                feedback_at = count;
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
            *finished = true;
            return;
        }
        s.hub_present = parsed.hub.is_some();
        s.count = count;
        s.endpoints = endpoints;
        s.feedback_at = feedback_at;
        s.parsed = Some(parsed);
        s.storage_plan = storage;
        s.nic_plan = nic;
        s.sound_plan = sound;
        s.push(Step::ConfigEp);
    }

    /// Queue the next HID function's steps: its report descriptor first when
    /// it is a mouse that published one, otherwise straight to its two class
    /// requests and install. A mouse whose report says it is not one is
    /// skipped, its pipe still spent, as the synchronous path spent it.
    fn queue_fn(&mut self, index: usize, s: &mut SetupState, now: u64, finished: &mut bool) {
        let _ = (index, now, finished);
        while s.fn_i < MAX_FUNCTIONS {
            let entry = s.parsed.as_ref().and_then(|p| p.functions[s.fn_i]);
            let Some((kind, _, interface)) = entry else { break };
            let boot = s.parsed.as_ref().map(|p| p.boot_iface.get(s.fn_i).copied().unwrap_or(true)).unwrap_or(true);
            let report_len = s.parsed.as_ref().map(|p| p.report_len[s.fn_i].1 as usize).unwrap_or(0);
            if kind == Kind::Mouse && report_len > 0 {
                s.push(Step::Ctrl {
                    setup: Setup { request_type: 0x81, request: 6, value: DESC_REPORT << 8, index: interface as u16, length: report_len.min(512) as u16 },
                    in_len: report_len.min(512),
                    dest: Some(Dest::Report),
                    required: false,
                    slot: s.fn_i,
                });
                return;
            }
            if kind == Kind::Mouse && !boot {
                s.fn_i += 1;
                continue;
            }
            s.push(Step::Ctrl { setup: Setup::class_out(0x0B, 0, interface as u16), in_len: 0, dest: None, required: false, slot: 0 });
            s.push(Step::Ctrl { setup: Setup::class_out(0x0A, 0, interface as u16), in_len: 0, dest: None, required: false, slot: 0 });
            s.push(Step::InstallFn { slot: s.fn_i });
            s.fn_i += 1;
        }
        if s.steps.len() == s.pc {
            // Nothing new was queued: every function is through, the driver
            // set-up is all that is left.
            s.push(Step::Finish);
        }
    }

    fn install_function(&mut self, index: usize, s: &mut SetupState, slot: usize, now: u64) {
        let _ = now;
        let Some(entry) = s.parsed.as_ref().and_then(|p| p.functions[slot]) else { return };
        let (kind, _, interface) = entry;
        let pipe = s.pipes[s.hub_present as usize + slot];
        let layout = s.layouts[slot];
        self.devices[index].functions[slot] =
            Some(Function { kind, interface, pipe, health: Health::default(), last: [0; 8], leds: 0xFF, layout, last_xy: (i32::MIN, i32::MIN) });
        let d = self.devices[index];
        let how = match (kind, layout) {
            (Kind::Keyboard, _) => "keyboard",
            (_, Some(l)) if l.absolute => "pointing device (absolute)",
            (_, Some(l)) if l.wheel.is_some() => "mouse with a wheel",
            (_, Some(_)) => "mouse, no wheel",
            _ => "mouse (boot protocol)",
        };
        println!("{}: {} {how}, {}", self.path(d.parent, d.port), Ids(d.vendor, d.product), d.info.speed.name());
    }

    /// The driver set-up, in the order the synchronous path ran it: storage,
    /// nic, audio. These keep their short synchronous control transfers (a
    /// GET_MAX_LUN, a MAC read) - the enumeration chain is what ran to
    /// seconds, and that is what is event-driven now.
    fn finish_setup(&mut self, index: usize, parent: u8, port: u8, s: &mut SetupState, now: u64, finished: &mut bool) {
        let Some(parsed) = s.parsed.take() else {
            *finished = true;
            return;
        };
        let base = s.hub_present as usize + parsed.functions.iter().flatten().count();
        if let Some(st) = s.storage_plan.take() {
            self.setup_storage(index, st, s.pipes[base], s.pipes[base + 1], now);
        }
        if let Some(n) = s.nic_plan.take()
            && let Err(e) = self.setup_nic(index, n, s.pipes[base + 2], s.pipes[base + 3])
        {
            let d = self.devices[index];
            println!("{}: {} network adapter not started: {e:?}", self.path(d.parent, d.port), Ids(d.vendor, d.product));
        }
        if let Some(plan) = s.sound_plan.take() {
            let path = self.path(parent, port);
            let ids = Ids(self.devices[index].vendor, self.devices[index].product);
            let feedback = if s.feedback_at != NONE as usize { s.pipes[s.feedback_at] } else { NONE };
            self.setup_audio(index, &plan.0, s.pipes[base + 4], feedback, &path, &ids);
        }
        *finished = true;
    }

    /// The whole of a root port's set-up for a host that resets synchronously:
    /// the reset is waited for here, one port at a time, as it always was.
    fn check_root_port(&mut self, port: u8, _now: u64) {
        #[cfg(feature = "wyse")]
        let began = timer::now();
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
        let answer = self.host.reset_root_port(port);
        #[cfg(feature = "wyse")]
        let done = timer::now();
        #[cfg(feature = "wyse")]
        self.finish_root_port(port, answer, began, done);
        #[cfg(not(feature = "wyse"))]
        self.finish_root_port(port, answer, _now, _now);
    }

    /// The first half of a root port's set-up: read the port once, then write
    /// the reset and leave. The port's own event brings the second half, so the
    /// reset costs this core one register write and nothing more.
    fn start_root_port(&mut self, port: u8, now: u64) {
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
        match self.host.reset_root_port_start(port) {
            Ok(None) => {
                self.root_resetting |= 1 << port;
                self.root_reset_began[port as usize] = timer::now();
            }
            // Already enabled, no reset asked for: set the device up now.
            Ok(Some(speed)) => self.finish_root_port(port, Ok(speed), now, now),
            Err(e) => match self.host.port_info(port) {
                Some((_, sc)) => println!("{}: port reset failed: {e} ({})", self.path(NONE, port), rootwatch::state(sc)),
                None => println!("{}: port reset failed: {e}", self.path(NONE, port)),
            },
        }
    }

    /// The second half, on the port's reset event: attach the device, and say
    /// what the port cost - the reset in wall time from the write to the port's
    /// own event, the set-up in time this core actually spent.
    #[cfg_attr(not(feature = "wyse"), allow(unused_variables))]
    fn finish_root_port(&mut self, port: u8, answer: Result<Speed, Error>, began: u64, now: u64) {
        match answer {
            Ok(speed) => {
                #[cfg(feature = "wyse")]
                let reset = timer::ticks_to_us(now.saturating_sub(began));
                #[cfg(feature = "wyse")]
                let set_up = timer::now();
                self.attach(NONE, port, speed, now);
                // What one device costs the boot core, in the two halves the
                // controller's own time goes into. A port that resets instantly
                // and then takes a second to answer is a different fix from a
                // port that sits in reset, and this is the only place the
                // difference shows.
                #[cfg(feature = "wyse")]
                crate::println!(
                    "usb: {} reset {} us, set up {} us",
                    self.path(NONE, port),
                    reset,
                    timer::ticks_to_us(timer::now().saturating_sub(set_up))
                );
            }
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
        if self.host.async_setup() {
            // The set-up becomes steps: Enable Slot first, everything after it
            // on the events the steps themselves raise. No core waits here.
            match self.host.slot_start(&mut self.devices[index].info) {
                Ok(()) => {
                    self.setups[index] = Some(SetupState::new(timer::now()));
                    return;
                }
                Err(e) => {
                    println!(
                        "{path}: {} device did not take an address: {e}{}; enumeration stopped",
                        speed.name(),
                        self.root_state(parent, port)
                    );
                    self.enum_failed(parent, port, index, now);
                    return;
                }
            }
        }
        if let Err(e) = self.host.address(&mut info) {
            self.devices[index].info = info;
            println!("{path}: {} device did not take an address: {e}{}; enumeration stopped", speed.name(), self.root_state(parent, port));
            self.enum_failed(parent, port, index, now);
            return;
        }
        self.devices[index].info = info;
        if let Err(e) = self.configure(index, now) {
            println!("{path}: setting up the device failed: {e}{}; enumeration stopped", self.root_state(parent, port));
            self.enum_failed(parent, port, index, now);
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
            self.setup_hub(index, pipe)?;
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
            let boot = parsed.boot_iface.get(slot).copied().unwrap_or(true);
            if kind == Kind::Mouse && layout.is_none() && !boot {
                // A HID interface whose report descriptor has no mouse in
                // it (media keys, a headset's buttons): not a mouse, leave
                // the slot free instead of eating its reports.
                continue;
            }
            let protocol = u16::from(layout.is_some());
            let _ = self.control(index, Setup::class_out(0x0B, protocol, interface as u16), Data::None);
            let _ = self.control(index, Setup::class_out(0x0A, 0, interface as u16), Data::None);
            self.devices[index].functions[slot] =
                Some(Function { kind, interface, pipe, health: Health::default(), last: [0; 8], leds: 0xFF, layout, last_xy: (i32::MIN, i32::MIN) });
            let how = match (kind, layout) {
                (Kind::Keyboard, _) => "keyboard",
                (_, Some(l)) if l.absolute => "pointing device (absolute)",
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

    fn setup_hub(&mut self, index: usize, pipe: u8) -> Result<(), Error> {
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
        self.devices[index].hub = Some(Hub {
            ports,
            pipe,
            health: Health::default(),
            pending: mask,
            ready_at: timer::now() + timer::us_to_ticks(power_ms * 1000),
            reset_ports: 0,
            reset_deadline: [0; 16],
            reset_late: 0,
            tries: [0; 16],
        });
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
        // Hub ports whose reset ran past its deadline. The hub's own report is
        // the wake; this is the backstop for a hub that never sends it, or
        // whose report was taken before the reset was over. The first time,
        // ask the port; the second, reset it again, and after WATCH_TRIES of
        // those report it and leave it alone until it changes. A port already queued for a look has its answer waiting.
        let mut resetting = hub.reset_ports & !(hub.pending as u16);
        while resetting != 0 {
            let bit = resetting.trailing_zeros();
            resetting &= !(1 << bit);
            if now >= hub.reset_deadline[bit as usize] {
                if hub.reset_late & (1 << bit) == 0 {
                    hub.reset_late |= 1 << bit;
                    hub.reset_deadline[bit as usize] = timer::now() + timer::us_to_ticks(RESET_TIMEOUT_US);
                    if hub.pending == 0 {
                        hub.ready_at = now;
                    }
                    hub.pending |= 1 << bit;
                    continue;
                }
                hub.reset_ports &= !(1 << bit);
                if hub.tries[bit as usize] < WATCH_TRIES {
                    // Start it again.
                    hub.tries[bit as usize] += 1;
                    if hub.pending == 0 {
                        hub.ready_at = now;
                    }
                    hub.pending |= 1 << bit;
                    continue;
                }
                let d = &self.devices[index];
                println!(
                    "{}: hub port {}: reset did not finish; left alone until it is unplugged or replugged",
                    self.path(d.parent, d.port),
                    bit
                );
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
        if !connected || change & PC_CONNECTION != 0 {
            if let Some(c) = child {
                self.detach(c);
            }
            // Whatever was being reset is no longer there.
            if let Some(hub) = self.devices[index].hub.as_mut() {
                hub.reset_ports &= !(1 << port);
            }
        }
        if !connected {
            return Ok(());
        }
        if change & PC_CONNECTION != 0 {
            if let Some(mut hub) = self.devices[index].hub {
                hub.pending |= 1 << port;
                hub.tries[port as usize & 15] = 0;
                hub.ready_at = timer::now() + timer::us_to_ticks(DEBOUNCE_US);
                self.devices[index].hub = Some(hub);
            }
            return Ok(());
        }
        if self.child(index as u8, port).is_some() {
            return Ok(());
        }
        // A reset this port already started, finishing: the hub reported the
        // port's change, and the status read above says whether the reset
        // completed and at what speed.
        if let Some(mut hub) = self.devices[index].hub
            && hub.reset_ports & (1 << port) != 0
        {
            // Looked at too early (an older change of this port, reported
            // while the reset runs): not a verdict. Its own report or the
            // deadline brings us back.
            if status & PS_RESET != 0 || (status & PS_ENABLE == 0 && change & PC_RESET == 0) {
                return Ok(());
            }
            hub.reset_ports &= !(1 << port);
            self.devices[index].hub = Some(hub);
            if status & PS_ENABLE == 0 {
                return Err(Error::Gone);
            }
            let speed = if status & PS_LOW_SPEED != 0 {
                Speed::Low
            } else if status & PS_HIGH_SPEED != 0 {
                Speed::High
            } else {
                Speed::Full
            };
            self.attach(index as u8, port, speed, now);
            return Ok(());
        }
        if self.host.async_setup() {
            // Start the reset and leave: the hub's own status change for this
            // port finishes it, the deadline in poll_hub bounds a hub that
            // never reports. No core waits in the reset.
            self.control(index, Setup::port(3, PORT_RESET, port), Data::None)?;
            if let Some(mut hub) = self.devices[index].hub {
                hub.reset_ports |= 1 << port;
                hub.reset_late &= !(1 << port);
                hub.reset_deadline[port as usize] = timer::now() + timer::us_to_ticks(RESET_TIMEOUT_US);
                self.devices[index].hub = Some(hub);
            }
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
            // A device that answers a person can have more than one report
            // waiting by the time this pass gets to it - a key press and its
            // release arrive forty microseconds apart - and the host keeps them
            // in order. Handing out one per pass would leave the release sitting
            // behind the press, which is a key that stays down, so the queue is
            // emptied here.
            // Bounded by the queue's own depth: a pass may hand over every report
            // waiting, and nothing may hand over more reports than there is room
            // for, because a queue that has come adrift would otherwise stream the
            // same stale report to the input layer for the whole pass.
            for _ in 0..4 {
            match self.host.poll_pipe(f.pipe, &mut report, now) {
                Poll::Data(n) => {
                    f.health.ok();
                    let report = &report[..n.min(report.len())];
                    match f.kind {
                        Kind::Keyboard => keyboard_report(&mut f, report, now),
                        Kind::Mouse => mouse_report(report, f.layout, &mut f.last_xy),
                    }
                    continue;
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
                Poll::Pending => break,
            }
            break;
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
        // A device unplugged mid-set-up: its steps are dropped, and the input
        // context it may have held comes back for the next device.
        self.setups[index] = None;
        if self.input_busy == Some(index) {
            self.input_busy = None;
        }
        if d.parent == NONE {
            self.root_gone |= 1u32 << d.port.min(31);
        }
        if d.functions.iter().flatten().any(|f| f.kind == Kind::Keyboard) {
            // The keyboard is gone, so whatever it held is gone: its keys are
            // let go, and the modifiers it set come off with the release
            // record they deserve - a switch session running on a held Cmd
            // from this board ends the way a let-go of the key would.
            input::release_all();
            input::set_modifiers(0);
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
    /// The interfaces that declared the boot subclass; a mouse function
    /// without one is kept only when its report descriptor parsed.
    boot_iface: [bool; MAX_FUNCTIONS],
    storage: Option<StorageEps>,
    other_storage: Option<(u8, u8)>,
    report_len: [(u8, u16); MAX_FUNCTIONS],
}

fn parse_config(config: &[u8], device_class: u8) -> Parsed {
    let mut parsed = Parsed { nic: None, vendor: None, hub: None, functions: [None; MAX_FUNCTIONS], boot_iface: [false; MAX_FUNCTIONS], storage: None, other_storage: None, report_len: [(0xFF, 0); MAX_FUNCTIONS] };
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
                    } else if class == CLASS_HID
                        && (subclass == 1 && (protocol == 1 || protocol == 2)
                            // A report-protocol-only pointing device (QEMU's
                            // usb-tablet, many wireless receivers) declares
                            // no boot subclass; the report descriptor's
                            // mouse usage decides at setup, and one that
                            // does not parse is dropped there.
                            || (subclass == 0 && protocol == 0))
                    {
                        let kind = if protocol == 1 { Kind::Keyboard } else { Kind::Mouse };
                        if let Some((free, boot)) = parsed
                            .functions
                            .iter_mut()
                            .zip(parsed.boot_iface.iter_mut())
                            .find(|(f, _)| f.is_none())
                        {
                            *free = Some((kind, ep, interface));
                            *boot = subclass == 1;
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

fn mouse_report(report: &[u8], layout: Option<hid::Mouse>, last_xy: &mut (i32, i32)) {
    if let Some(l) = layout {
        if let Some((buttons, x, y, wheel)) = l.read(report) {
            if l.absolute {
                // The descriptor carries absolute positions (a tablet) in
                // the device's logical range; the input layer integrates
                // deltas, so hand it the move since the last report, and
                // the first report as no move at all.
                let (dx, dy) = if *last_xy == (i32::MIN, i32::MIN) {
                    (0, 0)
                } else {
                    (x - last_xy.0, y - last_xy.1)
                };
                *last_xy = (x, y);
                input::mouse(buttons, dx, dy, wheel);
            } else {
                input::mouse(buttons, x, y, wheel);
            }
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
    let began = timer::now();
    init();
    let taken = timer::ticks_to_us(timer::now().saturating_sub(began));
    // What this module costs the boot core, printed so a reader of the log can
    // see it grow or shrink without a stopwatch. Since the scan moved to the run
    // loop this is controller bring-up only: the window, the vectors, the rings.
    crate::println!("usb: brought up in {taken} us, enumeration from the run loop");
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
            for (n, count, mask) in xhci_pci::interrupts_by_ring(bus) {
                let mut cores = String::new();
                for core in 0..32 {
                    if mask >> core & 1 != 0 {
                        if !cores.is_empty() {
                            cores.push(' ');
                        }
                        cores.push_str(&alloc::format!("{core}"));
                    }
                }
                println!(
                    "usb{bus}:   ring {n}: {count} interrupt(s), cores {}",
                    if cores.is_empty() { "-" } else { &cores }
                );
            }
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
    buses.get(bus)?.as_ref()?;
    drop(buses);
    Some(xhci_pci::interrupts(bus))
}

/// The interrupters a controller routes slots to, so a report can say how many of
/// them have a message behind them.
/// The interrupt path's registers for one controller, for the boot report. The
/// driver's own text includes the MSI-X table it was handed at bring-up: the
/// front end keeps that readback rather than printing it, five lines of boot log
/// and forty milliseconds of serial, and a reader who wants it is one command away.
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
    // On the Wyse the controllers come up and the scan does not. Nothing before
    // `ready in` reads a keyboard or the stick - the saved-files mount that wants
    // the stick runs after it, from the same run loop that will do the scanning -
    // so the hundred-odd milliseconds a port scan and an enumeration cost the boot
    // core are bought for nobody. `poll` picks it up on the first pass.
    #[cfg(not(feature = "wyse"))]
    scan_buses(&mut buses);
    #[cfg(feature = "wyse")]
    let _ = &buses;
}

/// The boot scan: every bus, until they all say they have nothing in flight or
/// the budget runs out. The budget is not a device timeout - one device that
/// answers nothing costs `attach`'s own 100 ms, not the budget - so a board with
/// nothing plugged in leaves here as early as it can: the first pass says every
/// port is quiet and the loop is over in one iteration.
fn scan_buses(buses: &mut [Option<Bus<Controller>>; MAX_BUSES]) {
    #[cfg(feature = "wyse")]
    let began = timer::now();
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
    // The boot core's cost for this function, printed because the rule is that a
    // change names its cost: the scan is the only part of USB that holds the boot
    // core, and a reader of the log should be able to see it stop growing.
    #[cfg(feature = "wyse")]
    crate::println!("usb: boot scan took {} us", timer::ticks_to_us(timer::now().saturating_sub(began)));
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
    if xhci::WORK.load(Ordering::Relaxed) != 0
        || now >= NEXT_POLL.load(Ordering::Relaxed)
        || !ENUMERATED.load(Ordering::Relaxed)
    {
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
    let work = xhci::take_work();
    let Some(mut buses) = BUSES.take() else {
        // Another core has the buses for a moment. The announcement goes back,
        // or this pass would have answered it without looking and the report
        // would wait for the next deadline, a quarter of a second away.
        xhci::WORK.fetch_or(work, Ordering::Relaxed);
        return;
    };
    let mut next = u64::MAX;
    for bus in buses.iter_mut().flatten() {
        bus.poll(now);
        next = next.min(bus.next_wake(now));
    }
    NEXT_POLL.store(now.max(next), Ordering::Relaxed);
    // The boot report, now that nothing in it happens at boot. Two passes and
    // then whatever came up has come up: the first pass is the one that scans the
    // ports and starts the enumerations, and a bus that is still probing a device
    // or holding a port change is not idle, so a slow stick simply waits longer
    // for its own line. `SCAN_BEGAN` is when that first pass ran, printed with
    // the report as the cost of enumeration on the core that did it.
    if !ENUMERATED.load(Ordering::Relaxed)
        && buses
            .iter()
            .flatten()
            .all(|b| b.settled() || b.devices.iter().any(|d| d.used))
    {
        ENUMERATED.store(true, Ordering::Relaxed);
    }
    let passes = PASSES.fetch_add(1, Ordering::Relaxed);
    if passes == 0 {
        SCAN_BEGAN.store(now, Ordering::Relaxed);
    }
    if passes > 0
        && buses.iter().flatten().all(|b| b.idle())
        && !REPORTED.swap(true, Ordering::Relaxed)
    {
        drop(buses);
        let took = timer::ticks_to_us(timer::now().saturating_sub(SCAN_BEGAN.load(Ordering::Relaxed)));
        report();
        crate::println!("usb: enumerated in {took} us of run-loop time");
    }
}

/// When a controller that interrupts will next be looked at with nothing having
/// arrived: the earliest deadline the buses gave at the last pass.
#[cfg(feature = "wyse")]
static NEXT_POLL: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Whether the first look at every bus is over. Until it is, every pass of the run
/// loop looks at USB whatever the interrupt mask and the next deadline say, because
/// there is nothing there worth skipping: the board is still finding out what is
/// plugged in, and on a Wyse the mount of the boot stick is waiting for that answer.
/// A skipped pass there costs a whole interval of enumeration rather than nothing,
/// and on a host running several boots at once the interval is long. Set once, when
/// every bus has read each of its root ports and has nothing in flight; after that
/// the idle return is worth what it saves, and a device plugged in later is announced
/// by the interrupt that says so.
#[cfg(feature = "wyse")]
static ENUMERATED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Passes taken, when the first one began, and whether the boot report has been
/// printed. See the tail of `poll_buses`.
#[cfg(feature = "wyse")]
static PASSES: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "wyse")]
static SCAN_BEGAN: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "wyse")]
static REPORTED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);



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

/// How soon to look again when an interrupt has been announced and another core
/// still holds the buses: longer than it holds them, shorter than anyone notices.
#[cfg(feature = "wyse")]
const RETRY_US: u64 = 100;

pub fn next_wake(now: u64) -> u64 {
    #[cfg(feature = "wyse")]
    if xhci::WORK.load(Ordering::Relaxed) != 0 {
        return now + if BUSES.take().is_some() { 0 } else { timer::us_to_ticks(RETRY_US) };
    }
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
