//! The network layer as the host test sees it: the `Device` contract the
//! driver implements, plus the two real driver modules pulled in by path so
//! the exact kernel code is what gets exercised.

use alloc::boxed::Box;
use alloc::vec::Vec;

/// What a network device answers for, as the host crate sees it. The two
/// default methods are left out on purpose: the driver does not implement
/// them, and nothing here needs them.
pub trait Device: Send {
    fn name(&self) -> &str;
    fn mac(&self) -> [u8; 6];
    fn link_up(&self) -> bool;
    fn transmit(&mut self, frame: &[u8]) -> bool;
    fn receive(&mut self) -> Option<Vec<u8>>;
    fn poll(&mut self, now: u64);
    fn quiet(&self, _now: u64) -> bool {
        false
    }

    /// Where this device keeps the three words that arm its receive ring, as
    /// `(avail_flags, used_event, used_idx)` addresses. Mirrors the kernel trait;
    /// a device that is not a virtio card answers `None`.
    fn signal_addrs(&self, _queue: usize) -> Option<(usize, usize, usize)> {
        None
    }
}

/// Where a finished device is handed to the scheduler; the tests only want
/// it back, so this swallows it.
pub fn register(_dev: Box<dyn Device>) {}

#[path = "../../../src/net/virtio.rs"]
pub mod virtio;
#[path = "../../../src/net/virtio_pci.rs"]
pub mod virtio_pci;
