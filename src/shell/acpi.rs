//! The `acpi` command: a read-only window on the firmware's ACPI tables.
//!
//! Written from the ACPI 6.4 specification (the only source used):
//! - 20-aml: the AML that a loaded namespace is built from.
//! - 05-model: the namespace the objects live in (the predefined methods the
//!   `list` and `temp` subcommands read: `_HID`/`_CID`/`_STA`, `_TMP`/`_PSV`/
//!   `_HOT`/`_CRT`).
//!
//! Subcommands:
//! - `acpi save` writes every table the firmware named as `acpi-<name>.bin`,
//!   through the same `vfs::save` the boot log uses. It reads the raw bytes,
//!   so it works even when the interpreter cannot make sense of a table.
//! - `acpi list` prints the devices (with `_HID`, `_CID`, `_STA`), the thermal
//!   zones and the processors, in namespace order.
//! - `acpi eval \PATH` evaluates one object (a method is run without
//!   arguments, a data object is read) and prints the result.
//! - `acpi temp` prints `_TMP`, `_PSV`, `_HOT`, `_CRT` of every thermal zone,
//!   in degrees.
//!
//! The command is root-only (it maps device memory and reads system memory).
//! It is read-only: the `KernelHost` it runs on refuses every region write
//! (counted and reported, never made). It never panics on a malformed table.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write as _;

use super::commands::{Ctx, Out};
use crate::acpi;
use crate::aml::{self, format_value, Interpreter, KernelHost, Limits, NameSeg, Obj, Value};
use crate::clock;
use crate::vfs;
use crate::println;

/// Microseconds since the start, for the cost lines the command reports.
fn now_us() -> u64 {
    clock::now_ns() / 1000
}

/// The four-character names the predefined methods use in the AML.
const HID: NameSeg = [b'_', b'H', b'I', b'D'];
const CID: NameSeg = [b'_', b'C', b'I', b'D'];
const STA: NameSeg = [b'_', b'S', b'T', b'A'];
const TMP: NameSeg = [b'_', b'T', b'M', b'P'];
const PSV: NameSeg = [b'_', b'P', b'S', b'V'];
const HOT: NameSeg = [b'_', b'H', b'O', b'T'];
const CRT: NameSeg = [b'_', b'C', b'R', b'T'];

pub fn acpi(ctx: &mut Ctx, args: &[String], _input: Option<&[u8]>, out: &mut Out) -> i32 {
    if ctx.user.uid != 0 {
        println!("acpi: must be root");
        return 1;
    }
    match args.first().map(|s| s.as_str()) {
        Some("save") => save(ctx, &args[1..], out),
        Some("list") => list(ctx, out),
        Some("eval") => eval(ctx, args, out),
        Some("temp") => temp(ctx, out),
        Some("report") => report(ctx, out),
        Some(h) => {
            println!("acpi: unknown subcommand {h}");
            println!("usage: acpi save | list | eval \\PATH | temp | report");
            1
        }
        None => {
            println!("usage: acpi save | list | eval \\PATH | temp | report");
            1
        }
    }
}

/// A value rendered as a printable string.
fn value_str(v: &Value) -> String {
    let mut s = String::new();
    format_value(v, &mut s);
    s
}

/// A member rendered for `acpi list`: the value, or `?` with the reason when
/// it is absent or its method fails to evaluate (the walk then goes on).
fn member_str(interp: &mut Interpreter, node: aml::NodeId, name: &NameSeg) -> String {
    match interp.read_named_reason(node, name) {
        Ok(Some(v)) => value_str(&v),
        Ok(None) => String::from("? (no such member)"),
        Err(e) => format!("? ({})", e.describe()),
    }
}

/// A member's integer value, for `acpi temp`: `Some(tenths)` when it reads as a
/// number, `None` when it is absent or not a number (the reason is in the
/// value's own rendering; the caller shows `?` for it).
fn member_tenths(interp: &mut Interpreter, node: aml::NodeId, name: &NameSeg) -> Option<u64> {
    match interp.read_named_reason(node, name) {
        Ok(Some(v)) => match v {
            Value::Integer(x) => Some(x),
            _ => None,
        },
        _ => None,
    }
}

