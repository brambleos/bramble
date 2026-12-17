use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{ed25519, old, sha512};

const SMALL: usize = 4096;
const OLD_MAX: usize = 64 << 20;

fn scripts() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts")
}

fn python(args: &[&str]) -> String {
    let out = Command::new("python3").arg("-I").args(args).output().expect("python3");
    assert!(out.status.success(), "{args:?}: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn package(name: &str, size: usize) -> Vec<u8> {
    let mut data = vec![0u8; size];
    for (d, b) in data.iter_mut().skip(64).take(1 << 16).zip(name.bytes().cycle()) {
        *d = b;
    }
    // The header's word for where the manifest starts; its length stays nil,
    // which is a package of the machine a missing `arch` key means.
    data[44..48].copy_from_slice(&96u32.to_le_bytes());
    data
}

struct Repo {
    dir: PathBuf,
    public: [u8; 32],
    digests: Vec<(String, [u8; 64])>,
}

impl Repo {
    fn new(name: &str, packages: &[(&str, &str, usize)]) -> Repo {
        let dir = std::env::temp_dir().join(format!("bramble-bigpkg-host-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let key = dir.join("test.key");
        let pkgrepo = scripts().join("pkgrepo.py");
        let public = python(&[pkgrepo.to_str().unwrap(), "keygen", key.to_str().unwrap()]);
        let public = ed25519::from_hex::<32>(public.trim()).unwrap();
        let (mut recipes, mut info, mut digests) = (String::new(), String::new(), Vec::new());
        for (name, version, size) in packages {
            let data = package(name, *size);
            digests.push((name.to_string(), sha512::digest(&data)));
            std::fs::write(dir.join(format!("{name}.app")), data).unwrap();
            recipes.push_str(&format!("{name} {version} {name}.app A test package of {size} bytes\n"));
            info.push_str(&format!("{name}\tTesting\tMIT\n"));
        }
        std::fs::write(dir.join("recipes"), recipes).unwrap();
        std::fs::write(dir.join("info"), info).unwrap();
        let d = |p: &str| dir.join(p).to_str().unwrap().to_string();
        python(&[pkgrepo.to_str().unwrap(), "build", &d("recipes"), &d("repo"), &d("test.key"), "100", "--info", &d("info")]);
        Repo { dir, public, digests }
    }

    fn signed(&self, path: &str) -> String {
        let text = std::fs::read(self.dir.join("repo").join(path)).unwrap();
        let sig = std::fs::read_to_string(self.dir.join("repo").join(format!("{path}.sig"))).unwrap();
        let sig = ed25519::from_hex::<64>(&sig).unwrap_or_else(|| panic!("{path}.sig is not 64 bytes in hex"));
        assert!(ed25519::verify(&self.public, &text, &sig), "{path}.sig does not verify with the repository key");
        String::from_utf8(text).unwrap()
    }

    fn line(&self, name: &str, version: &str, size: usize) -> String {
        let digest = &self.digests.iter().find(|(n, _)| n == name).unwrap().1;
        format!("package {name}\t{version}\t{size}\t{}\tpool/{name}-{version}.app\tA test package of {size} bytes", hex(digest))
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn old_kernels_still_read_the_index_beside_a_100_mib_package() {
    let big = 100 << 20;
    let r = Repo::new("hundred", &[("tiny", "1.0", SMALL), ("big", "2.0", big)]);
    let index = r.signed("index");
    let parsed = old::parse_index(&index).unwrap_or_else(|e| panic!("the 0.25.0 rules refuse the index: {e}"));
    assert_eq!(parsed.serial, 100);
    let names: Vec<&str> = parsed.packages.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["tiny"]);
    assert_eq!(parsed.packages[0].size, SMALL as u64);
    assert_eq!(parsed.packages[0].digest, r.digests[0].1);
    assert!(parsed.packages.iter().all(|p| p.size <= OLD_MAX as u64));
    println!("0.25.0 parse_index on the index: serial {}, packages {names:?}", parsed.serial);

    let large = r.signed("pool/index-large");
    assert_eq!(large, format!("bramble-repo-large 1\nserial 100\n{}\n", r.line("big", "2.0", big)));
    assert!(old::parse_index(&large).is_err(), "the list of large packages must not pass for an index");
    assert_eq!(std::fs::metadata(r.dir.join("repo/pool/big-2.0.app")).unwrap().len(), big as u64);

    let before = format!("{index}{}\n", r.line("big", "2.0", big));
    let refused = old::parse_index(&before).err().expect("the 0.25.0 rules accepted a 100 MiB package");
    assert_eq!(refused, "big: bad size");
    println!("0.25.0 parse_index on an index that still lists big: {refused}");

    let meta = r.signed("meta");
    assert_eq!(r.signed("pool/meta"), meta);
    assert!(meta.starts_with("bramble-meta 1\nserial 100\n"));
    assert!(meta.contains("meta tiny\ttool\tTesting\tMIT\t\ttiny\n") && meta.contains("meta big\ttool\tTesting\tMIT\t\tbig\n"), "{meta}");
}

#[test]
fn exactly_64_mib_stays_in_the_index() {
    let r = Repo::new("edge", &[("edge", "1.0", OLD_MAX), ("over", "1.0", OLD_MAX + 1)]);
    let parsed = old::parse_index(&r.signed("index")).unwrap_or_else(|e| panic!("the 0.25.0 rules refuse the index: {e}"));
    assert_eq!(parsed.packages.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["edge"]);
    assert_eq!(r.signed("pool/index-large"), format!("bramble-repo-large 1\nserial 100\n{}\n", r.line("over", "1.0", OLD_MAX + 1)));
}

#[test]
fn without_large_packages_the_index_is_unchanged() {
    let r = Repo::new("small", &[("tiny", "1.0", SMALL), ("tinier", "0.1", 128)]);
    assert_eq!(r.signed("index"), format!("bramble-repo 1\nserial 100\n{}\n{}\n", r.line("tiny", "1.0", SMALL), r.line("tinier", "0.1", 128)));
    assert_eq!(r.signed("pool/index-large"), "bramble-repo-large 1\nserial 100\n");
    assert_eq!(r.signed("pool/meta"), r.signed("meta"));
}
