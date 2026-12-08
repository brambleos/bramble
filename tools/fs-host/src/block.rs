use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Error {
    Gone,
    Io,
    ReadOnly,
    Range,
    Busy,
}

pub trait Device: Send {
    fn block_size(&self) -> usize;
    fn blocks(&self) -> u64;
    fn read_only(&self) -> bool;
    fn read(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), Error>;
    fn write(&mut self, lba: u64, buf: &[u8]) -> Result<(), Error>;
    fn flush(&mut self) -> Result<(), Error> {
        Ok(())
    }
}

#[derive(Clone)]
pub struct Info {
    pub id: u32,
    pub name: String,
    pub model: String,
    pub removable: bool,
    pub block_size: usize,
    pub blocks: u64,
    pub read_only: bool,
}

#[derive(Clone)]
pub struct Handle {
    pub info: Info,
    dev: Arc<Mutex<Box<dyn Device>>>,
}

impl Handle {
    pub fn new(dev: Box<dyn Device>) -> Self {
        let info = Info {
            id: 1,
            name: "sda".into(),
            model: "host".into(),
            removable: true,
            block_size: dev.block_size(),
            blocks: dev.blocks(),
            read_only: dev.read_only(),
        };
        Self { info, dev: Arc::new(Mutex::new(dev)) }
    }

    fn check(&self, lba: u64, len: usize) -> Result<u64, Error> {
        let bs = self.info.block_size;
        if len == 0 || !len.is_multiple_of(bs) {
            panic!("misaligned block I/O: lba {lba} len {len} bs {bs}");
        }
        let n = (len / bs) as u64;
        if lba.checked_add(n).is_none_or(|end| end > self.info.blocks) {
            return Err(Error::Range);
        }
        Ok(n)
    }

    pub fn read(&self, lba: u64, buf: &mut [u8]) -> Result<(), Error> {
        self.check(lba, buf.len())?;
        self.dev.lock().unwrap().read(lba, buf)
    }

    pub fn write(&self, lba: u64, buf: &[u8]) -> Result<(), Error> {
        self.check(lba, buf.len())?;
        if self.info.read_only {
            return Err(Error::ReadOnly);
        }
        self.dev.lock().unwrap().write(lba, buf)
    }

    pub fn flush(&self) -> Result<(), Error> {
        self.dev.lock().unwrap().flush()
    }

    pub fn gone(&self) -> bool {
        false
    }
}

#[derive(Default)]
pub struct State {
    pub data: Vec<u8>,
    pub bs: usize,
    pub ro: bool,
    pub budget: Option<u64>,
    pub torn: u64,
    pub cut: bool,
    pub reads: u64,
    pub writes: u64,
    pub rbytes: u64,
    pub wbytes: u64,
    pub flushes: u64,
    pub max_io: usize,
}

#[derive(Clone)]
pub struct Mem(pub Arc<Mutex<State>>);

impl Mem {
    pub fn new(data: Vec<u8>, bs: usize) -> Self {
        Mem(Arc::new(Mutex::new(State { data, bs, ..Default::default() })))
    }

    pub fn handle(&self) -> Handle {
        Handle::new(Box::new(self.clone()))
    }

    pub fn data(&self) -> Vec<u8> {
        self.0.lock().unwrap().data.clone()
    }
}

impl Device for Mem {
    fn block_size(&self) -> usize {
        self.0.lock().unwrap().bs
    }

    fn blocks(&self) -> u64 {
        let s = self.0.lock().unwrap();
        (s.data.len() / s.bs) as u64
    }

    fn read_only(&self) -> bool {
        self.0.lock().unwrap().ro
    }

    fn read(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), Error> {
        let mut s = self.0.lock().unwrap();
        let o = lba as usize * s.bs;
        buf.copy_from_slice(&s.data[o..o + buf.len()]);
        s.reads += 1;
        s.rbytes += buf.len() as u64;
        s.max_io = s.max_io.max(buf.len());
        Ok(())
    }

    fn write(&mut self, lba: u64, buf: &[u8]) -> Result<(), Error> {
        let mut s = self.0.lock().unwrap();
        if s.cut {
            return Err(Error::Gone);
        }
        let o = lba as usize * s.bs;
        if let Some(b) = s.budget {
            if b == 0 {
                s.cut = true;
                let bs = s.bs;
                let keep = (s.torn as usize % (buf.len() / bs + 1)) * bs;
                s.data[o..o + keep].copy_from_slice(&buf[..keep]);
                return Err(Error::Gone);
            }
            s.budget = Some(b - 1);
        }
        s.data[o..o + buf.len()].copy_from_slice(buf);
        s.writes += 1;
        s.wbytes += buf.len() as u64;
        s.max_io = s.max_io.max(buf.len());
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Error> {
        let mut s = self.0.lock().unwrap();
        if s.cut {
            return Err(Error::Gone);
        }
        s.flushes += 1;
        Ok(())
    }
}

pub struct Overlay {
    pub base: Arc<Vec<u8>>,
    pub bs: usize,
    pub over: std::collections::HashMap<u64, Vec<u8>>,
}

impl Overlay {
    pub fn poke(&mut self, off: usize, b: u8) {
        let lba = (off / self.bs) as u64;
        let bs = self.bs;
        let base = &self.base;
        let blk = self.over.entry(lba).or_insert_with(|| base[lba as usize * bs..(lba as usize + 1) * bs].to_vec());
        blk[off % bs] = b;
    }

    pub fn peek(&self, off: usize) -> u8 {
        match self.over.get(&((off / self.bs) as u64)) {
            Some(b) => b[off % self.bs],
            None => self.base[off],
        }
    }
}

impl Device for Overlay {
    fn block_size(&self) -> usize {
        self.bs
    }

    fn blocks(&self) -> u64 {
        (self.base.len() / self.bs) as u64
    }

    fn read_only(&self) -> bool {
        false
    }

    fn read(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), Error> {
        for (i, chunk) in buf.chunks_mut(self.bs).enumerate() {
            let b = lba + i as u64;
            match self.over.get(&b) {
                Some(v) => chunk.copy_from_slice(v),
                None => chunk.copy_from_slice(&self.base[b as usize * self.bs..(b as usize + 1) * self.bs]),
            }
        }
        Ok(())
    }

    fn write(&mut self, lba: u64, buf: &[u8]) -> Result<(), Error> {
        for (i, chunk) in buf.chunks(self.bs).enumerate() {
            self.over.insert(lba + i as u64, chunk.to_vec());
        }
        Ok(())
    }
}

pub struct FileDev {
    pub file: std::fs::File,
    pub bs: usize,
    pub blocks: u64,
}

impl FileDev {
    pub fn open(path: &std::path::Path, bs: usize) -> Self {
        let file = std::fs::OpenOptions::new().read(true).write(true).open(path).unwrap();
        let blocks = file.metadata().unwrap().len() / bs as u64;
        FileDev { file, bs, blocks }
    }
}

impl Device for FileDev {
    fn block_size(&self) -> usize {
        self.bs
    }

    fn blocks(&self) -> u64 {
        self.blocks
    }

    fn read_only(&self) -> bool {
        false
    }

    fn read(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), Error> {
        use std::os::unix::fs::FileExt;
        self.file.read_exact_at(buf, lba * self.bs as u64).map_err(|_| Error::Io)
    }

    fn write(&mut self, lba: u64, buf: &[u8]) -> Result<(), Error> {
        use std::os::unix::fs::FileExt;
        self.file.write_all_at(buf, lba * self.bs as u64).map_err(|_| Error::Io)
    }
}
