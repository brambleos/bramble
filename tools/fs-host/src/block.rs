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

/// The queue of a disk, with FS_QUEUE=1 in the environment: a write is done at some later
/// `poll`, in no order, which is what a SATA disk may do. What a file system must not rely on,
/// such as a direct access while something is queued, is a panic here.
pub struct Buffer(Vec<u8>);

impl Buffer {
    pub fn new(len: usize) -> Option<Self> {
        Some(Buffer(vec![0xA5; len.max(1).next_multiple_of(4096)]))
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        &mut self.0
    }
}

/// The answer to a request for a flush, as the kernel's.
pub enum Flush {
    Queued(u64),
    Busy,
    Unsupported,
}

pub enum Finished {
    Wrote(Buffer),
    Failed,
}

struct Request {
    id: u64,
    dev: Arc<Mutex<Box<dyn Device>>>,
    lba: u64,
    blocks: u64,
    bytes: usize,
    buf: Buffer,
    done: Option<bool>,
}

const DEPTH: usize = 4;
static REQUESTS: Mutex<(u64, u64, Vec<Request>)> = Mutex::new((1, 0x9E37_79B9, Vec::new()));
pub static QUEUED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn queue_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("FS_QUEUE").is_some())
}

fn one_more(all: &mut (u64, u64, Vec<Request>)) {
    let waiting: Vec<usize> = (0..all.2.len()).filter(|&i| all.2[i].done.is_none()).collect();
    if waiting.is_empty() {
        return;
    }
    all.1 = all.1.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(0x1405_7B7E_F767_814F);
    let r = &mut all.2[waiting[(all.1 >> 33) as usize % waiting.len()]];
    if r.blocks == 0 {
        r.done = Some(r.dev.lock().unwrap().flush().is_ok());
        return;
    }
    r.done = Some(r.dev.lock().unwrap().write(r.lba, &r.buf.0[..r.bytes]).is_ok());
}

pub fn poll() {
    one_more(&mut REQUESTS.lock().unwrap_or_else(|e| e.into_inner()));
}

pub fn finished(id: u64) -> Option<Finished> {
    let mut all = REQUESTS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(i) = all.2.iter().position(|r| r.id == id) else { return Some(Finished::Failed) };
    let ok = all.2[i].done?;
    let r = all.2.swap_remove(i);
    Some(if ok { Finished::Wrote(r.buf) } else { Finished::Failed })
}

pub fn abandon(id: u64) {
    REQUESTS.lock().unwrap_or_else(|e| e.into_inner()).2.retain(|r| r.id != id);
}

pub fn eta(_id: u64) -> u64 {
    crate::timer::now()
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

    fn idle(&self, what: &str) {
        if queue_on() && REQUESTS.lock().unwrap_or_else(|e| e.into_inner()).2.iter().any(|r| r.blocks > 0 && r.done.is_none() && Arc::ptr_eq(&r.dev, &self.dev)) {
            panic!("a direct {what} while a write is queued");
        }
    }

    pub fn queues(&self) -> bool {
        queue_on()
    }

    pub fn room(&self) -> usize {
        DEPTH.saturating_sub(REQUESTS.lock().unwrap_or_else(|e| e.into_inner()).2.iter().filter(|r| Arc::ptr_eq(&r.dev, &self.dev)).count())
    }

    pub fn write_async(&self, runs: &[(u64, u64)], buf: Buffer) -> Result<u64, Buffer> {
        let [(lba, blocks)] = *runs else { panic!("one run at a time") };
        let bytes = blocks as usize * self.info.block_size;
        if self.info.read_only || self.room() == 0 || bytes > buf.0.len() || self.check(lba, bytes).is_err() {
            return Err(buf);
        }
        let mut all = REQUESTS.lock().unwrap_or_else(|e| e.into_inner());
        if all.2.iter().any(|r| r.done.is_none() && Arc::ptr_eq(&r.dev, &self.dev) && r.lba < lba + blocks && lba < r.lba + r.blocks) {
            panic!("two writes of the same blocks in the queue");
        }
        let id = all.0;
        all.0 += 1;
        all.2.push(Request { id, dev: self.dev.clone(), lba, blocks, bytes, buf, done: None });
        QUEUED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if id.is_multiple_of(3) {
            one_more(&mut all);
        }
        Ok(id)
    }

    pub fn read(&self, lba: u64, buf: &mut [u8]) -> Result<(), Error> {
        self.check(lba, buf.len())?;
        self.idle("read");
        self.dev.lock().unwrap().read(lba, buf)
    }

    pub fn write(&self, lba: u64, buf: &[u8]) -> Result<(), Error> {
        self.check(lba, buf.len())?;
        if self.info.read_only {
            return Err(Error::ReadOnly);
        }
        self.idle("write");
        self.dev.lock().unwrap().write(lba, buf)
    }

    pub fn flush(&self) -> Result<(), Error> {
        self.idle("flush");
        self.dev.lock().unwrap().flush()
    }

    /// With the queue on, a flush is a request like a write, done at some later `poll`.
    pub fn flush_async(&self) -> Flush {
        if !queue_on() || self.info.read_only {
            return Flush::Unsupported;
        }
        self.idle("flush");
        if self.room() == 0 {
            return Flush::Busy;
        }
        let mut all = REQUESTS.lock().unwrap_or_else(|e| e.into_inner());
        let id = all.0;
        all.0 += 1;
        all.2.push(Request { id, dev: self.dev.clone(), lba: 0, blocks: 0, bytes: 0, buf: Buffer(Vec::new()), done: None });
        Flush::Queued(id)
    }

    pub fn flush_done(&self, id: u64) -> Option<Result<(), Error>> {
        finished(id).map(|f| if matches!(f, Finished::Failed) { Err(Error::Io) } else { Ok(()) })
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
    /// A disk with a cache that forgets: what was written since the last flush, as place, bytes
    /// before and bytes after. `forget` keeps a random part of it.
    pub cache: Option<Vec<(usize, Vec<u8>, Vec<u8>)>>,
}

impl State {
    pub fn forget(&mut self, mut pick: impl FnMut() -> bool) {
        let Some(log) = self.cache.take() else { return };
        for (o, old, _) in log.iter().rev() {
            self.data[*o..*o + old.len()].copy_from_slice(old);
        }
        for (o, _, new) in log.iter().filter(|_| pick()) {
            self.data[*o..*o + new.len()].copy_from_slice(new);
        }
    }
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
        if s.cache.is_some() {
            let old = s.data[o..o + buf.len()].to_vec();
            s.cache.as_mut().unwrap().push((o, old, buf.to_vec()));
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
        if let Some(c) = s.cache.as_mut() {
            c.clear();
        }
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
