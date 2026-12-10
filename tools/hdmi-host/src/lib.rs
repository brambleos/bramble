extern crate alloc;

#[path = "../../../src/vchiq/link.rs"]
pub mod link;
#[path = "../../../src/sound/vcmsg.rs"]
pub mod vcmsg;
#[path = "../../../src/sound/edid.rs"]
pub mod edid;

#[cfg(test)]
mod peer;
#[cfg(test)]
mod tests;