/// Degrees Celsius from tenths of a kelvin, one decimal place: the tenths minus
/// 2732, rendered as a signed fixed-point number.
fn celsius(tenths_kelvin: Option<u64>) -> String {
    let Some(k) = tenths_kelvin else {
        return String::from("?");
    };
    let signed = k as i64 - 2732;
    let neg = signed < 0;
    let a = if neg { -signed } else { signed };
    format!("{}{}.{:1}", if neg { "-" } else { "" }, a / 10, a % 10)
}

/// The full `\`-prefixed path of a namespace node, built from its ancestors.
fn node_path(ns: &aml::Namespace, node: aml::NodeId) -> String {
    let mut parts = Vec::new();
    let mut cur = Some(node);
    while let Some(c) = cur {
        if c == aml::ROOT {
            break;
        }
        parts.push(aml::string_of(&ns.nodes[c].name));
        cur = Some(ns.nodes[c].parent);
    }
    parts.reverse();
    format!("\\{}", parts.join("."))
}

/// What a namespace node is, for the walk: nothing, a device, a thermal zone,
/// or a processor (with its UID).
#[derive(Clone, Copy)]
enum Kind {
    Device,
    Zone,
    Proc(u32),
}

/// The DSDT (then the SSDTs) loaded into a fresh interpreter. The integer
/// width follows the DSDT's revision (ACPI 2.0+ is 64-bit).
fn build_namespace() -> Result<Interpreter, aml::AmlError> {
    let tables = acpi::table_list()
        .map_err(|e| aml::AmlError::Other(format!("cannot re-walk the table list: {:?}", e)))?;
    let dsdt = tables
        .iter()
        .find(|t| &t.sig == b"DSDT")
        .ok_or_else(|| aml::AmlError::Other(String::from("no DSDT in the table list")))?;
    let bytes = acpi::table_bytes(dsdt.addr, dsdt.len)
        .ok_or_else(|| aml::AmlError::Other(String::from("the DSDT is no longer readable")))?;
    let rev = bytes.get(8).copied().unwrap_or(0);
    let width = if rev >= 2 { 64 } else { 32 };
    // The budget grows with what the firmware brought: the names and method
    // bodies of a table take a few times its own size.
    let aml: usize = tables.iter().filter(|t| &t.sig == b"DSDT" || &t.sig == b"SSDT").map(|t| t.len as usize).sum();
    let limits = Limits { max_object_bytes: (1 << 20) + (aml * 8).min(7 << 20), ..Limits::default() };
    let mut interp = Interpreter::new(Box::new(KernelHost::new()), width, limits);
    let t0 = now_us();
    interp.load(&bytes)?;
    // Supplemental SSDTs; a bad one is skipped, not fatal to the whole load.
    for t in tables.iter().filter(|t| &t.sig == b"SSDT") {
        if let Some(b) = acpi::table_bytes(t.addr, t.len) {
            if let Err(e) = interp.load(&b) {
                println!("acpi: skipped a bad SSDT: {}", e.describe());
            }
        }
    }
    let nodes = interp.ns.nodes.len();
    println!(
        "acpi: namespace loaded in {} us ({} nodes, {} KiB of AML)",
        now_us() - t0,
        nodes,
        bytes.len() / 1024
    );
    Ok(interp)
}

/// The ASCII name of a four-character table signature, e.g. `DSDT`.
fn sig_name(sig: &[u8; 4]) -> String {
    let b: Vec<u8> = sig.iter().map(|c| if c.is_ascii_alphanumeric() { *c } else { b'_' }).collect();
    String::from_utf8(b).unwrap_or_default()
}

/// Append the refused-write count to the output, when there are any.
fn report_writes(interp: &Interpreter, text: &mut String) {
    let w = interp.host_write_count();
    if w > 0 {
        let _ = writeln!(text, "acpi: {} region write(s) refused (not made)", w);
    }
}

