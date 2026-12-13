//! Kernel threads. STAGE (step 9): the switch asm, stack layout and canary
//! mirror the aarch64 module once the scheduler runs on this port; until the
//! shared boot path starts, a Fiber cannot be spawned and nothing asks for
//! one. Signatures per docs/arch.md.

pub const NEVER: u64 = u64::MAX;

pub struct Fiber;

impl Fiber {
    pub fn new(_entry: alloc::boxed::Box<dyn FnOnce()>) -> Option<Self> {
        None
    }

    pub fn resume(&mut self) -> bool {
        true
    }

    pub fn done(&self) -> bool {
        true
    }

    pub fn ready(&self, _now: u64) -> bool {
        false
    }

    pub fn wake(&self) -> u64 {
        NEVER
    }
}

/// Never inside a fiber, so every caller takes its busy path.
pub fn wait(_until: u64) -> bool {
    false
}

pub fn rest(_until: u64) -> bool {
    false
}

pub fn due() -> bool {
    false
}

pub fn share() {}
