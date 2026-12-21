use alloc::borrow::Cow;
use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::clock;
use crate::sync::SpinLock;
use crate::vfs::names;

pub const ROOT: usize = 0;
const QUOTA_MIN: usize = 64 << 20;
static QUOTA: AtomicUsize = AtomicUsize::new(QUOTA_MIN);
const MAX_NODES: usize = 100_000;
const MAX_NAME: usize = 255;
pub const LINK_MAX: usize = 4095;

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
    Loop,
}

impl Error {
    pub fn text(self) -> &'static str {
        match self {
            Error::NotFound => "No such file or directory",
            Error::NotDirectory => "Not a directory",
            Error::IsDirectory => "Is a directory",
            Error::Exists => "File exists",
            Error::NotEmpty => "Directory not empty",
            Error::NoSpace => "No space left on device",
            Error::InvalidName => "Invalid argument",
            Error::Busy => "Device or resource busy",
            Error::Permission => "Permission denied",
            Error::ReadOnly => "Read-only file system",
            Error::CrossDevice => "Invalid cross-device link",
            Error::Io => "Input/output error",
            Error::Gone => "No such device",
            Error::TooBig => "File too large",
            Error::Unsupported => "Operation not supported",
            Error::Loop => "Too many levels of symbolic links",
        }
    }
}

pub enum Kind {
    Dir(Vec<usize>),
    File(Data),
    Static(&'static [u8]),
    Link(String),
    Null,
    Fifo,
    Socket,
    Hard(usize),
}

/// A file's bytes: one buffer while it is small, pieces of one MiB once it
/// grows past that. A whole file is one `Vec` exactly as it always was - small
/// files are nearly all files and their speed must not change. Above
/// `Data::PIECE` the file is pieces that never move: growing appends a piece
/// and copies or clears no other, so no pass pays for more than one piece of
/// copying because a file grew. A piece that was never written is `None` and
/// reads as zeros, so `write_at` far past the end costs the directory and the
/// pieces the data touches, not the hole.
pub enum Data {
    Whole(Vec<u8>),
    Parts(Parts),
}

/// Pieces of one MiB, addressed by offset, and the file's length: holes have
/// no bytes to address, so the length is stored and not derived.
pub struct Parts {
    len: usize,
    pieces: Vec<Option<Vec<u8>>>,
}

impl Data {
    /// The size of a piece, and the largest copy or clear any growth pass
    /// makes because of a file's size.
    pub const PIECE: usize = 1 << 20;

    fn new() -> Self {
        Data::Whole(Vec::new())
    }

    fn from_slice(data: &[u8]) -> Result<Self, Error> {
        let mut out = Data::new();
        out.grow_to(data.len())?;
        out.copy_at(0, data)?;
        Ok(out)
    }

    /// The empty file in pieces, for a caller that wants the shape itself
    /// rather than the crossing. Nothing ever crosses back: once a file is
    /// spread over pieces it keeps that shape, so pieces stay put, which is
    /// the point of the layout, and a test can try the layout at its own size
    /// instead of the 1 MiB a growth would need.
    fn new_parts() -> Self {
        Data::Parts(Parts { len: 0, pieces: Vec::new() })
    }

    /// Set the span of an empty file in pieces, for a test that builds one.
    #[allow(dead_code)] // used only through data_with_pieces
    fn set_span(&mut self, len: usize) {
        if let Data::Parts(p) = self {
            p.len = len;
            p.pieces.clear();
            p.pieces.resize(Parts::pieces_for(len), None);
        }
    }

    /// Add one piece at the end of the directory, for a test that builds one.
    #[allow(dead_code)] // used only through data_with_pieces
    fn push_piece(&mut self, piece: Option<&[u8]>) {
        if let Data::Parts(p) = self {
            p.pieces.push(piece.map(|b| b.to_vec()));
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Data::Whole(v) => v.len(),
            Data::Parts(p) => p.len,
        }
    }

    /// The bytes in one buffer, when they already are: the single-buffer file
    /// answers without a copy, the piece file does not. A caller that wants to
    /// read through this must hold the file system's lock over the read, which
    /// outlives the borrow of the data, so nothing in the tree takes it; the
    /// read path goes through `Fs::read_at`, which serves both shapes without
    /// a borrow to keep.
    #[allow(dead_code)]
    fn whole(&self) -> Option<&[u8]> {
        match self {
            Data::Whole(v) => Some(v),
            Data::Parts(_) => None,
        }
    }

    /// Reading at an offset goes straight from the pieces out; a caller that
    /// reads part of a big file never makes the kernel materialise all of it.
    fn read_at(&self, off: usize, buf: &mut [u8]) -> usize {
        match self {
            Data::Whole(v) => {
                let start = off.min(v.len());
                let n = (v.len() - start).min(buf.len());
                buf[..n].copy_from_slice(&v[start..start + n]);
                n
            }
            Data::Parts(p) => p.read_at(off, buf),
        }
    }

    /// A copy of everything, for a caller that truly needs one slice. The
    /// one-buffer file is cloned and the multi-piece file is walked piece by
    /// piece into one new buffer; the cost is the copy, once.
    fn materialise(&self) -> Result<Vec<u8>, Error> {
        match self {
            Data::Whole(v) => {
                let mut out = Vec::new();
                out.try_reserve_exact(v.len()).map_err(|_| Error::NoSpace)?;
                out.extend_from_slice(v);
                Ok(out)
            }
            Data::Parts(p) => p.materialise(),
        }
    }

