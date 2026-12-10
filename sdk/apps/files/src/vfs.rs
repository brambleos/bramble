use std::collections::HashMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::sync::Mutex;

pub type Id = usize;
pub const ROOT: Id = 0;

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
        crate::files::why(self)
    }

    fn named(s: &str) -> Error {
        match s {
            "NotFound" => Error::NotFound,
            "NotDirectory" => Error::NotDirectory,
            "IsDirectory" => Error::IsDirectory,
            "Exists" => Error::Exists,
            "NotEmpty" => Error::NotEmpty,
            "NoSpace" => Error::NoSpace,
            "InvalidName" => Error::InvalidName,
            "Busy" => Error::Busy,
            "Permission" => Error::Permission,
            "ReadOnly" => Error::ReadOnly,
            "CrossDevice" => Error::CrossDevice,
            "Gone" => Error::Gone,
            "TooBig" => Error::TooBig,
            "Unsupported" => Error::Unsupported,
            "Loop" => Error::Loop,
            _ => Error::Io,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Error {
        match e.raw_os_error().unwrap_or(5) {
            2 => Error::NotFound,
            20 => Error::NotDirectory,
            21 => Error::IsDirectory,
            17 => Error::Exists,
            39 => Error::NotEmpty,
            28 => Error::NoSpace,
            22 | 36 => Error::InvalidName,
            16 => Error::Busy,
            1 | 13 => Error::Permission,
            30 => Error::ReadOnly,
            18 => Error::CrossDevice,
            27 => Error::TooBig,
            38 | 95 => Error::Unsupported,
            40 => Error::Loop,
            _ => Error::Io,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Dir,
    File,
    Link,
}

#[derive(Clone, Debug)]
pub struct Node {
    pub name: String,
    pub kind: Kind,
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    pub mtime: u64,
    pub len: u64,
}

impl Node {
    pub fn is_dir(&self) -> bool {
        self.kind == Kind::Dir
    }

    pub fn allows(&self, uid: u32, gid: u32, bits: u16) -> bool {
        if uid == 0 {
            return true;
        }
        let shift = if uid == self.uid {
            6
        } else if gid == self.gid {
            3
        } else {
            0
        };
        (self.mode >> shift) & bits == bits
    }
}

#[derive(Clone, Debug)]
pub struct Volume {
    pub id: Id,
    pub path: String,
    pub name: String,
    pub kind: String,
    pub device: String,
    pub total: u64,
    pub free: u64,
    pub read_only: bool,
    pub system: bool,
    pub health: Option<String>,
    pub checked: Option<String>,
}

#[derive(Clone)]
pub struct Disk {
    pub id: u32,
    pub name: String,
    pub model: String,
    pub removable: bool,
    pub system: bool,
    pub block_size: usize,
    pub blocks: u64,
    pub read_only: bool,
}

impl Disk {
    pub fn bytes(&self) -> u64 {
        self.blocks * self.block_size as u64
    }
}

struct Names {
    paths: Vec<(String, bool)>,
    index: HashMap<(String, bool), Id>,
}

static NAMES: Mutex<Option<Names>> = Mutex::new(None);

fn intern(path: &str, follow: bool) -> Id {
    let path = clean(path);
    let mut g = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    let n = g.get_or_insert_with(|| {
        let mut index = HashMap::new();
        index.insert((String::from("/"), true), 0);
        Names { paths: vec![(String::from("/"), true)], index }
    });
    let key = (path, follow);
    if let Some(&id) = n.index.get(&key) {
        return id;
    }
    let id = n.paths.len();
    n.paths.push(key.clone());
    n.index.insert(key, id);
    id
}

fn entry(id: Id) -> (String, bool) {
    let mut g = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    match g.as_mut().and_then(|n| n.paths.get(id).cloned()) {
        Some(e) => e,
        None => (String::from("/"), true),
    }
}

fn clean(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for p in path.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(p),
        }
    }
    format!("/{}", parts.join("/"))
}

fn join(dir: &str, name: &str) -> String {
    if name.starts_with('/') { name.to_string() } else { crate::files::join(dir, name) }
}

pub fn ctl(req: &str) -> String {
    let mut buf = vec![0u8; 64 << 10];
    let n = bramble_gui::sys::syscall(1039, req.as_ptr() as u64, req.len() as u64, buf.as_mut_ptr() as u64, buf.len() as u64);
    if n <= 0 {
        return String::new();
    }
    buf.truncate((n as usize).min(buf.len()));
    String::from_utf8_lossy(&buf).into_owned()
}

pub fn generation() -> u64 {
    ctl("files gen").trim().parse().unwrap_or(0)
}

pub fn human(bytes: u64) -> String {
    bramble_draw::ui::human(bytes)
}

pub fn disks() -> Vec<Disk> {
    ctl("files disks")
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            (f.len() >= 8).then(|| Disk {
                id: f[0].parse().unwrap_or(0),
                name: f[1].to_string(),
                model: f[2].to_string(),
                removable: f[3] == "1",
                system: f[4] == "1",
                block_size: f[5].parse().unwrap_or(512),
                blocks: f[6].parse().unwrap_or(0),
                read_only: f[7] == "1",
            })
        })
        .collect()
}

