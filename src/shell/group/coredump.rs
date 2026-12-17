use alloc::format;
use alloc::vec::Vec;

use super::trace::{fpregs, prstatus};
use super::{siginfo, Group, Info, SI_KERNEL};
use crate::task::{Kept, Region};
use crate::{println, vfs};

const CORE_SIGNALS: [i32; 10] = [3, 4, 5, 6, 7, 8, 11, 24, 25, 31];
const NT_PRSTATUS: u32 = 1;
#[cfg(target_arch = "aarch64")]
const NT_FPREGSET: u32 = 2;
#[cfg(target_arch = "x86_64")]
const NT_PRFPREG: u32 = 0x100;
#[cfg(target_arch = "aarch64")]
const NT_FPNOTE: u32 = NT_FPREGSET;
#[cfg(target_arch = "x86_64")]
const NT_FPNOTE: u32 = NT_PRFPREG;
const NT_PRPSINFO: u32 = 3;
const NT_AUXV: u32 = 6;
const NT_SIGINFO: u32 = 0x5349_4749;
const NT_FILE: u32 = 0x4649_4c45;
#[cfg(target_arch = "aarch64")]
const NT_ARM_TLS: u32 = 0x401;
const PAGE: u64 = 4096;
const PT_LOAD: u32 = 1;
const PT_NOTE: u32 = 4;
const EHDR: usize = 64;
const PHDR: usize = 56;
const ET_CORE: u16 = 4;
const EM_AARCH64: u16 = 183;
const EM_X86_64: u16 = 62;
/// e_machine of a core file this kernel writes, that is, of its own programs.
const EM_HOST: u16 = if cfg!(feature = "wyse") { EM_X86_64 } else { EM_AARCH64 };
// Offset and length of the register payload inside the NT_PRSTATUS note. Both
// arches place it at 112, matching elf_prstatus's pr_reg; the length is 272 on
// arm64 (31 GPR + SP + PC + SPSCR) and 216 on x86_64 (27-word
// user_regs_struct), with pr_fpvalid immediately after.
#[cfg(target_arch = "aarch64")]
const REG_OFF: usize = 112;
#[cfg(target_arch = "aarch64")]
const REG_LEN: usize = 272;
#[cfg(target_arch = "aarch64")]
const PRSTATUS: usize = 392;
#[cfg(target_arch = "x86_64")]
const REG_OFF: usize = 112;
#[cfg(target_arch = "x86_64")]
const REG_LEN: usize = 216;
#[cfg(target_arch = "x86_64")]
const PRSTATUS: usize = 336;
const PRPSINFO: usize = 136;
const CORE_DUMPED: i32 = 0x80;
const FILTER: u64 = 0x33;
const ANON_PRIVATE: u64 = 1;
const ANON_SHARED: u64 = 2;
const MAPPED_PRIVATE: u64 = 4;
const MAPPED_SHARED: u64 = 8;
const ELF_HEADERS: u64 = 16;

struct Run {
    at: u64,
    len: u64,
    flags: u32,
    zero: bool,
}