    /// Make the data span `len` bytes by growing: pieces, the directory and
    /// the one buffer. Everything that can fail to allocate is allocated
    /// before a byte moves, so a failure leaves the file as it was. New span
    /// reads as zeros: a new piece is empty and a grown buffer is zeroed.
    fn grow_to(&mut self, len: usize) -> Result<(), Error> {
        match self {
            Data::Whole(v) if len <= Data::PIECE => {
                if len > v.len() {
                    v.try_reserve(len - v.len()).map_err(|_| Error::NoSpace)?;
                    v.resize(len, 0);
                }
                Ok(())
            }
            Data::Whole(v) => {
                // The file crossed one piece. Its buffer becomes piece zero -
                // at most one piece of copying - and the rest of the span is
                // new pieces, allocated after the copy so nothing moved when
                // an allocation still can fail.
                let keep = v.len();
                let most = Parts::pieces_for(len);
                let mut moved: Option<Vec<u8>> = None;
                if keep > 0 {
                    let mut piece = Vec::new();
                    piece.try_reserve_exact(Data::PIECE).map_err(|_| Error::NoSpace)?;
                    piece.extend_from_slice(&v[..keep]);
                    moved = Some(piece);
                }
                let mut pieces: Vec<Option<Vec<u8>>> = Vec::new();
                pieces.try_reserve_exact(most).map_err(|_| Error::NoSpace)?;
                for _ in 0..most {
                    pieces.push(None);
                }
                if let Some(piece) = moved {
                    pieces[0] = Some(piece);
                }
                *self = Data::Parts(Parts { len, pieces });
                Ok(())
            }
            Data::Parts(p) => p.grow_to(len),
        }
    }

    /// Shrink to `len`, giving back the whole pieces past it and cutting the
    /// boundary piece at the new end: grown again, the file reads zeros where
    /// its old bytes were, as a file that grew back has to.
    fn truncate_to(&mut self, len: usize) {
        match self {
            Data::Whole(v) => v.resize(len, 0),
            Data::Parts(p) => {
                p.truncate_to(len);
                // Shrunk back under one piece, the file is a small file and
                // goes back to one buffer: the piece it holds moves, at most
                // one piece of copying, and every other piece and the
                // directory itself are given back. A file cut down across a
                // hole it had never written keeps that hole and gains its
                // zeros, so the buffer is the length the file reports.
                if len <= Data::PIECE {
                    let mut v = p.piece_zero();
                    v.resize(len, 0);
                    *self = Data::Whole(v);
                }
            }
        }
    }

    /// Give every byte of the file back: the buffer or the pieces, one at a
    /// time, so the biggest single free inside the pass is one piece however
    /// big the file was, and the file ends as an empty single buffer ready for
    /// the next write. `remove` and `set_len(0)` end here. The bytes go one
    /// by one, not the file all at once: a free cannot fail and cannot be
    /// half-done, so there is nothing to unwind and no reason to hold the
    /// whole span until the pass ends, which is the pass a 200 MiB file
    /// would otherwise make.
    fn clear_all(&mut self) {
        if let Data::Parts(p) = self {
            while let Some(piece) = p.pieces.pop() {
                drop(piece);
            }
        }
        *self = Data::Whole(Vec::new());
    }

    /// Copy `data` in at `off`; the span must already reach `off + data.len()`.
    /// The pieces to put bytes into are bought as the copy walks, and the
    /// rare piece that cannot be bought stops the copy: the caller recounts
    /// the length from the data itself.
    fn copy_at(&mut self, off: usize, data: &[u8]) -> Result<(), Error> {
        match self {
            Data::Whole(v) => {
                let end = off + data.len();
                if end > v.len() {
                    v.resize(end, 0);
                }
                v[off..end].copy_from_slice(data);
                Ok(())
            }
            Data::Parts(p) => p.write_at(off, data),
        }
    }
}

impl Parts {
    fn pieces_for(len: usize) -> usize {
        len.div_ceil(Data::PIECE)
    }

    /// The slots, present or hole, for the tests that look inside.
    #[allow(dead_code)] // the host ramfs suite reads them
    fn slots(&self) -> &[Option<Vec<u8>>] {
        &self.pieces
    }

    /// The bytes held: the pieces that are there, not the span they cover.
    #[allow(dead_code)] // the host ramfs suite counts them
    fn held(&self) -> usize {
        self.pieces.iter().filter(|p| p.is_some()).count()
    }

    /// The first piece's bytes, taken: what a shrunk file keeps as its one
    /// buffer, empty if the file shrank to nothing.
    fn piece_zero(&mut self) -> Vec<u8> {
        let first = self.pieces.first_mut().and_then(|p| p.take());
        self.pieces.clear();
        first.unwrap_or_default()
    }

    /// The bytes a piece spans in a file of `len`, and where it starts.
    fn span(i: usize, len: usize) -> (usize, usize) {
        let start = i * Data::PIECE;
        (len.min(start + Data::PIECE) - start, start)
    }

    fn read_at(&self, off: usize, buf: &mut [u8]) -> usize {
        let start = off.min(self.len);
        let n = (self.len - start).min(buf.len());
        let mut done = 0;
        while done < n {
            let at = start + done;
            let i = at / Data::PIECE;
            let within = at - i * Data::PIECE;
            let take = (Data::PIECE - within).min(n - done);
            match &self.pieces[i] {
                Some(piece) => {
                    // A piece shorter than its span is a boundary piece that
                    // the file grew past: bytes the write never reached read
                    // as the zeros they always were.
                    let have = piece.len().saturating_sub(within).min(take);
                    if have > 0 {
                        buf[done..done + have].copy_from_slice(&piece[within..within + have]);
                    }
                    if have < take {
                        buf[done + have..done + take].fill(0);
                    }
                }
                None => buf[done..done + take].fill(0),
            }
            done += take;
        }
        n
    }

    fn materialise(&self) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        out.try_reserve_exact(self.len).map_err(|_| Error::NoSpace)?;
        out.resize(self.len, 0);
        self.read_at(0, &mut out);
        Ok(out)
    }

    /// Grow the span and the directory to `len`, never shrink it: shrinking
    /// gives pieces back and belongs to `truncate_to`. The pieces stay `None`:
    /// a hole costs its slots in the directory and nothing else.
    fn grow_to(&mut self, len: usize) -> Result<(), Error> {
        if len <= self.len {
            return Ok(());
        }
        let most = Self::pieces_for(len);
        if most > self.pieces.len() {
            self.pieces.try_reserve(most - self.pieces.len()).map_err(|_| Error::NoSpace)?;
            while self.pieces.len() < most {
                self.pieces.push(None);
            }
        }
        self.len = len;
        Ok(())
    }

