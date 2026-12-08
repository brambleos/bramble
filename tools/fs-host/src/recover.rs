use std::collections::BTreeMap;
use std::path::Path;

use crate::fs::{Error, FileSystem};
use crate::img;
use crate::suites::mount_image;
use crate::util::{Item, Rng, Tree, fs_tree, resolve, split};

#[derive(Default)]
pub struct Stats {
    pub clean: usize,
    pub fixed: usize,
    pub problems: BTreeMap<String, usize>,
    pub steps: u64,
    pub max_us: u64,
    pub reclaimed: u64,
    pub fscks: usize,
    pub interleaved: usize,
    pub restarts: usize,
}

pub fn fsck_free(out: &str) -> Option<u64> {
    let i = out.find(" clusters)")?;
    let s = &out[..i];
    let j = s.rfind('(')?;
    s[j + 1..].trim().parse().ok()
}

pub fn run_check(f: &mut dyn FileSystem, budget: u64, st: &mut Stats) -> Result<(), String> {
    for _ in 0..2_000_000 {
        let t0 = std::time::Instant::now();
        let more = f.background(budget);
        let us = t0.elapsed().as_micros() as u64;
        st.max_us = st.max_us.max(us);
        st.steps += 1;
        if !more {
            return Ok(());
        }
    }
    Err("check never finished".into())
}

fn problem_key(p: &str) -> String {
    p.split(':').next().unwrap_or(p).to_string()
}

pub fn after_cut(data: Vec<u8>, bs: usize, exfat: bool, judge: &dyn Fn(&Tree) -> Result<(), String>, path: &Path, st: &mut Stats, fsck: bool) -> Result<(), String> {
    let (mem, mut f) = mount_image(data.clone(), bs, true)?;
    let h0 = f.health();
    if h0.is_none() {
        st.clean += 1;
        return Ok(());
    }
    let (_, free0) = f.usage().map_err(|e| format!("usage {e:?}"))?;
    run_check(&mut *f, 200, st)?;
    match f.health() {
        None => {
            st.fixed += 1;
            let (_, free1) = f.usage().map_err(|e| format!("usage {e:?}"))?;
            st.reclaimed += free1.saturating_sub(free0);
            let got = fs_tree(&mut *f).map_err(|e| format!("walk after check {e:?}"))?;
            judge(&got)?;
            let root = f.root();
            let ino = f.create(root, "after check.txt", false).map_err(|e| format!("create after check {e:?}"))?;
            f.sync().map_err(|e| format!("sync {e:?}"))?;
            let (_, free1) = f.usage().map_err(|e| format!("usage {e:?}"))?;
            f.write(ino, 0, &[7u8; 5000]).map_err(|e| format!("write after check {e:?}"))?;
            f.sync().map_err(|e| format!("sync {e:?}"))?;
            f.remove(root, "after check.txt").map_err(|e| format!("remove after check {e:?}"))?;
            f.sync().map_err(|e| format!("sync {e:?}"))?;
            let (_, free2) = f.usage().map_err(|e| format!("usage {e:?}"))?;
            if free2 != free1 {
                return Err(format!("remove after check did not free: {free1} -> {free2}"));
            }
            drop(f);
            if fsck {
                st.fscks += 1;
                std::fs::write(path, mem.data()).unwrap();
                img::fsck(path, exfat).map_err(|e| format!("fsck after check: {e}"))?;
                if !exfat {
                    let (_, out) = crate::util::sh("fsck_msdos", &["-n", path.to_str().unwrap()]);
                    let (_, f2) = mount_image(mem.data(), bs, false)?;
                    let mut f2 = f2;
                    let (_, free) = f2.usage().map_err(|e| format!("{e:?}"))?;
                    let cs = cluster_size(&mem.data());
                    if fsck_free(&out) != Some(free / cs) {
                        return Err(format!("free {} clusters, fsck says {:?}", free / cs, fsck_free(&out)));
                    }
                }
            }
            Ok(())
        }
        Some(p) => {
            *st.problems.entry(problem_key(&p)).or_default() += 1;
            drop(f);
            if mem.data() != data {
                return Err(format!("check wrote to a volume it gave up on ({p})"));
            }
            let (_, mut f) = mount_image(data, bs, true)?;
            let root = f.root();
            let ino = f.create(root, "still usable.txt", false).map_err(|e| format!("create on problem volume {e:?}"))?;
            f.write(ino, 0, b"yes").map_err(|e| format!("write on problem volume {e:?}"))?;
            f.sync().map_err(|e| format!("{e:?}"))?;
            Ok(())
        }
    }
}

fn cluster_size(d: &[u8]) -> u64 {
    let mut o = 0usize;
    if d[510] == 0x55 && d[511] == 0xAA && d[0] != 0xEB && d[0] != 0xE9 {
        o = u32::from_le_bytes([d[454], d[455], d[456], d[457]]) as usize * 512;
    }
    u16::from_le_bytes([d[o + 11], d[o + 12]]) as u64 * d[o + 13] as u64
}

