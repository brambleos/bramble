use std::path::{Path, PathBuf};
use std::process::Command;

use crate::ed25519;
use crate::bootfile;
use crate::plan::{self, Phase, Record, Role, Running, Slot, Staged, Start, State};
use crate::sha512;

const FACTORY: &str = include_str!("../../../boot/config.txt");

fn scripts() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts")
}

fn python(args: &[&str]) -> String {
    let out = Command::new("python3").arg("-I").args(args).output().expect("python3");
    assert!(out.status.success(), "{args:?}: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

struct Repo {
    dir: PathBuf,
    key: PathBuf,
    public: [u8; 32],
}

fn repo(name: &str) -> Repo {
    let dir = std::env::temp_dir().join(format!("bramble-update-host-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let key = dir.join("test.key");
    let pkgrepo = scripts().join("pkgrepo.py");
    let public = python(&[pkgrepo.to_str().unwrap(), "keygen", key.to_str().unwrap()]);
    let public = ed25519::from_hex::<32>(public.trim()).unwrap();
    std::fs::write(dir.join("kernel.img"), vec![0x5au8; 4096]).unwrap();
    std::fs::write(dir.join("base.cpio"), b"070701".iter().copied().chain(std::iter::repeat_n(b'0', 2042)).collect::<Vec<u8>>()).unwrap();
    Repo { dir, key, public }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Repo {
    fn publish(&self, version: &str, serial: u64, boards: &[&str]) {
        let tool = scripts().join("sysrelease.py");
        let mut args: Vec<String> = vec![tool.display().to_string(), "build".into(), self.dir.join("www").display().to_string(), self.key.display().to_string(), version.into(), serial.to_string()];
        for b in boards {
            args.push(format!("{b}={},{}", self.dir.join("kernel.img").display(), self.dir.join("base.cpio").display()));
        }
        args.push("--notes".into());
        args.push(format!("Test release {version}"));
        let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        python(&refs);
    }

    fn file(&self, rel: &str) -> Vec<u8> {
        std::fs::read(self.dir.join("www").join(rel)).unwrap()
    }

    fn index(&self, board: &str) -> (Vec<u8>, Vec<u8>) {
        (self.file(&format!("system/{board}/index")), self.file(&format!("system/{board}/index.sig")))
    }
}

fn running(version: &str) -> Running {
    Running { version: version.into(), board: Some("pi3".into()), marked: true }
}

fn factory() -> Running {
    plan::running(None, "0.7.0")
}

fn state(phase: Phase, slot: Slot, version: &str, serial: u64) -> State {
    State { board: "pi3".into(), phase, slot, version: version.into(), serial, from: "0.7.0".into(), seen: serial, files: Vec::new(), note: String::new() }
}

#[test]
fn signed_index_from_sysrelease_verifies() {
    let r = repo("verify");
    r.publish("0.8.0", 100, &["pi3", "pi4"]);
    let (index, sig) = r.index("pi3");
    let rel = plan::verify_index(&index, &sig, &r.public, "pi3").unwrap();
    assert_eq!((rel.board.as_str(), rel.serial, rel.version.as_str(), rel.notes.as_str()), ("pi3", 100, "0.8.0", "Test release 0.8.0"));
    assert_eq!(rel.files.len(), 2);
    assert_eq!(rel.files[0].role, Role::Kernel);
    assert_eq!(rel.files[1].role, Role::Initramfs);
    for f in &rel.files {
        let data = r.file(&f.path);
        assert_eq!(data.len() as u64, f.size);
        plan::check_file(f, data.len() as u64, &sha512::digest(&data)).unwrap();
    }
    let cpio = r.file(&rel.files[1].path);
    let got = plan::running(Some(marker_of(&cpio)), "0.7.0");
    assert_eq!(got, Running { version: "0.8.0".into(), board: Some("pi3".into()), marked: true });
    let (index4, sig4) = r.index("pi4");
    assert!(plan::verify_index(&index4, &sig4, &r.public, "pi4").is_ok());
    let wrong = plan::verify_index(&index4, &sig4, &r.public, "pi3").unwrap_err();
    assert!(wrong.contains("is for pi4, not pi3"), "{wrong}");
}

fn marker_of(cpio: &[u8]) -> &[u8] {
    assert_eq!(&cpio[..6], b"070701");
    let field = |i: usize| usize::from_str_radix(std::str::from_utf8(&cpio[6 + i * 8..14 + i * 8]).unwrap(), 16).unwrap();
    let (size, namesize) = (field(6), field(11));
    let name_end = 110 + namesize;
    assert_eq!(&cpio[110..name_end - 1], plan::MARKER.as_bytes());
    let start = name_end.next_multiple_of(4);
    &cpio[start..start + size]
}

#[test]
fn tampered_index_is_refused() {
    let r = repo("tamper");
    r.publish("0.8.0", 100, &["pi3"]);
    let (index, sig) = r.index("pi3");
    for at in [0, index.len() / 2, index.len() - 2] {
        let mut bad = index.clone();
        bad[at] ^= 1;
        let e = plan::verify_index(&bad, &sig, &r.public, "pi3").unwrap_err();
        assert!(e.contains("signature does not match"), "{e}");
    }
    let mut bad_sig = sig.clone();
    bad_sig[3] = if bad_sig[3] == b'0' { b'1' } else { b'0' };
    assert!(plan::verify_index(&index, &bad_sig, &r.public, "pi3").unwrap_err().contains("signature does not match"));
    assert!(plan::verify_index(&index, b"zz", &r.public, "pi3").unwrap_err().contains("unreadable"));
    let mut other = r.public;
    other[0] ^= 0x40;
    assert!(plan::verify_index(&index, &sig, &other, "pi3").is_err());
}

#[test]
fn tampered_file_is_refused() {
    let r = repo("file");
    r.publish("0.8.0", 100, &["pi3"]);
    let (index, sig) = r.index("pi3");
    let rel = plan::verify_index(&index, &sig, &r.public, "pi3").unwrap();
    let k = &rel.files[0];
    let mut data = r.file(&k.path);
    let last = data.len() - 1;
    data[last] ^= 1;
    let e = plan::check_file(k, data.len() as u64, &sha512::digest(&data)).unwrap_err();
    assert!(e.contains("does not match the signed checksum"), "{e}");
    data.push(0);
    let e = plan::check_file(k, data.len() as u64, &sha512::digest(&data)).unwrap_err();
    assert!(e.contains("not the"), "{e}");
}

#[test]
fn older_serial_is_refused() {
    let r = repo("serial");
    r.publish("0.8.0", 100, &["pi3"]);
    let (index, sig) = r.index("pi3");
    let rel = plan::verify_index(&index, &sig, &r.public, "pi3").unwrap();
    let seen = State { seen: 200, ..state(Phase::Failed, Slot::B, "0.9.0", 200) };
    let e = plan::plan_install(FACTORY, Some(&seen), &rel, &factory(), "pi3").unwrap_err();
    assert!(e.contains("older system index (serial 100 after 200)"), "{e}");
    let fine = State { seen: 100, ..seen };
    assert_eq!(plan::plan_install(FACTORY, Some(&fine), &rel, &factory(), "pi3"), Ok(Slot::A));
}

fn index_text(extra: &str) -> String {
    let d = plan::hex(&sha512::digest(b"x"));
    format!("bramble-system 1\nboard pi3\nserial 7\nversion 1.2.3\nfile kernel 10 {d} system/pi3/1.2.3/bramble-pi3.img\nfile initramfs 20 {d} system/pi3/1.2.3/bramble-pi3.cpio\n{extra}")
}

#[test]
fn index_parsing_is_strict() {
    let ok = plan::parse_index(&index_text(""), "pi3").unwrap();
    assert_eq!(ok.total(), 30);
    let d = plan::hex(&sha512::digest(b"x"));
    for (text, why) in [
        (index_text("").replace("bramble-system 1", "bramble-system 2"), "format"),
        (index_text("serial 8\n"), "twice"),
        (index_text("colour blue\n"), "does not understand"),
        (index_text("").replace("version 1.2.3", "version 1.2.x"), "bad version"),
        (index_text("").replace("serial 7", "serial 0"), "bad serial"),
        (index_text("").replace("file kernel 10", "file kernel 0"), "bad size"),
        (index_text("").replace("file kernel 10", "file kernel 99999999999"), "bad size"),
        (index_text("").replace(&format!("10 {d}"), "10 abc"), "bad checksum"),
        (index_text("").replace("system/pi3/1.2.3/bramble-pi3.img", "system/pi3/1.2.3/../../../etc"), "not allowed"),
        (index_text("").replace("system/pi3/1.2.3/bramble-pi3.img", "system/pi4/1.2.3/bramble-pi3.img"), "not allowed"),
        (index_text("").replace("system/pi3/1.2.3/bramble-pi3.img", "/bramble-pi3.img"), "not allowed"),
        (index_text("").replace("system/pi3/1.2.3/bramble-pi3.img", "system/pi3/1.2.3/.hidden"), "not allowed"),
        (index_text("").replace("file initramfs", "file firmware"), "does not know"),
        (index_text(&format!("file kernel 10 {d} system/pi3/1.2.3/k2\n")), "twice"),
        (index_text("").lines().filter(|l| !l.starts_with("file initramfs")).map(|l| format!("{l}\n")).collect(), "no initramfs"),
        (index_text("").replace("board pi3\n", ""), "names no board"),
        (index_text(&format!("notes {}\n", "n".repeat(300))), "too long"),
    ] {
        let e = plan::parse_index(&text, "pi3").unwrap_err();
        assert!(e.contains(why), "{why}: {e}");
    }
}

#[test]
fn versions_compare_by_number() {
    assert!(plan::newer("0.10.0", "0.9.9"));
    assert!(plan::newer("1.0", "0.99.99"));
    assert!(plan::newer("0.8.0.1", "0.8.0"));
    assert!(!plan::newer("0.8.0", "0.8"));
    assert!(!plan::newer("0.7.0", "0.8.0"));
    assert!(!plan::newer("x", "0.1"));
}

fn effective(config: &str, board: &str) -> (String, String) {
    let b = plan::effective(config, board).unwrap();
    (b.kernel.unwrap_or_default(), b.initramfs.map(|r| format!("{} {}", r.0, r.1)).unwrap_or_default())
}

#[test]
fn factory_card_starts_the_factory_set() {
    for b in plan::BOARDS {
        assert_eq!(plan::committed(FACTORY, b), Ok(Slot::Factory));
        assert_eq!(effective(FACTORY, b), (format!("bramble-{b}.img"), "bramble-firmware.cpio 0x20000000".into()));
    }
}

#[test]
fn retarget_touches_only_one_board() {
    let a = plan::retarget(FACTORY, "pi3", Slot::A).unwrap();
    assert_eq!(effective(&a, "pi3"), ("bramble-pi3-a.img".into(), "bramble-pi3-a.cpio 0x20000000".into()));
    assert_eq!(effective(&a, "pi4"), ("bramble-pi4.img".into(), "bramble-firmware.cpio 0x20000000".into()));
    assert_eq!(effective(&a, "pi5"), ("bramble-pi5.img".into(), "bramble-firmware.cpio 0x20000000".into()));
    assert_eq!(plan::committed(&a, "pi3"), Ok(Slot::A));
    for line in ["arm_64bit=1", "kernel_address=0x80000", "enable_uart=1", "disable_overscan=1", "framebuffer_depth=32", "os_check=0", "pciex4_reset=0", "usb_max_current_enable=1"] {
        assert!(a.lines().any(|l| l == line), "lost {line}");
    }
    assert_eq!(plan::retarget(&a, "pi3", Slot::A).unwrap(), a);
    let b = plan::retarget(&a, "pi3", Slot::B).unwrap();
    assert_eq!(plan::committed(&b, "pi3"), Ok(Slot::B));
    let both = plan::retarget(&b, "pi5", Slot::A).unwrap();
    assert_eq!(plan::committed(&both, "pi3"), Ok(Slot::B));
    assert_eq!(plan::committed(&both, "pi5"), Ok(Slot::A));
    assert_eq!(plan::committed(&both, "pi4"), Ok(Slot::Factory));
    let back = plan::retarget(&b, "pi3", Slot::Factory).unwrap();
    assert_eq!(plan::committed(&back, "pi3"), Ok(Slot::Factory));
    for brd in plan::BOARDS {
        assert_eq!(effective(&back, brd), effective(FACTORY, brd));
    }
}

#[test]
fn retarget_keeps_what_people_add() {
    let mine = format!("# my settings\n{FACTORY}\n[all]\ndtoverlay=disable-bt\nhdmi_group=2\n\n[cm4]\notg_mode=1\n\n[pi3]\ngpu_mem=64\n");
    let a = plan::retarget(&mine, "pi3", Slot::A).unwrap();
    for keep in ["# my settings", "dtoverlay=disable-bt", "hdmi_group=2", "[cm4]", "otg_mode=1", "gpu_mem=64"] {
        assert!(a.contains(keep), "lost {keep}");
    }
    assert_eq!(effective(&a, "pi3").0, "bramble-pi3-a.img");
    assert_eq!(effective(&a, "pi4"), effective(&mine, "pi4"));
    let no_ramdisk = "[all]\narm_64bit=1\n[pi3]\nkernel=bramble-pi3.img\n";
    let e = plan::committed(no_ramdisk, "pi3").unwrap_err();
    assert!(e.contains("do not belong together"), "{e}");
}

#[test]
fn strange_configs_are_left_alone() {
    for (text, why) in [
        (format!("{FACTORY}\nos_prefix=other/\n"), "os_prefix"),
        (format!("{FACTORY}\ninclude extra.txt\n"), "include"),
        (format!("{FACTORY}\n[cm4]\nkernel=mine.img\n"), "filter other than"),
        (format!("{FACTORY}\n[pi3]\nkernel=linux.img\n"), "did not install"),
        (format!("{FACTORY}\n[all]\nkernel=linux.img\n"), "did not install"),
    ] {
        let e = plan::committed(&text, "pi3").unwrap_err();
        assert!(e.contains(why), "{why}: {e}");
        assert!(plan::retarget(&text, "pi3", Slot::A).is_err(), "{why}");
    }
    assert!(plan::retarget(FACTORY, "cm4", Slot::A).is_err());
}

#[test]
fn slots_alternate_and_never_reuse_the_running_one() {
    let rel = plan::parse_index(&index_text(""), "pi3").unwrap();
    assert_eq!(plan::plan_install(FACTORY, None, &rel, &factory(), "pi3"), Ok(Slot::A));
    let a = plan::retarget(FACTORY, "pi3", Slot::A).unwrap();
    assert_eq!(plan::plan_install(&a, None, &rel, &running("1.0.0"), "pi3"), Ok(Slot::B));
    let b = plan::retarget(FACTORY, "pi3", Slot::B).unwrap();
    assert_eq!(plan::plan_install(&b, None, &rel, &running("1.0.0"), "pi3"), Ok(Slot::A));
    assert!(plan::plan_install(&b, None, &rel, &running("1.2.3"), "pi3").unwrap_err().contains("up to date"));
    assert!(plan::plan_install(&b, None, &rel, &running("2.0"), "pi3").unwrap_err().contains("up to date"));
    let trying = state(Phase::Trying, Slot::A, "1.2.0", 6);
    assert!(plan::plan_install(FACTORY, Some(&trying), &rel, &factory(), "pi3").unwrap_err().contains("being tried"));
    assert!(plan::plan_install(FACTORY, None, &rel, &factory(), "pi4").unwrap_err().contains("not pi4"));
}

#[test]
fn boot_decisions() {
    let trying = state(Phase::Trying, Slot::A, "0.8.0", 5);
    assert_eq!(plan::on_boot(Some(&trying), &running("0.8.0"), "pi3"), Start::Trial);
    assert_eq!(plan::on_boot(Some(&trying), &factory(), "pi3"), Start::FellBack);
    assert_eq!(plan::on_boot(Some(&trying), &running("0.7.5"), "pi3"), Start::FellBack);
    let elsewhere = Running { board: Some("pi4".into()), ..running("0.8.0") };
    assert_eq!(plan::on_boot(Some(&trying), &elsewhere, "pi3"), Start::FellBack);
    assert_eq!(plan::on_boot(Some(&trying), &running("0.8.0"), "pi4"), Start::Normal);
    for p in [Phase::Ready, Phase::Committed, Phase::Failed] {
        assert_eq!(plan::on_boot(Some(&State { phase: p, ..trying.clone() }), &running("0.8.0"), "pi3"), Start::Normal);
    }
    assert_eq!(plan::on_boot(None, &running("0.8.0"), "pi3"), Start::Normal);
    let failed = plan::fell_back(&trying, &factory());
    assert_eq!(failed.phase, Phase::Failed);
    assert!(failed.note.contains("0.8.0 did not start") && failed.note.contains("back to 0.7.0"), "{}", failed.note);
}

#[test]
fn commit_points_config_at_the_trial() {
    let text = plan::commit_config(FACTORY, "pi3", Slot::A).unwrap().unwrap();
    assert_eq!(plan::committed(&text, "pi3"), Ok(Slot::A));
    assert_eq!(plan::commit_config(&text, "pi3", Slot::A), Ok(None));
    let tryboot = plan::retarget(FACTORY, "pi3", Slot::A).unwrap();
    assert_eq!(text, tryboot);
}

#[test]
fn state_round_trips() {
    let s = State {
        files: vec![Staged { name: "bramble-pi3-a.img".into(), size: 12, digest: sha512::digest(b"k") }, Staged { name: "bramble-pi3-a.cpio".into(), size: 34, digest: sha512::digest(b"c") }],
        note: "line one\nline two".into(),
        seen: 9,
        ..state(Phase::Ready, Slot::A, "0.8.0", 5)
    };
    let back = plan::parse_state(&s.text()).unwrap();
    assert_eq!(back.note, "line one line two");
    assert_eq!(State { note: s.note.clone(), ..back }, s);
    assert!(plan::parse_state("bramble-update 2\nboard pi3\n").is_none());
    assert!(plan::parse_state(&s.text().replace("phase ready", "phase maybe")).is_none());
    assert!(plan::parse_state(&s.text().replace("board pi3", "board pc")).is_none());
    assert!(plan::parse_state("").is_none());
}

#[test]
fn only_its_own_files_are_touched() {
    for name in ["config.txt", "tryboot.txt", "bramble-update.txt", "bramble-update.txt.part", "bramble-pi3-a.img", "bramble-pi3-a.cpio", "bramble-pi3-b.img", "bramble-pi3-b.cpio", "bramble-pi3-b.img.part", "config.txt.part"] {
        assert!(plan::owned(name, "pi3"), "{name}");
    }
    for name in [
        "bramble",
        "bramble/accounts",
        "bramble-pi3.img",
        "bramble-firmware.cpio",
        "bramble-pi4-a.img",
        "bramble-pi5-b.cpio",
        "bootcode.bin",
        "start.elf",
        "fixup.dat",
        "start4.elf",
        "LICENCE.broadcom",
        "My Notes.txt",
        "system.bfs",
        "bramble-devtools.cpio",
        "bramble-packages.cpio",
        "config.txt.bak",
        "cmdline.txt",
        "autoboot.txt",
        "../config.txt",
        "",
        ".part",
    ] {
        assert!(!plan::owned(name, "pi3"), "{name}");
    }
    for s in [Slot::A, Slot::B] {
        for r in [Role::Kernel, Role::Initramfs] {
            assert!(plan::owned(&s.name(r, "pi4"), "pi4"));
        }
    }
    assert!(!plan::owned(&Slot::Factory.name(Role::Kernel, "pi3"), "pi3"));
    assert!(!plan::owned(&Slot::Factory.name(Role::Initramfs, "pi3"), "pi3"));
}

#[test]
fn unmarked_initramfs_is_the_factory_build() {
    assert_eq!(plan::running(None, "0.7.0"), Running { version: "0.7.0".into(), board: None, marked: false });
    assert_eq!(plan::running(Some(b"bramble-release 2\nversion 9\n"), "0.7.0").marked, false);
    assert_eq!(plan::running(Some(b"bramble-release 1\nboard pi5\nversion 0.9.1\n"), "0.7.0"), Running { version: "0.9.1".into(), board: Some("pi5".into()), marked: true });
    assert_eq!(plan::running(Some(b"bramble-release 1\nboard pi5\nversion nine\n"), "0.7.0").marked, false);
}

fn wyse(phase: Phase, slot: Slot, version: &str) -> State {
    State { board: "wyse".into(), ..state(phase, slot, version, 5) }
}

fn armed(good: Slot, slot: Slot) -> Record {
    let file = |name: &str, size, b| Staged { name: name.into(), size, digest: [b; 64] };
    Record { good, ..Record::fresh() }.arm(slot, &file("k", 6_650_208, 0xa1), &file("c", 20_639_920, 0x0c))
}

#[test]
fn the_loader_reads_the_record_the_kernel_writes() {
    for (good, g) in [(Slot::Factory, bootfile::ROOT), (Slot::A, bootfile::A), (Slot::B, bootfile::B)] {
        let text = Record { good, ..Record::fresh() }.text();
        let b = bootfile::parse(text.as_bytes()).unwrap();
        assert_eq!((b.good, b.trial, b.used, b.nfiles), (g, bootfile::NONE, bootfile::NONE, 0));
        assert_eq!(Record::parse(&text), Some(Record { good, ..Record::fresh() }));
    }
    for (slot, n) in [(Slot::A, bootfile::A), (Slot::B, bootfile::B)] {
        let r = armed(slot.other(), slot);
        let text = r.text();
        assert!(text.len() <= bootfile::MAX, "{} bytes", text.len());
        let b = bootfile::parse(text.as_bytes()).unwrap();
        assert_eq!((b.trial, b.used, b.nfiles), (n, bootfile::NONE, 2));
        let of = |role| b.files.iter().find(|f| f.role == role).unwrap();
        assert_eq!((of(bootfile::ROLE_KERNEL).size, of(bootfile::ROLE_KERNEL).sha), (6_650_208, [0xa1; 64]));
        assert_eq!((of(bootfile::ROLE_CPIO).size, of(bootfile::ROLE_CPIO).sha), (20_639_920, [0x0c; 64]));
        assert_eq!(Record::parse(&text), Some(r));
    }
}

#[test]
fn the_loader_marks_a_trial_in_place() {
    let before = armed(Slot::Factory, Slot::A).text();
    let mut bytes = before.clone().into_bytes();
    let at = bootfile::used_offset(&bytes).unwrap();
    bootfile::mark_used(&mut bytes, at, bootfile::A);
    assert_eq!(bytes.len(), before.len());
    assert_eq!(bytes.iter().zip(before.as_bytes()).enumerate().filter(|(_, (a, b))| a != b).map(|(i, _)| i).all(|i| (at..at + 4).contains(&i)), true, "only the mark changes");
    assert_eq!(bootfile::parse(&bytes).unwrap().used, bootfile::A);
    let r = Record::parse(std::str::from_utf8(&bytes).unwrap()).unwrap();
    assert_eq!((r.good, r.trial, r.used), (Slot::Factory, Slot::A, Slot::A));
    // Arming again clears the mark, or the loader would refuse the second try.
    assert_eq!(armed(Slot::Factory, Slot::A).used, Slot::None);
    assert_eq!(r.disarm().trial, Slot::None);
    let kept = r.promote(Slot::A).text();
    assert_eq!(bootfile::parse(kept.as_bytes()).map(|b| (b.good, b.trial, b.nfiles)), Some((bootfile::A, bootfile::NONE, 0)));
}

#[test]
fn damage_is_never_half_believed() {
    let good = armed(Slot::B, Slot::A).text();
    for cut in 0..good.len() {
        let part = &good[..cut];
        // A record that lost its end is no record for either reader, except when
        // all that went is the last line's newline.
        let (l, k) = (bootfile::parse(part.as_bytes()).is_some(), Record::parse(part).is_some());
        assert_eq!((l, k), (cut == good.len() - 1, cut == good.len() - 1), "cut at {cut}");
    }
    for (from, to) in [("good b", "good c"), ("good b   ", "good none"), ("trial a", "trial b"), ("used none", "used nope"), ("kernel", "cpio"), ("6650208", "0"), ("bramble-boot 1", "bramble-boot 2")] {
        let bad = good.replacen(from, to, 1);
        assert_ne!(bad, good, "{from}");
        assert!(bootfile::parse(bad.as_bytes()).is_none() && Record::parse(&bad).is_none(), "{from} -> {to}");
    }
}

#[test]
fn a_wyse_update_never_lands_on_the_good_set() {
    let text = index_text("").replace("pi3", "wyse").replace("initramfs", "cpio");
    let rel = plan::parse_index(&text, "wyse").unwrap();
    let plan_on = |r: Option<&Record>, s: Option<&State>| plan::plan_install_record(r, s, &rel, &running("1.0.0"), "wyse");
    assert_eq!(plan_on(None, None), Ok(Slot::A));
    for (good, want) in [(Slot::Factory, Slot::A), (Slot::A, Slot::B), (Slot::B, Slot::A)] {
        assert_eq!(plan_on(Some(&Record { good, ..Record::fresh() }), None), Ok(want));
    }
    let trying = wyse(Phase::Trying, Slot::A, "1.2.0");
    assert!(plan_on(None, Some(&trying)).unwrap_err().contains("being tried"), "its files are the ones this start runs from");
}

#[test]
fn the_loaders_word_decides_a_wyse_trial() {
    let run = |v: &str| Running { board: Some("wyse".into()), ..running(v) };
    for phase in [Phase::Trying, Phase::Ready] {
        let s = wyse(phase, Slot::A, "0.8.0");
        assert_eq!(plan::on_boot_slot(Some(&s), &run("0.8.0"), "wyse", Slot::A), Start::Trial, "{phase:?}");
    }
    let s = wyse(Phase::Trying, Slot::A, "0.8.0");
    assert_eq!(plan::on_boot_slot(Some(&s), &run("0.7.0"), "wyse", Slot::None), Start::FellBack);
    assert_eq!(plan::on_boot_slot(Some(&s), &run("0.8.0"), "wyse", Slot::None), Start::FellBack, "the same version, copied to the root by hand");
    assert_eq!(plan::on_boot_slot(Some(&s), &run("0.8.0"), "wyse", Slot::B), Start::FellBack);
    let waiting = wyse(Phase::Ready, Slot::A, "0.8.0");
    assert_eq!(plan::on_boot_slot(Some(&waiting), &run("0.7.0"), "wyse", Slot::None), Start::Normal, "downloaded, not asked for yet");
    for phase in [Phase::Committed, Phase::Failed] {
        assert_eq!(plan::on_boot_slot(Some(&wyse(phase, Slot::A, "0.8.0")), &run("0.8.0"), "wyse", Slot::A), Start::Normal);
    }
    assert!(plan::fell_back(&s, &run("0.7.0")).note.contains("so this disk went back to 0.7.0"));
}
