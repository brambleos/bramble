#![allow(dead_code)]

extern crate alloc;

#[path = "../../../src/netfs/crypto.rs"]
mod crypto;
#[path = "../../../src/netfs/dcerpc.rs"]
mod dcerpc;
#[path = "../../../src/netfs/link.rs"]
mod link;
#[path = "../../../src/netfs/nfs.rs"]
mod nfs;
#[path = "../../../src/netfs/ntlm.rs"]
mod ntlm;
#[path = "../../../src/netfs/rpc.rs"]
mod rpc;
#[path = "../../../src/sha512.rs"]
mod sha512;
#[path = "../../../src/netfs/smb.rs"]
mod smb;
mod sys;
mod tcp;

mod gnet;

/// The kernel's clock: a tick is a microsecond here.
mod timer {
    pub fn now() -> u64 {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64
    }

    pub fn us_to_ticks(v: u64) -> u64 {
        v
    }

    pub fn ticks_to_us(v: u64) -> u64 {
        v
    }
}

/// The kernel's cooperative tasks: nothing here has to give the processor back.
mod fiber {
    pub fn due() -> bool {
        false
    }
}

use link::Fail;

fn hex(s: &str) -> Vec<u8> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn check(name: &str, got: &[u8], want: &str) -> bool {
    let w = hex(want);
    let ok = got == w.as_slice();
    println!("{} {name}", if ok { "ok  " } else { "FAIL" });
    if !ok {
        println!("     got  {}", got.iter().map(|b| format!("{b:02x}")).collect::<String>());
        println!("     want {want}");
    }
    ok
}

fn mk(seq: u32, ack: u32, flags: u8, data: &[u8]) -> Vec<u8> {
    let (l, r) = ([10, 0, 2, 15], [10, 0, 2, 2]);
    let mut s = vec![0u8; 24];
    s[0..2].copy_from_slice(&445u16.to_be_bytes());
    s[2..4].copy_from_slice(&50000u16.to_be_bytes());
    s[4..8].copy_from_slice(&seq.to_be_bytes());
    s[8..12].copy_from_slice(&ack.to_be_bytes());
    s[12] = 6 << 4;
    s[13] = flags;
    s[14..16].copy_from_slice(&65535u16.to_be_bytes());
    s[20..24].copy_from_slice(&[2, 4, 5, 180]);
    s.extend_from_slice(data);
    let c = gnet::wire::transport_checksum(r, l, 6, &s);
    s[16..18].copy_from_slice(&c.to_be_bytes());
    s
}

fn tcp_tests() -> bool {
    use gnet::tcp::Table;
    let (l, r) = ([10, 0, 2, 15], [10, 0, 2, 2]);
    let (l6, r6) = (gnet::ipv6::mapped(l), gnet::ipv6::mapped(r));
    let mut t = Table::new();
    let h = t.connect(l6, r6, 445, 0, 7).unwrap();
    let syn = t.out.remove(0).2;
    let iss = u32::from_be_bytes(syn[4..8].try_into().unwrap());
    let mut local = [0u8; 2];
    local.copy_from_slice(&syn[0..2]);
    let fix = |mut s: Vec<u8>| {
        s[2..4].copy_from_slice(&local);
        s[16..18].copy_from_slice(&[0, 0]);
        let c = gnet::wire::transport_checksum(r, l, 6, &s);
        s[16..18].copy_from_slice(&c.to_be_bytes());
        s
    };
    t.input(r6, l6, &fix(mk(1000, iss.wrapping_add(1), 0x12, &[])), 1000, 1);
    t.out.clear();
    let data = vec![7u8; 40_000];
    let n = t.send(h, &data, 2000).unwrap();
    let sent: Vec<(u32, usize)> = t.out.drain(..).map(|(_, _, s)| (u32::from_be_bytes(s[4..8].try_into().unwrap()), s.len() - 20)).filter(|x| x.1 > 0).collect();
    let high = sent.iter().map(|(q, n)| q.wrapping_add(*n as u32)).max().unwrap();
    t.tick(10_000_000);
    let resent = t.out.drain(..).filter(|(_, _, s)| s.len() > 20).count();
    t.input(r6, l6, &fix(mk(1001, high, 0x10, &[])), 10_000_100, 1);
    let replies: Vec<Vec<u8>> = t.out.drain(..).map(|x| x.2).collect();
    let bare = replies.iter().filter(|s| s.len() == 20).count();
    let next = replies.iter().filter(|s| s.len() > 20).map(|s| u32::from_be_bytes(s[4..8].try_into().unwrap())).min();
    let acked = high.wrapping_sub(iss.wrapping_add(1)) as usize;
    let ok = resent >= 1 && bare == 0 && (acked >= n || next == Some(high));
    println!("{} tcp: {} bytes queued, {} sent before the timeout, {} resent after it; an ACK for all {} sent bytes gave {} bare ACKs and resumed at {:?} (want {})", if ok { "ok  " } else { "FAIL" }, n, sent.len(), resent, acked, bare, next.map(|q| q.wrapping_sub(iss.wrapping_add(1))), acked);
    ok
}