/// `acpi save` (every table) or `acpi save SIG` (one signature). The bytes are
/// read straight off the identity map - no interpreter is involved - so a table
/// works even when the AML in it cannot be understood. Several tables that
/// share a signature (the SSDTs) are numbered in list order: `acpi-SSDT1.bin`,
/// `acpi-SSDT2.bin`, ...
fn save(ctx: &mut Ctx, args: &[String], out: &mut Out) -> i32 {
    let t0 = now_us();
    let want: Option<[u8; 4]> = if args.is_empty() {
        None
    } else if args[0].len() == 4 {
        Some([
            args[0].as_bytes()[0],
            args[0].as_bytes()[1],
            args[0].as_bytes()[2],
            args[0].as_bytes()[3],
        ])
    } else {
        let mut text = String::new();
        let _ = writeln!(text, "acpi: a signature is four letters, e.g. acpi save FACP");
        ctx.emit(out, text.as_bytes());
        return 1;
    };
    let tables = match acpi::table_list() {
        Ok(t) => t,
        Err(e) => {
            let mut text = String::new();
            let _ = writeln!(text, "acpi: cannot re-walk the tables: {:?}", e);
            ctx.emit(out, text.as_bytes());
            return 1;
        }
    };
    let kept: Vec<&acpi::TableRef> =
        tables.iter().filter(|t| want.is_none() || want == Some(t.sig)).collect();
    if kept.is_empty() {
        let mut text = String::new();
        let _ = writeln!(text, "acpi: no tables found");
        ctx.emit(out, text.as_bytes());
        return 1;
    }
    let mut text = String::new();
    let mut saved = 0usize;
    let mut seen: Vec<[u8; 4]> = Vec::new();
    for t in &kept {
        // A signature that occurs more than once is numbered; a singleton is not.
        let total = kept.iter().filter(|x| x.sig == t.sig).count();
        let occ = seen.iter().filter(|&p| *p == t.sig).count() + 1;
        seen.push(t.sig);
        let fname = if total > 1 {
            format!("acpi-{}{}.bin", sig_name(&t.sig), occ)
        } else {
            format!("acpi-{}.bin", sig_name(&t.sig))
        };
        match acpi::table_bytes(t.addr, t.len) {
            Some(data) => match vfs::with(|v| {
                if v.can_save() {
                    v.save(&fname, &data)
                } else {
                    Err(vfs::Error::ReadOnly)
                }
            }) {
                Some(Ok(())) => {
                    saved += 1;
                    let _ = writeln!(text, "{fname} ({} bytes)", data.len());
                }
                _ => {
                    let _ = writeln!(
                        text,
                        "{fname} (not saved: the volume is busy or read-only)"
                    );
                }
            },
            None => {
                let _ = writeln!(
                    text,
                    "{fname} (no longer readable at its original address)"
                );
            }
        }
    }
    let _ = writeln!(text, "acpi: saved {} of {} tables", saved, kept.len());
    let _ = writeln!(text, "acpi: save took {} us", now_us() - t0);
    ctx.emit(out, text.as_bytes());
    0
}

/// A depth-first walk of the namespace that, for each node, records its
/// `Kind` and its path (pulled out under an immutable borrow) and returns the
/// children to visit next.
fn classify(interp: &Interpreter, node: aml::NodeId) -> (Option<Kind>, String, Vec<aml::NodeId>) {
    let ns = &interp.ns;
    let n = &ns.nodes[node];
    let kind = match &n.obj {
        Obj::Device => Some(Kind::Device),
        Obj::ThermalZone => Some(Kind::Zone),
        Obj::Processor { id, .. } => Some(Kind::Proc(*id)),
        _ => None,
    };
    (kind, node_path(ns, node), n.children.clone())
}