fn pad(out: &mut Vec<u8>) {
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

fn note(out: &mut Vec<u8>, name: &str, kind: u32, desc: &[u8]) {
    out.extend_from_slice(&(name.len() as u32 + 1).to_le_bytes());
    out.extend_from_slice(&(desc.len() as u32).to_le_bytes());
    out.extend_from_slice(&kind.to_le_bytes());
    out.extend_from_slice(name.as_bytes());
    out.push(0);
    pad(out);
    out.extend_from_slice(desc);
    pad(out);
}

fn kept(r: &Region) -> u64 {
    let whole = r.end - r.start;
    let wanted = |bit: u64| if FILTER & bit != 0 { whole } else { 0 };
    match r.kept {
        _ if r.prot == 0 => 0,
        Kept::Private => wanted(ANON_PRIVATE),
        Kept::Shared => wanted(ANON_SHARED),
        Kept::FileShared => wanted(MAPPED_SHARED),
        Kept::Text(_) if FILTER & MAPPED_PRIVATE != 0 => whole,
        Kept::Text(header) => if header && FILTER & ELF_HEADERS != 0 { PAGE.min(whole) } else { 0 },
    }
}

fn file_note(regions: &[Region]) -> Vec<u8> {
    let named: Vec<&Region> = regions.iter().filter(|r| !r.name.is_empty()).collect();
    let mut f = Vec::new();
    f.extend_from_slice(&(named.len() as u64).to_le_bytes());
    f.extend_from_slice(&PAGE.to_le_bytes());
    for r in &named {
        for v in [r.start, r.end, r.offset / PAGE] {
            f.extend_from_slice(&v.to_le_bytes());
        }
    }
    for r in &named {
        f.extend_from_slice(r.name.as_bytes());
        f.push(0);
    }
    f
}

fn text(field: &mut [u8], s: &str) {
    let n = s.len().min(field.len() - 1);
    field[..n].copy_from_slice(&s.as_bytes()[..n]);
}

impl Group {
    pub(super) fn dump_core(&mut self, i: usize, status: i32) -> i32 {
        let sig = status & 0x7f;
        if !CORE_SIGNALS.contains(&sig) || status & 0xff00 != 0 {
            return status;
        }
        let m = &self.members[i];
        let (limit, tgid) = (m.debug.core_limit, m.tgid);
        if limit == 0 || !m.debug.dumpable {
            return status;
        }
        let mut threads: Vec<usize> = Vec::new();
        if m.task.is_some() {
            threads.push(i);
        }
        threads.extend((0..self.members.len()).filter(|&k| k != i && self.members[k].tgid == tgid && self.members[k].task.is_some()));
        let Some(&first) = threads.first() else { return status };
        let (uid, gid) = match &self.members[first].table {
            Some(t) => {
                let t = t.borrow();
                (t.uid(), t.gid())
            }
            None => (0, 0),
        };
        let name = self.members[first].name.clone();
        let Some(data) = self.core_image(&threads, sig as u32, limit) else {
            println!("{name}: core dump skipped, it would be over the core size limit");
            return status;
        };
        let file = format!("core.{tgid}");
        let saved = vfs::with(|fs| {
            let dir = match fs.resolve(vfs::ROOT, "/cores") {
                Ok(d) => d,
                Err(_) => {
                    let d = fs.create(vfs::ROOT, "cores", true, 0, 0)?;
                    fs.set_mode(d, 0o1777)?;
                    d
                }
            };
            if let Ok(old) = fs.lookup(dir, &file) {
                fs.remove(old, false)?;
            }
            let id = fs.create(dir, &file, false, uid, gid)?;
            fs.set_mode(id, 0o600)?;
            fs.write(id, &data, false)
        });
        match saved {
            Some(Ok(())) => {
                println!("{name}: core dumped to /cores/{file}");
                status | CORE_DUMPED
            }
            _ => {
                println!("{name}: could not write /cores/{file}");
                status
            }
        }
    }

    fn core_image(&mut self, threads: &[usize], sig: u32, limit: u64) -> Option<Vec<u8>> {
        let mut notes = Vec::new();
        for (n, &k) in threads.iter().enumerate() {
            let m = &mut self.members[k];
            let (pending, mask) = (m.pending, u64::from_le_bytes(m.state.sigmask));
            let (pid, ppid, pgid, sid, nice) = (m.pid, m.ppid, m.pgid, m.sid, m.state.nice);
            let (uid, gid) = m.table.as_ref().map_or((0, 0), |t| {
                let t = t.borrow();
                (t.uid(), t.gid())
            });
            let name = m.name.clone();
            let task = m.task.as_mut().unwrap();
            // `Regs` is `Copy` on x86_64 but only `Clone` on aarch64.
            #[allow(clippy::clone_on_copy)]
            let regs = task.regs().clone();
            let mut d = alloc::vec![0u8; PRSTATUS];
            d[0..4].copy_from_slice(&(sig as i32).to_le_bytes());
            d[12..14].copy_from_slice(&(sig as u16).to_le_bytes());
            d[16..24].copy_from_slice(&pending.to_le_bytes());
            d[24..32].copy_from_slice(&mask.to_le_bytes());
            for (j, v) in [pid, ppid, pgid, sid].iter().enumerate() {
                d[32 + j * 4..36 + j * 4].copy_from_slice(&v.to_le_bytes());
            }
            d[REG_OFF..REG_OFF + REG_LEN].copy_from_slice(&prstatus(&regs));
            d[REG_OFF + REG_LEN..REG_OFF + REG_LEN + 4].copy_from_slice(&1u32.to_le_bytes());
            note(&mut notes, "CORE", NT_PRSTATUS, &d);
            if n == 0 {
                let mut p = alloc::vec![0u8; PRPSINFO];
                p[1] = b'R';
                p[3] = nice as i8 as u8;
                for (j, v) in [uid, gid, pid, ppid, pgid, sid].iter().enumerate() {
                    p[16 + j * 4..20 + j * 4].copy_from_slice(&v.to_le_bytes());
                }
                text(&mut p[40..56], &name);
                text(&mut p[56..136], &name);
                note(&mut notes, "CORE", NT_PRPSINFO, &p);
                let addr = if matches!(sig, 4 | 7 | 8 | 11) { regs.far } else { regs.pc };
                note(&mut notes, "CORE", NT_SIGINFO, &siginfo(sig, &Info { code: SI_KERNEL, addr, ..Info::default() }));
                note(&mut notes, "CORE", NT_AUXV, &task.auxv());
                note(&mut notes, "CORE", NT_FILE, &file_note(&task.regions()));
            }
            note(&mut notes, "CORE", NT_FPNOTE, &fpregs(&regs));
            #[cfg(target_arch = "aarch64")]
            note(&mut notes, "LINUX", NT_ARM_TLS, &task.tls().to_le_bytes());
        }
        let task = self.members[threads[0]].task.as_ref().unwrap();
        let mut runs: Vec<Run> = Vec::new();
        let mut page = alloc::vec![0u8; PAGE as usize];
        for r in task.regions() {
            let flags = (if r.prot & 1 != 0 { 4 } else { 0 }) | (if r.prot & 2 != 0 { 2 } else { 0 }) | (if r.prot & 4 != 0 { 1 } else { 0 });
            let keep = r.start + kept(&r);
            let mut at = r.start;
            while at < r.end {
                let zero = at >= keep || !task.dump_page(at, &mut page);
                match runs.last_mut() {
                    Some(r) if r.at + r.len == at && r.flags == flags && r.zero == zero => r.len += PAGE,
                    _ => runs.push(Run { at, len: PAGE, flags, zero }),
                }
                at += PAGE;
            }
        }
        let phnum = 1 + runs.len();
        let notes_at = EHDR + PHDR * phnum;
        let data_at = (notes_at + notes.len()).next_multiple_of(PAGE as usize);
        let body: u64 = runs.iter().filter(|r| !r.zero).map(|r| r.len).sum();
        let total = data_at as u64 + body;
        if total > limit {
            return None;
        }
        let mut out: Vec<u8> = Vec::new();
        out.try_reserve_exact(total as usize).ok()?;
        out.extend_from_slice(&[0x7f, b'E', b'L', b'F', 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        out.extend_from_slice(&ET_CORE.to_le_bytes());
        out.extend_from_slice(&EM_HOST.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&(EHDR as u64).to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        for v in [EHDR as u16, PHDR as u16, phnum.min(0xffff) as u16, 64, 0, 0] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        let phdr = |out: &mut Vec<u8>, kind: u32, flags: u32, offset: u64, at: u64, filesz: u64, memsz: u64, align: u64| {
            out.extend_from_slice(&kind.to_le_bytes());
            out.extend_from_slice(&flags.to_le_bytes());
            for v in [offset, at, 0, filesz, memsz, align] {
                out.extend_from_slice(&v.to_le_bytes());
            }
        };
        phdr(&mut out, PT_NOTE, 4, notes_at as u64, 0, notes.len() as u64, 0, 4);
        let mut offset = data_at as u64;
        for r in runs.iter() {
            let filesz = if r.zero { 0 } else { r.len };
            phdr(&mut out, PT_LOAD, r.flags, offset, r.at, filesz, r.len, PAGE);
            offset += filesz;
        }
        out.extend_from_slice(&notes);
        out.resize(data_at, 0);
        for r in runs.iter().filter(|r| !r.zero) {
            for at in (r.at..r.at + r.len).step_by(PAGE as usize) {
                task.dump_page(at, &mut page);
                out.extend_from_slice(&page);
            }
        }
        Some(out)
    }
}
