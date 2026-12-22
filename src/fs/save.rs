use alloc::format;
use alloc::vec::Vec;

use super::{Error, FileSystem, Ino, Stage};

/// The new contents of a file, beside it as `NAME.new`.
fn write_beside(fs: &mut dyn FileSystem, dir: Ino, name: &str, data: &[u8]) -> Result<(), Error> {
    let tmp = format!("{name}.new");
    let ino = match fs.lookup(dir, &tmp) {
        Ok(ino) => ino,
        Err(Error::NotFound) => fs.create(dir, &tmp, false)?,
        Err(e) => return Err(e),
    };
    fs.truncate(ino, 0)?;
    let mut done = 0;
    while done < data.len() {
        let wrote = fs.write(ino, done as u64, &data[done..])?;
        if wrote == 0 {
            return Err(Error::NoSpace);
        }
        done += wrote;
    }
    Ok(())
}

/// `NAME.new` takes the place of the file. A cut in between leaves `NAME.new`, which
/// `load_saved` reads as well.
fn move_over(fs: &mut dyn FileSystem, dir: Ino, name: &str) -> Result<(), Error> {
    let tmp = format!("{name}.new");
    // Not there: somebody else saved the file meanwhile, and what is there now stays.
    fs.lookup(dir, &tmp)?;
    match fs.remove(dir, name) {
        Ok(()) | Err(Error::NotFound) => {}
        Err(e) => return Err(e),
    }
    fs.rename(dir, &tmp, dir, name)
}

pub fn write_whole(fs: &mut dyn FileSystem, dir: Ino, name: &str, data: &[u8]) -> Result<(), Error> {
    write_beside(fs, dir, name, data)?;
    fs.sync()?;
    move_over(fs, dir, name)?;
    fs.sync()
}

/// A small file being saved a stage at a time, so that core 0 never stands at the disk while it
/// empties its cache: a save asks for that four times, and a busy stick takes up to a second
/// for each.
pub struct Save {
    name: &'static str,
    data: Vec<u8>,
    step: u8,
    at: Stage,
}

impl Save {
    pub fn new(name: &'static str, data: Vec<u8>) -> Self {
        Self { name, data, step: 0, at: Stage::default() }
    }

    /// Goes on as far as the disk lets it; true when the file is saved.
    pub fn go(&mut self, fs: &mut dyn FileSystem, dir: Ino) -> Result<bool, Error> {
        loop {
            let done = match self.step {
                0 => fs.mark_step(&mut self.at)?,
                1 => write_beside(fs, dir, self.name, &self.data).map(|()| true)?,
                2 => fs.sync_step(&mut self.at, false)?,
                3 => move_over(fs, dir, self.name).map(|()| true)?,
                4 => fs.sync_step(&mut self.at, true)?,
                _ => return Ok(true),
            };
            if !done {
                return Ok(false);
            }
            self.step += 1;
            self.at = Stage::default();
        }
    }
}