/// The `acpi list` walk, as a string: every device (with `_HID`, `_CID`,
/// `_STA`), thermal zone and processor, in namespace order, then the summary.
/// Shared by the `list` and `report` subcommands.
fn list_lines(interp: &mut Interpreter) -> String {
    let mut text = String::new();
    let mut devices = 0;
    let mut zones = 0;
    let mut procs = 0;
    let mut stack = vec![aml::ROOT];
    while let Some(node) = stack.pop() {
        let (kind, path, children) = classify(interp, node);
        match kind {
            Some(Kind::Device) => {
                devices += 1;
                let _ = writeln!(
                    text,
                    "device {}  _HID={}  _CID={}  _STA={}",
                    path,
                    member_str(interp, node, &HID),
                    member_str(interp, node, &CID),
                    member_str(interp, node, &STA)
                );
            }
            Some(Kind::Zone) => {
                zones += 1;
                let _ = writeln!(text, "thermal  {}", path);
            }
            Some(Kind::Proc(id)) => {
                procs += 1;
                let _ = writeln!(text, "processor {}  uid={}", path, id);
            }
            _ => {}
        }
        for &c in children.iter().rev() {
            stack.push(c);
        }
    }
    let _ = writeln!(
        text,
        "acpi: {} devices, {} thermal zones, {} processors",
        devices, zones, procs
    );
    text
}

fn list(ctx: &mut Ctx, out: &mut Out) -> i32 {
    let t0 = now_us();
    let mut interp = match build_namespace() {
        Ok(i) => i,
        Err(e) => {
            println!("acpi: cannot load the namespace: {}", e.describe());
            return 1;
        }
    };
    let mut text = list_lines(&mut interp);
    report_writes(&interp, &mut text);
    let _ = writeln!(text, "acpi: list took {} us", now_us() - t0);
    ctx.emit(out, text.as_bytes());
    0
}

fn eval(ctx: &mut Ctx, args: &[String], out: &mut Out) -> i32 {
    let t0 = now_us();
    let Some(path) = args.get(1) else {
        println!("usage: acpi eval \\PATH");
        return 1;
    };
    let mut interp = match build_namespace() {
        Ok(i) => i,
        Err(e) => {
            println!("acpi: cannot load the namespace: {}", e.describe());
            return 1;
        }
    };
    let mut text = String::new();
    match interp.eval_path(path) {
        Ok(v) => {
            let _ = writeln!(text, "{} = {}", path, value_str(&v));
            report_writes(&interp, &mut text);
            let _ = writeln!(text, "acpi: eval took {} us", now_us() - t0);
            ctx.emit(out, text.as_bytes());
            0
        }
        Err(e) => {
            let _ = writeln!(text, "acpi: {} : {}", path, e.describe());
            ctx.emit(out, text.as_bytes());
            1
        }
    }
}

fn temp(ctx: &mut Ctx, out: &mut Out) -> i32 {
    let t0 = now_us();
    let mut interp = match build_namespace() {
        Ok(i) => i,
        Err(e) => {
            println!("acpi: cannot load the namespace: {}", e.describe());
            return 1;
        }
    };
    let mut text = temp_lines(&mut interp);
    report_writes(&interp, &mut text);
    let _ = writeln!(text, "acpi: temp took {} us", now_us() - t0);
    ctx.emit(out, text.as_bytes());
    0
}

/// The `acpi temp` walk, as a string: `_TMP`, `_PSV`, `_HOT`, `_CRT` of every
/// thermal zone, in degrees. Shared by the `temp` and `report` subcommands.
fn temp_lines(interp: &mut Interpreter) -> String {
    let mut text = String::new();
    let zones: Vec<(aml::NodeId, String)> = {
        let mut v = Vec::new();
        let mut stack = vec![aml::ROOT];
        while let Some(node) = stack.pop() {
            let (kind, path, children) = classify(interp, node);
            if matches!(kind, Some(Kind::Zone)) {
                v.push((node, path));
            }
            for &c in children.iter().rev() {
                stack.push(c);
            }
        }
        v
    };
    if zones.is_empty() {
        let _ = writeln!(text, "acpi: no thermal zones");
    }
    for (node, path) in zones {
        let _ = writeln!(
            text,
            "{}  _TMP={} C  _PSV={} C  _HOT={} C  _CRT={} C",
            path,
            celsius(member_tenths(interp, node, &TMP)),
            celsius(member_tenths(interp, node, &PSV)),
            celsius(member_tenths(interp, node, &HOT)),
            celsius(member_tenths(interp, node, &CRT))
        );
    }
    text
}

