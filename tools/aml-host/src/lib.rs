//! Host tests for the AML interpreter: they include the exact kernel module
//! (src/aml) and drive it over a synthetic operation-region buffer, using
//! hand-assembled AML byte streams (no other implementation's code).
#![cfg_attr(not(test), no_std)]
#![allow(dead_code)]
extern crate alloc;

#[path = "../../../src/aml/mod.rs"]
mod aml;

use aml::{Host, Space};
use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

/// A synthetic host: SystemMemory over a `Vec<u8>` window, SystemIO over a
/// port map. Everything else fails cleanly (a region in an unsupported space
/// reports a field-access error rather than doing anything unsafe).
struct MemHost {
    base: u64,
    ram: Vec<u8>,
    io: BTreeMap<u64, u8>,
}

impl MemHost {
    fn new(base: u64, size: usize) -> Self {
        MemHost { base, ram: vec![0u8; size], io: BTreeMap::new() }
    }
}

impl Host for MemHost {
    fn region_read(&mut self, space: Space, addr: u64, out: &mut [u8]) -> bool {
        match space {
            Space::SystemMemory => {
                let off = addr.wrapping_sub(self.base) as usize;
                for i in 0..out.len() {
                    let idx = off + i;
                    if idx >= self.ram.len() {
                        return false;
                    }
                    out[i] = self.ram[idx];
                }
                true
            }
            Space::SystemIO => {
                for i in 0..out.len() {
                    out[i] = self.io.get(&(addr + i as u64)).copied().unwrap_or(0);
                }
                true
            }
            _ => false,
        }
    }
    fn region_write(&mut self, space: Space, addr: u64, data: &[u8]) -> bool {
        match space {
            Space::SystemMemory => {
                let off = addr.wrapping_sub(self.base) as usize;
                for i in 0..data.len() {
                    let idx = off + i;
                    if idx >= self.ram.len() {
                        return false;
                    }
                    self.ram[idx] = data[i];
                }
                true
            }
            Space::SystemIO => {
                for i in 0..data.len() {
                    self.io.insert(addr + i as u64, data[i]);
                }
                true
            }
            _ => false,
        }
    }
}

// ---------------- AML byte-stream builders (hand-assembled, no ASL tool) ----------------

fn name_seg4(s: &str) -> [u8; 4] {
    let mut seg = [b'_'; 4];
    for (i, c) in s.chars().take(4).enumerate() {
        seg[i] = c as u8;
    }
    seg
}

/// Encode a value as a PkgLength (1-4 bytes).
fn pkg_len_only(n: u32) -> Vec<u8> {
    if n < 0x40 {
        vec![n as u8]
    } else if n < 0x1000 {
        vec![0b01000000 | ((n & 0x0F) as u8), ((n >> 4) & 0xFF) as u8]
    } else if n < 0x100000 {
        vec![
            0b10000000 | ((n & 0x0F) as u8),
            ((n >> 4) & 0xFF) as u8,
            ((n >> 12) & 0xFF) as u8,
        ]
    } else {
        vec![
            0b11000000 | ((n & 0x0F) as u8),
            ((n >> 4) & 0xFF) as u8,
            ((n >> 12) & 0xFF) as u8,
            ((n >> 20) & 0x0F) as u8,
        ]
    }
}

/// Emit `PkgLength + content`, choosing the length's size class so the
/// announced total (PkgLength bytes + content) is self-consistent.
fn pkg(content: &[u8]) -> Vec<u8> {
    let clen = content.len();
    let plen = if 1 + clen < 0x40 {
        pkg_len_only(1 + clen as u32)
    } else if 2 + clen < 0x1000 {
        pkg_len_only(2 + clen as u32)
    } else if 3 + clen < 0x100000 {
        pkg_len_only(3 + clen as u32)
    } else {
        pkg_len_only(4 + clen as u32)
    };
    let mut out = plen;
    out.extend_from_slice(content);
    out
}

