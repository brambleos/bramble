use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::super::check::Marks;
use super::super::fat::{le16, le32};
use super::dir::{has_tail, parse};
use super::{BG_BLOCK_UNINIT, BG_INODE_UNINIT, Ext4, FL_EXTENTS, FL_INDEX, FL_INLINE, IN_FILETYPE, ROOT, S_IFLNK, S_IFMT, S_IFREG, crc32c};

const MAX_BLOCKS: u64 = 1 << 26;
const MAX_INODES: u64 = 1 << 22;
const RESIZE_INO: u64 = 7;
const COMPAT_ORPHAN_FILE: u32 = 0x1000;

struct Report {
    problems: Vec<String>,
    count: usize,
}

impl Report {
    fn add(&mut self, p: String) {
        self.count += 1;
        if self.problems.len() < 6 {
            self.problems.push(p);
        }
    }
}

pub(super) fn check(fs: &mut Ext4) -> Result<String, String> {
    if fs.total > MAX_BLOCKS || fs.inodes > MAX_INODES {
        return Err(String::from("the volume is too large to check here; use e2fsck"));
    }
    let mut r = Report { problems: Vec::new(), count: 0 };
    let mut used = Marks::new(fs.total as u32);
    let itb = (fs.ipg * fs.isz as u64).div_ceil(fs.bsu);
    let io = |e: super::Error| format!("the check could not read the disk ({})", e.text());
    for b in 0..fs.first_data {
        used.set(b as u32);
    }
    for g in 0..fs.groups {
        let gs = fs.group_first(g);
        for b in gs..gs + fs.super_span(g) {
            used.set(b as u32);
        }
        let (gb, o) = fs.gd_loc(g);
        let dsz = fs.dsz;
        let raw = fs.get(gb).map_err(io)?[o..o + dsz].to_vec();
        if (fs.csum || fs.gdt_csum) && le16(&raw, 0x1E) != fs.gd_csum(g, &raw) {
            r.add(format!("the checksum of block group {g} is wrong"));
        }
        let d = fs.gd(g).map_err(io)?;
        for (b, n) in [(d.block_bitmap, 1), (d.inode_bitmap, 1), (d.inode_table, itb)] {
            if b < fs.first_data || b + n > fs.total {
                r.add(format!("block group {g} points outside the volume"));
                continue;
            }
            for x in b..b + n {
                if used.set(x as u32) && x >= fs.first_data + fs.super_span(0) {
                    r.add(format!("block {x} holds metadata of two block groups"));
                }
            }
        }
        if fs.csum {
            for (on, b, len, lo, hi, flag) in [(true, d.block_bitmap, fs.bpg as usize / 8, 0x18, 0x38, BG_BLOCK_UNINIT), (false, d.inode_bitmap, fs.ipg as usize / 8, 0x1A, 0x3A, BG_INODE_UNINIT)] {
                if d.flags & flag != 0 || b >= fs.total {
                    continue;
                }
                let c = crc32c(fs.seed, &fs.get(b).map_err(io)?[..len]);
                let stored = le16(&raw, lo) as u32 | if fs.dsz >= 64 { (le16(&raw, hi) as u32) << 16 } else { 0 };
                let want = if fs.dsz >= 64 { c } else { c & 0xFFFF };
                if stored != want {
                    r.add(format!("the {} bitmap checksum of block group {g} is wrong", if on { "block" } else { "inode" }));
                }
            }
        }
    }
    let mut links = vec![0u16; fs.inodes as usize + 1];
    let mut in_use = Marks::new(fs.inodes as u32 + 1);
    let mut dirs: Vec<u64> = Vec::new();
    let mut files = 0u64;
    let mut seen_xattr: Vec<u64> = Vec::new();
    for g in 0..fs.groups {
        let d = fs.gd(g).map_err(io)?;
        if d.flags & BG_INODE_UNINIT != 0 && (fs.csum || fs.gdt_csum) {
            continue;
        }
        let ipg = fs.ipg as usize;
        let bm = fs.get(d.inode_bitmap).map_err(io)?[..ipg.div_ceil(8)].to_vec();
        for idx in 0..fs.ipg as usize {
            if bm[idx / 8] & (1 << (idx % 8)) == 0 {
                continue;
            }
            let ino = g * fs.ipg + idx as u64 + 1;
            if ino > fs.inodes {
                break;
            }
            in_use.set(ino as u32);
            let n = fs.inode_raw(ino).map_err(io)?;
            if ino < fs.first_ino && ino != ROOT && n.mode() == 0 {
                continue;
            }
            if fs.csum {
                let (c, hi) = fs.inode_csum(ino, &n.raw);
                let stored = le16(&n.raw, 0x7C) as u32 | if hi { (le16(&n.raw, 0x82) as u32) << 16 } else { 0 };
                if stored != if hi { c } else { c & 0xFFFF } {
                    r.add(format!("the checksum of inode {ino} is wrong"));
                    continue;
                }
            }
            if n.links() == 0 && ino >= fs.first_ino && !fs.kept.contains(&ino) {
                r.add(format!("inode {ino} is in use but has no links"));
                continue;
            }
            if ino == RESIZE_INO {
                let dind = le32(n.iblock(), 13 * 4) as u64;
                if dind != 0 && dind < fs.total {
                    used.set(dind as u32);
                }
                continue;
            }
            let kind = n.mode() & S_IFMT;
            if n.is_dir() {
                dirs.push(ino);
            } else if kind == S_IFREG || kind == S_IFLNK {
                files += 1;
            }
            let mut count = 0u64;
            if !n.fast_link() && n.flags() & FL_INLINE == 0 {
                let mut runs: Vec<(u64, u64)> = Vec::new();
                let mut meta: Vec<u64> = Vec::new();
                if n.flags() & FL_EXTENTS != 0 {
                    match fs.ext_load(ino, &n) {
                        Ok((ext, leaves, idx)) => {
                            runs.extend(ext.iter().map(|e| (e.pblk, e.len)));
                            meta.extend(leaves);
                            meta.extend(idx);
                            if let Some(e) = ext.last()
                                && !n.is_dir()
                                && (e.lblk + e.len) * fs.bsu > n.size().div_ceil(fs.bsu) * fs.bsu
                                && !e.unwritten
                            {
                                r.add(format!("inode {ino} has blocks past its end"));
                            }
                        }
                        Err(_) => {
                            r.add(format!("the extent tree of inode {ino} is damaged"));
                            continue;
                        }
                    }
                } else {
                    let mut data = Vec::new();
                    if fs.ind_all(&n, &mut data, &mut meta).is_err() {
                        r.add(format!("the block map of inode {ino} is damaged"));
                        continue;
                    }
                    runs.extend(data.into_iter().map(|b| (b, 1)));
                }
                for (b, len) in runs.into_iter().chain(meta.into_iter().map(|b| (b, 1))) {
                    if b < fs.first_data || b.saturating_add(len) > fs.total {
                        r.add(format!("inode {ino} points outside the volume"));
                        continue;
                    }
                    for x in b..b + len {
                        if used.set(x as u32) {
                            r.add(format!("block {x} is used twice (inode {ino})"));
                        }
                    }
                    count += len;
                }
            }
            let acl = n.acl();
            if acl != 0 {
                if acl >= fs.total {
                    r.add(format!("inode {ino} has an attribute block outside the volume"));
                } else if !seen_xattr.contains(&acl) {
                    seen_xattr.push(acl);
                    if used.set(acl as u32) {
                        r.add(format!("block {acl} is used twice (attributes of inode {ino})"));
                    }
                }
                count += 1;
            }
            let unit = if n.flags() & super::FL_HUGE != 0 { 1 } else { fs.bsu / 512 };
            if n.sectors(fs.huge()) != count * unit {
                r.add(format!("inode {ino} counts {} blocks but uses {count}", n.sectors(fs.huge()) / unit));
            }
        }
    }
    let ft = fs.incompat & IN_FILETYPE != 0;
    let bs = fs.bs;
    for &dir in &dirs {
        let n = fs.inode_raw(dir).map_err(io)?;
        let seed = fs.iseed(dir, n.generation());
        if n.flags() & FL_INLINE != 0 {
            match fs.entries(dir, &n) {
                Ok(list) => {
                    for (name, ino, _) in list {
                        if name == b"." {
                            continue;
                        }
                        count_link(&mut r, &mut links, &in_use, dir, ino);
                    }
                    links[dir as usize] = links[dir as usize].saturating_add(1);
                }
                Err(_) => r.add(format!("folder {dir} is damaged")),
            }
            continue;
        }
        let indexed = n.flags() & FL_INDEX != 0;
        let mut dot = false;
        let mut dotdot = false;
        for l in 0..n.size() / fs.bsu {
            let p = match fs.lookup_blk(dir, &n, l) {
                Ok(super::map::Run::Data(p, _)) => p,
                Ok(_) => continue,
                Err(_) => {
                    r.add(format!("folder {dir} cannot be mapped"));
                    break;
                }
            };
            let blk = fs.get(p).map_err(io)?.to_vec();
            let tailed = has_tail(&blk, bs);
            if fs.csum && tailed && le32(&blk, bs - 4) != crc32c(seed, &blk[..bs - 12]) {
                r.add(format!("the checksum of block {l} of folder {dir} is wrong"));
            }
            if fs.csum && !tailed && !indexed {
                r.add(format!("block {l} of folder {dir} has no checksum"));
            }
            let Some(ents) = parse(&blk, bs, ft) else {
                r.add(format!("block {l} of folder {dir} is damaged"));
                continue;
            };
            for e in ents.iter().filter(|e| e.ino != 0) {
                let name = &blk[e.off + 8..e.off + 8 + e.nlen];
                let ino = e.ino as u64;
                if name == b"." {
                    dot = true;
                    if ino != dir {
                        r.add(format!("'.' in folder {dir} points elsewhere"));
                    }
                    links[dir as usize] = links[dir as usize].saturating_add(1);
                    continue;
                }
                if name == b".." {
                    dotdot = true;
                }
                if ft && e.ft == 0 {
                    r.add(format!("an entry in folder {dir} has no type"));
                }
                count_link(&mut r, &mut links, &in_use, dir, ino);
            }
        }
        if !dot || !dotdot {
            r.add(format!("folder {dir} lacks '.' or '..'"));
        }
    }
    let orphan = if fs.compat & COMPAT_ORPHAN_FILE != 0 { fs.s32(0x280) as u64 } else { 0 };
    for g in 0..fs.groups {
        let d = fs.gd(g).map_err(io)?;
        if d.flags & BG_INODE_UNINIT != 0 && (fs.csum || fs.gdt_csum) {
            continue;
        }
        for idx in 0..fs.ipg {
            let ino = g * fs.ipg + idx + 1;
            if ino > fs.inodes || !in_use.get(ino as u32) || ino < fs.first_ino && ino != ROOT || ino == orphan {
                continue;
            }
            let Ok(n) = fs.inode_raw(ino) else { continue };
            if n.links() == 0 {
                continue;
            }
            let got = links[ino as usize] as u32;
            let dir_ok = n.is_dir() && n.links() == 1 && got >= 2;
            if got == 0 {
                r.add(format!("inode {ino} is in no folder"));
            } else if got != n.links() && !dir_ok {
                r.add(format!("inode {ino} has link count {} but {got} links", n.links()));
            }
        }
    }
    let mut free_total = 0u64;
    for g in 0..fs.groups {
        let d = fs.gd(g).map_err(io)?;
        let gs = fs.group_first(g);
        let len = fs.group_len(g);
        let disk: Vec<u8> = if d.flags & BG_BLOCK_UNINIT != 0 && (fs.csum || fs.gdt_csum) {
            Vec::new()
        } else {
            fs.get(d.block_bitmap).map_err(io)?.to_vec()
        };
        let mut lost = 0;
        let mut leaked = 0;
        let mut free = 0u64;
        for i in 0..len {
            let mine = used.get((gs + i) as u32);
            let theirs = if disk.is_empty() { mine } else { disk[i as usize / 8] & (1 << (i % 8)) != 0 };
            if !theirs {
                free += 1;
            }
            match (mine, theirs) {
                (true, false) => lost += 1,
                (false, true) => leaked += 1,
                _ => {}
            }
        }
        if lost > 0 {
            r.add(format!("{lost} blocks in group {g} are in use but marked free"));
        }
        if leaked > 0 {
            r.add(format!("{leaked} blocks in group {g} are marked used but nothing uses them"));
        }
        if !disk.is_empty() && free != d.free_blocks as u64 {
            r.add(format!("block group {g} counts {} free blocks but has {free}", d.free_blocks));
        }
        free_total += free;
        if d.flags & BG_INODE_UNINIT == 0 || !(fs.csum || fs.gdt_csum) {
            let bm = fs.get(d.inode_bitmap).map_err(io)?.to_vec();
            let free_i = (0..fs.ipg as usize).filter(|&i| bm[i / 8] & (1 << (i % 8)) == 0).count();
            if free_i as u32 != d.free_inodes {
                r.add(format!("block group {g} counts {} free inodes but has {free_i}", d.free_inodes));
            }
        }
    }
    if r.count > 0 {
        let more = if r.count > r.problems.len() { format!(" and {} more", r.count - r.problems.len()) } else { String::new() };
        return Err(format!("{}{more}", r.problems.join("; ")));
    }
    Ok(format!("{files} files, {} folders, {} blocks free", dirs.len(), free_total))
}

fn count_link(r: &mut Report, links: &mut [u16], in_use: &Marks, dir: u64, ino: u64) {
    if ino as usize >= links.len() || !in_use.get(ino as u32) {
        r.add(format!("folder {dir} names inode {ino}, which is not in use"));
        return;
    }
    links[ino as usize] = links[ino as usize].saturating_add(1);
}
