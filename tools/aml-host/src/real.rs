//! Real-table acceptance. Loads the ACPI table whose path is named by the
//! `AML_TABLE` environment variable into the interpreter and reports the
//! number of objects it creates and the errors it meets. The `.bin` is kept
//! out of the tree (and out of the diff): this test is a no-op that passes
//! when `AML_TABLE` is unset or the file cannot be read. The integer width
//! follows the table's revision (ACPI 2.0 and later are 64-bit, earlier are
//! 32-bit), exactly as the kernel's `acpi` command decides it.

use alloc::vec;
use alloc::vec::Vec;

#[test]
fn load_the_real_table() {
    use crate::aml::{Interpreter, Limits, NoHost};
    use std::env;
    use std::fs;
    use std::path::Path;

    let path = match env::var("AML_TABLE") {
        Ok(p) if !p.is_empty() => p,
        _ => {
            eprintln!("AML_TABLE not set: skipping the real-table test");
            return;
        }
    };
    let data = match fs::read(Path::new(&path)) {
        Ok(d) if d.len() >= 36 => d,
        _ => {
            eprintln!("AML_TABLE {} not readable: skipping", path);
            return;
        }
    };
    let rev = data[8];
    let width = if rev >= 2 { 64 } else { 32 };
    let mut interp = Interpreter::new(Box::new(NoHost), width, Limits::default());
    let t0 = std::time::Instant::now();
    match interp.load(&data) {
        Ok(()) => println!(
            "real table {} ({} bytes, rev {}): loaded in {} us, {} objects, {} object bytes, {} load errors",
            path,
            data.len(),
            rev,
            t0.elapsed().as_micros(),
            interp.ns.nodes.len(),
            interp.object_bytes(),
            interp.load_errors.len()
        ),
        Err(e) => println!(
            "real table {} ({} bytes, rev {}): load error: {}; {} objects so far, {} object bytes",
            path,
            data.len(),
            rev,
            e.describe(),
            interp.ns.nodes.len(),
            interp.object_bytes()
        ),
    }
    // When AML_DUMP is set, print every node the loader created, in arena
    // order, with its name and object kind. This is a debugging aid for
    // reading a real table by hand; it never fails the test.
    if env::var("AML_DUMP").is_ok() {
        for (id, n) in interp.ns.nodes.iter().enumerate() {
            let kind = match &n.obj {
                crate::aml::Obj::Scope => "Scope",
                crate::aml::Obj::Device => "Device",
                crate::aml::Obj::Processor { .. } => "Processor",
                crate::aml::Obj::ThermalZone => "ThermalZone",
                crate::aml::Obj::PowerResource { .. } => "PowerResource",
                crate::aml::Obj::Method(_) => "Method",
                crate::aml::Obj::Mutex { .. } => "Mutex",
                crate::aml::Obj::Event { .. } => "Event",
                crate::aml::Obj::Region(_) => "Region",
                crate::aml::Obj::Field(_) => "Field",
                crate::aml::Obj::External => "External",
                crate::aml::Obj::Integer(_) => "Integer",
                crate::aml::Obj::String(_) => "String",
                crate::aml::Obj::Buffer(_) => "Buffer",
                crate::aml::Obj::Package(_) => "Package",
                crate::aml::Obj::Ref(_) => "Ref",
                crate::aml::Obj::Uninitialized => "Uninitialized",
            };
            let nm = n
                .name
                .iter()
                .take_while(|c| **c != 0)
                .map(|c| *c as char)
                .collect::<String>();
            println!(
                "  node {:>3}  parent {:>3}  {:<12}  {:<14}  children {}",
                id,
                n.parent,
                kind,
                if nm.is_empty() { "-" } else { &nm },
                n.children.len()
            );
        }
        if !interp.load_errors.is_empty() {
            println!("  load errors:");
            for (off, e) in &interp.load_errors {
                println!("    @ {:>5}: {}", off, e.describe());
            }
        }
    }
}