pub fn interleaved(data: Vec<u8>, bs: usize, exfat: bool, seed: u64, path: &Path, st: &mut Stats) -> Result<(), String> {
    let (mem, mut f) = mount_image(data, bs, true)?;
    if f.health().is_none() {
        return Ok(());
    }
    let e = |x: Error| format!("{x:?}");
    let mut model = fs_tree(&mut *f).map_err(|x| format!("walk {x:?}"))?;
    let mut rng = Rng(seed);
    let mut n = 0;
    let mut renamed = false;
    for i in 0..100_000 {
        let more = f.background(50);
        st.steps += 1;
        if i % 3 == 0 || !more {
            let files: Vec<String> = model.iter().filter(|(_, v)| matches!(v, Item::File(_))).map(|(k, _)| k.clone()).collect();
            let dirs: Vec<String> = std::iter::once(String::new()).chain(model.iter().filter(|(_, v)| matches!(v, Item::Dir)).map(|(k, _)| k.clone())).collect();
            match rng.below(7) {
                0 | 1 => {
                    let d = &dirs[rng.below(dirs.len() as u64) as usize];
                    let name = format!("during check {n}.bin");
                    n += 1;
                    let p = if d.is_empty() { name.clone() } else { format!("{d}/{name}") };
                    let dir = resolve(&mut *f, d).map_err(e)?;
                    let ino = f.create(dir, &name, false).map_err(e)?;
                    let k = rng.below(40_000) as usize;
                    let data = rng.bytes(k);
                    if !data.is_empty() {
                        f.write(ino, 0, &data).map_err(e)?;
                    }
                    model.insert(p, Item::File(data));
                }
                2 if !files.is_empty() => {
                    let p = files[rng.below(files.len() as u64) as usize].clone();
                    let ino = resolve(&mut *f, &p).map_err(e)?;
                    let k = rng.below(20_000) as usize + 1;
                    let add = rng.bytes(k);
                    if let Some(Item::File(v)) = model.get_mut(&p) {
                        f.write(ino, v.len() as u64, &add).map_err(e)?;
                        v.extend_from_slice(&add);
                    }
                }
                3 if !files.is_empty() => {
                    let p = files[rng.below(files.len() as u64) as usize].clone();
                    let ino = resolve(&mut *f, &p).map_err(e)?;
                    if let Some(Item::File(v)) = model.get_mut(&p) {
                        let k = rng.below(v.len() as u64 + 1) as usize;
                        f.truncate(ino, k as u64).map_err(e)?;
                        v.truncate(k);
                    }
                }
                4 if !files.is_empty() => {
                    let p = files[rng.below(files.len() as u64) as usize].clone();
                    let (d, name) = split(&p);
                    let dir = resolve(&mut *f, d).map_err(e)?;
                    f.remove(dir, name).map_err(e)?;
                    model.remove(&p);
                }
                5 if !renamed && !files.is_empty() => {
                    renamed = true;
                    let p = files[rng.below(files.len() as u64) as usize].clone();
                    let (d, name) = split(&p);
                    let dir = resolve(&mut *f, d).map_err(e)?;
                    let root = f.root();
                    let to = format!("moved during check {n}");
                    n += 1;
                    f.rename(dir, name, root, &to).map_err(e)?;
                    let v = model.remove(&p).unwrap();
                    model.insert(to, v);
                    st.restarts += 1;
                }
                _ => {
                    let d = &dirs[rng.below(dirs.len() as u64) as usize];
                    let name = format!("dir during check {n}");
                    n += 1;
                    let p = if d.is_empty() { name.clone() } else { format!("{d}/{name}") };
                    let dir = resolve(&mut *f, d).map_err(e)?;
                    f.create(dir, &name, true).map_err(e)?;
                    model.insert(p, Item::Dir);
                }
            }
            f.sync().map_err(e)?;
        }
        if !more {
            break;
        }
    }
    let health = f.health();
    let fixed = health.is_none();
    let alias = health.as_deref().is_some_and(|h| h.starts_with("cross-linked") || h.starts_with("damaged folder"));
    let got = fs_tree(&mut *f).map_err(|x| format!("walk {x:?}"))?;
    if !alias {
        crate::util::diff(&model, &got)?;
    }
    drop(f);
    st.interleaved += 1;
    if fixed {
        std::fs::write(path, mem.data()).unwrap();
        img::fsck(path, exfat).map_err(|x| format!("fsck after interleaved check: {x}"))?;
        st.fscks += 1;
        let (_, mut f) = mount_image(mem.data(), bs, false)?;
        let got = fs_tree(&mut *f).map_err(|x| format!("remount walk {x:?}"))?;
        crate::util::diff(&model, &got)?;
    }
    Ok(())
}
