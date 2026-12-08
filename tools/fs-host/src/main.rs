#![allow(dead_code)]

extern crate alloc;

mod bfstest;
mod block;
mod ctx;
mod img;
mod parts;
mod dirty;
mod recover;
mod scen;
mod shim;
mod stress;
mod suites;
mod util;
#[path = "../../../src/fs/mod.rs"]
mod fs;

pub use shim::{clock, ramfs, timer};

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
    let mut rep = Report::new();
    let all = what == "all";
    let mut rng = Rng(0xB4A3_B1E5_0000_0001);
    if all || what == "read" {
        println!("read: macOS-written images");
        suites::make_images(&work, &mut rng, &mut rep, false);
    }
    if all || what == "part" {
        println!("part: partition tables and odd layouts");
        parts::part_suite(&work, &mut rep);
        parts::fat_fragmented(&work, &mut rep);
        parts::cross_links(&work, &mut rep);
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
    if all || what == "bfs" {
        println!("bfs: BrambleFS");
        bfstest::suite(&mut rep, only.as_deref() == Some("quick"), &work);
    }
    if all || what == "fuzz" {
        println!("fuzz: corrupted images");
        stress::fuzz_suite(&work, &mut rep, iters);
    }
    if all || what == "bench" {
        println!("bench: in-memory device");
        stress::bench(&work, &mut rep);
    }
    println!("{} passed, {} failed", rep.pass, rep.fail);
    if rep.fail > 0 {
        for l in rep.lines.iter().filter(|l| l.contains("FAIL")) {
            println!("{l}");
        }
        std::process::exit(1);
    }
}