    /// Write into a span already reserved to cover it. A piece the data
    /// touches comes into being zeroed up to where the data starts in it - one
    /// piece of zeroing per touched piece, never a run of cleared holes. A
    /// piece that cannot be bought stops the write with the length left at
    /// what really holds bytes.
    fn write_at(&mut self, off: usize, data: &[u8]) -> Result<(), Error> {
        let end = off + data.len();
        let mut done = 0;
        while done < data.len() {
            let at = off + done;
            let i = at / Data::PIECE;
            let (size, start) = Self::span(i, self.len);
            let within = at - start;
            let take = (size - within).min(data.len() - done);
            match &mut self.pieces[i] {
                Some(piece) => {
                    if piece.len() < within + take {
                        piece.resize(within + take, 0);
                    }
                    piece[within..within + take].copy_from_slice(&data[done..done + take]);
                }
                None => {
                    let mut piece = Vec::new();
                    if piece.try_reserve_exact(Data::PIECE).is_err() {
                        self.len = self.len.max(off + done);
                        return Err(Error::NoSpace);
                    }
                    piece.resize(within + take, 0);
                    piece[within..within + take].copy_from_slice(&data[done..done + take]);
                    self.pieces[i] = Some(piece);
                }
            }
            done += take;
        }
        if end > self.len {
            self.len = end;
        }
        Ok(())
    }

    fn truncate_to(&mut self, len: usize) {
        if len >= self.len {
            return;
        }
        let most = Self::pieces_for(len);
        self.pieces.truncate(most);
        if let Some(Some(piece)) = self.pieces.last_mut() {
            let (size, _) = Self::span(most - 1, len);
            piece.resize(size, 0);
        }
        self.len = len;
    }
}

pub struct Node {
    pub name: String,
    pub parent: usize,
    pub kind: Kind,
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    /// The access time, kept apart from the modification time for stat(2) and
    /// utimensat(2). Reads do not move it: a read that stamped every file would
    /// put a write on the read path, which the relatime rule exists to avoid
    /// and which Bramble would not pay for on a RAM file system anyway, so the
    /// access time only moves when utimensat(2) or a create says so.
    pub atime: u64,
    pub mtime: u64,
    pub links: u32,
    pub opens: u32,
    pub orphan: bool,
}

impl Node {
    pub fn is_dir(&self) -> bool {
        matches!(self.kind, Kind::Dir(_))
    }

    /// The stored data of a file, whatever shape it is in, and of an initrd
    /// file as one buffer. The host ramfs suite looks inside files through
    /// this; the kernel asks nodes for their size, not their bytes.
    #[allow(dead_code)] // the host ramfs suite reads it
    pub fn data(&self) -> Option<&Data> {
        match &self.kind {
            Kind::File(d) => Some(d),
            _ => None,
        }
    }

    /// The initrd bytes of a static file.
    #[allow(dead_code)] // the host ramfs suite reads it
    pub fn static_bytes(&self) -> Option<&'static [u8]> {
        match &self.kind {
            Kind::Static(d) => Some(d),
            _ => None,
        }
    }

    pub fn size(&self) -> usize {
        match &self.kind {
            Kind::Dir(_) => 4096,
            Kind::File(data) => data.len(),
            Kind::Static(data) => data.len(),
            Kind::Link(target) => target.len(),
            Kind::Null | Kind::Fifo | Kind::Socket | Kind::Hard(_) => 0,
        }
    }

}

pub struct Fs {
    nodes: Vec<Option<Node>>,
    free: Vec<usize>,
    bytes: usize,
    count: usize,
}

pub static FS: SpinLock<Option<Fs>> = SpinLock::new(None);

pub fn with<R>(f: impl FnOnce(&mut Fs) -> R) -> Option<R> {
    let mut guard = FS.lock();
    guard.as_mut().map(f)
}

/// How many bytes of `d` land in `buf` from `offset` on, and where they stop.
fn window(d: &[u8], offset: u64, buf: &mut [u8]) -> usize {
    let start = usize::try_from(offset).unwrap_or(usize::MAX).min(d.len());
    let n = (d.len() - start).min(buf.len());
    buf[..n].copy_from_slice(&d[start..start + n]);
    n
}

/// An empty file in pieces, for the tests that ask for the shape directly.
#[allow(dead_code)] // the host ramfs suite builds shapes to look inside
pub fn new_parts() -> Data {
    Data::new_parts()
}

/// The size the data reports, which for a file in pieces is the span and not
/// the bytes held: a hole is not free.
#[allow(dead_code)] // the host ramfs suite reads it
pub fn data_size(data: &Data) -> usize {
    data.len()
}

/// How the file is stored: one buffer, or pieces.
#[allow(dead_code)] // the host ramfs suite reads it
pub fn data_shape(data: &Data) -> &'static str {
    match data {
        Data::Whole(_) => "whole",
        Data::Parts(_) => "parts",
    }
}

/// The whole file at once, as one buffer the caller owns: what `Fs::read`
/// gives back for a file in pieces, without the file system's lock.
#[allow(dead_code)] // the host ramfs suite reads it
pub fn data_bytes(data: &Data) -> Vec<u8> {
    data.materialise().expect("a copy out of a file fits in memory")
}

/// The pieces that hold bytes: one for a single-buffer file with bytes in it,
/// none for an empty one, and the pieces present for a file in pieces.
#[allow(dead_code)] // the host ramfs suite counts them
pub fn data_held(data: &Data) -> Option<usize> {
    match data {
        Data::Whole(v) => Some(if v.is_empty() { 0 } else { 1 }),
        Data::Parts(p) => Some(p.held()),
    }
}

/// The pieces of a file in pieces, slot by slot: present, or a hole.
#[allow(dead_code)] // the host ramfs suite looks inside
pub fn data_pieces(data: &Data) -> Option<&[Option<Vec<u8>>]> {
    match data {
        Data::Whole(_) => None,
        Data::Parts(p) => Some(p.slots()),
    }
}

/// An empty file in pieces with a given span and given pieces, for the tests
/// that build a shape to look inside. A `None` piece is a hole.
#[allow(dead_code)] // the host ramfs suite builds shapes
pub fn data_with_pieces(span: usize, pieces: &[Option<&[u8]>]) -> Data {
    let mut d = Data::new_parts();
    d.set_span(span);
    for piece in pieces {
        d.push_piece(*piece);
    }
    d
}



