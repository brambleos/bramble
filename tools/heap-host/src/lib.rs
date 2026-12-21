#![allow(dead_code)]

#[path = "../../../src/heap.rs"]
mod heap;

mod sync {
    pub struct SpinLock<T>(std::sync::Mutex<T>);

    impl<T> SpinLock<T> {
        pub const fn new(v: T) -> Self {
            Self(std::sync::Mutex::new(v))
        }

        pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
            self.0.lock().unwrap_or_else(|e| e.into_inner())
        }
    }
}

mod smp {
    pub fn core_id() -> usize {
        0
    }
}

mod task {
    pub fn relieve() -> bool {
        false
    }
}