fn crypto_tests() -> bool {
    let mut ok = true;
    ok &= check("md4 empty", &crypto::md4(b""), "31d6cfe0d16ae931b73c59d7e0c089c0");
    ok &= check("md4 abc", &crypto::md4(b"abc"), "a448017aaf21d8525fc10ae87aa6729d");
    ok &= check("md4 long", &crypto::md4(b"12345678901234567890123456789012345678901234567890123456789012345678901234567890"), "e33b4ddc9c38f2199c3e7b164fcc0536");
    ok &= check("md5 abc", &crypto::md5(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
    ok &= check("md5 long", &crypto::md5(b"12345678901234567890123456789012345678901234567890123456789012345678901234567890"), "57edf4a22be3c955ac49da2e2107b67a");
    ok &= check("sha256 abc", &crypto::sha256(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    ok &= check("sha256 448", &crypto::sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"), "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1");
    ok &= check("hmac-md5", &crypto::hmac_md5(&[0x0b; 16], &[b"Hi There"]), "9294727a3638bb1c13f48ef8158bfc9d");
    ok &= check("hmac-sha256", &crypto::hmac_sha256(&[0x0b; 20], &[b"Hi ", b"There"]), "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7");
    ok &= check("hmac-sha256 long key", &crypto::hmac_sha256(&[0xaa; 131], &[b"Test Using Larger Than Block-Size Key - Hash Key First"]), "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54");
    let mut b: [u8; 16] = hex("00112233445566778899aabbccddeeff").try_into().unwrap();
    crypto::Aes::new(&hex("000102030405060708090a0b0c0d0e0f").try_into().unwrap()).encrypt(&mut b);
    ok &= check("aes-128", &b, "69c4e0d86a7b0430d8cdb78070b4c55a");
    let cm = crypto::Cmac::new(&hex("2b7e151628aed2a6abf7158809cf4f3c").try_into().unwrap());
    let m = hex("6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e5130c81c46a35ce411e5fbc1191a0a52eff69f2445df4f9b17ad2b417be66c3710");
    ok &= check("cmac 0", &cm.mac(&[]), "bb1d6929e95937287fa37d129b756746");
    ok &= check("cmac 16", &cm.mac(&[&m[..16]]), "070a16b46b4d4144f79bdd9dd04a287c");
    ok &= check("cmac 40", &cm.mac(&[&m[..7], &m[7..40]]), "dfa66747de9ae63030ca32611497c827");
    ok &= check("cmac 64", &cm.mac(&[&m]), "51f0bebf7e3b9d92fc49741779363cfe");
    let g = crypto::Gcm::new(&hex("feffe9928665731c6d6a8f9467308308").try_into().unwrap());
    let mut p = hex("d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39");
    let aad = hex("feedfacedeadbeeffeedfacedeadbeefabaddad2");
    let iv = hex("cafebabefacedbaddecaf888");
    let tag = g.seal(&iv, &aad, &mut p);
    ok &= check("gcm ct", &p, "42831ec2217774244b7221b784d0d49ce3aa212f2c02a4e035c17e2329aca12e21d514b25466931c7d8f6a5aac84aa051ba30b396a0aac973d58e091");
    ok &= check("gcm tag", &tag, "5bc94fbc3221a5db94fae95ae7121a47");
    ok &= g.open(&iv, &aad, &mut p, &tag);
    ok &= check("gcm open", &p, "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39");
    let g0 = crypto::Gcm::new(&[0; 16]);
    let mut z = [0u8; 16];
    let t0 = g0.seal(&[0; 12], &[], &mut z);
    ok &= check("gcm tc2 ct", &z, "0388dace60b6a392f328c2b971b2fe78");
    ok &= check("gcm tc2 tag", &t0, "ab6e47d42cec13bdf53a67b21257bddf");
    let c = crypto::Ccm::new(&hex("404142434445464748494a4b4c4d4e4f").try_into().unwrap());
    let mut p = hex("20212223");
    let t = c.seal(&hex("10111213141516"), &hex("0001020304050607"), &mut p, 4);
    ok &= check("ccm ex1", &[p.as_slice(), &t[..4]].concat(), "7162015b4dac255d");
    let mut p = hex("202122232425262728292a2b2c2d2e2f");
    let t = c.seal(&hex("1011121314151617"), &hex("000102030405060708090a0b0c0d0e0f"), &mut p, 6);
    ok &= check("ccm ex2", &[p.as_slice(), &t[..6]].concat(), "d2a1f0e051ea5f62081a7792073d593d1fc64fbfaccd");
    let mut p = hex("202122232425262728292a2b2c2d2e2f3031323334353637");
    let n3 = hex("101112131415161718191a1b");
    let a3 = hex("000102030405060708090a0b0c0d0e0f10111213");
    let t = c.seal(&n3, &a3, &mut p, 8);
    ok &= check("ccm ex3", &[p.as_slice(), &t[..8]].concat(), "e3b201a9f5b71a7a9b1ceaeccd97e70b6176aad9a4428aa5484392fbc1b09951");
    ok &= c.open(&n3, &a3, &mut p, &t[..8]);
    ok &= check("ccm open", &p, "202122232425262728292a2b2c2d2e2f3031323334353637");
    let k = ntlm::ntowfv2("User", "Domain", "Password");
    ok &= check("ntowfv2", &k, "0c868a403bfd7a93a3001ef22ef02e3f");
    let info = hex("02000c0044006f006d00610069006e0001000c0053006500720076006500720000000000");
    let r = ntlm::v2(&k, &hex("0123456789abcdef").try_into().unwrap(), &[0xaa; 8], &[0; 8], &info, false);
    ok &= check("ntlmv2 proof", &r.nt[..16], "68cd0ab851e51c96aabc927bebef6a1c");
    ok &= check("ntlmv2 lm", &r.lm, "86c35097ac9cec102554764a57cccc19aaaaaaaaaaaaaaaa");
    ok &= check("ntlmv2 base", &r.base, "8de40ccadbc14a82f15cb0ad0de95ca3");
    let mut e = [0x55u8; 16];
    crypto::rc4(&r.base, &mut e);
    ok &= check("ntlm key exchange", &e, "c5dad2544fc9799094ce1ce90bc9d03e");
    let mut r = *b"Plaintext";
    crypto::rc4(b"Key", &mut r);
    ok &= check("rc4", &r, "bbf316e8d940af0ad3");
    ok
}

fn w() -> impl FnMut(u64) -> bool {
    |_| false
}

fn seq_test(addr: &str, share: &str) -> bool {
    let mut wt = w();
    let mut s = match smb::Smb::connect(tcp::HostLink::open(addr), "127.0.0.1", &ntlm::Login::Guest, 0x311, &mut wt) {
        Ok(s) => s,
        Err(e) => {
            println!("connect: {}", e.text());
            return false;
        }
    };
    let ra = smb::READ_ATTRIBUTES | smb::SYNCHRONIZE;
    let r = (|| -> Result<(), Fail> {
        let t = s.tree(share, &mut wt)?;
        let access = smb::READ_DATA | smb::WRITE_DATA | smb::APPEND_DATA | ra | smb::WRITE_ATTRIBUTES;
        let (f, _) = s.create(&t, "seq.txt", access, smb::ATTR_NORMAL, smb::SHARE_ALL, smb::CREATE_NEW, smb::NON_DIRECTORY_FILE, &mut wt)?;
        s.close(&t, &f, &mut wt)?;
        let (f, _) = s.create(&t, "seq.txt", access, 0, smb::SHARE_ALL, smb::OPEN, smb::NON_DIRECTORY_FILE, &mut wt)?;
        s.set_size(&t, &f, 0, &mut wt)?;
        s.write(&t, &f, 0, b"hello\n", &mut wt)?;
        s.close(&t, &f, &mut wt)?;
        let (f, _) = s.create(&t, "seq.txt", smb::DELETE | ra, 0, smb::SHARE_ALL, smb::OPEN, smb::NON_DIRECTORY_FILE, &mut wt)?;
        s.set(&t, &f, 13, &[1], &mut wt)?;
        s.close(&t, &f, &mut wt)
    })();
    match r {
        Ok(()) => {
            println!("PASS");
            true
        }
        Err(e) => {
            println!("seq: {}", e.text());
            println!("FAIL");
            false
        }
    }
}

fn smb_test(addr: &str, user: &str, pass: &str, share: &str, max: u16) -> bool {
    let login = if user.is_empty() { ntlm::Login::Guest } else { ntlm::Login::User { user: user.into(), domain: String::new(), password: pass.into() } };
    let mut wt = w();
    let mut s = match smb::Smb::connect(tcp::HostLink::open(addr), "127.0.0.1", &login, max, &mut wt) {
        Ok(s) => s,
        Err(e) => {
            println!("connect: {}", e.text());
            return false;
        }
    };
    println!("dialect {} signing {} guest {} encrypted {}", s.dialect_name(), s.signing, s.guest, s.encrypted());
    match dcerpc::shares(&mut s, "127.0.0.1", &mut wt) {
        Ok(v) => {
            for sh in v {
                println!("share {} {} {}", sh.name, sh.kind_name(), sh.comment);
            }
        }
        Err(e) => println!("shares: {}", e.text()),
    }
    if share.is_empty() {
        return true;
    }
    let t = match s.tree(share, &mut wt) {
        Ok(t) => t,
        Err(e) => {
            println!("tree: {}", e.text());
            return false;
        }
    };
    println!("tree {} encrypt {}", t.id, t.encrypt);
    let r = (|| -> Result<(), Fail> {
        let (f, i) = s.create(&t, "hello-host.txt", smb::READ_DATA | smb::WRITE_DATA | smb::READ_ATTRIBUTES | smb::SYNCHRONIZE, smb::ATTR_NORMAL, smb::SHARE_ALL, 5, smb::NON_DIRECTORY_FILE, &mut wt)?;
        println!("created size {}", i.size);
        let data: Vec<u8> = (0..3_000_000u32).map(|i| (i * 7 + i / 251) as u8).collect();
        let mut off = 0;
        while off < data.len() {
            off += s.write(&t, &f, off as u64, &data[off..], &mut wt)? as usize;
        }
        let mut back = Vec::new();
        loop {
            let d = s.read(&t, &f, back.len() as u64, 1 << 20, &mut wt)?;
            if d.is_empty() {
                break;
            }
            back.extend_from_slice(&d);
        }
        println!("round trip {} bytes, same {}", back.len(), back == data);
        s.set_size(&t, &f, 10, &mut wt)?;
        s.close(&t, &f, &mut wt)?;
        let (d, _) = s.create(&t, "", smb::READ_DATA | smb::READ_ATTRIBUTES | smb::SYNCHRONIZE, 0, smb::SHARE_ALL, smb::OPEN, smb::DIRECTORY_FILE, &mut wt)?;
        for e in s.list(&t, &d, &mut wt)? {
            println!("entry {} dir {} size {}", e.name, e.info.dir, e.info.size);
        }
        println!("space {:?}", s.space(&t, &d, &mut wt)?);
        s.close(&t, &d, &mut wt)?;
        let (f, _) = s.create(&t, "hello-host.txt", smb::DELETE | smb::READ_ATTRIBUTES | smb::SYNCHRONIZE, 0, smb::SHARE_ALL, smb::OPEN, 0, &mut wt)?;
        s.rename(&t, &f, "renamed-host.txt", true, &mut wt)?;
        s.close(&t, &f, &mut wt)?;
        let (f, _) = s.create(&t, "renamed-host.txt", smb::DELETE | smb::READ_ATTRIBUTES | smb::SYNCHRONIZE, 0, smb::SHARE_ALL, smb::OPEN, 0x1000, &mut wt)?;
        s.close(&t, &f, &mut wt)?;
        s.echo(&mut wt)?;
        s.untree(&t, &mut wt)?;
        s.logoff(&mut wt)?;
        Ok(())
    })();
    match r {
        Ok(()) => true,
        Err(e) => {
            println!("op failed: {}", e.text());
            false
        }
    }
}

fn nfs_test(pm: &str, host: &str, export: &str, uid: u32) -> bool {
    let mut wt = w();
    let r = (|| -> Result<(), Fail> {
        let mport = rpc::getport(tcp::HostLink::open(pm), nfs::MOUNT_PROG, 3, &mut wt)?;
        let nport = rpc::getport(tcp::HostLink::open(pm), nfs::NFS_PROG, 3, &mut wt)?;
        println!("mountd {mport} nfsd {nport}");
        let cred = rpc::Cred::Sys { uid, gid: uid, gids: vec![uid], host: "bramble".into() };
        let mut m = nfs::Mount::new(tcp::HostLink::open(&format!("{host}:{mport}")), cred.clone());
        for (d, g) in m.exports(&mut wt)? {
            println!("export {d} {g:?}");
        }
        let root = m.mnt(export, &mut wt)?;
        println!("root handle {} bytes", root.len());
        let mut n = nfs::Nfs::new(tcp::HostLink::open(&format!("{host}:{nport}")), cred);
        n.fsinfo(&root, &mut wt)?;
        println!("rtmax {} wtmax {}", n.rtmax, n.wtmax);
        for e in n.list(&root, &mut wt)? {
            println!("entry {} attr {:?}", e.name, e.attr.map(|a| (a.mode, a.uid, a.size)));
        }
        let (pubdir, _) = n.lookup(&root, "pub", &mut wt)?;
        let name = format!("host-{uid}.bin");
        let _ = n.remove(&pubdir, &name, &mut wt);
        let (f, a) = n.create(&pubdir, &name, 0o644, &mut wt)?;
        println!("created owner {:?}", a.map(|a| (a.uid, a.gid, a.mode)));
        let data: Vec<u8> = (0..2_000_000u32).map(|i| (i * 13 + i / 7) as u8).collect();
        let mut off = 0;
        while off < data.len() {
            off += n.write(&f, off as u64, &data[off..], &mut wt)?.0 as usize;
        }
        let mut back = Vec::new();
        loop {
            let (d, eof, _) = n.read(&f, back.len() as u64, 1 << 20, &mut wt)?;
            back.extend_from_slice(&d);
            if eof || d.is_empty() {
                break;
            }
        }
        println!("round trip {} same {}", back.len(), back == data);
        n.rename(&pubdir, &name, &pubdir, "renamed.bin", &mut wt)?;
        n.remove(&pubdir, "renamed.bin", &mut wt)?;
        let (dd, _) = n.mkdir(&pubdir, "newdir", 0o755, &mut wt)?;
        let _ = dd;
        n.rmdir(&pubdir, "newdir", &mut wt)?;
        match n.create(&root, "rootfile", 0o644, &mut wt) {
            Ok(_) => println!("created in export root"),
            Err(e) => println!("create in export root: {}", e.text()),
        }
        println!("fsstat {:?}", n.fsstat(&root, &mut wt)?);
        m.umnt(export, &mut wt)?;
        Ok(())
    })();
    match r {
        Ok(()) => true,
        Err(e) => {
            println!("nfs failed: {}", e.text());
            false
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let what = args.get(1).map(String::as_str).unwrap_or("unit");
    let ok = match what {
        "unit" => crypto_tests() & tcp_tests(),
        "smb" => smb_test(&args[2], args.get(3).map_or("", |s| s), args.get(4).map_or("", |s| s), args.get(5).map_or("", |s| s), args.get(6).and_then(|s| u16::from_str_radix(s, 16).ok()).unwrap_or(0x311)),
        "seq" => seq_test(&args[2], &args[3]),
        "nfs" => nfs_test(&args[2], &args[3], &args[4], args.get(5).and_then(|s| s.parse().ok()).unwrap_or(0)),
        _ => {
            println!("usage: netfs-host unit");
            false
        }
    };
    println!("{}", if ok { "PASS" } else { "FAIL" });
    std::process::exit(if ok { 0 } else { 1 });
}