/// Wrap bytes as an initrd file, so a test can hand one to `set_static` and
/// watch it earn its own bytes. The kernel builds these only from `&'static`
/// images; a test leaks the bytes instead, which the same lifetime allows.
#[allow(dead_code)] // the host ramfs suite builds one
pub fn data_static(data: &[u8]) -> &'static [u8] {
    Box::leak(data.to_vec().into_boxed_slice())
}

pub fn put_etc(name: &str, text: &str) -> bool {
    let Some(mut guard) = FS.try_lock() else { return false };
    let Some(fs) = guard.as_mut() else { return false };
    let Ok(etc) = fs.resolve(ROOT, "/etc") else { return false };
    let id = match fs.lookup(etc, name) {
        Ok(id) => Ok(id),
        Err(_) => fs.create(etc, name, false, 0, 0),
    };
    id.is_ok_and(|id| fs.write(id, text.as_bytes(), false).is_ok())
}

impl Fs {
    pub fn new() -> Self {
        let root = Node { name: String::new(), parent: ROOT, kind: Kind::Dir(Vec::new()), mode: 0o755, uid: 0, gid: 0, atime: clock::now(), mtime: clock::now(), links: 1, opens: 0, orphan: false };
        Self { nodes: alloc::vec![Some(root)], free: Vec::new(), bytes: 0, count: 1 }
    }

    pub fn node(&self, id: usize) -> Option<&Node> {
        self.nodes.get(id)?.as_ref()
    }

    pub fn real(&self, id: usize) -> usize {
        match self.node(id) {
            Some(Node { kind: Kind::Hard(to), .. }) => *to,
            _ => id,
        }
    }

    fn node_mut(&mut self, id: usize) -> Option<&mut Node> {
        self.nodes.get_mut(id)?.as_mut()
    }

    pub fn heir(&self, id: usize) -> Option<usize> {
        if self.node(id).is_none_or(|n| n.opens > 0) {
            return None;
        }
        (0..self.nodes.len()).find(|&k| matches!(self.node(k), Some(Node { kind: Kind::Hard(to), .. }) if *to == id))
    }

    pub fn children(&self, dir: usize) -> Result<&[usize], Error> {
        match &self.node(dir).ok_or(Error::NotFound)?.kind {
            Kind::Dir(c) => Ok(c),
            _ => Err(Error::NotDirectory),
        }
    }

    pub fn lookup(&self, dir: usize, name: &str) -> Result<usize, Error> {
        let children = self.children(dir)?;
        match name {
            "" | "." => Ok(dir),
            ".." => Ok(self.node(dir).ok_or(Error::NotFound)?.parent),
            _ => children.iter().copied().find(|&c| self.node(c).is_some_and(|n| n.name == name)).ok_or(Error::NotFound),
        }
    }

    pub fn resolve(&self, cwd: usize, path: &str) -> Result<usize, Error> {
        let mut at = if path.starts_with('/') { ROOT } else { cwd };
        for part in path.split('/').filter(|p| !p.is_empty()) {
            at = self.lookup(at, part)?;
        }
        if path.ends_with('/') && !self.node(at).is_some_and(Node::is_dir) {
            return Err(Error::NotDirectory);
        }
        Ok(at)
    }

    pub fn path(&self, id: usize) -> String {
        let mut parts = Vec::new();
        let mut at = id;
        while at != ROOT && parts.len() <= self.nodes.len() {
            match self.node(at) {
                Some(n) => {
                    parts.push(n.name.as_str());
                    at = n.parent;
                }
                None => break,
            }
        }
        if parts.is_empty() {
            return "/".to_string();
        }
        let mut out = String::new();
        for p in parts.iter().rev() {
            out.push('/');
            out.push_str(p);
        }
        if self.node(id).is_some_and(|n| n.orphan) {
            out.push_str(" (deleted)");
        }
        out
    }

    fn valid_name(name: &str) -> bool {
        !name.is_empty() && name != "." && name != ".." && name.len() <= MAX_NAME && !name.contains('/')
    }

    fn insert(&mut self, node: Node) -> Result<usize, Error> {
        if self.count >= MAX_NODES {
            return Err(Error::NoSpace);
        }
        let id = match self.free.pop() {
            Some(free) => {
                self.nodes[free] = Some(node);
                free
            }
            None => {
                self.nodes.try_reserve(1).map_err(|_| Error::NoSpace)?;
                self.free.try_reserve(self.nodes.len() + 1).map_err(|_| Error::NoSpace)?;
                self.nodes.push(Some(node));
                self.nodes.len() - 1
            }
        };
        self.count += 1;
        Ok(id)
    }

    fn create_kind(&mut self, parent: usize, name: &str, kind: Kind, mode: u16, uid: u32, gid: u32) -> Result<usize, Error> {
        if !Self::valid_name(name) {
            return Err(Error::InvalidName);
        }
        if self.node(parent).is_some_and(|n| n.orphan) {
            return Err(Error::NotFound);
        }
        if self.lookup(parent, name).is_ok() {
            return Err(Error::Exists);
        }
        let node = Node { name: name.to_string(), parent, kind, mode, uid, gid, atime: clock::now(), mtime: clock::now(), links: 1, opens: 0, orphan: false };
        let id = self.insert(node)?;
        names::forget_dir(id);
        names::forget_name(parent, name);
        names::forget_attrs(parent);
        if let Some(Node { kind: Kind::Dir(c), mtime, .. }) = self.node_mut(parent)
            && c.try_reserve(1).is_ok()
        {
            c.push(id);
            *mtime = clock::now();
            return Ok(id);
        }
        self.nodes[id] = None;
        self.free.push(id);
        self.count -= 1;
        Err(Error::NoSpace)
    }

    pub fn create(&mut self, parent: usize, name: &str, dir: bool, uid: u32, gid: u32) -> Result<usize, Error> {
        let (kind, mode) = if dir { (Kind::Dir(Vec::new()), 0o755) } else { (Kind::File(Data::new()), 0o644) };
        self.create_kind(parent, name, kind, mode, uid, gid)
    }

