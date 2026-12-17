extern crate alloc;

#[path = "../../../src/sha512.rs"]
pub mod sha512;
#[path = "../../../src/ed25519.rs"]
pub mod ed25519;
#[path = "../../../src/update/plan.rs"]
pub mod plan;
/// The loader's half of the slot record: what it reads must be what `plan` writes.
#[path = "../../../uefi/src/bootfile.rs"]
pub mod bootfile;

#[cfg(test)]
mod tests;