/// The firmware's thermal limits, for the package thermal path: `_PSV`
/// (passive) and `_CRT` (critical) of the first thermal zone, in whole degrees
/// Celsius. `None` when there is no thermal zone or the methods do not read as
/// numbers, in which case the caller uses the Tjmax fallback.
pub fn read_thermal_limits() -> Option<crate::thermal::Limits> {
    let mut interp = build_namespace().ok()?;
    let zone = {
        let mut found = None;
        let mut stack = vec![aml::ROOT];
        while let Some(node) = stack.pop() {
            let (kind, _path, children) = classify(&mut interp, node);
            if matches!(kind, Some(Kind::Zone)) {
                found = Some(node);
                break;
            }
            for &c in children.iter().rev() {
                stack.push(c);
            }
        }
        found
    }?;
    let passive = member_tenths(&mut interp, zone, &PSV)?;
    let critical = member_tenths(&mut interp, zone, &CRT)?;
    Some(crate::thermal::Limits {
        passive: tenths_to_celsius(passive),
        critical: tenths_to_celsius(critical),
        firm: true,
    })
}

/// Whole degrees Celsius from the ACPI tenths of a kelvin the zone methods
/// return: `tenths / 10 - 273`, the integer form of [`celsius`].
fn tenths_to_celsius(tenths_kelvin: u64) -> i32 {
    (tenths_kelvin as i64 / 10 - 273) as i32
}

/// `acpi report` runs `list`, `eval \_S5`, and `temp` against one namespace
/// load, then `save`, and writes the combined text to `acpi-report.txt` in the
/// saved folder. The file is the offline record of what the firmware's tables
/// say; it is also where the boot log points when a table misbehaves.
fn report(ctx: &mut Ctx, out: &mut Out) -> i32 {
    let t0 = now_us();
    let mut interp = match build_namespace() {
        Ok(i) => i,
        Err(e) => {
            println!("acpi: cannot load the namespace: {}", e.describe());
            return 1;
        }
    };
    let mut text = String::new();
    let _ = writeln!(text, "=== acpi list ===");
    text.push_str(&list_lines(&mut interp));
    let _ = writeln!(text, "\n=== acpi eval \\_S5 ===");
    match interp.eval_path("\\_S5") {
        Ok(v) => { let _ = writeln!(text, "\\_S5 = {}", value_str(&v)); }
        Err(e) => { let _ = writeln!(text, "\\_S5 : {}", e.describe()); }
    }
    let _ = writeln!(text, "\n=== acpi temp ===");
    text.push_str(&temp_lines(&mut interp));
    let _ = writeln!(text, "\nacpi: report built in {} us", now_us() - t0);
    // A report is meant to be read: mirror the full text to the console as
    // well, so it lands on the serial line even when the terminal is on a
    // framebuffer the reader cannot see.
    for line in text.lines() {
        println!("{}", line);
    }
    // Write the combined text to the saved folder; the .bin tables are written
    // by `save` below so the report and its raw tables land together.
    match vfs::with(|v| {
        if v.can_save() { v.save("acpi-report.txt", text.as_bytes()) } else { Err(vfs::Error::ReadOnly) }
    }) {
        Some(Ok(())) => {
            let mut msg = String::new();
            let _ = writeln!(msg, "acpi: wrote acpi-report.txt ({} bytes)", text.len());
            ctx.emit(out, msg.as_bytes());
        }
        _ => {
            let mut msg = String::new();
            let _ = writeln!(msg, "acpi: could not write acpi-report.txt (volume read-only)");
            ctx.emit(out, msg.as_bytes());
        }
    }
    save(ctx, &[], out);
    0
}