    pub fn mknod(&mut self, parent: usize, name: &str, fifo: bool, mode: u16, uid: u32, gid: u32) -> Result<usize, Error> {
        self.create_kind(parent, name, if fifo { Kind::Fifo } else { Kind::Socket }, mode & 0o7777, uid, gid)
    }

    pub fn link(&mut self, id: usize, parent: usize, name: &str) -> Result<usize, Error> {
        let to = self.real(id);
        let n = self.node(to).ok_or(Error::NotFound)?;
        if n.orphan && n.links == 0 {
            return Err(Error::NotFound);
        }
        if n.is_dir() {
            return Err(Error::Permission);
        }
        let made = self.create_kind(parent, name, Kind::Hard(to), 0, 0, 0)?;
        if let Some(n) = self.node_mut(to) {
            n.links += 1;
        }
        names::forget_attrs(to);
        Ok(made)
    }

    pub fn symlink(&mut self, parent: usize, name: &str, target: &str, uid: u32, gid: u32) -> Result<usize, Error> {
        if target.is_empty() || target.len() > LINK_MAX {
            return Err(Error::InvalidName);
        }
        if self.bytes + target.len() > quota() {
            return Err(Error::NoSpace);
        }
        let id = self.create_kind(parent, name, Kind::Link(target.to_string()), 0o777, uid, gid)?;
        self.bytes += target.len();
        Ok(id)
    }

    pub fn readlink(&self, id: usize) -> Result<String, Error> {
        match &self.node(self.real(id)).ok_or(Error::NotFound)?.kind {
            Kind::Link(t) => Ok(t.clone()),
            _ => Err(Error::InvalidName),
        }
    }

    pub fn mkdir_all(&mut self, path: &str, uid: u32, gid: u32) -> Result<usize, Error> {
        let mut at = ROOT;
        for part in path.split('/').filter(|p| !p.is_empty()) {
            at = match self.lookup(at, part) {
                Ok(id) if self.node(id).is_some_and(Node::is_dir) => id,
                Ok(_) => return Err(Error::NotDirectory),
                Err(_) => self.create(at, part, true, uid, gid)?,
            };
        }
        Ok(at)
    }