// A copy of the pure byte-scanner from src/acpi_s5.rs (the part that reads the
// first two elements of an `\_S5` package by opcode pattern). It has no
// dependency on the `acpi` module, so it can live here and let the test
// compare the interpreter's `eval \_S5` against the exact numbers the kernel's
// power-off path uses.
const S5_NAME: &[u8] = b"_S5_";
const fn pkg_length_bytes(lead: u8) -> usize { 1 + (lead >> 6) as usize }
fn s5_const_value(aml: &[u8], pos: usize) -> Option<(u8, usize)> {
    match *aml.get(pos)? {
        0x00 => Some((0, 1)),
        0x01 => Some((1, 1)),
        0x0A => Some((aml.get(pos + 1)? & 7, 2)),
        0x0B => Some((u16::from_le_bytes([*aml.get(pos + 1)?, *aml.get(pos + 2)?]) as u8 & 7, 3)),
        0x0C => Some((u32::from_le_bytes([*aml.get(pos + 1)?, *aml.get(pos + 2)?, *aml.get(pos + 3)?, *aml.get(pos + 4)?]) as u8 & 7, 5)),
        _ => None,
    }
}
fn s5_values(aml: &[u8], pos: usize) -> Option<(u8, u8)> {
    if aml.get(pos) != Some(&0x12) { return None; }
    let first = pos + 1 + pkg_length_bytes(*aml.get(pos + 1)?) + 1;
    let (a, used) = s5_const_value(aml, first)?;
    let (b, _) = s5_const_value(aml, first + used)?;
    Some((a, b))
}
fn find_s5(aml: &[u8]) -> Option<(u8, u8)> {
    (1..aml.len().saturating_sub(S5_NAME.len())).find_map(|i| {
        let named = aml[i - 1] == 0x08 || (aml[i - 1] == 0x5C && i >= 2 && aml[i - 2] == 0x08);
        let after = i + S5_NAME.len();
        if named && aml[i..].starts_with(S5_NAME) { s5_values(aml, after) } else { None }
    })
}

/// `acpi eval \_S5` must return the same two SLP_TYP numbers that the byte-scanner
/// in src/acpi_s5.rs finds. Load the real DSDT, eval the package, and compare.
#[test]
fn s5_matches_the_byte_scanner() {
    use crate::aml::{Interpreter, Limits, NoHost, Value};
    let path = std::env::var("AML_TABLE").unwrap_or_else(|_| "/tmp/real-DSDT.bin".into());
    let Ok(data) = std::fs::read(&path) else {
        eprintln!("no AML_TABLE: skipping s5 test");
        return;
    };
    if data.len() < 36 { return; }
    let aml = &data[36..];
    let Some((a, b)) = find_s5(aml) else {
        eprintln!("byte scanner found no _S5");
        return;
    };
    let mut it = Interpreter::new(Box::new(NoHost), 64, Limits::default());
    let load_ok = it.load(&data).is_ok();
    let v = it.eval_path("\\_S5");
    eprintln!("byte scanner _S5 = ({a}, {b}); load_ok={load_ok}; eval \\S5 = {v:?}");
    match v {
        Ok(Value::Package(ref p)) => {
            let nums: Vec<u64> = p.iter().filter_map(|e| match e {
                Value::Integer(n) => Some(*n), _ => None,
            }).take(2).collect();
            eprintln!("interpreter first2 = {nums:?}");
            assert_eq!(nums.get(0).copied(), Some(a as u64), "first SLP_TYP mismatch");
            assert_eq!(nums.get(1).copied(), Some(b as u64), "second SLP_TYP mismatch");
        }
        Ok(other) => panic!("eval \\S5 did not return a package: {other:?}"),
        Err(e) => panic!("eval \\S5 failed: {}", e.describe()),
    }
}

/// Memory-budget guard for the damage workload.
///
/// The rebase's predecessor grew without a bound while mutating and
/// reloading a table a hundred thousand times, reaching ~50 GB in a single
/// test run and choking the build machine. The object-byte budget
/// (`Limits::max_object_bytes`, 1 MiB) exists to make that impossible: every
/// byte a live object holds is charged against it, and a table that would
/// cross it is refused, not grown. This test runs the same shape of workload
/// (random mutations, full-budget loads) and records the highest object-byte
/// total any load ever reached; it must stay far under the budget, and the
/// budget must actually bite when a mutation makes an object grow past it.
#[test]
fn damage_workload_object_bytes_stay_bounded() {
    use crate::aml::{AmlError, Interpreter, Limits, NoHost};

    let mut d = 0xD1B5_4A32u64;
    let next = |d: &mut u64| -> u64 {
        *d ^= *d << 13;
        *d ^= *d >> 7;
        *d ^= *d << 17;
        *d
    };

    let good = crate::build_test_dsdt();
    let mut peak = 0usize;
    for round in 0..20_000u64 {
        let mut t = good.clone();
        for _ in 0..1 + round % 4 {
            if t.len() < 36 {
                break;
            }
            let at = (next(&mut d) % t.len() as u64) as usize;
            match next(&mut d) % 4 {
                0 => t[at] = next(&mut d) as u8,
                1 => t[at] ^= 1 << (next(&mut d) % 8),
                2 => {
                    t.remove(at);
                }
                _ => t.truncate(at.max(36)),
            }
        }
        let len = t.len() as u32;
        if t.len() >= 8 {
            t[4..8].copy_from_slice(&len.to_le_bytes());
        }
        let mut m = Interpreter::new(Box::new(NoHost), 64, Limits::default());
        let _ = m.load(&t);
        peak = peak.max(m.object_bytes());
    }

    let budget = Limits::default().max_object_bytes;

    // The budget must actually bite: twenty named 64 KiB buffers total
    // 1.25 MiB, past the 1 MiB budget, so the later definitions are refused
    // with a MemoryBudget load error instead of allocated.
    let big = over_budget_table();
    let mut m = Interpreter::new(Box::new(NoHost), 64, Limits::default());
    let _ = m.load(&big);
    let big_peak = m.object_bytes();
    let budget_hits = m
        .load_errors
        .iter()
        .filter(|(_, e)| matches!(e, AmlError::MemoryBudget(_)))
        .count();

    println!(
        "damage workload: 20000 mutated loads, peak object bytes {} ({} KiB); over-budget table ({} bytes) stopped at {} KiB with {} memory-budget errors; budget {} KiB",
        peak,
        peak / 1024,
        big.len(),
        big_peak / 1024,
        budget_hits,
        budget / 1024
    );
    assert!(peak < budget, "peak object bytes {peak} reached the budget {budget}");
    assert!(big_peak < budget, "over-budget table held {big_peak} past the budget {budget}");
    assert!(budget_hits > 0, "the 1.25 MiB buffer table never hit the memory budget");
}

