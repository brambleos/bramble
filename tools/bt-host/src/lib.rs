extern crate alloc;

#[path = "../../../src/usb/hid.rs"]
pub mod usb_hid;
pub mod usb {
    pub use super::usb_hid as hid;
}

#[path = "../../../src/bluetooth/aes.rs"]
pub mod aes;
#[path = "../../../src/bluetooth/att.rs"]
pub mod att;
#[path = "../../../src/bluetooth/bond.rs"]
pub mod bond;
#[path = "../../../src/bluetooth/crypto.rs"]
pub mod crypto;
#[path = "../../../src/bluetooth/hci.rs"]
pub mod hci;
#[path = "../../../src/bluetooth/hid.rs"]
pub mod hid;
#[path = "../../../src/bluetooth/host.rs"]
pub mod host;
#[path = "../../../src/bluetooth/l2cap.rs"]
pub mod l2cap;
#[path = "../../../src/bluetooth/p256.rs"]
pub mod p256;
#[path = "../../../src/bluetooth/smp.rs"]
pub mod smp;

#[cfg(test)]
mod tests;