fn byte_const(v: u8) -> Vec<u8> {
    vec![0x0A, v]
}
fn dword_const(v: u32) -> Vec<u8> {
    vec![
        0x0C,
        (v & 0xFF) as u8,
        ((v >> 8) & 0xFF) as u8,
        ((v >> 16) & 0xFF) as u8,
        ((v >> 24) & 0xFF) as u8,
    ]
}
fn name_obj(name: &str, data: Vec<u8>) -> Vec<u8> {
    let mut content = Vec::new();
    content.extend_from_slice(&name_seg4(name));
    content.extend_from_slice(&data);
    let mut out = vec![0x08];
    out.extend_from_slice(&content);
    out
}
fn method(name: &str, num_args: u8, body: Vec<u8>) -> Vec<u8> {
    let mut content = Vec::new();
    content.extend_from_slice(&name_seg4(name));
    content.push(num_args & 0b0000_0111);
    content.extend_from_slice(&body);
    let mut out = vec![0x14];
    out.extend(pkg(&content));
    out
}
fn op_region(name: &str, space: u8, offset: u32, length: u32) -> Vec<u8> {
    // OpRegion has no PkgLength (20-aml 0x5B 0x80): name, space, offset, length.
    let mut out = vec![0x5B, 0x80];
    out.extend_from_slice(&name_seg4(name));
    out.push(space);
    out.extend_from_slice(&dword_const(offset));
    out.extend_from_slice(&dword_const(length));
    out
}
fn field_unit(name: &str, bits: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&name_seg4(name));
    out.extend_from_slice(&pkg_len_only(bits));
    out
}
fn field(region_name: &str, flags: u8, units: Vec<u8>) -> Vec<u8> {
    let mut content = Vec::new();
    content.extend_from_slice(&name_seg4(region_name));
    content.push(flags);
    content.extend_from_slice(&units);
    let mut out = vec![0x5B, 0x81];
    out.extend(pkg(&content));
    out
}
fn scope(name: &str, term_list: Vec<u8>) -> Vec<u8> {
    let mut content = Vec::new();
    content.extend_from_slice(&name_seg4(name));
    content.extend_from_slice(&term_list);
    let mut out = vec![0x10];
    out.extend(pkg(&content));
    out
}

/// The full synthetic DSDT used by the tests.
fn build_test_dsdt() -> Vec<u8> {
    let fields = {
        let mut f = Vec::new();
        f.extend(field_unit("F0", 8));
        f.extend(field_unit("F1", 8));
        f
    };
    let region = op_region("REG0", 0x00, 0x1000, 0x10);
    let field_term = field("REG0", 0x01, fields); // ByteAcc
    let w1 = name_obj("W1", byte_const(42));

    let ret_body = {
        let mut b = Vec::new();
        b.push(0xA4);
        b.extend(byte_const(5));
        b
    };
    let ret = method("RET", 0, ret_body);

    let add_body = {
        let mut b = Vec::new();
        b.push(0x70);
        b.push(0x00);
        b.push(0x60); // Store (0, Local0)
        b.push(0x72);
        b.push(0x68);
        b.push(0x69);
        b.push(0x60); // Add (Arg0, Arg1, Local0)
        b.push(0xA4);
        b.push(0x60); // Return (Local0)
        b
    };
    let add = method("ADD", 2, add_body);

    let cnt_body = {
        let while_body = {
            let mut wb = Vec::new();
            wb.push(0x72);
            wb.push(0x61);
            wb.push(0x01);
            wb.push(0x61); // Add (Local1, 1, Local1)
            wb.push(0x74);
            wb.push(0x60);
            wb.push(0x01);
            wb.push(0x60); // Subtract (Local0, 1, Local0)
            wb
        };
        let pred = vec![0x60]; // Local0
        let while_content = {
            let mut wc = Vec::new();
            wc.extend_from_slice(&pred);
            wc.extend_from_slice(&while_body);
            wc
        };
        let mut b = Vec::new();
        b.push(0x70);
        b.push(0x68);
        b.push(0x60); // Store (Arg0, Local0)
        b.push(0x70);
        b.push(0x00);
        b.push(0x61); // Store (0, Local1)
        b.push(0xA2);
        b.extend(pkg(&while_content));
        b.push(0xA4);
        b.push(0x61); // Return (Local1)
        b
    };
    let cnt = method("CNT", 1, cnt_body);

    // A predefined-style method with a capital letter in the name: `_S5`.
    // The case-insensitivity test evaluates it with a lowercase `s`.
    let s5_body = {
        let mut b = Vec::new();
        b.push(0xA4);
        b.extend(byte_const(7));
        b
    };
    let s5 = method("_S5", 0, s5_body);

    let mut term_list = Vec::new();
    term_list.extend(&region);
    term_list.extend(&field_term);
    term_list.extend(&w1);
    term_list.extend(&ret);
    term_list.extend(&add);
    term_list.extend(&cnt);
    term_list.extend(&s5);

    let scope_term = scope("TEST", term_list);

    let mut dsdt = Vec::new();
    dsdt.extend_from_slice(b"DSDT");
    dsdt.extend_from_slice(&0u32.to_le_bytes());
    dsdt.push(0x02);
    dsdt.push(0x00);
    dsdt.extend_from_slice(b"BRAMBL");
    dsdt.extend_from_slice(b"AMLTEST\0");
    dsdt.extend_from_slice(&0u32.to_le_bytes());
    dsdt.extend_from_slice(b"BRAM");
    dsdt.extend_from_slice(&0u32.to_le_bytes());
    dsdt.extend(&scope_term);
    let len = dsdt.len() as u32;
    dsdt[4..8].copy_from_slice(&len.to_le_bytes());
    dsdt
}

#[cfg(test)]
mod tests {
    use super::*;
    use aml::{Limits, NoHost, Interpreter};

    fn interp_with_dsdt() -> Interpreter {
        let mut host = MemHost::new(0x1000, 16);
        host.ram[0] = 0xAB;
        host.ram[1] = 0xCD;
        let mut interp = Interpreter::new(Box::new(host), 64, Limits::default());
        let dsdt = build_test_dsdt();
        assert!(interp.load(&dsdt).is_ok(), "DSDT failed to load");
        interp
    }