    pub fn read(&self, id: usize) -> Result<Cow<'_, [u8]>, Error> {
        match &self.node(self.real(id)).ok_or(Error::NotFound)?.kind {
            Kind::File(Data::Whole(d)) => Ok(Cow::Borrowed(d)),
            Kind::File(Data::Parts(p)) => Ok(Cow::Owned(p.materialise()?)),
            Kind::Static(d) => Ok(Cow::Borrowed(d)),
            Kind::Null | Kind::Fifo | Kind::Socket | Kind::Hard(_) => Ok(Cow::Borrowed(&[])),
            Kind::Link(t) => Ok(Cow::Borrowed(t.as_bytes())),
            Kind::Dir(_) => Err(Error::IsDirectory),
        }
    }

    /// Read the bytes at an offset into the caller's buffer. For a file in
    /// pieces this copies straight from the pieces, so reading a part of a
    /// big file never costs a pass over all of it. A hole reads as zeros,
    /// like the pieces that were never written.
    pub fn read_at(&self, id: usize, offset: u64, buf: &mut [u8]) -> Result<usize, Error> {
        match &self.node(self.real(id)).ok_or(Error::NotFound)?.kind {
            Kind::File(d) => {
                let start = usize::try_from(offset).unwrap_or(usize::MAX).min(d.len());
                Ok(d.read_at(start, buf))
            }
            Kind::Static(d) => Ok(window(d, offset, buf)),
            Kind::Link(t) => Ok(window(t.as_bytes(), offset, buf)),
            Kind::Null | Kind::Fifo | Kind::Socket | Kind::Hard(_) => Ok(0),
            Kind::Dir(_) => Err(Error::IsDirectory),
        }
    }

    /// Everything the file holds, in one buffer the caller owns. Only for
    /// callers that genuinely need the whole thing; the read path does not.
    pub fn copy_out(&self, id: usize) -> Result<Vec<u8>, Error> {
        match &self.node(self.real(id)).ok_or(Error::NotFound)?.kind {
            Kind::File(d) => d.materialise(),
            Kind::Static(d) => Ok(d.to_vec()),
            Kind::Link(t) => Ok(t.as_bytes().to_vec()),
            Kind::Null | Kind::Fifo | Kind::Socket | Kind::Hard(_) => Ok(Vec::new()),
            Kind::Dir(_) => Err(Error::IsDirectory),
        }
    }

    pub fn set_static(&mut self, id: usize, data: &'static [u8]) -> Result<(), Error> {
        let id = self.real(id);
        names::forget_attrs(id);
        let node = self.node_mut(id).ok_or(Error::NotFound)?;
        let old = match &node.kind {
            Kind::File(d) => d.len(),
            Kind::Static(_) => 0,
            _ => return Err(Error::IsDirectory),
        };
        if let Kind::File(d) = &mut node.kind {
            d.clear_all();
        }
        node.kind = Kind::Static(data);
        self.bytes -= old;
        Ok(())
    }

    pub fn write(&mut self, id: usize, data: &[u8], append: bool) -> Result<(), Error> {
        let id = self.real(id);
        names::forget_attrs(id);
        if let Some(Node { kind: Kind::Static(d), .. }) = self.node(id) {
            // An initrd file earns its own bytes before it can change them:
            // an append keeps what lies there, an overwrite starts empty.
            let owned = if append { Data::from_slice(d)? } else { Data::new() };
            if self.bytes + owned.len() > quota() {
                return Err(Error::NoSpace);
            }
            self.bytes += owned.len();
            if let Some(n) = self.node_mut(id) {
                n.kind = Kind::File(owned);
            }
        }
        let node = self.node(id).ok_or(Error::NotFound)?;
        let old = match &node.kind {
            Kind::Null => return Ok(()),
            Kind::Dir(_) => return Err(Error::IsDirectory),
            Kind::Link(_) | Kind::Fifo | Kind::Socket | Kind::Hard(_) => return Err(Error::InvalidName),
            Kind::File(d) => d.len(),
            Kind::Static(_) => return Err(Error::Unsupported),
        };
        let new_len = if append { old + data.len() } else { data.len() };
        let total = self.bytes - old + new_len;
        if total > quota() {
            return Err(Error::NoSpace);
        }
        let Some(Node { kind: Kind::File(d), mtime, .. }) = self.node_mut(id) else { return Err(Error::IsDirectory) };
        // The write first reserves - the buffer, the crossing into pieces, the
        // piece slots the data reaches - and only then moves bytes, so a
        // failure that costs an allocation leaves the file whole. The old
        // bytes of an overwrite are given back after the reservation: they are
        // the bytes this write replaces, and one pass may clear no more than
        // it must.
        d.grow_to(new_len)?;
        if !append {
            d.truncate_to(new_len);
        }
        let at = if append { old } else { 0 };
        let copied = d.copy_at(at, data);
        let now = d.len();
        *mtime = clock::now();
        self.bytes = self.bytes - old + now;
        copied
    }

    pub fn write_at(&mut self, id: usize, offset: u64, data: &[u8]) -> Result<(), Error> {
        let id = self.real(id);
        names::forget_attrs(id);
        let at = usize::try_from(offset).map_err(|_| Error::NoSpace)?;
        let end = at.checked_add(data.len()).ok_or(Error::NoSpace)?;
        if let Some(Node { kind: Kind::Static(d), .. }) = self.node(id) {
            // The initrd file copies itself out whole before a byte of the
            // write lands, as it always did.
            let owned = Data::from_slice(d)?;
            if self.bytes + owned.len().max(end) > quota() {
                return Err(Error::NoSpace);
            }
            self.bytes += owned.len();
            if let Some(n) = self.node_mut(id) {
                n.kind = Kind::File(owned);
            }
        }
        let old = match &self.node(id).ok_or(Error::NotFound)?.kind {
            Kind::Null => return Ok(()),
            Kind::Dir(_) => return Err(Error::IsDirectory),
            Kind::Link(_) | Kind::Fifo | Kind::Socket | Kind::Hard(_) => return Err(Error::InvalidName),
            Kind::File(d) => d.len(),
            Kind::Static(_) => return Err(Error::Unsupported),
        };
        let total = self.bytes - old + old.max(end);
        if total > quota() {
            return Err(Error::NoSpace);
        }
        let Some(Node { kind: Kind::File(d), mtime, .. }) = self.node_mut(id) else { return Err(Error::IsDirectory) };
        // The span is reserved first: for a file in pieces that is the
        // directory and nothing else until the copy buys a piece, so a write
        // far past the end does not clear, zero or buy the hole - it reads as
        // zeros because the pieces there are `None`.
        d.grow_to(end)?;
        let copied = d.copy_at(at, data);
        let now = d.len();
        *mtime = clock::now();
        self.bytes = self.bytes - old + now;
        copied
    }

    pub fn set_len(&mut self, id: usize, len: u64) -> Result<(), Error> {
        let id = self.real(id);
        names::forget_attrs(id);
        let len = usize::try_from(len).map_err(|_| Error::NoSpace)?;
        if let Some(Node { kind: Kind::Static(d), .. }) = self.node(id) {
            let keep = d.len().min(len);
            let mut owned = Data::new();
            owned.grow_to(keep)?;
            owned.copy_at(0, &d[..keep])?;
            if self.bytes + owned.len().max(len) > quota() {
                return Err(Error::NoSpace);
            }
            self.bytes += owned.len();
            if let Some(n) = self.node_mut(id) {
                n.kind = Kind::File(owned);
            }
        }
        let old = match &self.node(id).ok_or(Error::NotFound)?.kind {
            Kind::Null => return Ok(()),
            Kind::Dir(_) => return Err(Error::IsDirectory),
            Kind::Link(_) | Kind::Fifo | Kind::Socket | Kind::Hard(_) => return Err(Error::InvalidName),
            Kind::File(d) => d.len(),
            Kind::Static(_) => return Err(Error::Unsupported),
        };
        let total = self.bytes - old + len;
        if len > old && total > quota() {
            return Err(Error::NoSpace);
        }
        let Some(Node { kind: Kind::File(d), mtime, .. }) = self.node_mut(id) else { return Err(Error::IsDirectory) };
        if len > old {
            d.grow_to(len)?;
        } else if len == 0 {
            d.clear_all();
        } else {
            d.truncate_to(len);
        }
        *mtime = clock::now();
        let now = d.len();
        self.bytes = self.bytes - old + now;
        Ok(())
    }

    pub fn touch(&mut self, id: usize) {
        let id = self.real(id);
        names::forget_attrs(id);
        if let Some(n) = self.node_mut(id) {
            n.mtime = clock::now();
        }
    }

    /// Set the access and modification times; `None` leaves a time alone, which
    /// is what utimensat(2) does with UTIME_OMIT.
    pub fn set_times(&mut self, id: usize, atime: Option<u64>, mtime: Option<u64>) {
        let id = self.real(id);
        names::forget_attrs(id);
        if let Some(n) = self.node_mut(id) {
            if let Some(when) = atime {
                n.atime = when;
            }
            if let Some(when) = mtime {
                n.mtime = when;
            }
        }
    }

    pub fn set_mode(&mut self, id: usize, mode: u16) -> Result<(), Error> {
        let id = self.real(id);
        names::forget_attrs(id);
        self.node_mut(id).ok_or(Error::NotFound)?.mode = mode & 0o7777;
        Ok(())
    }

    pub fn set_owner(&mut self, id: usize, uid: u32, gid: u32) {
        let id = self.real(id);
        names::forget_attrs(id);
        if let Some(n) = self.node_mut(id) {
            n.uid = uid;
            n.gid = gid;
        }
    }

    pub fn is_ancestor(&self, ancestor: usize, mut id: usize) -> bool {
        for _ in 0..=self.nodes.len() {
            if id == ancestor {
                return true;
            }
            if id == ROOT {
                return false;
            }
            match self.node(id) {
                Some(n) => id = n.parent,
                None => return false,
            }
        }
        false
    }

    pub fn remove(&mut self, id: usize, recursive: bool) -> Result<(), Error> {
        if id == ROOT {
            return Err(Error::Busy);
        }
        let node = self.node(id).ok_or(Error::NotFound)?;
        if node.orphan {
            return Err(Error::NotFound);
        }
        if !recursive && matches!(&node.kind, Kind::Dir(c) if !c.is_empty()) {
            return Err(Error::NotEmpty);
        }
        let parent = node.parent;
        names::forget_name(parent, &node.name);
        names::forget_attrs(parent);
        if let Some(Node { kind: Kind::Dir(c), mtime, .. }) = self.node_mut(parent) {
            c.retain(|&x| x != id);
            *mtime = clock::now();
        }
        let mut stack = alloc::vec![id];
        while let Some(at) = stack.pop() {
            names::forget_dir(at);
            if self.keep(at, &mut stack) || self.promote(at) {
                continue;
            }
            let Some(node) = self.nodes.get_mut(at).and_then(Option::take) else { continue };
            self.free.push(at);
            self.count -= 1;
            match node.kind {
                Kind::Dir(c) => stack.extend(c),
                Kind::File(mut d) => {
                    self.bytes -= d.len();
                    d.clear_all();
                }
                Kind::Link(t) => self.bytes -= t.len(),
                Kind::Hard(to) => self.unname(to),
                Kind::Static(_) | Kind::Null | Kind::Fifo | Kind::Socket => {}
            }
        }
        Ok(())
    }

    fn keep(&mut self, at: usize, stack: &mut Vec<usize>) -> bool {
        let Some(n) = self.node_mut(at).filter(|n| n.opens > 0) else { return false };
        n.orphan = true;
        n.parent = ROOT;
        let to = match &mut n.kind {
            Kind::Dir(c) => {
                stack.extend(core::mem::take(c));
                None
            }
            Kind::Hard(to) => Some(*to),
            _ => {
                n.links = n.links.saturating_sub(1);
                None
            }
        };
        if let Some(to) = to {
            self.unname(to);
        }
        true
    }

    fn unname(&mut self, to: usize) {
        names::forget_attrs(to);
        if let Some(n) = self.node_mut(to) {
            n.links = if n.orphan { n.links.saturating_sub(1) } else { n.links.saturating_sub(1).max(1) };
        }
        self.reap(to);
    }

    fn reap(&mut self, at: usize) {
        let gone = self.node(at).is_some_and(|n| n.orphan && n.opens == 0 && (n.links == 0 || matches!(n.kind, Kind::Hard(_) | Kind::Dir(_))));
        if !gone {
            return;
        }
        names::forget_dir(at);
        let Some(node) = self.nodes.get_mut(at).and_then(Option::take) else { return };
        self.free.push(at);
        self.count -= 1;
        match node.kind {
            Kind::File(mut d) => {
                self.bytes -= d.len();
                d.clear_all();
            }
            Kind::Link(t) => self.bytes -= t.len(),
            _ => {}
        }
    }

    pub fn hold(&mut self, id: usize) {
        let real = self.real(id);
        let both = [id, real];
        for &at in &both[..if real == id { 1 } else { 2 }] {
            if let Some(n) = self.node_mut(at) {
                n.opens += 1;
            }
        }
    }

    pub fn release(&mut self, id: usize) {
        let real = self.real(id);
        let both = [id, real];
        for &at in &both[..if real == id { 1 } else { 2 }] {
            if let Some(n) = self.node_mut(at) {
                n.opens = n.opens.saturating_sub(1);
            }
            self.reap(at);
        }
    }

    fn promote(&mut self, at: usize) -> bool {
        if !self.node(at).is_some_and(|n| n.links > 1 && !n.is_dir() && !matches!(n.kind, Kind::Hard(_))) {
            return false;
        }
        let Some(heir) = (0..self.nodes.len()).find(|&k| matches!(self.node(k), Some(Node { kind: Kind::Hard(to), .. }) if *to == at)) else { return false };
        let Some(old) = self.nodes[at].take() else { return false };
        self.free.push(at);
        self.count -= 1;
        for n in self.nodes.iter_mut().flatten() {
            if matches!(n.kind, Kind::Hard(to) if to == at) {
                n.kind = Kind::Hard(heir);
            }
        }
        names::forget_dir(heir);
        if let Some(n) = self.node_mut(heir) {
            n.kind = old.kind;
            n.mode = old.mode;
            n.uid = old.uid;
            n.gid = old.gid;
            n.atime = old.atime;
            n.mtime = old.mtime;
            n.links = old.links - 1;
        }
        true
    }

    pub fn rename(&mut self, id: usize, parent: usize, name: &str) -> Result<(), Error> {
        if id == ROOT {
            return Err(Error::Busy);
        }
        if !Self::valid_name(name) || self.is_ancestor(id, parent) {
            return Err(Error::InvalidName);
        }
        self.children(parent)?;
        if self.node(id).is_none_or(|n| n.orphan) || self.node(parent).is_some_and(|n| n.orphan) {
            return Err(Error::NotFound);
        }
        if let Some(Node { kind: Kind::Dir(c), .. }) = self.node_mut(parent) {
            c.try_reserve(1).map_err(|_| Error::NoSpace)?;
        }
        if let Ok(existing) = self.lookup(parent, name) {
            if existing == id {
                return Ok(());
            }
            let replacing_dir = self.node(existing).is_some_and(Node::is_dir);
            let moving_dir = self.node(id).is_some_and(Node::is_dir);
            if replacing_dir != moving_dir {
                return Err(if replacing_dir { Error::IsDirectory } else { Error::NotDirectory });
            }
            self.remove(existing, false)?;
        }
        let old_parent = self.node(id).ok_or(Error::NotFound)?.parent;
        if let Some(old) = self.node(id) {
            names::forget_name(old_parent, &old.name);
        }
        names::forget_name(parent, name);
        names::forget_attrs(old_parent);
        names::forget_attrs(parent);
        names::forget_attrs(id);
        if let Some(Node { kind: Kind::Dir(c), mtime, .. }) = self.node_mut(old_parent) {
            c.retain(|&x| x != id);
            *mtime = clock::now();
        }
        if let Some(Node { kind: Kind::Dir(c), mtime, .. }) = self.node_mut(parent) {
            c.push(id);
            *mtime = clock::now();
        }
        let node = self.node_mut(id).ok_or(Error::NotFound)?;
        node.name = name.to_string();
        node.parent = parent;
        Ok(())
    }

    pub fn usage(&self) -> (usize, usize, usize, usize) {
        (self.bytes, quota(), self.count, MAX_NODES)
    }
}

