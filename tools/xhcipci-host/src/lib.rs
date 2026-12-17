//! Host tests for the PCI front end of the xHCI driver: `src/usb/xhci_pci.rs`
//! and the interrupter arithmetic in `src/usb/xhci.rs`, included by path so the
//! checks run against exactly what the kernel builds.
//!
//! Run: `~/.cargo/bin/cargo test` in this directory. Nothing here touches
//! hardware: the config space, the BAR and the MSI-X table are byte arrays, and
//! the tests that would open the controller check its refusal instead, because
//! the kernel's fault probe reports every address as faulting on the host.
//!
//! `src/pci.rs` is the kernel's own file, unmodified. Its MSI-X writes go
//! through `pci::Reg`, a volatile pointer into a mapped BAR; the table below
//! hands out addresses inside a static array, which is the same shape.

#![cfg_attr(not(test), no_std)]
#![allow(dead_code)]

extern crate alloc;

#[path = "../../../src/pci.rs"]
mod pci;

/// The kernel's `usb` module is the driver's home; the driver names its own
/// types through `super::`, so give it a stand-in with the names it uses and
/// no behaviour: nothing in these tests reaches a Host method.
pub mod usb {
    pub use crate::{usb_xhci as xhci, usb_xhci_pci as xhci_pci};
    pub mod rootwatch {
        #[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
        pub struct Notes;
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        pub enum Action {
            None,
            PowerOn,
            WarmReset,
        }
        #[derive(Clone, Copy, Default)]
        pub struct Port;
        impl Port {
            pub fn step(&mut self, _sc: u32, _usb3: bool, _now: u64) -> (Notes, Action) {
                (Notes, Action::None)
            }
        }
        pub fn link(_sc: u32) -> &'static str {
            "U0"
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Speed {
        Low,
        Full,
        High,
        Super,
    }

    #[derive(Clone, Copy, Debug)]
    pub enum Error {
        Timeout,
        Stall,
        Nak,
        Transfer(u8),
        NoResources,
        Protocol,
        Gone,
    }

    #[derive(Clone, Copy, Debug)]
    pub struct Tt {
        pub hub: u8,
        pub port: u8,
    }

    #[derive(Clone, Copy, Debug)]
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

    #[derive(Clone, Copy, Debug)]
    pub struct Endpoint {
        pub number: u8,
        pub mps: u16,
        pub interval: u8,
        pub kind: EpKind,
        pub burst: u8,
    }

    #[derive(Clone, Copy, Debug)]
    pub struct HubParams {
        pub ports: u8,
        pub think_time: u8,
    }

    #[derive(Clone, Copy, Default, Debug)]
    pub struct RootPort {
        pub connected: bool,
        pub changed: bool,
        pub sc: Option<u32>,
        pub notes: rootwatch::Notes,
    }

    #[derive(Clone, Copy, Debug)]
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

        pub fn get_descriptor(kind: u8, index: u8, length: usize) -> Self {
            Self { request_type: 0x80, request: 6, value: (kind as u16) << 8 | index as u16, index: 0, length: length as u16 }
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
        fn port_info(&self, port: u8) -> Option<(u8, u32)>;
        fn release(&mut self, dev: &DeviceInfo);
        fn service(&mut self) -> bool;
        fn next_wake(&self, now: u64) -> Option<u64>;
        fn interrupts_live(&self) -> bool {
            false
        }
        fn interrupt_debug(&mut self) -> alloc::string::String {
            alloc::string::String::new()
        }
        fn iso_space(&mut self, pipe: u8) -> Option<(usize, usize)>;
        fn iso_send(&mut self, pipe: u8, data: &[u8]) -> Result<(), Error>;
        fn iso_stop(&mut self, pipe: u8);
        fn iso_report(&self, pipe: u8) -> Option<(u32, u32, u32)>;
        fn audio_class2(&self) -> bool;
        fn feedback_start(&mut self, pipe: u8) -> bool;
        fn feedback_value(&mut self, pipe: u8) -> Option<([u8; 4], usize, u32)>;
        fn feedback_stop(&mut self, pipe: u8);
        fn iso_limit(&self, _dev: &DeviceInfo) -> Option<usize> {
            None
        }
        /// Drain interrupter `n` because the interrupt that names it arrived, and
        /// say how many events came off its ring and whether one of them completed
        /// an endpoint that polls. Mirrors `src/usb/mod.rs`; a host with one
        /// interrupter and no way to be told to look answers None.
        fn irq_service(&mut self, _n: u8) -> Option<(u64, bool)> {
            None
        }
        // The asynchronous reset and set-up halves, with the defaults
        // `src/usb/mod.rs` gives them.
        fn async_reset(&self) -> bool {
            false
        }
        fn reset_root_port_start(&mut self, _port: u8) -> Result<Option<Speed>, Error> {
            Err(Error::Protocol)
        }
        fn reset_root_port_poll(&mut self, _port: u8) -> Option<Result<Speed, Error>> {
            None
        }
        fn async_setup(&self) -> bool {
            false
        }
        fn slot_start(&mut self, _dev: &mut DeviceInfo) -> Result<(), Error> {
            Err(Error::Protocol)
        }
        fn slot_result(&mut self, _dev: &mut DeviceInfo) -> Option<Result<(), Error>> {
            None
        }
        fn slot_abort(&mut self, _dev: &DeviceInfo) {}
        fn address_start(&mut self, _dev: &mut DeviceInfo) -> Result<(), Error> {
            Err(Error::Protocol)
        }
        fn address_result(&mut self, _dev: &mut DeviceInfo) -> Option<Result<(), Error>> {
            None
        }
        fn address_abort(&mut self, _dev: &DeviceInfo) {}
        fn setup_control_start(&mut self, _dev: &DeviceInfo, _setup: Setup, _in_len: usize) -> Result<(), Error> {
            Err(Error::Protocol)
        }
        fn setup_control_result(&mut self, _dev: &DeviceInfo, _buf: &mut [u8]) -> Option<Result<usize, Error>> {
            None
        }
        fn setup_control_abort(&mut self, _dev: &DeviceInfo) {}
        fn config_ep_start(&mut self, _dev: &DeviceInfo, _endpoints: &[Endpoint]) -> Result<[u8; MAX_ENDPOINTS], Error> {
            Err(Error::Protocol)
        }
        fn config_ep_result(&mut self, _dev: &DeviceInfo) -> Option<Result<(), Error>> {
            None
        }
        fn config_ep_abort(&mut self, _dev: &DeviceInfo) {}
        fn set_hub_start(&mut self, _dev: &DeviceInfo, _hub: HubParams) -> Result<(), Error> {
            Err(Error::Protocol)
        }
        fn set_hub_result(&mut self, _dev: &DeviceInfo) -> Option<Result<(), Error>> {
            None
        }
        fn set_hub_abort(&mut self, _dev: &DeviceInfo) {}
        fn mps0_start(&mut self, _dev: &DeviceInfo, _mps: u16) -> Result<(), Error> {
            Err(Error::Protocol)
        }
        fn mps0_result(&mut self, _dev: &DeviceInfo) -> Option<Result<(), Error>> {
            None
        }
        fn mps0_abort(&mut self, _dev: &DeviceInfo) {}
    }

