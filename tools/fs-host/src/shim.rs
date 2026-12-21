pub mod clock {
    use std::sync::atomic::{AtomicU64, Ordering};

    pub static FAKE: AtomicU64 = AtomicU64::new(0);

    pub fn now() -> u64 {
        now_ns() / 1_000_000_000
    }

    /// Nanoseconds, like the kernel's: the ramfs pass timings subtract two
    /// readings of this, and seconds would round every pass to zero.
    pub fn now_ns() -> u64 {
        match FAKE.load(Ordering::Relaxed) {
            0 => std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64),
            t => t.saturating_mul(1_000_000_000),
        }
    }
}

pub mod note {
    use std::sync::atomic::{AtomicBool, Ordering};

    pub static QUIET: AtomicBool = AtomicBool::new(false);

    pub fn say(text: &str) {
        if !QUIET.load(Ordering::Relaxed) {
            println!("{text}");
        }
    }
}

pub mod ramfs {
    #[allow(dead_code)]
    #[derive(Clone, Copy, PartialEq, Debug)]
    pub enum Error {
        NotFound,
        NotDirectory,
        IsDirectory,
        Exists,
        NotEmpty,
        NoSpace,
        InvalidName,
        Busy,
        Permission,
        ReadOnly,
        CrossDevice,
        Io,
        Gone,
        TooBig,
        Unsupported,
    }

    impl Error {
        pub fn text(self) -> &'static str {
            match self {
                Error::NotFound => "not found",
                Error::NotDirectory => "not a directory",
                Error::IsDirectory => "is a directory",
                Error::Exists => "exists",
                Error::NotEmpty => "not empty",
                Error::NoSpace => "no space",
                Error::InvalidName => "invalid name",
                Error::Busy => "busy",
                Error::Permission => "permission",
                Error::ReadOnly => "read-only",
                Error::CrossDevice => "cross device",
                Error::Io => "I/O error",
                Error::Gone => "gone",
                Error::TooBig => "too big",
                Error::Unsupported => "unsupported",
            }
        }
    }
}

pub mod timer {
    use std::sync::OnceLock;
    use std::time::Instant;

    static START: OnceLock<Instant> = OnceLock::new();

    pub fn now() -> u64 {
        START.get_or_init(Instant::now).elapsed().as_nanos() as u64
    }

    pub fn ticks_to_us(t: u64) -> u64 {
        t / 1000
    }

    pub fn us_to_ticks(us: u64) -> u64 {
        us * 1000
    }
}