/// A table of twenty named 64 KiB buffers: 1.25 MiB total, past the 1 MiB
/// object-byte budget, so a robust load must stop charging and report
/// MemoryBudget rather than allocate the rest.
fn over_budget_table() -> Vec<u8> {
    let mut names = Vec::new();
    for n in 0..20u32 {
        // Name segment "B<n>" padded with "_" to four characters.
        let name = [b'B', b'0' + (n / 10) as u8, b'0' + (n % 10) as u8, b'_'];
        // 0x11 buffer: pkglen, then [size-expression, bytes] (no count byte),
        // mirroring the `buffer` helper the accept tests use.
        let mut body = Vec::new();
        let mut size = vec![0x0C]; // 4-byte integer
        size.extend_from_slice(&(65536u32).to_le_bytes());
        body.extend_from_slice(&size);
        body.extend(core::iter::repeat(0x5A).take(65536));
        let mut buf = vec![0x11];
        buf.extend(pkglen(body.len()));
        buf.extend_from_slice(&body);
        // 0x08 Name: name, term (no pkglen in this dialect, as in `name_obj`).
        let mut name_op = vec![0x08];
        name_op.extend_from_slice(&name);
        name_op.extend_from_slice(&buf);
        names.push(name_op);
    }
    // Wrap in a scope; the table header matches the one the tests use.
    let term = names.concat();
    let mut content = vec![b'T', b'E', b'S', b'T'];
    content.extend_from_slice(&term);
    let mut scope = vec![0x10];
    scope.extend(pkglen(content.len()));
    scope.extend_from_slice(&content);
    let mut dsdt = Vec::new();
    dsdt.extend_from_slice(b"DSDT");
    dsdt.extend_from_slice(&0u32.to_le_bytes());
    dsdt.push(0x02);
    dsdt.push(0x00);
    dsdt.extend_from_slice(b"BRAMBL");
    dsdt.extend_from_slice(b"BUDGET\0\0"); // 8-byte OEM table id
    dsdt.extend_from_slice(&0u32.to_le_bytes());
    dsdt.extend_from_slice(b"BRAM");
    dsdt.extend_from_slice(&0u32.to_le_bytes());
    dsdt.extend_from_slice(&scope);
    let len = dsdt.len() as u32;
    dsdt[4..8].copy_from_slice(&len.to_le_bytes());
    dsdt
}

/// The AML package-length bytes (20-aml 3.2.1) for a body of `n` bytes: the
/// encoded length includes the pkglen bytes themselves.
fn pkglen(n: usize) -> Vec<u8> {
    if n + 1 < 64 {
        vec![(n + 1) as u8]
    } else if n + 2 < 1 << 12 {
        let l = n + 2;
        vec![0x40 | (l & 15) as u8, (l >> 4) as u8]
    } else if n + 3 < 1 << 20 {
        let l = n + 3;
        vec![0x80 | (l & 15) as u8, (l >> 4) as u8, (l >> 12) as u8]
    } else {
        let l = n + 4;
        vec![0xC0 | (l & 15) as u8, (l >> 4) as u8, (l >> 12) as u8, (l >> 20) as u8]
    }
}

