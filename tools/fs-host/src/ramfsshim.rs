// The kernel's spin lock, stood in for by a std mutex. The host suite is one
// thread and never holds the lock across anything that could re-enter, so the
// mutex waits where the kernel lock would spin, and the tests see the same
// surface: `new`, `lock`, `try_lock`.
pub struct SpinLock<T> {
    value: std::sync::Mutex<T>,
}

pub struct SpinGuard<'a, T> {
    guard: std::sync::MutexGuard<'a, T>,
}

unsafe impl<T: Send> Sync for SpinLock<T> {}

impl<T> SpinLock<T> {
    pub const fn new(value: T) -> Self {
        Self { value: std::sync::Mutex::new(value) }
    }

    pub fn lock(&self) -> SpinGuard<'_, T> {
        SpinGuard { guard: self.value.lock().unwrap_or_else(|e| e.into_inner()) }
    }

    pub fn try_lock(&self) -> Option<SpinGuard<'_, T>> {
        self.value.try_lock().ok().map(|guard| SpinGuard { guard })
    }
}

impl<T> std::ops::Deref for SpinGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> std::ops::DerefMut for SpinGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}