fn quota() -> usize {
    QUOTA.load(Ordering::Relaxed)
}

static SHELLS: &str = include_str!("../assets/etc/shells");
static ZSHRC: &str = include_str!("../assets/etc/zshrc");
static ZPROFILE: &str = include_str!("../assets/etc/zprofile");

pub fn init(hostname: &str, board: &str, commands: &[&str]) {
    let (used, size) = crate::heap::usage();
    QUOTA.store((size.saturating_sub(used) / 2).max(QUOTA_MIN), Ordering::Relaxed);
    let mut fs = Fs::new();
    for dir in ["/bin", "/dev", "/etc", "/home", "/root", "/tmp", "/var/run/wireguard"] {
        let _ = fs.mkdir_all(dir, 0, 0);
    }
    if let Ok(wg) = fs.resolve(ROOT, "/var/run/wireguard") {
        let _ = fs.set_mode(wg, 0o700);
    }
    if let Ok(tmp) = fs.resolve(ROOT, "/tmp") {
        let _ = fs.set_mode(tmp, 0o1777);
    }
    if let Ok(root) = fs.resolve(ROOT, "/root") {
        let _ = fs.set_mode(root, 0o700);
    }
    if let Ok(dev) = fs.resolve(ROOT, "/dev") {
        for name in ["null", "zero", "random", "urandom", "full", "tty", "ptmx", "dsp", "mixer"] {
            let _ = fs.create_kind(dev, name, Kind::Null, 0o666, 0, 0);
        }
        if let Ok(pts) = fs.mkdir_all("/dev/pts", 0, 0) {
            let _ = fs.set_mode(pts, 0o755);
        }
        if let Ok(net) = fs.mkdir_all("/dev/net", 0, 0) {
            let _ = fs.set_mode(net, 0o755);
            let _ = fs.create_kind(net, "tun", Kind::Null, 0o600, 0, 0);
        }
        if let Ok(shm) = fs.mkdir_all("/dev/shm", 0, 0) {
            let _ = fs.set_mode(shm, 0o1777);
        }
    }
    if let Ok(bin) = fs.resolve(ROOT, "/bin") {
        for &name in commands.iter().chain(&["sh"]) {
            if let Ok(id) = fs.create(bin, name, false, 0, 0) {
                let _ = fs.set_mode(id, 0o755);
            }
        }
    }
    let release = alloc::format!(
        "NAME=\"Bramble\"\nVERSION=\"{0}\"\nID=bramble\nPRETTY_NAME=\"Bramble {0} ({1})\"\n",
        env!("CARGO_PKG_VERSION"),
        board
    );
    let hosts = alloc::format!("127.0.0.1\tlocalhost\n127.0.1.1\t{hostname}\n::1\tlocalhost\n");
    let hostname = alloc::format!("{hostname}\n");
    if let Ok(etc) = fs.resolve(ROOT, "/etc") {
        let shells = [("shells", SHELLS), ("zshrc", ZSHRC), ("zprofile", ZPROFILE)];
        for (name, text) in [("hostname", hostname.as_str()), ("os-release", release.as_str()), ("hosts", hosts.as_str()), ("resolv.conf", "")].into_iter().chain(shells) {
            if let Ok(id) = fs.create(etc, name, false, 0, 0) {
                let _ = fs.write(id, text.as_bytes(), false);
            }
        }
    }
    write_accounts(&mut fs);
    *FS.lock() = Some(fs);
}