    #[test]
    fn loads_and_reads_named_integer() {
        let mut i = interp_with_dsdt();
        let v = i.get("\\TEST.W1").expect("W1 not found");
        match v {
            aml::Value::Integer(n) => assert_eq!(n, 42),
            other => panic!("expected integer, got {:?}", other),
        }
    }

    #[test]
    fn reads_memory_region_field() {
        let mut i = interp_with_dsdt();
        assert_eq!(i.read_field("\\TEST.F0").expect("F0"), 0xAB);
        assert_eq!(i.read_field("\\TEST.F1").expect("F1"), 0xCD);
    }

    #[test]
    fn method_returns_constant() {
        let mut i = interp_with_dsdt();
        let v = i.invoke_path("\\TEST.RET", &[]).expect("RET");
        match v {
            aml::Value::Integer(n) => assert_eq!(n, 5),
            other => panic!("expected integer, got {:?}", other),
        }
    }

    #[test]
    fn method_adds_two_args() {
        let mut i = interp_with_dsdt();
        let v = i.invoke_path("\\TEST.ADD", &[10, 32]).expect("ADD");
        match v {
            aml::Value::Integer(n) => assert_eq!(n, 42),
            other => panic!("expected integer, got {:?}", other),
        }
    }

    #[test]
    fn method_while_loop_counts() {
        let mut i = interp_with_dsdt();
        let v = i.invoke_path("\\TEST.CNT", &[5]).expect("CNT");
        match v {
            aml::Value::Integer(n) => assert_eq!(n, 5),
            other => panic!("expected integer, got {:?}", other),
        }
    }

    #[test]
    fn unknown_name_is_a_clean_error() {
        let mut i = interp_with_dsdt();
        let r = i.get("\\NOPE.NOPE");
        assert!(r.is_err());
    }

    #[test]
    fn nohost_region_read_fails_cleanly() {
        // A method that reads a region with a NoHost reports a field-access
        // error rather than panicking. (We reuse the loaded DSDT but swap the
        // host is not trivial, so instead just verify NoHost fails a read.)
        let mut h = NoHost;
        let mut buf = [0u8; 4];
        assert!(!h.region_read(Space::SystemMemory, 0x1000, &mut buf));
    }

    // The `acpi eval` entry point: resolves a path and returns its value,
    // invoking it when it is a method, reading it when it is a data object.

    #[test]
    fn eval_path_reads_data_object() {
        let mut i = interp_with_dsdt();
        let v = i.eval_path("\\TEST.W1").expect("W1 via eval_path");
        match v {
            aml::Value::Integer(n) => assert_eq!(n, 42),
            other => panic!("expected integer, got {:?}", other),
        }
    }

    #[test]
    fn eval_path_invokes_method() {
        let mut i = interp_with_dsdt();
        let v = i.eval_path("\\TEST.RET").expect("RET via eval_path");
        match v {
            aml::Value::Integer(n) => assert_eq!(n, 5),
            other => panic!("expected integer, got {:?}", other),
        }
    }

    #[test]
    fn eval_path_unknown_is_a_clean_error() {
        let mut i = interp_with_dsdt();
        assert!(i.eval_path("\\NOPE.NOPE").is_err());
    }

    // ACPI names are case-insensitive (05-model 5.2): the DSDT defines `_S5`
    // with a capital `S`, but a caller typing `\TEST._s5` must match it.
    #[test]
    fn eval_path_is_case_insensitive() {
        let mut i = interp_with_dsdt();
        let v = i.eval_path("\\TEST._s5").expect("_s5 via eval_path (case-insensitive)");
        match v {
            aml::Value::Integer(7) => {}
            other => panic!("expected _S5=7, got {:?}", other),
        }
    }

    // The `acpi list`/`temp` helper: read a named child of a node, invoking it
    // when it is a method.

    fn node_by_name(i: &Interpreter, name: &str) -> Option<aml::NodeId> {
        let ns = &i.ns;
        ns.nodes
            .iter()
            .enumerate()
            .find(|(_, n)| n.name == name_seg4(name))
            .map(|(idx, _)| idx)
    }

    #[test]
    fn read_named_reads_child_and_invokes_method() {
        let mut i = interp_with_dsdt();
        let test_node = node_by_name(&i, "TEST").expect("TEST scope");
        match i.read_named(test_node, &name_seg4("W1")) {
            Some(aml::Value::Integer(42)) => {}
            other => panic!("expected W1=42, got {:?}", other),
        }
        match i.read_named(test_node, &name_seg4("RET")) {
            Some(aml::Value::Integer(5)) => {}
            other => panic!("expected RET=5, got {:?}", other),
        }
        assert!(i.read_named(test_node, &name_seg4("NOPE")).is_none());
    }
}

#[cfg(test)]
mod accept;
mod real;