    pub const MAX_DEVICES: usize = 16;
    pub const MAX_ENDPOINTS: usize = 5;
    pub const NONE: u8 = 0xFF;
    pub const DESC_DEVICE: u8 = 1;

}

/// The kernel's `dma` pool, without the pool: the reads and writes go straight
/// to the address, so a test can point the driver at its own array. The
/// allocation is refused, because the tests that would open a controller stop
/// before the pool is touched: the fault probe reports every address as
/// faulting on the host.
pub mod dma {
    pub fn alloc(_size: usize, _align: usize) -> Option<usize> {
        None
    }
    pub fn zero(_addr: usize, _len: usize) {}
    pub fn read32(addr: usize) -> u32 {
        unsafe { core::ptr::read_volatile(addr as *const u32) }
    }
    pub fn write32(addr: usize, value: u32) {
        unsafe { core::ptr::write_volatile(addr as *mut u32, value) }
    }
    pub fn read64(addr: usize) -> u64 {
        read32(addr) as u64 | (read32(addr + 4) as u64) << 32
    }
    pub fn write64(addr: usize, value: u64) {
        write32(addr, value as u32);
        write32(addr + 4, (value >> 32) as u32);
    }
    pub fn copy_in(_addr: usize, _data: &[u8]) {}
    pub fn copy_out(_addr: usize, _out: &mut [u8]) {}
    pub fn publish() {}
}

/// The kernel's timer. The driver's bounded waits call these; nothing in these
/// tests reaches one.
pub mod timer {
    pub fn now() -> u64 {
        0
    }
    pub fn deadline_us(us: u64) -> u64 {
        us
    }
    pub fn delay_ms(_ms: u64) {}
    pub fn us_to_ticks(us: u64) -> u64 {
        us
    }
    pub fn ticks_to_us(ticks: u64) -> u64 {
        ticks
    }
}

/// The kernel's fault probe. On the host every address faults, which is the
/// honest answer for a test that must not touch memory it does not own.
pub mod exception {
    pub fn probe_faults(_addr: u64, _write: bool) -> bool {
        true
    }
}

/// The kernel's console.
#[macro_export]
macro_rules! println {
    ($($t:tt)*) => {{}};
}

#[macro_export]
macro_rules! print {
    ($($t:tt)*) => {{}};
}

// The driver names the rest of its module through `super::`, so the crate root
// carries the same names the kernel's `usb` module does, and the stand-in `usb`
// module below points at the files.
#[path = "../../../src/usb/xhci.rs"]
pub mod usb_xhci;
#[path = "../../../src/usb/xhci_pci.rs"]
pub mod usb_xhci_pci;

pub use usb::{
    Data, DeviceInfo, EpKind, Endpoint, Error, Host, HubParams, Poll, RootPort, Setup, Speed, MAX_DEVICES, MAX_ENDPOINTS,
    DESC_DEVICE, NONE,
    // The mounted driver names its siblings through `super::`, which is this crate
    // root, so the module names have to be reachable from here too.
    rootwatch, xhci, xhci_pci,
};

#[cfg(test)]
mod tests;