static HOMES: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

pub fn homes_in_memory(on: bool) {
    HOMES.store(on, core::sync::atomic::Ordering::Relaxed);
}

fn write_accounts(fs: &mut Fs) {
    let mut passwd = String::new();
    let list = crate::accounts::list();
    for a in &list {
        passwd.push_str(&alloc::format!("{}:x:{}:{}:{}:{}:{}\n", a.name, a.uid, a.gid, a.name, a.home, crate::accounts::shell(a.uid)));
    }
    passwd.push_str(&crate::sysusers::passwd(&list));
    if let Ok(etc) = fs.resolve(ROOT, "/etc") {
        let id = match fs.lookup(etc, "passwd") {
            Ok(id) => Ok(id),
            Err(_) => fs.create(etc, "passwd", false, 0, 0),
        };
        if let Ok(id) = id {
            let _ = fs.write(id, passwd.as_bytes(), false);
        }
        let mut group = String::new();
        for a in &list {
            if !list.iter().any(|b| b.gid == a.gid && b.uid < a.uid) {
                let members: Vec<&str> = list.iter().filter(|b| b.gid == a.gid && b.uid != a.gid).map(|b| b.name).collect();
                let name = list.iter().find(|b| b.uid == a.gid).map_or(a.name, |b| b.name);
                group.push_str(&alloc::format!("{}:x:{}:{}\n", name, a.gid, members.join(",")));
            }
        }
        group.push_str(&crate::sysusers::group(&list));
        for (name, text, mode) in [("group", group, 0o644), ("shadow", crate::accounts::shadow_text(), 0o600)] {
            let id = match fs.lookup(etc, name) {
                Ok(id) => Ok(id),
                Err(_) => fs.create(etc, name, false, 0, 0),
            };
            if let Ok(id) = id {
                let _ = fs.set_mode(id, mode);
                let _ = fs.write(id, text.as_bytes(), false);
            }
        }
    }
    for a in &list {
        if HOMES.load(core::sync::atomic::Ordering::Relaxed) && a.uid != 0 && a.home != "/" && fs.resolve(ROOT, a.home).is_err() && let Ok(home) = fs.mkdir_all(a.home, 0, 0) {
            fs.set_owner(home, a.uid, a.gid);
            let _ = fs.set_mode(home, 0o700);
        }
    }
}

pub fn refresh_accounts() {
    with(write_accounts);
}
