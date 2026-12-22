
pub mod bfs;
mod check;
pub mod cpio;
pub mod exfat;
pub mod ext4;
pub mod fat;
pub mod part;
pub mod pkgimg;
pub mod save;

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

pub use crate::ramfs::Error;

pub type Ino = u64;

pub const S_IFMT: u32 = 0o170000;
pub const S_IFDIR: u32 = 0o040000;
pub const S_IFREG: u32 = 0o100000;
pub const S_IFLNK: u32 = 0o120000;

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Posix {
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub nlink: u32,
    pub ino: u64,
    pub atime_ns: u64,
    pub mtime_ns: u64,
    pub ctime_ns: u64,
    pub rdev: u64,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Meta {
    pub dir: bool,
    pub size: u64,
    pub mtime: u64,
    pub read_only: bool,
    pub posix: Option<Posix>,
}

pub struct Map {
    pub dev: crate::block::Handle,
    pub runs: Vec<(u64, u64)>,
    pub skip: usize,
    pub len: usize,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Started {
    Done,
    Flying,
    Later,
}

/// How far a sync in stages has come; see [`FileSystem::sync_step`]. A new one starts at the
/// beginning.
#[derive(Default)]
pub struct Stage {
    step: u8,
    /// The flush the disk was asked for and has not answered.
    flush: Option<u64>,
    /// What the file system had counted when the stage began, to see whether somebody else
    /// wrote in between.
    seen: u64,
    tries: u8,
}

pub trait FileSystem: Send {
    fn kind(&self) -> &'static str;
    fn label(&self) -> String;
    fn root(&self) -> Ino;
    fn read_only(&self) -> bool;
    fn meta(&mut self, ino: Ino) -> Result<Meta, Error>;
    fn list(&mut self, dir: Ino) -> Result<Vec<(String, Ino)>, Error>;
    fn lookup(&mut self, dir: Ino, name: &str) -> Result<Ino, Error>;
    fn read(&mut self, ino: Ino, offset: u64, buf: &mut [u8]) -> Result<usize, Error>;
    fn write(&mut self, ino: Ino, offset: u64, data: &[u8]) -> Result<usize, Error>;
    fn truncate(&mut self, ino: Ino, size: u64) -> Result<(), Error>;
    fn create(&mut self, dir: Ino, name: &str, is_dir: bool) -> Result<Ino, Error>;
    fn remove(&mut self, dir: Ino, name: &str) -> Result<(), Error>;
    fn rename(&mut self, dir: Ino, name: &str, to_dir: Ino, to_name: &str) -> Result<(), Error>;
    fn set_mtime(&mut self, ino: Ino, secs: u64) -> Result<(), Error>;
    /// Set the access and modification times; `None` leaves a time alone, which
    /// is what utimensat(2) does with UTIME_OMIT. The default keeps what the
    /// format can: only the modification time, where the format has no field
    /// for an access time on disk.
    fn set_times(&mut self, ino: Ino, _atime: Option<u64>, mtime: Option<u64>) -> Result<(), Error> {
        match mtime {
            Some(when) => self.set_mtime(ino, when),
            None => Ok(()),
        }
    }
    fn usage(&mut self) -> Result<(u64, u64), Error>;
    fn sync(&mut self) -> Result<(), Error>;
    /// Makes the volume ready to be changed, without standing still while the disk empties its
    /// cache: false means "call again on a later pass". Not calling it costs one wait inside the
    /// first change.
    fn mark_step(&mut self, _at: &mut Stage) -> Result<bool, Error> {
        Ok(true)
    }
    /// [`FileSystem::sync`] in stages, for core 0: false means "call again on a later pass".
    /// With `last` the volume is also marked clean again, when nobody else is changing it.
    fn sync_step(&mut self, _at: &mut Stage, _last: bool) -> Result<bool, Error> {
        self.sync().map(|()| true)
    }
    fn background(&mut self, _budget_us: u64) -> bool {
        false
    }
    fn first_aid(&mut self) -> Result<String, String> {
        Err(String::from("this kind of volume cannot be checked"))
    }
    fn checked(&self) -> Option<String> {
        None
    }
    fn health(&self) -> Option<String> {
        None
    }
    fn create_node(&mut self, dir: Ino, name: &str, mode: u32, _uid: u32, _gid: u32) -> Result<Ino, Error> {
        match mode & S_IFMT {
            S_IFDIR => self.create(dir, name, true),
            S_IFREG | 0 => self.create(dir, name, false),
            _ => Err(Error::Unsupported),
        }
    }
    fn set_mode(&mut self, _ino: Ino, _mode: u32) -> Result<(), Error> {
        Err(Error::Unsupported)
    }
    fn set_owner(&mut self, _ino: Ino, _uid: u32, _gid: u32) -> Result<(), Error> {
        Err(Error::Unsupported)
    }
    fn symlink(&mut self, _dir: Ino, _name: &str, _target: &str, _uid: u32, _gid: u32) -> Result<Ino, Error> {
        Err(Error::Unsupported)
    }
    fn readlink(&mut self, _ino: Ino) -> Result<String, Error> {
        Err(Error::Unsupported)
    }
    fn link(&mut self, _ino: Ino, _dir: Ino, _name: &str) -> Result<(), Error> {
        Err(Error::Unsupported)
    }
    fn reserve(&mut self, _dir: Ino, _name: &str, _bytes: u64) -> Result<Ino, Error> {
        Err(Error::Unsupported)
    }
    fn extents(&mut self, _ino: Ino) -> Result<Vec<(u64, u64)>, Error> {
        Err(Error::Unsupported)
    }
    /// Makes the file `size` long for a caller who writes everything from `from` on at once, so
    /// that the file system does not have to clear it first.
    fn make_room(&mut self, ino: Ino, _from: u64, size: u64) -> Result<(), Error> {
        self.truncate(ino, size)
    }
    fn extend(&mut self, _ino: Ino, _bytes: u64) -> Result<(), Error> {
        Err(Error::Unsupported)
    }
    fn unlink_kept(&mut self, _dir: Ino, _name: &str) -> Result<bool, Error> {
        Err(Error::Unsupported)
    }
    fn drop_kept(&mut self, _ino: Ino) -> Result<(), Error> {
        Ok(())
    }
    fn replace(&mut self, _dir: Ino, _name: &str, _from: &str) -> Result<(), Error> {
        Err(Error::Unsupported)
    }
    fn block_map(&mut self, _ino: Ino, _offset: u64, _len: usize) -> Option<Map> {
        None
    }
    fn verify(&mut self, _ino: Ino, _offset: u64, _data: &[u8]) -> bool {
        true
    }
    fn settled(&mut self, _ino: Ino) -> Result<bool, Error> {
        Ok(false)
    }
    fn ticket(&mut self, _ino: Ino) -> Option<u64> {
        None
    }
    fn room(&mut self) -> Option<usize> {
        None
    }
    fn durable(&mut self) -> Result<u64, Error> {
        Ok(0)
    }
    fn start_sync(&mut self) -> Result<Started, Error> {
        self.sync().map(|_| Started::Done)
    }
    fn queued(&mut self) -> Option<u64> {
        None
    }
}

pub fn mount_any(dev: crate::block::Handle, start: u64, blocks: u64, read_only: bool) -> Result<Box<dyn FileSystem>, Error> {
    let mut b = vec![0u8; dev.info.block_size.max(512)];
    if blocks == 0 || b.len() != dev.info.block_size {
        return Err(Error::Unsupported);
    }
    dev.read(start, &mut b).map_err(fat::io)?;
    if exfat::probe(&b) {
        exfat::mount(dev, start, blocks, read_only)
    } else if fat::probe(&b) {
        fat::mount(dev, start, blocks, read_only)
    } else if ext4::sniff(&dev, start) {
        ext4::mount(dev, start, blocks, read_only)
    } else {
        Err(Error::Unsupported)
    }
}