pub struct Vfs;

pub fn with<R>(f: impl FnOnce(&mut Vfs) -> R) -> Option<R> {
    Some(f(&mut Vfs))
}

fn meta(path: &str, follow: bool) -> Option<fs::Metadata> {
    if follow { fs::metadata(path).ok() } else { fs::symlink_metadata(path).ok() }
}

impl Vfs {
    pub fn path(&self, id: Id) -> String {
        entry(id).0
    }

    pub fn node(&self, id: Id) -> Option<Node> {
        let (path, follow) = entry(id);
        let md = meta(&path, follow)?;
        let ft = md.file_type();
        let kind = if ft.is_dir() {
            Kind::Dir
        } else if ft.is_symlink() {
            Kind::Link
        } else {
            Kind::File
        };
        let name = if path == "/" { String::from("/") } else { path.rsplit('/').next().unwrap_or("").to_string() };
        Some(Node {
            name,
            kind,
            mode: (md.mode() & 0o7777) as u16,
            uid: md.uid(),
            gid: md.gid(),
            mtime: md.mtime().max(0) as u64,
            len: md.len(),
        })
    }

    pub fn children(&self, dir: Id) -> Result<Vec<Id>, Error> {
        let path = self.path(dir);
        let mut out = Vec::new();
        for e in fs::read_dir(&path)? {
            let Ok(e) = e else { continue };
            let name = e.file_name().to_string_lossy().into_owned();
            out.push(intern(&join(&path, &name), false));
        }
        Ok(out)
    }

    pub fn lookup(&self, dir: Id, name: &str) -> Result<Id, Error> {
        let p = join(&self.path(dir), name);
        fs::symlink_metadata(&p)?;
        Ok(intern(&p, false))
    }

    pub fn resolve(&self, cwd: Id, path: &str) -> Result<Id, Error> {
        let p = join(&self.path(cwd), path);
        fs::metadata(&p)?;
        Ok(intern(&p, true))
    }

    pub fn resolve_link(&self, cwd: Id, path: &str) -> Result<Id, Error> {
        let p = join(&self.path(cwd), path);
        fs::symlink_metadata(&p)?;
        Ok(intern(&p, false))
    }

    pub fn readlink(&self, id: Id) -> Result<String, Error> {
        Ok(fs::read_link(self.path(id))?.to_string_lossy().into_owned())
    }

    pub fn symlink(&self, parent: Id, name: &str, target: &str, _uid: u32, _gid: u32) -> Result<Id, Error> {
        let p = join(&self.path(parent), name);
        std::os::unix::fs::symlink(target, &p)?;
        Ok(intern(&p, false))
    }

    pub fn create(&self, parent: Id, name: &str, dir: bool, _uid: u32, _gid: u32) -> Result<Id, Error> {
        let p = join(&self.path(parent), name);
        if dir {
            fs::create_dir(&p)?;
        } else {
            fs::OpenOptions::new().write(true).create_new(true).open(&p)?;
        }
        Ok(intern(&p, false))
    }

    pub fn mkdir_all(&self, path: &str, _uid: u32, _gid: u32) -> Result<Id, Error> {
        fs::create_dir_all(path)?;
        Ok(intern(path, true))
    }

    pub fn read(&self, id: Id) -> Result<Vec<u8>, Error> {
        Ok(fs::read(self.path(id))?)
    }

