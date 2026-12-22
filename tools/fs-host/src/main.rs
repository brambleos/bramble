#![allow(dead_code)]

extern crate alloc;

mod bfstest;
mod block;
mod ctx;
mod img;
mod parts;
mod dirty;
mod ext4test;
mod recover;
mod replace;
mod scen;
mod shim;
mod stress;
mod suites;
mod swapfiles;
mod util;
#[path = "../../../src/fs/mod.rs"]
mod fs;
#[path = "../../../src/saved.rs"]
mod saved;

pub use shim::{clock, note, timer};
// The kernel's own ramfs, compiled here against the shims below, so the
// chunked file data is tested as the code that ships and not as a copy.
#[path = "../../../src/ramfs.rs"]
mod ramfs;
// The storage as it was before the chunked file data, vendored so the
// ramfs suite can time the two against each other in one process.
#[path = "ramfs_base/mod.rs"]
mod ramfs_base;
#[path = "ramfsshim.rs"]
mod sync;
#[path = "ramfsvfs-shim.rs"]
mod vfs;
#[path = "ramfsheapshim.rs"]
mod heap;
#[path = "ramfsaccshim.rs"]
mod accounts;
#[path = "ramfssyshim.rs"]
mod sysusers;
mod ramfstest;

use std::path::PathBuf;

use suites::Report;
use util::{Rng, have};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let work = PathBuf::from(args.get(1).cloned().unwrap_or_else(|| "build/fs-test".into()));
    let what = args.get(2).cloned().unwrap_or_else(|| "all".into());
    let opt = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned();
    let only = opt("--only");
    let iters: u64 = opt("--iters").and_then(|v| v.parse().ok()).unwrap_or(20_000);
    let cuts: usize = opt("--cuts").and_then(|v| v.parse().ok()).unwrap_or(400);
    std::fs::create_dir_all(&work).unwrap();
    let work = work.canonicalize().unwrap();
    if what == "mkbfs" {
        let img = only.expect("mkbfs needs --only <image>");
        match bfstest::make(std::path::Path::new(&img), &opt("--label").unwrap_or_else(|| "Bramble".into())) {
            Ok(text) => {
                println!("mkbfs: {text}");
                return;
            }
            Err(e) => {
                println!("mkbfs FAIL: {e}");
                std::process::exit(1);
            }
        }
    }
    if !["newfs_msdos", "fsck_msdos", "hdiutil"].iter().all(|c| have(c)) {
        println!("fs-host needs macOS (newfs_msdos, fsck_msdos, hdiutil)");
        std::process::exit(1);
    }
    if what == "store" {
        let img = only.expect("store needs --only <image>");
        match bfstest::check_store(std::path::Path::new(&img)) {
            Ok(text) => {
                println!("store ok: {text}");
                return;
            }
            Err(e) => {
                println!("store FAIL: {e}");
                std::process::exit(1);
            }
        }
    }
    if what == "get" {
        // Extract one file from the store of a stick image to stdout:
        //   fs-host <work> get --only <stick.img> --name root/slog.bin
        let img = only.expect("get needs --only <stick.img>");
        let name = opt("--name").expect("get needs --name <path in store>");
        match bfstest::get_store_file(std::path::Path::new(&img), &name) {
            Ok(data) => {
                use std::io::Write;
                std::io::stdout().write_all(&data).ok();
                eprintln!("got {name}: {} bytes", data.len());
                return;
            }
            Err(e) => {
                eprintln!("get FAIL: {e}");
                std::process::exit(1);
            }
        }
    }
    let mut rep = Report::new();
    let all = what == "all";
    let mut rng = Rng(0xB4A3_B1E5_0000_0001);
    if all || what == "read" {
        println!("read: macOS-written images");
        suites::make_images(&work, &mut rng, &mut rep, false);
    }
    if what == "saved" {
        parts::saved_suite(&mut rep);
    }
    if all || what == "part" {
        println!("part: partition tables and odd layouts");
        parts::part_suite(&work, &mut rep);
        parts::fat_fragmented(&work, &mut rep);
        parts::cross_links(&work, &mut rep);
        parts::growing(&work, &mut rep);
        parts::saved_suite(&mut rep);
        if only.as_deref() != Some("quick") {
            parts::exfat_extra(&work, &mut rep);
        }
    }
    if all || what == "write" {
        println!("write: scenarios, each checked by fsck_msdos, a remount and macOS");
        let kinds = suites::make_images(&work, &mut rng, &mut rep, true);
        suites::write_suite(&work, &kinds, &mut rep, only.as_deref());
    }
    if all || what == "power" {
        println!("power: simulated power cuts");
        dirty::dirty_suite(&work, &mut rep);
        let msgs = stress::power_suite(&work, &mut rep, cuts, only.as_deref());
        for (m, n) in msgs {
            let l = format!("fsck after cut: {n} x {m}");
            println!("  {l}");
            rep.lines.push(l);
        }
    }
    if all || what == "replace" {
        println!("replace: config.txt swapped in one step, with power cuts");
        replace::suite(&work, &mut rep);
    }
    if all || what == "save" {
        println!("save: the settings saved in stages, with power cuts and a disk cache that forgets");
        replace::save_suite(&work, &mut rep);
    }
    if all || what == "bfs" {
        println!("bfs: BrambleFS");
        bfstest::suite(&mut rep, only.as_deref() == Some("quick"), &work);
    }
    if all || what == "storegrow" {
        println!("storegrow: the store file and BrambleFS growing, with power cuts");
        bfstest::growtest::suite(&mut rep, &work);
    }
    if all || what == "ramfs" {
        println!("ramfs: the kernel file data, chunked, timed and all");
        ramfstest::suite(&mut rep);
    }
    if all || what == "ext4" {
        if ext4test::available() {
            println!("ext4: images made by mke2fs, checked by e2fsck and debugfs");
            ext4test::suite(&work, &mut rep, only.as_deref());
        } else if all {
            println!("ext4: skipped, e2fsprogs not found (brew install e2fsprogs)");
        } else {
            rep.bad("ext4", "e2fsprogs not found (brew install e2fsprogs)");
        }
    }
    if all || what == "swap" {
        println!("swap: swap files mapped to their blocks");
        swapfiles::suite(&work, &mut rep);
    }
    if all || what == "fuzz" {
        println!("fuzz: corrupted images");
        stress::fuzz_suite(&work, &mut rep, iters);
    }
    if all || what == "bench" {
        println!("bench: in-memory device");
        stress::bench(&work, &mut rep);
    }
    if block::queue_on() {
        println!("{} writes went through the queue", block::QUEUED.load(std::sync::atomic::Ordering::Relaxed));
    }
    println!("{} passed, {} failed", rep.pass, rep.fail);
    if rep.fail > 0 {
        for l in rep.lines.iter().filter(|l| l.contains("FAIL")) {
            println!("{l}");
        }
        std::process::exit(1);
    }
}
