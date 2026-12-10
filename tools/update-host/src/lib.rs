extern crate alloc;

#[path = "../../../src/sha512.rs"]
pub mod sha512;
#[path = "../../../src/ed25519.rs"]
pub mod ed25519;
#[path = "../../../src/update/plan.rs"]
pub mod plan;

#[cfg(test)]
mod tests;
