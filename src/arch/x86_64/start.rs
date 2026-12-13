//! Secondary core start-up, the contract in docs/arch.md: `snapshot` once,
//! then `wake(core)` for each core; a woken core arrives in
//! `secondary_main(core)`. The work is ap.rs (page, per-core state, entry)
//! and smpboot.rs (trampoline, INIT-SIPI-SIPI).

/// Copy and patch the trampoline page and record the BSP state the
/// secondaries copy. A boot without a low page or an APIC stays one-core:
/// every `wake` then answers false.
pub fn snapshot() {
    let _ = super::ap::prepare();
}

/// The first call starts every core at once (one INIT gap for all, see
/// smpboot.rs) and waits until they have left the trampoline; each call
/// answers whether `core` reached its entry.
pub fn wake(core: usize) -> bool {
    super::ap::wake(core)
}
