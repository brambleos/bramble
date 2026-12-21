//! Intel (x86_64) program loading, checked on the Mac.
//!
//! `src/app.rs` is included with the host's `wyse` feature on, which is the
//! same switch the kernel build passes, so the loader answers for Intel here
//! exactly as it does on the 5070. It runs over the stripped static-pie musl
//! programs in `data/` (see `data/build.sh`); `--no-default-features` runs the
//! same tests against the arm64 view, which is what the Pi builds compile.
//!
//! The kernel pieces app.rs leans on are stubbed below to the smallest thing
//! that compiles: the tests hand the loader a file already in memory, so no
//! path is ever looked up and the file system is never asked for anything.

extern crate alloc;

#[allow(dead_code)]
mod cpu {
    //! src/sync.rs masks interrupts through the processor layer; a host test
    //! runs on one thread, so there is nothing to mask.
    pub fn irq_save() -> u64 {
        0
    }

    pub fn irq_restore(_: u64) {}
}

#[allow(dead_code)]
mod fiber {
    //! A long check lets other work on the core run in between; the host has none.
    pub fn share() {}
}

#[allow(dead_code)]
mod vfs {
    //! The pieces src/app.rs names. `with` finds no tree, so every path lookup
    //! fails, which is what the tests expect of a kernel with no card in it.
    pub type Id = usize;
    pub const ROOT: Id = 1;

    #[derive(Clone)]
    pub struct Node {
        pub name: String,
        pub mode: u16,
    }

    impl Node {
        pub fn is_dir(&self) -> bool {
            false
        }
    }

    pub struct Error;

    pub struct Vfs;

    impl Vfs {
        pub fn node(&self, _: Id) -> Option<Node> {
            None
        }

        pub fn path(&self, _: Id) -> String {
            String::new()
        }

        pub fn resolve(&self, _: Id, _: &str) -> Result<Id, Error> {
            Err(Error)
        }

        pub fn read(&self, _: Id) -> Result<Vec<u8>, Error> {
            Err(Error)
        }

        pub fn read_at(&self, _: Id, _: u64, _: &mut [u8]) -> Result<usize, Error> {
            Err(Error)
        }
    }

    pub fn with<R>(_: impl FnOnce(&mut Vfs) -> R) -> Option<R> {
        None
    }

    pub fn layered(_: Id) -> bool {
        false
    }

    pub fn cacheable(_: Id) -> bool {
        false
    }

    pub fn inode(id: Id) -> Id {
        id
    }

    pub fn generation() -> u64 {
        0
    }
}

#[allow(dead_code)]
mod ramfs {
    //! Only `fixed()` reads this, to see whether a program is a constant in
    //! the kernel image; nothing loaded from memory is.
    pub enum Kind {
        Static(&'static [u8]),
        Dir,
    }

    pub struct Node {
        pub kind: Kind,
    }

    pub struct Fs;

    impl Fs {
        pub fn node(&mut self, _: usize) -> Option<Node> {
            None
        }
    }

    pub fn with<R>(_: impl FnOnce(&mut Fs) -> R) -> Option<R> {
        None
    }
}

#[allow(dead_code)]
mod task {
    use alloc::rc::Rc;

    pub struct Object;

    pub fn cached(_: usize) -> Option<Rc<Object>> {
        None
    }
}

#[allow(dead_code)]
mod jitnote {
    //! The .bramble,jit note check: these programs carry none.
    pub fn wants_jit(_: &crate::app::Program, _: impl Iterator<Item = (u32, u64, u64)>) -> bool {
        false
    }
}

#[allow(dead_code)]
mod compat {
    //! The glibc tree, which these tests do not use. The paths are Debian's
    //! for the architecture under test, as src/compat.rs picks them.
    pub const LIBRARIES: [&str; 2] = ["/usr/compat/debian/lib/", "/usr/compat/debian/usr/lib/"];

    pub fn permissions(_: &str, given: u32) -> u32 {
        given
    }

    pub fn is_loader(_: &str) -> bool {
        false
    }

    pub fn loader(name: &str) -> Option<String> {
        (name == if cfg!(feature = "wyse") { "/lib64/ld-linux-x86-64.so.2" } else { "/lib/ld-linux-aarch64.so.1" }).then(|| format!("/usr/compat/debian{name}"))
    }

    pub fn missing_loader(_: &str) -> Option<String> {
        None
    }
}

// src/sha512.rs is another folder's file: its clippy notes belong with it, so
// the declaration site quiets them instead of editing across the boundary.
#[allow(clippy::new_without_default)]
#[path = "../../../src/sha512.rs"]
pub mod sha512;
#[path = "../../../src/sync.rs"]
pub mod sync;
#[path = "../../../src/app.rs"]
pub mod app;

#[cfg(test)]
mod tests;