    pub fn read_at(&self, id: Id, offset: u64, buf: &mut [u8]) -> Result<usize, Error> {
        let mut f = fs::File::open(self.path(id))?;
        f.seek(SeekFrom::Start(offset))?;
        let mut got = 0;
        while got < buf.len() {
            let n = f.read(&mut buf[got..])?;
            if n == 0 {
                break;
            }
            got += n;
        }
        Ok(got)
    }

    pub fn write(&self, id: Id, data: &[u8], append: bool) -> Result<(), Error> {
        let mut f = fs::OpenOptions::new().write(true).append(append).truncate(!append).open(self.path(id))?;
        f.write_all(data)?;
        Ok(())
    }

    pub fn write_at(&self, id: Id, offset: u64, data: &[u8]) -> Result<(), Error> {
        let mut f = fs::OpenOptions::new().write(true).open(self.path(id))?;
        f.seek(SeekFrom::Start(offset))?;
        f.write_all(data)?;
        Ok(())
    }

    pub fn flush(&self, _id: Id) -> Result<(), Error> {
        Ok(())
    }

    pub fn truncate(&self, id: Id, len: u64) -> Result<(), Error> {
        fs::OpenOptions::new().write(true).open(self.path(id))?.set_len(len)?;
        Ok(())
    }

    pub fn set_mode(&self, id: Id, mode: u16) -> Result<(), Error> {
        fs::set_permissions(self.path(id), fs::Permissions::from_mode(mode as u32))?;
        Ok(())
    }

    pub fn is_ancestor(&self, ancestor: Id, id: Id) -> bool {
        let (a, b) = (self.path(ancestor), self.path(id));
        a == b || a == "/" || b.starts_with(&format!("{a}/"))
    }

    pub fn remove(&self, id: Id, recursive: bool) -> Result<(), Error> {
        let p = self.path(id);
        let md = fs::symlink_metadata(&p)?;
        if md.is_dir() {
            if recursive { fs::remove_dir_all(&p)? } else { fs::remove_dir(&p)? }
        } else {
            fs::remove_file(&p)?;
        }
        Ok(())
    }

    pub fn rename(&self, id: Id, parent: Id, name: &str) -> Result<(), Error> {
        fs::rename(self.path(id), join(&self.path(parent), name))?;
        Ok(())
    }

    pub fn usage(&self) -> (usize, usize, usize, usize) {
        let v: Vec<usize> = ctl("files usage").split_whitespace().filter_map(|n| n.parse().ok()).collect();
        (v.first().copied().unwrap_or(0), v.get(1).copied().unwrap_or(0), v.get(2).copied().unwrap_or(0), v.get(3).copied().unwrap_or(0))
    }

    pub fn volumes(&self) -> Vec<Volume> {
        ctl("files volumes")
            .lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                (f.len() >= 11).then(|| Volume {
                    id: intern(f[0], true),
                    path: f[0].to_string(),
                    name: f[1].to_string(),
                    kind: f[2].to_string(),
                    device: f[4].to_string(),
                    total: f[5].parse().unwrap_or(0),
                    free: f[6].parse().unwrap_or(0),
                    read_only: f[7] == "1",
                    system: f[8] == "1",
                    health: (!f[9].is_empty()).then(|| f[9].to_string()),
                    checked: (!f[10].is_empty()).then(|| f[10].to_string()),
                })
            })
            .collect()
    }

    pub fn volume_of(&self, id: Id) -> Option<Id> {
        let p = self.path(id);
        self.volumes().into_iter().filter(|v| p == v.path || v.path == "/" || p.starts_with(&format!("{}/", v.path))).max_by_key(|v| v.path.len()).map(|v| v.id)
    }

    pub fn eject(&self, id: Id) -> Result<String, Error> {
        let r = ctl(&format!("files eject {}", self.path(id)));
        match r.split_once('\t') {
            Some(("ok", msg)) => Ok(msg.to_string()),
            Some((_, e)) => Err(Error::named(e.trim())),
            None => Err(Error::Io),
        }
    }

    pub fn first_aid(&self, id: Id) -> Result<String, String> {
        let r = ctl(&format!("files firstaid {}", self.path(id)));
        match r.split_once('\t') {
            Some(("ok", report)) => Ok(report.to_string()),
            Some((_, e)) => Err(e.to_string()),
            None => Err(String::from("the disk could not be checked")),
        }
    }
}
