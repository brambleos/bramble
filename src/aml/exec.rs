//! AML execution: the term-list walker, definitions, statements, expressions,
//! field access and method invocation.
//!
//! Written from ACPI 6.4 chapter 19 (the operator reference: every operator's
//! operands and semantics), 20.2.5 (the term encodings), 05-model 5.5 (control
//! method execution: the seven arguments, the eight locals, the implicit
//! return, dynamic-object destruction on exit, blocking) and 5.3 (name
//! resolution).
//!
//! The walk is iterative over the term list; the only recursion is into method
//! invocations, bounded by the method-depth limit, and into index/bank field
//! selects, which are bounded by the same depth limit.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use alloc::format;

use super::data::{
    buffer_to_integer, implicit_result, integer_to_buffer, mask, seg4,
    string_to_integer_decimal, to_buffer, to_integer, Access, ConvertTarget, Field,
    FieldKind, Lock, Method, NameSeg, NodeId, Obj, ObjectType, Region, Reference, Space, Update,
    Value, ROOT,
};
use super::ns::{create_parent_scope, lookup, strict_resolve, string_of, Name, Namespace, Node, MAX_NAME_SEGS};
use super::{AmlError, DEPTH_LIMIT, Interpreter};

/// The fixed cost of one namespace arena slot, charged into the object
/// memory budget with every node that enters the arena.
pub(crate) const NODE_BYTES: usize = core::mem::size_of::<Node>();

/// The payload bytes a value holds: strings and buffers their bytes, packages
/// the sum of their elements (recursively), everything else nothing. This is
/// what the object memory budget counts (the live bytes of
/// `Limits::max_object_bytes`).
pub(crate) fn value_bytes(v: &Value) -> usize {
    value_bytes_depth(v, 0)
}

fn value_bytes_depth(v: &Value, depth: usize) -> usize {
    if depth > 128 {
        return 0;
    }
    match v {
        Value::String(s) => s.len(),
        Value::Buffer(b) => b.len(),
        Value::Package(p) => p
            .iter()
            .map(|e| value_bytes_depth(e, depth + 1))
            .sum::<usize>(),
        _ => 0,
    }
}

/// The payload bytes an object holds: the value bytes of its data payload,
/// or the body of a method; structural objects hold no payload.
pub(crate) fn obj_bytes(o: &Obj) -> usize {
    match o {
        Obj::String(s) => s.len(),
        Obj::Buffer(b) => b.len(),
        Obj::Package(p) => p.iter().map(|e| value_bytes(e)).sum::<usize>(),
        Obj::Method(m) => m.body.len(),
        _ => 0,
    }
}

// ---------------------------------------------------------------------------
// Low-level readers
// ---------------------------------------------------------------------------

/// The one-byte or two-byte (extended) opcode at `pos`, and the position just
/// past it.
fn read_opcode(code: &[u8], pos: usize) -> Result<(u16, usize), AmlError> {
    let b = *code.get(pos).ok_or(AmlError::Truncated(pos))?;
    if b == 0x5B {
        let b2 = *code.get(pos + 1).ok_or(AmlError::Truncated(pos + 1))?;
        Ok((0x5B00 | b2 as u16, pos + 2))
    } else {
        Ok((b as u16, pos + 1))
    }
}

/// A 1-to-4-byte PkgLength at `pos` (20.2.4). Returns the total length (which
/// includes the PkgLength bytes themselves) and the position just past the
/// PkgLength bytes.
fn pkg_length(code: &[u8], pos: usize) -> Result<(u32, usize), AmlError> {
    let lead = *code.get(pos).ok_or(AmlError::Truncated(pos))?;
    let count = (lead >> 6) & 0b11;
    let mut next = pos + 1;
    let len: u64 = match count {
        0 => (lead & 0b0011_1111) as u64,
        1 => {
            let b0 = *code.get(next).ok_or(AmlError::Truncated(next))?;
            next += 1;
            ((lead & 0b0000_1111) as u64) | ((b0 as u64) << 4)
        }
        2 => {
            let b0 = *code.get(next).ok_or(AmlError::Truncated(next))?;
            let b1 = *code.get(next + 1).ok_or(AmlError::Truncated(next + 1))?;
            next += 2;
            ((lead & 0b0000_1111) as u64) | ((b0 as u64) << 4) | ((b1 as u64) << 12)
        }
        _ => {
            let b0 = *code.get(next).ok_or(AmlError::Truncated(next))?;
            let b1 = *code.get(next + 1).ok_or(AmlError::Truncated(next + 1))?;
            let b2 = *code.get(next + 2).ok_or(AmlError::Truncated(next + 2))?;
            next += 3;
            ((lead & 0b0000_1111) as u64)
                | ((b0 as u64) << 4)
                | ((b1 as u64) << 12)
                | ((b2 as u64) << 20)
        }
    };
    Ok((len as u32, next))
}

/// The content region of a PkgLength-delimited structure whose PkgLength starts
/// at `plen_pos`: the content begins after the PkgLength bytes and ends at
/// `plen_pos + length`.
fn pkg_region(code: &[u8], plen_pos: usize) -> Result<(usize, usize), AmlError> {
    let (len, content) = pkg_length(code, plen_pos)?;
    let end = plen_pos + len as usize;
    if end > code.len() {
        return Err(AmlError::BadPkgLength(plen_pos));
    }
    Ok((content, end))
}

/// Whether a PkgLength follows the opcode (20.2.5).
fn has_pkg_length(op: u16) -> bool {
    matches!(op, 0x10..=0x14 | 0xA0..=0xA2 | 0x5B81..=0x5B87)
}

/// What follows the opcode of a term without a PkgLength, one letter for each operand (20.2.5): `n` a name, `t` a
/// TermArg, `s` a SuperName or a Target, and `b`, `w`, `d`, `q` one, two, four or eight raw bytes.
fn operands(op: u16) -> Option<&'static str> {
    Some(match op {
        0x00 | 0x01 | 0xFF | 0x60..=0x6E | 0x9F | 0xA3 | 0xA5 | 0xCC | 0x5B30 | 0x5B31 | 0x5B33 => "",
        0x0A => "b",
        0x0B => "w",
        0x0C => "d",
        0x0E => "q",
        0x06 => "nn",
        0x08 => "nt",
        0x15 => "nbb",
        0x5B01 => "nb",
        0x5B02 => "n",
        0x5B80 => "nbtt",
        0x5B88 => "nttt",
        0x8A..=0x8D | 0x8F => "ttn",
        0x5B13 => "tttn",
        0x71 | 0x75 | 0x76 | 0x87 | 0x8E | 0x5B24 | 0x5B26 | 0x5B27 => "s",
        0x83 | 0x92 | 0xA4 | 0x5B21 | 0x5B22 => "t",
        0x70 | 0x80..=0x82 | 0x96..=0x99 | 0x9D | 0x5B28 | 0x5B29 => "ts",
        0x90 | 0x91 | 0x93..=0x95 => "tt",
        0x72..=0x74 | 0x77 | 0x79..=0x7F | 0x84 | 0x85 | 0x88 | 0x9C => "tts",
        0x78 => "ttss",
        0x9E => "ttts",
        0x89 => "tbtbtt",
        0x86 | 0x5B25 => "st",
        0x5B12 => "ss",
        0x5B23 => "sw",
        0x5B20 => "ns",
        0x5B1F => "tttttt",
        0x5B32 => "bdt",
        _ => return None,
    })
}

/// The largest table that Load takes out of a region.
const TABLE_MAX: u32 = 64 << 10;

/// A 32-bit name segment at `pos`.
fn parse_nameseg(code: &[u8], pos: usize) -> Result<NameSeg, AmlError> {
    let lead = *code.get(pos).ok_or(AmlError::Truncated(pos))?;
    if !(lead.is_ascii_uppercase() || lead == b'_') {
        return Err(AmlError::BadOpcode(pos, lead));
    }
    let mut seg = [0u8; 4];
    seg[0] = lead;
    for i in 1..4 {
        let b = *code.get(pos + i).ok_or(AmlError::Truncated(pos + i))?;
        if !(b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_') {
            return Err(AmlError::BadOpcode(pos + i, b));
        }
        seg[i] = b;
    }
    Ok(seg)
}

/// A NameString at `pos` (20.2.3): a leading run of `^`/`\` prefix chars, then
/// a single NameSeg, a dual (0x2E + two segs), a multi (0x2F + count + segs),
/// or the null name (0x00). Returns the parsed name and the next position.
fn parse_name(code: &[u8], pos: usize) -> Result<(Name, usize), AmlError> {
    let mut p = pos;
    let mut parents: u32 = 0;
    let mut absolute = false;
    loop {
        let b = *code.get(p).ok_or(AmlError::Truncated(p))?;
        if b == 0x5E {
            parents += 1;
            p += 1;
        } else if b == 0x5C {
            absolute = true;
            p += 1;
        } else {
            break;
        }
    }
    let mut name = Name {
        parents,
        absolute,
        segs: [NameSeg::default(); MAX_NAME_SEGS],
        segs_len: 0,
    };
    let b = *code.get(p).ok_or(AmlError::Truncated(p))?;
    if b == 0x00 {
        p += 1;
        return Ok((name, p));
    }
    if b == 0x2E {
        p += 1;
        if name.segs_len + 2 > MAX_NAME_SEGS {
            return Err(AmlError::Other("name path too long".into()));
        }
        name.segs[name.segs_len] = parse_nameseg(code, p)?;
        name.segs_len += 1;
        p += 4;
        name.segs[name.segs_len] = parse_nameseg(code, p)?;
        name.segs_len += 1;
        p += 4;
        return Ok((name, p));
    }
    if b == 0x2F {
        p += 1;
        let count = *code.get(p).ok_or(AmlError::Truncated(p))? as usize;
        p += 1;
        if count > MAX_NAME_SEGS {
            return Err(AmlError::Other("name path too long".into()));
        }
        for i in 0..count {
            name.segs[i] = parse_nameseg(code, p)?;
            p += 4;
        }
        name.segs_len = count;
        return Ok((name, p));
    }
    if name.segs_len + 1 > MAX_NAME_SEGS {
        return Err(AmlError::Other("name path too long".into()));
    }
    name.segs[0] = parse_nameseg(code, p)?;
    name.segs_len = 1;
    p += 4;
    Ok((name, p))
}

/// An argument or local slot from its opcode byte (0x68-0x6E args, 0x60-0x67
/// locals).
fn slot_of(b: u8) -> Option<usize> {
    match b {
        0x68..=0x6E => Some((b - 0x68) as usize),
        0x60..=0x67 => Some(7 + (b - 0x60) as usize),
        _ => None,
    }
}

/// Whether a byte is a lead name char or a name-path marker (the start of a
/// bare NameSeg, a dual/multi path, or a root/parent prefix).
fn is_name_lead(b: u8) -> bool {
    b.is_ascii_uppercase() || b == b'_' || b == 0x2E || b == 0x2F || b == 0x5C || b == 0x5E
}

/// Extract `bit_len` bits starting at `bit_off` from a little-endian byte
/// buffer (the value of a sub-byte or bit-aligned field).
fn bits_get(buf: &[u8], bit_off: u64, bit_len: u64) -> u64 {
    let mut v = 0u64;
    for i in 0..bit_len.min(64) {
        let bit = bit_off + i;
        let byte = (bit / 8) as usize;
        let shift = (bit % 8) as u32;
        if byte < buf.len() && (buf[byte] >> shift) & 1 != 0 {
            v |= 1u64 << i;
        }
    }
    v
}

/// Set `bit_len` bits starting at `bit_off` of a byte buffer to the low bits of
/// `val`, clearing any field bits not set in `val`.
/// Set `len` bits of `buf` from bit position `bit_off`, taking them from
/// `src` (LSB-first); bits past the end of `src` read as zero.
fn bits_set_bytes(buf: &mut [u8], bit_off: u64, src: &[u8], len: u64) {
    for i in 0..len {
        let on = (src.get(i as usize / 8).copied().unwrap_or(0) >> (i % 8)) & 1;
        let pos = bit_off + i;
        if pos / 8 >= buf.len() as u64 {
            break;
        }
        let b = &mut buf[(pos / 8) as usize];
        let bit = 1u8 << (pos % 8);
        if on == 1 {
            *b |= bit;
        } else {
            *b &= !bit;
        }
    }
}


// ---------------------------------------------------------------------------
// Control flow and targets
// ---------------------------------------------------------------------------

/// The control flow a term-list walk produces.
pub(super) enum Flow {
    /// Normal: continue from the given position.
    Next(usize),
    /// A `Return` statement: carry the value to the enclosing method.
    Return(Value),
    /// A `Break` statement: exit the innermost `While`.
    Break,
    /// A `Continue` statement: the next iteration of the innermost `While`.
    Continue,
}

/// A target operand (a name, an arg/local, or the debug object).
enum Target {
    Node(NodeId),
    Slot(usize),
    Debug,
    /// NullName (0x00): storing here is a no-op.
    Null,
    /// A reference expression (Index, DerefOf, RefOf) as a target.
    Reference(Reference),
}

/// Where an `Index` source value lives, so the reference can address its
/// storage in place (a named object, a local/arg slot, or an ephemeral value
/// that must be copied into a scratch node).
enum Source {
    Node(NodeId),
    Slot(usize),
    Ephemeral,
}

impl Interpreter {
    // -----------------------------------------------------------------------
    // Entry points
    // -----------------------------------------------------------------------

    /// Parse a dotted name path string (e.g. `\SB.PCI0._S5` or `^_HID`) into a
    /// `Name`. A leading `\` makes it absolute; `^` prefixes go up; segments
    /// are split on `.`.
    pub fn parse_path(s: &str) -> Name {
        let mut name = Name {
            parents: 0,
            absolute: false,
            segs: [NameSeg::default(); MAX_NAME_SEGS],
            segs_len: 0,
        };
        let mut first = true;
        for part in s.split('.') {
            let mut seg_src = part;
            if first {
                first = false;
                // Skip the leading prefix (one or more `\` or `^`) before the
                // first name segment; it is not part of the segment itself.
                let bytes = part.as_bytes();
                let mut i = 0;
                while i < bytes.len() {
                    match bytes[i] {
                        b'\\' => {
                            name.absolute = true;
                            i += 1;
                        }
                        b'^' => {
                            name.parents += 1;
                            i += 1;
                        }
                        _ => break,
                    }
                }
                seg_src = &part[i..];
            }
            if seg_src.is_empty() || name.segs_len >= MAX_NAME_SEGS {
                continue;
            }
            let mut seg = [b'_'; 4];
            for (i, c) in seg_src.bytes().take(4).enumerate() {
                seg[i] = c;
            }
            name.segs[name.segs_len] = seg;
            name.segs_len += 1;
        }
        name
    }

    /// Invoke a method by its (string) path, with integer arguments.
    pub fn invoke_path(&mut self, path: &str, args: &[u64]) -> Result<Value, AmlError> {
        let name = Self::parse_path(path);
        let node = lookup(&self.ns, ROOT, &name)
            .ok_or_else(|| AmlError::NameNotFound(name_path_str(&name, &self.ns)))?;
        self.fresh_budget();
        let args_v: Vec<Value> = args.iter().map(|&x| Value::Integer(x)).collect();
        self.invoke_node(node, &args_v)
    }

    /// Read a named object (a field, integer, string, buffer or package) by
    /// path, returning its value.
    pub fn get(&mut self, path: &str) -> Result<Value, AmlError> {
        let name = Self::parse_path(path);
        let node = lookup(&self.ns, ROOT, &name)
            .ok_or_else(|| AmlError::NameNotFound(name_path_str(&name, &self.ns)))?;
        self.node_value(node)
    }

    /// Read a field or integer object by path, returning its integer value.
    pub fn read_field(&mut self, path: &str) -> Result<u64, AmlError> {
        let v = self.get(path)?;
        to_integer(&v, self.width).ok_or(AmlError::BadConversion)
    }

    /// Resolve a path and return its value: invoking it when it is a method,
    /// reading it when it is a data object. The `acpi eval` subcommand uses
    /// this, because a name like `\_S5` may be either a method or a package.
    pub fn eval_path(&mut self, path: &str) -> Result<Value, AmlError> {
        let name = Self::parse_path(path);
        let node = lookup(&self.ns, ROOT, &name)
            .ok_or_else(|| AmlError::NameNotFound(name_path_str(&name, &self.ns)))?;
        self.fresh_budget();
        if matches!(&self.ns.nodes[node].obj, Obj::Method(_)) {
            self.invoke_node(node, &[])
        } else {
            self.node_value(node)
        }
    }

    /// The number of region writes the host has refused, for the command to
    /// report (this first version makes no writes).
    pub fn host_write_count(&self) -> u64 {
        self.host.write_count()
    }

    /// Invoke a method by its node id with already-evaluated arguments.
    fn invoke_node(&mut self, node: NodeId, args: &[Value]) -> Result<Value, AmlError> {
        let m: Method = match &self.ns.nodes[node].obj {
            Obj::Method(m) => m.clone(),
            _ => return Err(AmlError::Other("not a method".into())),
        };
        let want = m.num_args as usize;
        if args.len() != want {
            return Err(AmlError::BadArgCount(args.len(), want));
        }
        // `\_OSI` is a predefined method with a special answer (item 23): it
        // answers Ones for the Windows system-interface strings up to "Windows
        // 2015" and 0 for everything else.
        if self.ns.nodes[node].name == seg4("_OSI") {
            let s = args
                .first()
                .and_then(|v| match v {
                    Value::String(x) => Some(x.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            let ans = self.osi_answer(&s);
            return Ok(Value::Integer(if ans { mask(self.width) } else { 0 }));
        }
        // The method's execution scope is the scope in which it was defined
        // (its parent), not the caller's scope (05-model 5.5).
        let scope = self.ns.parent(node).unwrap_or(ROOT);
        // Push the method's frame first; on an error inside the body the frame
        // is still released on the way out (item 26), so a repeated failing
        // call cannot exhaust the method-depth budget.
        if let Err(e) = self.push_frame(scope, true) {
            return Err(e);
        }
        for (i, a) in args.iter().enumerate() {
            if let Err(e) = self.slot_set(i, a) {
                self.pop_frame();
                return Err(e);
            }
        }
        let body = m.body.clone();
        let ret = match self.exec_term_list(&body, 0, body.len()) {
            Ok(Flow::Return(v)) => Ok(v),
            Ok(_) => Ok(Value::Uninitialized),
            Err(e) => Err(e),
        };
        self.pop_frame();
        ret
    }

    /// Robustly load a table's top-level term list (item 28): a bad piece is
    /// reported and skipped past its PkgLength, and the rest of the table
    /// still loads. Unlike `exec_term_list`, an error in one term does not
    /// abort the whole load; the last failure is remembered (for the command
    /// to report) but does not make the load itself fail.
    pub(super) fn load_top(&mut self, code: &[u8]) -> Result<(), AmlError> {
        self.seed_predefined();
        let end = code.len();
        let mut pos = 0;
        while pos < end {
            if read_opcode(code, pos).is_err() {
                break;
            }
            match self.exec_term(code, pos, end) {
                Ok(Flow::Next(p)) => {
                    pos = p;
                }
                Ok(_) => pos = self.skip_term(code, pos, end, 0),
                Err(e) => {
                    self.record_load_error(pos, e);
                    pos = self.skip_term(code, pos, end, 0);
                }
            }
        }
        Ok(())
    }

    /// The position just past the term at `pos`, which is read but not carried out: where a load goes on after a term
    /// it could not take. A byte that begins no term is stepped over.
    fn skip_term(&self, code: &[u8], pos: usize, end: usize, depth: usize) -> usize {
        if depth > DEPTH_LIMIT {
            return end;
        }
        let Ok((op, next)) = read_opcode(code, pos) else { return end };
        let arg = |p: usize| self.skip_term(code, p, end, depth + 1);
        let past = if has_pkg_length(op) {
            pkg_region(code, next).map_or(next, |(_, past)| past)
        } else if op == 0x0D {
            code[next..].iter().position(|&b| b == 0).map_or(end, |n| next + n + 1)
        } else if let Some(shape) = operands(op) {
            shape.bytes().fold(next, |p, kind| match kind {
                b'b' => p + 1,
                b'w' => p + 2,
                b'd' => p + 4,
                b'q' => p + 8,
                b'n' => parse_name(code, p).map_or(end, |(_, past)| past),
                _ if p >= end => end,
                _ => arg(p),
            })
        } else if let Ok((name, past)) = parse_name(code, pos) {
            // A method's arguments follow its name.
            let args = lookup(&self.ns, self.scope(), &name).map_or(0, |n| match &self.ns.nodes[n].obj {
                Obj::Method(m) => m.num_args,
                _ => 0,
            });
            (0..args).fold(past, |p, _| if p >= end { end } else { arg(p) })
        } else {
            next
        };
        past.max(pos + 1).min(end)
    }

    /// Remember a load-time error (offset and reason) for a caller to report,
    /// without failing the load itself (item 28). The list is capped: a table
    /// full of bad pieces must not be able to grow it without bound.
    fn record_load_error(&mut self, pos: usize, e: AmlError) {
        if self.load_errors.len() < 4096 {
            self.load_errors.push((pos, e));
        }
    }

    /// The errors collected during a robust load, for the `acpi` command to
    /// report.
    pub fn load_errors(&self) -> &[(usize, AmlError)] {
        &self.load_errors
    }

    /// The answer of `\_OSI` (5.7.2): yes to the interface strings of Windows up to "Windows 2015", no to everything else.
    /// It does not say that this is Windows. Firmware turns its newer paths on by it, so a no costs function.
    fn osi_answer(&self, s: &[u8]) -> bool {
        let lower = |b: u8| if b.is_ascii_uppercase() { b + 0x20 } else { b };
        let bytes: Vec<u8> = s.iter().map(|&b| lower(b)).collect();
        let text = core::str::from_utf8(&bytes).unwrap_or("");
        let text = text.trim_start();
        let rest = match text.strip_prefix("windows") {
            Some(r) => r.trim_start(),
            None => return false,
        };
        let digits: Vec<u8> = rest.bytes().take_while(|b| b.is_ascii_digit()).collect();
        if digits.len() < 4 {
            return false;
        }
        let year: u64 = digits
            .iter()
            .take(4)
            .fold(0, |a, &b| a * 10 + (b - b'0') as u64);
        (2000..=2015).contains(&year)
    }

    /// The names that exist before any table (5.3.1, 5.7). `add_node` refuses a name that exists, so nothing a table
    /// defines for itself may be here: a seeded `\_PTS` would take the place of the machine's own.
    pub(super) fn seed_predefined(&mut self) {
        let root = ROOT;
        let defs: &[(&str, Obj)] = &[
            ("_SB", Obj::Scope),
            ("_PR", Obj::Scope),
            ("_TZ", Obj::Scope),
            ("_SI", Obj::Scope),
            ("_GPE", Obj::Scope),
            ("_GL", Obj::Mutex { sync_level: 0 }),
            (
                "_OSI",
                Obj::Method(Method {
                    num_args: 1,
                    serialized: false,
                    sync_level: 0,
                    body: Vec::new(),
                    offset: 0,
                }),
            ),
            // 2: both widths of integers are supported (5.7.4).
            ("_REV", Obj::Integer(2)),
            ("_OS", Obj::String(b"Bramble".to_vec())),
        ];
        for (nm, obj) in defs {
            let _ = self.ns.add_node(root, seg4(nm), obj.clone());
        }
    }

    /// The value carried by a named object, or the value of a field it holds.
    fn node_value(&mut self, node: NodeId) -> Result<Value, AmlError> {
        match &self.ns.nodes[node].obj {
            Obj::Integer(x) => Ok(Value::Integer(x & mask(self.width))),
            Obj::String(s) => Ok(Value::String(s.clone())),
            Obj::Buffer(b) => Ok(Value::Buffer(b.clone())),
            Obj::Package(p) => Ok(Value::Package(p.clone())),
            Obj::Ref(r) => Ok(Value::Reference(r.clone())),
            Obj::Field(_) => self.read_field_node(node),
            // A mutex or event used where a value is expected answers with
            // zero (19.6.38): it carries no data of its own.
            Obj::Mutex { .. } | Obj::Event { .. } => Ok(Value::Integer(0)),
            Obj::Uninitialized | Obj::External => Ok(Value::Uninitialized),
            _ => Err(AmlError::Other("not a data object".into())),
        }
    }

    /// Read a named child of `node` by its four-character name: invoking it
    /// when it is a method, reading it when it is a data object. Returns
    /// `None` when the child is absent or the read fails; a caller (the `acpi`
    /// command) reports that as "no such member" rather than an error.
    pub fn read_named(&mut self, node: NodeId, name: &NameSeg) -> Option<Value> {
        let child = {
            let ns = &self.ns;
            let parent = ns.nodes.get(node)?;
            let c = parent.children.iter().find(|&c| ns.nodes[*c].name == *name)?;
            *c
        };
        // A fresh iteration budget per call when we are at the top level, so
        // one expensive method cannot starve the others in a `list`/`temp`
        // walk; nested calls keep the enclosing method's remaining budget.
        self.fresh_budget();
        if matches!(&self.ns.nodes[child].obj, Obj::Method(_)) {
            self.invoke_node(child, &[]).ok()
        } else {
            self.node_value(child).ok()
        }
    }

    /// Like `read_named`, but distinguishing "absent" from "failed", so a
    /// caller (`acpi list`) can show the reason for an object it cannot read.
    /// `Ok(None)` is absent; `Err` is a read or evaluation failure.
    pub fn read_named_reason(&mut self, node: NodeId, name: &NameSeg) -> Result<Option<Value>, AmlError> {
        let child = {
            let ns = &self.ns;
            let parent = ns.nodes.get(node).ok_or(AmlError::Other("node out of range".into()))?;
            let c = parent
                .children
                .iter()
                .find(|&c| ns.nodes[*c].name == *name)
                .copied()
                .ok_or_else(|| AmlError::NameNotFound(String::from(string_of(name))))?;
            c
        };
        self.fresh_budget();
        if matches!(&self.ns.nodes[child].obj, Obj::Method(_)) {
            self.invoke_node(child, &[]).map(Some)
        } else {
            self.node_value(child).map(Some)
        }
    }

    /// A printable path for a parsed name.
    fn name_of(&self, name: &Name) -> String {
        name_path_str(name, &self.ns)
    }

    // -----------------------------------------------------------------------
    // Term-list walk
    // -----------------------------------------------------------------------

    /// Enter one level of evaluation recursion (a term list or an
    /// expression), or report the depth cap as a clean error.
    fn enter(&mut self) -> Result<(), AmlError> {
        if self.depth >= DEPTH_LIMIT {
            return Err(AmlError::MethodDepth(DEPTH_LIMIT));
        }
        self.depth += 1;
        Ok(())
    }

    fn leave(&mut self) {
        if self.depth > 0 {
            self.depth -= 1;
        }
    }

    pub(super) fn exec_term_list(&mut self, code: &[u8], start: usize, end: usize) -> Result<Flow, AmlError> {
        self.enter()?;
        let r = self.exec_term_list_i(code, start, end);
        self.leave();
        r
    }

    fn exec_term_list_i(&mut self, code: &[u8], start: usize, end: usize) -> Result<Flow, AmlError> {
        let mut pos = start;
        loop {
            if pos >= end {
                return Ok(Flow::Next(end));
            }
            match self.exec_term(code, pos, end)? {
                Flow::Next(p) => pos = p,
                other => return Ok(other),
            }
        }
    }

    fn exec_term(&mut self, code: &[u8], pos: usize, end: usize) -> Result<Flow, AmlError> {
        if pos >= code.len() || pos >= end {
            return Ok(Flow::Next(end));
        }
        let (op, next) = read_opcode(code, pos)?;
        match op {
            // Scope-like objects (recurse into their term list).
            0x10 => self.def_scope(code, next, true),
            0x5B85 => self.def_scope(code, next, false), // ThermalZone
            0x5B82 => self.def_device(code, next),
            0x5B84 => self.def_powerres(code, next),
            0x5B83 => self.def_processor(code, next),
            // Named data objects.
            0x08 => self.def_name(code, next),
            0x06 => self.def_alias(code, next),
            0x15 => self.def_external(code, next),
            // CreateXField: named fields over a buffer (20.2.13).
            0x8A => self.def_create_field(code, next, 32, false, false), // DWord
            0x8B => self.def_create_field(code, next, 16, false, false), // Word
            0x8C => self.def_create_field(code, next, 8, false, false), // Byte
            0x8D => self.def_create_field(code, next, 1, true, false), // Bit
            0x8F => self.def_create_field(code, next, 64, false, false), // QWord
            // CreateField: bit index plus an explicit width operand.
            0x5B13 => self.def_create_field(code, next, 0, true, true),
            // Methods, regions, fields.
            0x14 => self.def_method(code, next),
            0x5B80 => self.def_region(code, next),
            0x5B88 => self.def_region(code, next), // DataRegion
            0x5B81 => self.def_field(code, next),
            0x5B86 => self.def_index_field(code, next),
            0x5B87 => self.def_bank_field(code, next),
            // Synchronization objects.
            0x5B01 => self.def_mutex(code, next),
            0x5B02 => self.def_event(code, next),
            // Statements.
            0x70 => self.stmt_store(code, next),
            0xA0 => self.stmt_if(code, next),
            0xA2 => self.stmt_while(code, next),
            0xA4 => self.stmt_return(code, next),
            0xA3 => Ok(Flow::Next(next)), // Noop
            0xCC => Ok(Flow::Next(next)), // BreakPoint: Noop in a non-debug build (19.6.9)
            0xA5 => Ok(Flow::Break),
            0x9F => Ok(Flow::Continue),
            0x86 => self.stmt_notify(code, next),
            0x5B32 => self.stmt_fatal(code, next),
            0x5B21 => Ok(Flow::Next(self.stmt_stall(code, next)?)),
            0x5B22 => Ok(Flow::Next(self.stmt_sleep(code, next)?)),
            0x5B24 => Ok(Flow::Next(self.stmt_signal(code, next)?)),
            0x5B26 => Ok(Flow::Next(self.stmt_reset(code, next)?)),
            0x5B27 => Ok(Flow::Next(self.stmt_release(code, next)?)),
            // Everything else is an expression: evaluate, discard the value.
            _ => {
                let (v, p) = self.exec_expression(code, pos)?;
                let _ = v;
                Ok(Flow::Next(p))
            }
        }
    }

    // -----------------------------------------------------------------------
    // Definitions
    // -----------------------------------------------------------------------

    fn ns_depth(&self, node: NodeId) -> usize {
        let mut d = 0;
        let mut cur = node;
        while cur != ROOT && d < 4096 {
            d += 1;
            match self.ns.parent(cur) {
                Some(p) => cur = p,
                None => break,
            }
        }
        d
    }

    /// Add a named object under `parent`, enforcing the object cap. Returns
    /// `None` when the name already exists or the cap is hit (the caller skips
    /// the definition; 05-model 5.3 makes a true collision fatal, but skipping
    /// the duplicate is the safe behaviour for a tolerant interpreter).
    fn add_named(&mut self, parent: NodeId, name: Name, obj: Obj) -> Option<NodeId> {
        // The arena slot and the object's payload enter live storage: charge
        // them against the object memory budget. Over the budget the
        // definition is skipped (a robust load records the error) and the
        // interpreter never keeps allocating.
        if self.charge(NODE_BYTES + obj_bytes(&obj)).is_err() {
            self.record_load_error(
                0,
                AmlError::MemoryBudget(self.limits.max_object_bytes),
            );
            return None;
        }
        let last = name.last_seg()?;
        let id = self.ns.add_node(parent, *last, obj)?;
        self.record_created(id);
        Some(id)
    }

    /// Get or create the node a scope-like definition recurses into (item 23
    /// and 22): if the name already exists (a predefined seed, or an earlier
    /// definition), the existing node is reused so the body still loads into
    /// it; otherwise a new node is created.
    fn open_scope_node(&mut self, name: &Name, obj: Obj) -> Result<NodeId, AmlError> {
        let parent = create_parent_scope(&self.ns, self.scope(), name)
            .ok_or_else(|| AmlError::NameNotFound(self.name_of(name)))?;
        if self.ns_depth(parent) + 1 > self.limits.max_ns_depth {
            return Err(AmlError::NamespaceDepth(self.limits.max_ns_depth));
        }
        // A name with no segment (`\` or `^` alone) has no parent scope and
        // was refused above.
        if let Some(existing) = name.last_seg().and_then(|last| self.ns.child(parent, last)) {
            return Ok(existing);
        }
        self.add_named(parent, *name, obj)
            .ok_or_else(|| AmlError::NameNotFound(self.name_of(name)))
    }

    /// Create a scope-like object (Scope or ThermalZone) and recurse into its
    /// term list.
    fn def_scope(&mut self, code: &[u8], plen_pos: usize, is_scope: bool) -> Result<Flow, AmlError> {
        let (content, end) = pkg_region(code, plen_pos)?;
        let (name, p) = parse_name(code, content)?;
        let obj = if is_scope { Obj::Scope } else { Obj::ThermalZone };
        // A name without a segment (`\`, `^`) is a scope that is there already.
        // Firmware writes `Scope (\)` to add methods to the root.
        let new = if name.segs_len == 0 {
            strict_resolve(&self.ns, self.scope(), &name)
                .ok_or_else(|| AmlError::NameNotFound(self.name_of(&name)))?
        } else {
            self.open_scope_node(&name, obj)?
        };
        let dynamic = self.stack.last().unwrap().dynamic;
        self.push_frame(new, dynamic)?;
        let flow = self.exec_term_list(code, p, end);
        self.pop_frame();
        let flow = flow?;
        match flow {
            Flow::Next(_) => Ok(Flow::Next(end)),
            other => Ok(other),
        }
    }

    fn def_device(&mut self, code: &[u8], plen_pos: usize) -> Result<Flow, AmlError> {
        let (content, end) = pkg_region(code, plen_pos)?;
        let (name, p) = parse_name(code, content)?;
        let new = self.open_scope_node(&name, Obj::Device)?;
        let dynamic = self.stack.last().unwrap().dynamic;
        self.push_frame(new, dynamic)?;
        let flow = self.exec_term_list(code, p, end);
        self.pop_frame();
        let flow = flow?;
        match flow {
            Flow::Next(_) => Ok(Flow::Next(end)),
            other => Ok(other),
        }
    }

    fn def_powerres(&mut self, code: &[u8], plen_pos: usize) -> Result<Flow, AmlError> {
        let (content, end) = pkg_region(code, plen_pos)?;
        let (name, p) = parse_name(code, content)?;
        let level = *code.get(p).ok_or(AmlError::Truncated(p))?;
        let p = p + 1;
        let order = (code.get(p).copied().unwrap_or(0) as u16)
            | ((code.get(p + 1).copied().unwrap_or(0) as u16) << 8);
        let p = p + 2;
        let new = self.open_scope_node(&name, Obj::PowerResource { level, order })?;
        let dynamic = self.stack.last().unwrap().dynamic;
        self.push_frame(new, dynamic)?;
        let flow = self.exec_term_list(code, p, end);
        self.pop_frame();
        let flow = flow?;
        match flow {
            Flow::Next(_) => Ok(Flow::Next(end)),
            other => Ok(other),
        }
    }

    /// The (deprecated) Processor object, `0x5B 0x83`. Its opcode is
    /// permanently reserved in ACPI 6.4 (20.3); we parse and skip it without
    /// creating a namespace object.
    /// The (legacy) Processor object (20.2.28): PkgLength NameString ProcID
    /// PblkAddr PblkLen TermList. It is scope-like, so its children (e.g. a
    /// `_STA`) live beneath the processor name.
    fn def_processor(&mut self, code: &[u8], plen_pos: usize) -> Result<Flow, AmlError> {
        let (content, end) = pkg_region(code, plen_pos)?;
        let (name, p) = parse_name(code, content)?;
        let id = code.get(p).copied().unwrap_or(0) as u32;
        let p = p + 1;
        let pblk_addr = (code.get(p).copied().unwrap_or(0) as u32)
            | ((code.get(p + 1).copied().unwrap_or(0) as u32) << 8)
            | ((code.get(p + 2).copied().unwrap_or(0) as u32) << 16)
            | ((code.get(p + 3).copied().unwrap_or(0) as u32) << 24);
        let pblk_len = code.get(p + 4).copied().unwrap_or(0);
        let p = p + 5;
        let end = end.min(code.len());
        let new = self
            .open_scope_node(&name, Obj::Processor { id, pblk_addr, pblk_len })?;
        let dynamic = self.stack.last().unwrap().dynamic;
        self.push_frame(new, dynamic)?;
        let flow = self.exec_term_list(code, p, end);
        self.pop_frame();
        let flow = flow?;
        match flow {
            Flow::Next(_) => Ok(Flow::Next(end)),
            other => Ok(other),
        }
    }

    /// `Name (X, DataRefObject)`: create a named object whose value is the
    /// evaluated DataRefObject.
    fn def_name(&mut self, code: &[u8], pos: usize) -> Result<Flow, AmlError> {
        let (name, p) = parse_name(code, pos)?;
        let (val, p) = self.exec_expression(code, p)?;
        let obj = value_to_obj(&val, self.width)?;
        let parent = create_parent_scope(&self.ns, self.scope(), &name)
            .ok_or_else(|| AmlError::NameNotFound(self.name_of(&name)))?;
        let _ = self.add_named(parent, name, obj);
        Ok(Flow::Next(p))
    }

    /// `Alias (SourceObject, AliasObject)`: the alias name is a second name
    /// for the source object (19.6.4) — a store through either name reaches
    /// the one underlying node.
    fn def_alias(&mut self, code: &[u8], pos: usize) -> Result<Flow, AmlError> {
        let (source_name, p) = parse_name(code, pos)?;
        let (alias_name, p) = parse_name(code, p)?;
        let source = lookup(&self.ns, self.scope(), &source_name)
            .ok_or_else(|| AmlError::NameNotFound(self.name_of(&source_name)))?;
        // The alias goes where its own path says, not always in the scope the
        // statement stands in.
        let parent = create_parent_scope(&self.ns, self.scope(), &alias_name)
            .ok_or_else(|| AmlError::NameNotFound(self.name_of(&alias_name)))?;
        if let Some(name) = alias_name.last_seg() {
            self.ns.add_alias(parent, *name, source);
        }
        Ok(Flow::Next(p))
    }

    fn def_external(&mut self, code: &[u8], pos: usize) -> Result<Flow, AmlError> {
        let (name, p) = parse_name(code, pos)?;
        let p = p + 2; // skip ObjectType + ArgumentCount bytes (unused here)
        if lookup(&self.ns, self.scope(), &name).is_none() {
            let parent = create_parent_scope(&self.ns, self.scope(), &name)
                .ok_or_else(|| AmlError::NameNotFound(self.name_of(&name)))?;
            let _ = self.add_named(parent, name, Obj::Uninitialized);
        }
        Ok(Flow::Next(p))
    }

    /// `Method (X, flags) {body}`: store the body lazily; it is parsed and
    /// executed only when the method is invoked.
    fn def_method(&mut self, code: &[u8], plen_pos: usize) -> Result<Flow, AmlError> {
        let (content, end) = pkg_region(code, plen_pos)?;
        let (name, p) = parse_name(code, content)?;
        let flags = *code.get(p).ok_or(AmlError::Truncated(p))?;
        let p = p + 1;
        let num_args = (flags & 0b0000_0111) as u8;
        let serialized = (flags & 0b0000_1000) != 0;
        let sync_level = (flags >> 4) & 0b1111;
        let end = end.min(code.len());
        let body = code.get(p..end).ok_or(AmlError::Truncated(p))?.to_vec();
        let m = Method {
            num_args,
            serialized,
            sync_level,
            body,
            offset: plen_pos,
        };
        let parent = create_parent_scope(&self.ns, self.scope(), &name)
            .ok_or_else(|| AmlError::NameNotFound(self.name_of(&name)))?;
        let _ = self.add_named(parent, name, Obj::Method(m));
        Ok(Flow::Next(end))
    }

    /// `OperationRegion (R, space, offset, length)` or `DataRegion`.
    fn def_region(&mut self, code: &[u8], pos: usize) -> Result<Flow, AmlError> {
        // OperationRegion/DataRegion have no PkgLength (20.2.5): the name is
        // the first byte after the two-byte opcode.
        let (name, p) = parse_name(code, pos)?;
        let space_id = *code.get(p).ok_or(AmlError::Truncated(p))?;
        let p = p + 1;
        let (off, p) = self.exec_expression(code, p)?;
        let (len, p) = self.exec_expression(code, p)?;
        let space = Space::from_id(space_id);
        let region = Region {
            space,
            address: to_integer(&off, 64).unwrap_or(0),
            length: to_integer(&len, 32).unwrap_or(0) as u32,
        };
        let parent = create_parent_scope(&self.ns, self.scope(), &name)
            .ok_or_else(|| AmlError::NameNotFound(self.name_of(&name)))?;
        let _ = self.add_named(parent, name, Obj::Region(region));
        Ok(Flow::Next(p))
    }

    /// The address a PCI_Config access at config-space offset `off` takes to
    /// the host: the device comes from the nearest ancestor's enclosing
    /// `_ADR`, whose high word is the device and low word the function
    /// (05-model 6.1.1, and the 19-asl 19.6.31 example: `_ADR` carries the
    /// PCI address, device and function, of the region's device). The bus
    /// starts at the host bridge's `_BBN` (05-model 6.5.5) and goes on
    /// through the secondary bus number of every bridge in between. Worked
    /// out when the region is read and not when it is declared, because a
    /// table may name `_ADR` after the region. A region under no host bridge
    /// has no address, and an offset past the end of the 4 KiB configuration
    /// space is a refusal, not a wrap.
    fn pci_address(&mut self, region: NodeId, off: u64) -> Option<u64> {
        if off > 0xFFF {
            return None;
        }
        let mut path = Vec::new();
        let mut cur = self.ns.parent(region);
        let (mut bus, seg) = loop {
            let at = cur?;
            if path.len() > 32 {
                return None;
            }
            let adr = self.member_number(at, b"_ADR");
            let bbn = self.member_number(at, b"_BBN");
            if bbn.is_some() || self.is_host_bridge(at) {
                if path.is_empty() {
                    path.push(adr.unwrap_or(0));
                }
                break (bbn.unwrap_or(0) & 0xFF, self.member_number(at, b"_SEG").unwrap_or(0) & 0xFFFF);
            }
            if let Some(a) = adr {
                path.push(a);
            }
            cur = self.ns.parent(at);
        };
        let pack = |bus: u64, adr: u64, off: u64| {
            seg << 32 | bus << 20 | (adr >> 16 & 0x1F) << 15 | (adr & 7) << 12 | off
        };
        while path.len() > 1 {
            let bridge = path.pop()?;
            let mut secondary = [0u8];
            if !self
                .host
                .region_read(Space::PciConfig, pack(bus, bridge, 0x19), &mut secondary)
                || secondary[0] == 0xFF
            {
                return None;
            }
            bus = u64::from(secondary[0]);
        }
        Some(pack(bus, path.pop()?, off))
    }

    /// Whether `_HID` or `_CID` names a PCI or PCI Express host bridge, PNP0A03
    /// or PNP0A08, as text or as the packed number.
    fn is_host_bridge(&mut self, node: NodeId) -> bool {
        [b"_HID", b"_CID"].into_iter().any(|name| {
            let Some(child) = self.ns.child(node, name) else {
                return false
            };
            match self.node_value(child) {
                Ok(Value::Integer(v)) => v == 0x030A_D041 || v == 0x080A_D041,
                Ok(Value::String(t)) => t[..] == *b"PNP0A03" || t[..] == *b"PNP0A08",
                _ => false,
            }
        })
    }

    /// A member of `node` as a number, when it has one by that name.
    fn member_number(&mut self, node: NodeId, name: &NameSeg) -> Option<u64> {
        let child = self.ns.child(node, name)?;
        let v = self.node_value(child).ok()?;
        to_integer(&v, 64)
    }

    /// `Field (region, flags) {field list}`.
    fn def_field(&mut self, code: &[u8], plen_pos: usize) -> Result<Flow, AmlError> {
        let (content, end) = pkg_region(code, plen_pos)?;
        let (base_name, p) = parse_name(code, content)?;
        let flags = *code.get(p).ok_or(AmlError::Truncated(p))?;
        let p = p + 1;
        let base = lookup(&self.ns, self.scope(), &base_name)
            .ok_or_else(|| AmlError::NameNotFound(self.name_of(&base_name)))?;
        let (fields, _) = self.parse_field_list(code, p, end, flags, FieldKind::Region(base), 0)?;
        let _ = end;
        let _ = fields;
        Ok(Flow::Next(end))
    }

    /// `IndexField (index, data, flags) {field list}`: the byte position is
    /// selected by the index field's value; the data field is the target.
    fn def_index_field(&mut self, code: &[u8], plen_pos: usize) -> Result<Flow, AmlError> {
        let (content, end) = pkg_region(code, plen_pos)?;
        let (index_name, p) = parse_name(code, content)?;
        let (data_name, p) = parse_name(code, p)?;
        let flags = *code.get(p).ok_or(AmlError::Truncated(p))?;
        let p = p + 1;
        let index = lookup(&self.ns, self.scope(), &index_name)
            .ok_or_else(|| AmlError::NameNotFound(self.name_of(&index_name)))?;
        let data = lookup(&self.ns, self.scope(), &data_name)
            .ok_or_else(|| AmlError::NameNotFound(self.name_of(&data_name)))?;
        let kind = FieldKind::Index { index, data };
        let (fields, _) = self.parse_field_list(code, p, end, flags, kind, 0)?;
        let _ = (fields, end);
        Ok(Flow::Next(end))
    }

    /// The `CreateXField` family (20.2.13): create a named field that is a
    /// window into a buffer. The index is in bytes for every variant except
    /// the bit field, whose index is in bits.
    fn def_create_field(
        &mut self,
        code: &[u8],
        pos: usize,
        width_bits: u32,
        bit_index: bool,
        has_width: bool,
    ) -> Result<Flow, AmlError> {
        let (src_name, p) = parse_name(code, pos)?;
        let (idx, p) = self.exec_expression(code, p)?;
        // CreateField (0x5B13) carries an explicit width; the others fix it.
        let (width_bits, p) = if has_width {
            let (w, p) = self.exec_expression(code, p)?;
            let w = match &w {
                Value::Integer(x) => *x as u32,
                _ => width_bits,
            };
            (w.max(1), p)
        } else {
            (width_bits, p)
        };
        let (dst_name, p) = parse_name(code, p)?;
        let src = lookup(&self.ns, self.scope(), &src_name)
            .ok_or_else(|| AmlError::NameNotFound(self.name_of(&src_name)))?;
        let offset = to_integer(&idx, 32).unwrap_or(0);
        let bit_offset = if bit_index {
            offset as u32
        } else {
            (offset * 8) as u32
        };
        let obj = Obj::Field(Field {
            kind: FieldKind::Buffer(src),
            bit_offset,
            bit_len: width_bits,
            access: Access::Undefined,
            lock: Lock::None,
            update: Update::Preserve,
            select_value: 0,
        });
        let parent = create_parent_scope(&self.ns, self.scope(), &dst_name)
            .ok_or_else(|| AmlError::NameNotFound(self.name_of(&dst_name)))?;
        let _ = self.add_named(parent, dst_name, obj);
        Ok(Flow::Next(p))
    }

    /// `BankField (region, bank, bankvalue, flags) {field list}`: the bank
    /// value is written to the bank-select field before each access.
    fn def_bank_field(&mut self, code: &[u8], plen_pos: usize) -> Result<Flow, AmlError> {
        let (content, end) = pkg_region(code, plen_pos)?;
        let (region_name, p) = parse_name(code, content)?;
        let (bank_name, p) = parse_name(code, p)?;
        let (bank_value, p) = self.exec_expression(code, p)?;
        let flags = *code.get(p).ok_or(AmlError::Truncated(p))?;
        let p = p + 1;
        let region = lookup(&self.ns, self.scope(), &region_name)
            .ok_or_else(|| AmlError::NameNotFound(self.name_of(&region_name)))?;
        let bank = lookup(&self.ns, self.scope(), &bank_name)
            .ok_or_else(|| AmlError::NameNotFound(self.name_of(&bank_name)))?;
        let kind = FieldKind::Bank { bank, region };
        let sel = to_integer(&bank_value, 32).unwrap_or(0);
        let (fields, _) = self.parse_field_list(code, p, end, flags, kind, sel)?;
        let _ = (fields, sel, end);
        Ok(Flow::Next(end))
    }

    /// Parse a field list into (name, field) pairs, creating each field object
    /// in the current scope and applying cumulative bit offsets.
    fn parse_field_list(
        &mut self,
        code: &[u8],
        pos: usize,
        end: usize,
        flags: u8,
        base_kind: FieldKind,
        select: u64,
    ) -> Result<(Vec<()>, usize), AmlError> {
        let mut p = pos;
        let mut running: u32 = 0;
        let mut access = access_from_flags(flags & 0b0000_1111);
        let lock = if flags & 0b0001_0000 != 0 { Lock::OneLock } else { Lock::NoLock };
        // UpdateRule is bits 5-6 of the field flags: 0 Preserve,
        // 1 WriteAsOnes, 2 WriteAsZeros; bit 7 is reserved (20-aml
        // FieldFlags). An AccessField in the list may override the access
        // type, but never the update rule.
        let update = match (flags >> 5) & 0b11 {
            0b01 => Update::Ones,
            0b10 => Update::Zeros,
            _ => Update::Preserve,
        };
        let mut created = Vec::new();
        while p < end {
            let b = *code.get(p).ok_or(AmlError::Truncated(p))?;
            if b == 0x00 {
                // ReservedField: advance the running offset by its length
                // (saturating: a damaged table's run of huge reserved fields
                // must not overflow the offset).
                let (blen, p2) = pkg_length(code, p + 1)?;
                running = running.saturating_add(blen);
                p = p2;
            } else if b == 0x01 {
                // AccessField: 3 bytes (0x01, AccessType, AccessAttrib).
                // The AccessType's bits 0-3 override the access type; its
                // bits 7-6 select the form of the AccessAttrib (Normal,
                // AttribBytes(x), AttribRawBytes(x),
                // AttribRawProcessBytes(x)), never the update rule
                // (20-aml AccessField). For a BufferAcc, x is the number of
                // bytes per access.
                let at = *code.get(p + 1).ok_or(AmlError::Truncated(p + 1))?;
                let attr = *code.get(p + 2).ok_or(AmlError::Truncated(p + 2))?;
                let kind = at & 0b0000_1111;
                access = if kind == 5 && at >> 6 != 0 {
                    Access::Buffer { width: attr as u32 }
                } else {
                    access_from_flags(kind)
                };
                p += 3;
            } else if b == 0x02 {
                // ConnectField: a NameString or a Buffer; skip it whole.
                let nb = *code.get(p + 1).ok_or(AmlError::Truncated(p + 1))?;
                if is_name_lead(nb) {
                    let (_, np) = parse_name(code, p + 1)?;
                    p = np;
                } else if nb == 0x11 {
                    let (content, end) = pkg_region(code, p + 2)?;
                    let (_, bp) = self.exec_expression(code, content)?;
                    p = end.max(bp);
                } else {
                    p += 1;
                }
            } else if b == 0x03 {
                // ExtendedAccessField: 4 bytes (0x03, type, attr, reserved).
                p += 4;
            } else if is_name_lead(b) && b != 0x2E && b != 0x2F {
                let (fname, fp) = parse_name(code, p)?;
                let (bit_len, fp) = pkg_length(code, fp)?;
                // A field longer than the largest region the spec allows
                // (65535 bytes = 524280 bits) is a damaged table: skip the
                // definition, keep the running offset (saturating, so a run
                // of huge fields cannot overflow it).
                if bit_len <= (1 << 19) {
                    let field = Field {
                        kind: clone_field_kind(&base_kind),
                        bit_offset: running,
                        bit_len,
                        access,
                        lock,
                        update,
                        select_value: select,
                    };
                    let parent = self.scope();
                    let _ = self.add_named(parent, fname, Obj::Field(field));
                }
                running = running.saturating_add(bit_len);
                created.push(());
                p = fp;
            } else {
                p += 1; // unknown field element: skip one byte
            }
        }
        Ok((created, p))
    }

    fn def_mutex(&mut self, code: &[u8], pos: usize) -> Result<Flow, AmlError> {
        let (name, p) = parse_name(code, pos)?;
        let sync = *code.get(p).ok_or(AmlError::Truncated(p))?;
        let p = p + 1;
        let parent = create_parent_scope(&self.ns, self.scope(), &name)
            .ok_or_else(|| AmlError::NameNotFound(self.name_of(&name)))?;
        let _ = self.add_named(parent, name, Obj::Mutex { sync_level: sync & 0x0F });
        Ok(Flow::Next(p))
    }

    fn def_event(&mut self, code: &[u8], pos: usize) -> Result<Flow, AmlError> {
        let (name, p) = parse_name(code, pos)?;
        let parent = create_parent_scope(&self.ns, self.scope(), &name)
            .ok_or_else(|| AmlError::NameNotFound(self.name_of(&name)))?;
        let _ = self.add_named(parent, name, Obj::Event { signals: 0 });
        Ok(Flow::Next(p))
    }

    // -----------------------------------------------------------------------
    // Statements
    // -----------------------------------------------------------------------

    /// `Store (value, target)`.
    fn stmt_store(&mut self, code: &[u8], pos: usize) -> Result<Flow, AmlError> {
        let (val, p) = self.exec_expression(code, pos)?;
        let (target, p) = self.parse_target(code, p)?;
        self.store_to(&val, &target)?;
        Ok(Flow::Next(p))
    }

    fn stmt_if(&mut self, code: &[u8], plen_pos: usize) -> Result<Flow, AmlError> {
        let (content, end) = pkg_region(code, plen_pos)?;
        let (pred, p) = self.exec_expression(code, content)?;
        let taken = to_integer(&pred, self.width).unwrap_or(0) != 0;
        // A following Else (0xA1) belongs to this If; a taken If must jump over it.
        let else_region = if code.get(end).copied() == Some(0xA1) {
            Some(pkg_region(code, end + 1)?)
        } else {
            None
        };
        if taken {
            match self.exec_term_list(code, p, end)? {
                Flow::Next(_) => {
                    let eend = else_region.as_ref().map(|(_, e)| *e).unwrap_or(end);
                    return Ok(Flow::Next(eend));
                }
                other => return Ok(other),
            }
        }
        if let Some((econtent, eend)) = else_region {
            if !taken {
                match self.exec_term_list(code, econtent, eend)? {
                    Flow::Next(_) => return Ok(Flow::Next(eend)),
                    other => return Ok(other),
                }
            }
            Ok(Flow::Next(eend))
        } else {
            Ok(Flow::Next(end))
        }
    }

    fn stmt_while(&mut self, code: &[u8], plen_pos: usize) -> Result<Flow, AmlError> {
        let (content, end) = pkg_region(code, plen_pos)?;
        let pred_pos = content;
        // Find where the body starts by measuring the predicate without running
        // it: a decrement-style predicate must not be applied before the loop.
        let body_start = {
            self.dry_run = true;
            let r = self.exec_expression(code, content).map(|(_, p)| p);
            self.dry_run = false;
            r?
        };
        loop {
            self.iter_count += 1;
            if self.iter_count > self.iter_budget {
                return Err(AmlError::Iterations(self.iter_budget));
            }
            let (pv, _) = self.exec_expression(code, pred_pos)?;
            if to_integer(&pv, self.width).unwrap_or(0) == 0 {
                break;
            }
            match self.exec_term_list(code, body_start, end)? {
                Flow::Next(_) | Flow::Continue => continue,
                Flow::Break => break,
                Flow::Return(v) => return Ok(Flow::Return(v)),
            }
        }
        Ok(Flow::Next(end))
    }

    fn stmt_return(&mut self, code: &[u8], pos: usize) -> Result<Flow, AmlError> {
        // `Return` always has an operand; a 0x00 there is the integer zero, not
        // "no return value".
        let (v, _) = self.exec_expression(code, pos)?;
        Ok(Flow::Return(v))
    }

    fn stmt_notify(&mut self, code: &[u8], pos: usize) -> Result<Flow, AmlError> {
        let (_, p) = self.parse_target(code, pos)?;
        let (_, p) = self.exec_expression(code, p)?;
        Ok(Flow::Next(p))
    }

    fn stmt_fatal(&mut self, code: &[u8], pos: usize) -> Result<Flow, AmlError> {
        let level = *code.get(pos).ok_or(AmlError::Truncated(pos))? as u32;
        let p = pos + 1;
        let detail = u32::from_le_bytes([
            code.get(p).copied().unwrap_or(0),
            code.get(p + 1).copied().unwrap_or(0),
            code.get(p + 2).copied().unwrap_or(0),
            code.get(p + 3).copied().unwrap_or(0),
        ]);
        let _ = self.exec_expression(code, p + 4)?;
        Err(AmlError::Fatal(level, detail))
    }

    /// Stall (19.6.127): the host waits for real, and an evaluation has a budget for it.
    fn stmt_stall(&mut self, code: &[u8], pos: usize) -> Result<usize, AmlError> {
        let (v, p) = self.exec_expression(code, pos)?;
        let us = to_integer(&v, self.width).ok_or(AmlError::BadConversion)? & 0xFF;
        self.stalled_us += us;
        if self.stalled_us > self.limits.max_stall_us || !self.host.stall_us(us) {
            return Err(AmlError::MustWait(us));
        }
        Ok(p)
    }

    /// Sleep (19.6.125): a method goes on only when the host did wait. Running on at once would break the order a
    /// device needs.
    fn stmt_sleep(&mut self, code: &[u8], pos: usize) -> Result<usize, AmlError> {
        let (v, p) = self.exec_expression(code, pos)?;
        let ms = to_integer(&v, self.width).ok_or(AmlError::BadConversion)?;
        if !self.host.sleep_ms(ms) {
            return Err(AmlError::MustWait(ms.saturating_mul(1000)));
        }
        Ok(p)
    }

    /// Acquire (19.6.2): False, the mutex was taken without a timeout. Nobody else can hold one: the interpreter has one
    /// thread, and a method may take again what its caller holds.
    fn acquire(&mut self, code: &[u8], pos: usize) -> Result<(Value, usize), AmlError> {
        let (_, p) = self.parse_target(code, pos)?;
        Ok((Value::Integer(0), p + 2)) // past the timeout, a word
    }

    fn stmt_release(&mut self, code: &[u8], pos: usize) -> Result<usize, AmlError> {
        Ok(self.parse_target(code, pos)?.1)
    }

    /// The signals an event holds, when the target is one.
    fn signals(&mut self, t: &Target) -> Option<&mut u64> {
        let Target::Node(n) = t else { return None };
        match &mut self.ns.nodes.get_mut(*n)?.obj {
            Obj::Event { signals } => Some(signals),
            _ => None,
        }
    }

    fn stmt_signal(&mut self, code: &[u8], pos: usize) -> Result<usize, AmlError> {
        let (t, p) = self.parse_target(code, pos)?;
        if let Some(n) = self.signals(&t) {
            *n = n.saturating_add(1);
        }
        Ok(p)
    }

    /// Wait (19.6.147): False when a signal was there, which it uses up, True for a timeout. With one thread nobody can
    /// signal meanwhile, so an event without one has timed out at once.
    fn wait(&mut self, code: &[u8], pos: usize) -> Result<(Value, usize), AmlError> {
        let (t, p) = self.parse_target(code, pos)?;
        let (_, p) = self.exec_expression(code, p)?;
        let came = match self.signals(&t) {
            Some(n) if *n > 0 => {
                *n -= 1;
                true
            }
            _ => false,
        };
        Ok((Value::Integer(if came { 0 } else { mask(self.width) }), p))
    }

    fn stmt_reset(&mut self, code: &[u8], pos: usize) -> Result<usize, AmlError> {
        let (t, p) = self.parse_target(code, pos)?;
        if let Some(n) = self.signals(&t) {
            *n = 0;
        }
        Ok(p)
    }

    /// Load (19.6.76): take a definition block out of a buffer, a field or a region in memory into the namespace. It
    /// runs inside the budgets of the method that asks for it, so a table that loads itself comes to an end. The value
    /// is False when there was no sound table.
    fn load_block(&mut self, code: &[u8], pos: usize) -> Result<(Value, usize), AmlError> {
        let (name, p) = parse_name(code, pos)?;
        let (result, p) = self.parse_target(code, p)?;
        let node = lookup(&self.ns, self.scope(), &name).ok_or_else(|| AmlError::NameNotFound(self.name_of(&name)))?;
        let table = match &self.ns.nodes[node].obj {
            Obj::Region(r) if r.space == Space::SystemMemory && r.length <= TABLE_MAX => {
                let n = r.length;
                self.region_bytes(node, 0, n as usize, 8)?.0
            }
            Obj::Region(_) => Vec::new(),
            _ => match self.node_value(node)? {
                Value::Buffer(b) => b,
                _ => Vec::new(),
            },
        };
        let sound = match table.get(4..8) {
            Some(n) if table.len() >= 36 => {
                let n = u32::from_le_bytes([n[0], n[1], n[2], n[3]]) as usize;
                table.get(..n).filter(|t| n > 36 && t.iter().fold(0u8, |a, &b| a.wrapping_add(b)) == 0)
            }
            _ => None,
        };
        let mut done = 0;
        if let Some(table) = sound {
            let block = &table[36..];
            self.push_frame(ROOT, false)?;
            let r = self.exec_term_list(block, 0, block.len());
            self.pop_frame();
            r?;
            done = mask(self.width);
        }
        self.store_to(&Value::Integer(done), &result)?;
        Ok((Value::Integer(done), p))
    }

    /// LoadTable (19.6.77): False, not found. The kernel loads every SSDT itself and looks for no others.
    fn load_table(&mut self, code: &[u8], pos: usize) -> Result<(Value, usize), AmlError> {
        let mut p = pos;
        for _ in 0..6 {
            p = self.exec_expression(code, p)?.1;
        }
        Ok((Value::Integer(0), p))
    }

    // -----------------------------------------------------------------------
    // Targets, stores, expressions
    // -----------------------------------------------------------------------

    /// A target operand (a name, an arg/local, or the debug object).
    fn parse_target(&mut self, code: &[u8], pos: usize) -> Result<(Target, usize), AmlError> {
        let b = *code.get(pos).ok_or(AmlError::Truncated(pos))?;
        if b == 0x00 {
            return Ok((Target::Null, pos + 1)); // NullName: store nothing
        }
        if let Some(slot) = slot_of(b) {
            return Ok((Target::Slot(slot), pos + 1));
        }
        if b == 0x5B {
            if let Some(b2) = code.get(pos + 1) {
                if *b2 == 0x31 {
                    return Ok((Target::Debug, pos + 2));
                }
            }
        }
        // Reference-form targets: Index, DerefOf, RefOf. Evaluate and target
        // what the reference names (a write through it mutates the element).
        if b == 0x88 || b == 0x83 || b == 0x71 {
            let (v, p) = self.exec_expression(code, pos)?;
            match v {
                Value::Reference(r) => return Ok((Target::Reference(r), p)),
                _ => return Err(AmlError::Other("reference is not a target".into())),
            }
        }
        let (name, p) = parse_name(code, pos)?;
        let node = lookup(&self.ns, self.scope(), &name)
            .ok_or_else(|| AmlError::NameNotFound(self.name_of(&name)))?;
        Ok((Target::Node(node), p))
    }

    /// Set a frame slot, keeping the object memory budget in step: the
    /// replaced value gives its bytes back, the new one charges them (its
    /// payload, recursively, for package elements).
    fn slot_set(&mut self, slot: usize, v: &Value) -> Result<(), AmlError> {
        if slot < 15 {
            let old = self
                .stack
                .last_mut()
                .and_then(|f| f.values[slot].take());
            if let Some(old) = old {
                self.uncharge(value_bytes(&old));
            }
            self.charge(value_bytes(v))?;
            if let Some(f) = self.stack.last_mut() {
                f.values[slot] = Some(v.clone());
            }
        }
        Ok(())
    }

    /// Write a value to a target, applying the implicit result conversion
    /// (Table 19.6) for the target's object type.
    fn store_to(&mut self, val: &Value, target: &Target) -> Result<(), AmlError> {
        // A dry run measures an expression's extent without making its stores;
        // the value is still computed so operands that read it stay consistent.
        if self.dry_run {
            return Ok(());
        }
        match target {
            Target::Null => Ok(()),
            Target::Slot(slot) => {
                // A slot holding a reference is a target that the store follows
                // (19.6.8): `Store (x, L0)` with L0 = a reference writes the
                // reference's target. Only when the value stored is itself not
                // a reference (so storing a reference still just binds it).
                if !matches!(val, Value::Reference(_)) {
                    if let Some(Value::Reference(r)) =
                        self.stack.last().and_then(|f| f.values[*slot].clone())
                    {
                        return self.store_to_reference(val, &r);
                    }
                }
                self.slot_set(*slot, val)?;
                Ok(())
            }
            Target::Debug => Ok(()),
            Target::Reference(r) => self.store_to_reference(val, r),
            Target::Node(node) => {
                let target_obj = self.ns.nodes[*node].obj.clone();
                if let Obj::Field(f) = target_obj {
                    // A field is converted per Table 19.7: a field wider
                    // than the interpreter's integer, or one declared
                    // BufferAcc, is a buffer; everything else an integer.
                    match f.store_target(self.width) {
                        ConvertTarget::Integer => {
                            let v = to_integer(val, self.width).ok_or(AmlError::BadConversion)?;
                            self.write_field_node(*node, v)
                        }
                        ConvertTarget::Buffer => {
                            let b = to_buffer(val, self.width).ok_or(AmlError::BadConversion)?;
                            self.write_field_bytes(*node, &b)
                        }
                        _ => Err(AmlError::BadConversion),
                    }
                } else if target_obj.is_data() {
                    let conv = match target_obj.store_target(self.width) {
                        Some(t) => implicit_result(val, t, self.width),
                        None => Some(val.clone()),
                    };
                    let conv = conv.ok_or(AmlError::BadConversion)?;
                    // A named Buffer keeps its declared length: the stored
                    // value is zero-extended or truncated to fit it (19.6.7).
                    let new_obj = match (&target_obj, conv) {
                        (Obj::Buffer(existing), Value::Buffer(mut b)) => {
                            b.resize(existing.len(), 0);
                            Obj::Buffer(b)
                        }
                        (_, v) => value_to_obj(&v, self.width)?,
                    };
                    // The payload enters (or re-enters) live storage: charge
                    // the new one first, so a failed charge changes nothing,
                    // then give the replaced one back.
                    self.charge(obj_bytes(&new_obj))?;
                    self.uncharge(obj_bytes(&target_obj));
                    self.ns.nodes[*node].obj = new_obj;
                    Ok(())
                } else {
                    Err(AmlError::Other("cannot store to this object".into()))
                }
            }
        }
    }

    /// Copy a value into a target, replacing the target's object with the
    /// value's own kind (CopyObject, 19.6.43) — no conversion to the target's
    /// existing kind, unlike `store_to`.
    fn copy_to(&mut self, val: &Value, target: &Target) -> Result<(), AmlError> {
        match target {
            Target::Null | Target::Debug => Ok(()),
            Target::Slot(slot) => self.slot_set(*slot, val),
            Target::Reference(r) => self.copy_to_reference(val, r),
            Target::Node(node) => {
                let new_obj = value_to_obj(val, self.width)?;
                let old = self.ns.nodes[*node].obj.clone();
                self.charge(obj_bytes(&new_obj))?;
                self.uncharge(obj_bytes(&old));
                self.ns.nodes[*node].obj = new_obj;
                Ok(())
            }
        }
    }

    /// The declared type of a package element, used to convert a value stored
    /// through a reference into that element (19.6.74: storing into a package
    /// element converts to the element's type).
    /// Replace one element of a named package object, keeping the object
    /// memory budget in step: the replaced element gives its bytes back, the
    /// new value charges them.
    fn node_pkg_elem_set(
        &mut self,
        n: NodeId,
        i: usize,
        val: &Value,
    ) -> Result<(), AmlError> {
        let old = match &self.ns.nodes[n].obj {
            Obj::Package(p) if i < p.len() => value_bytes(&p[i]),
            Obj::Package(_) => {
                return Err(AmlError::Other("package index out of range".into()));
            }
            _ => return Err(AmlError::Other("reference is not a package element".into())),
        };
        self.charge(value_bytes(val))?;
        self.uncharge(old);
        let p = self.node_pkg_mut(n)?;
        p[i] = val.clone();
        Ok(())
    }

    /// Replace one element of a package held in a frame slot, keeping the
    /// budget in step (the same rule as `node_pkg_elem_set`).
    fn slot_pkg_elem_set(&mut self, slot: usize, i: usize, val: &Value) -> Result<(), AmlError> {
        let old = {
            let f = self
                .stack
                .last()
                .ok_or_else(|| AmlError::Other("no frame".into()))?;
            match &f.values[slot] {
                Some(Value::Package(p)) if i < p.len() => value_bytes(&p[i]),
                Some(Value::Package(_)) => {
                    return Err(AmlError::Other("package index out of range".into()));
                }
                _ => return Err(AmlError::Other("slot is not a package".into())),
            }
        };
        self.charge(value_bytes(val))?;
        self.uncharge(old);
        let p = self.slot_pkg_mut(slot)?;
        p[i] = val.clone();
        Ok(())
    }

    /// Copy through a reference (CopyObject on an Index result): replace the
    /// addressed element with the value's own kind.
    fn copy_to_reference(&mut self, val: &Value, r: &Reference) -> Result<(), AmlError> {
        match r {
            Reference::Named(n) => self.copy_to(val, &Target::Node(*n)),
            Reference::Package(n, idx) => self.node_pkg_elem_set(*n, *idx as usize, val),
            Reference::Buffer(n, idx) => {
                let b = to_integer(val, self.width).unwrap_or(0) as u8;
                let v = self.node_buf_mut(*n)?;
                let i = *idx as usize;
                if i >= v.len() {
                    return Err(AmlError::Other("buffer index out of range".into()));
                }
                v[i] = b;
                Ok(())
            }
            Reference::SlotPackage(slot, idx) => {
                self.slot_pkg_elem_set(*slot, *idx as usize, val)
            }
            Reference::SlotBuffer(slot, idx) => {
                let b = to_integer(val, self.width).unwrap_or(0) as u8;
                let v = self.slot_buf_mut(*slot)?;
                let i = *idx as usize;
                if i >= v.len() {
                    return Err(AmlError::Other("buffer index out of range".into()));
                }
                v[i] = b;
                Ok(())
            }
        }
    }

    /// Store through a reference: a `Named` reference targets the object's
    /// storage; a package / buffer element reference writes the addressed
    /// element in place, converting the value to the element's declared type
    /// (19.6: an Index into a package returns a reference to its element, and
    /// a Store through it changes the element).
    fn store_to_reference(&mut self, val: &Value, r: &Reference) -> Result<(), AmlError> {
        let width = self.width;
        match r {
            Reference::Named(n) => self.store_to(val, &Target::Node(*n)),
            Reference::Package(n, idx) => {
                let i = *idx as usize;
                let existing = match &self.ns.nodes[*n].obj {
                    Obj::Package(p) if i < p.len() => value_to_obj(&p[i], width)?,
                    Obj::Package(_) => {
                        return Err(AmlError::Other("package index out of range".into()));
                    }
                    _ => {
                        return Err(
                            AmlError::Other("reference is not a package element".into()),
                        );
                    }
                };
                let conv = match existing.store_target(width) {
                    Some(t) => implicit_result(val, t, width).unwrap_or(val.clone()),
                    None => val.clone(),
                };
                self.node_pkg_elem_set(*n, i, &conv)
            }
            Reference::Buffer(n, idx) => {
                let b = to_integer(val, width).unwrap_or(0) as u8;
                let v = self.node_buf_mut(*n)?;
                let i = *idx as usize;
                if i >= v.len() {
                    return Err(AmlError::Other("buffer index out of range".into()));
                }
                v[i] = b;
                Ok(())
            }
            Reference::SlotPackage(slot, idx) => {
                let i = *idx as usize;
                let f = self
                    .stack
                    .last()
                    .ok_or_else(|| AmlError::Other("no frame".into()))?;
                let existing = match &f.values[*slot] {
                    Some(Value::Package(p)) if i < p.len() => value_to_obj(&p[i], width)?,
                    Some(Value::Package(_)) => {
                        return Err(AmlError::Other("package index out of range".into()));
                    }
                    _ => return Err(AmlError::Other("slot is not a package".into())),
                };
                let conv = match existing.store_target(width) {
                    Some(t) => implicit_result(val, t, width).unwrap_or(val.clone()),
                    None => val.clone(),
                };
                self.slot_pkg_elem_set(*slot, i, &conv)
            }
            Reference::SlotBuffer(slot, idx) => {
                let b = to_integer(val, width).unwrap_or(0) as u8;
                let f = self.stack.last_mut().ok_or_else(|| AmlError::Other("no frame".into()))?;
                let v = match &mut f.values[*slot] {
                    Some(Value::Buffer(v)) => v,
                    _ => return Err(AmlError::Other("slot is not a buffer".into())),
                };
                let i = *idx as usize;
                if i >= v.len() {
                    return Err(AmlError::Other("buffer index out of range".into()));
                }
                v[i] = b;
                Ok(())
            }
        }
    }

    /// Mutable access to a named object's package or buffer storage, for the
    /// reference operators.
    fn node_pkg_mut(&mut self, n: NodeId) -> Result<&mut Vec<Value>, AmlError> {
        match &mut self.ns.nodes[n].obj {
            Obj::Package(p) => Ok(p),
            _ => Err(AmlError::Other("reference target is not a package".into())),
        }
    }
    fn node_buf_mut(&mut self, n: NodeId) -> Result<&mut Vec<u8>, AmlError> {
        match &mut self.ns.nodes[n].obj {
            Obj::Buffer(b) => Ok(b),
            _ => Err(AmlError::Other("reference target is not a buffer".into())),
        }
    }
    fn slot_pkg_mut(&mut self, slot: usize) -> Result<&mut Vec<Value>, AmlError> {
        let f = self.stack.last_mut().ok_or_else(|| AmlError::Other("no frame".into()))?;
        match &mut f.values[slot] {
            Some(Value::Package(p)) => Ok(p),
            _ => Err(AmlError::Other("slot is not a package".into())),
        }
    }
    fn slot_buf_mut(&mut self, slot: usize) -> Result<&mut Vec<u8>, AmlError> {
        let f = self.stack.last_mut().ok_or_else(|| AmlError::Other("no frame".into()))?;
        match &mut f.values[slot] {
            Some(Value::Buffer(b)) => Ok(b),
            _ => Err(AmlError::Other("slot is not a buffer".into())),
        }
    }

    /// The value a reference points at (DerefOf). Reading an out-of-range
    /// package or buffer element is an error, not an unspecified value.
    fn reference_value(&mut self, r: &Reference) -> Result<Value, AmlError> {
        match r {
            Reference::Named(n) => self.node_value(*n),
            Reference::Package(n, idx) => match self.node_value(*n)? {
                Value::Package(p) => p.get(*idx as usize).cloned()
                    .ok_or_else(|| AmlError::Other("package index out of range".into())),
                _ => Err(AmlError::Other("reference target is not a package".into())),
            },
            Reference::Buffer(n, idx) => match self.node_value(*n)? {
                Value::Buffer(b) => Ok(Value::Integer(b.get(*idx as usize).copied()
                    .ok_or_else(|| AmlError::Other("buffer index out of range".into()))? as u64)),
                Value::String(s) => Ok(Value::Integer(s.get(*idx as usize).copied()
                    .ok_or_else(|| AmlError::Other("string index out of range".into()))? as u64)),
                _ => Err(AmlError::Other("reference target is not a buffer".into())),
            },
            Reference::SlotPackage(slot, idx) => {
                let f = self.stack.last().ok_or_else(|| AmlError::Other("no frame".into()))?;
                match &f.values[*slot] {
                    Some(Value::Package(p)) => p.get(*idx as usize).cloned()
                        .ok_or_else(|| AmlError::Other("package index out of range".into())),
                    _ => Err(AmlError::Other("slot is not a package".into())),
                }
            }
            Reference::SlotBuffer(slot, idx) => {
                let f = self.stack.last().ok_or_else(|| AmlError::Other("no frame".into()))?;
                match &f.values[*slot] {
                    Some(Value::Buffer(b)) => Ok(Value::Integer(b.get(*idx as usize).copied()
                        .ok_or_else(|| AmlError::Other("buffer index out of range".into()))? as u64)),
                    _ => Err(AmlError::Other("slot is not a buffer".into())),
                }
            }
        }
    }

    /// Create a scratch namespace node (under the root) to hold an ephemeral
    /// package or buffer that an `Index` reference must address, since a plain
    /// value on the stack has no stable name (item 15).
    fn scratch_node(&mut self, obj: Obj) -> Result<NodeId, AmlError> {
        // The scratch node and its payload enter live storage: charge them
        // against the object memory budget. A While that indexes an ephemeral
        // package would otherwise create a scratch node per iteration that
        // nothing ever freed (the run of 17 Dec that took fifty gigabytes),
        // so the budget stops it here instead.
        self.charge(NODE_BYTES + obj_bytes(&obj))?;
        let n = self.scratch_next;
        self.scratch_next += 1;
        let name = [
            b'@',
            b'S',
            b'a' + ((n / 26) % 26) as u8,
            b'a' + (n % 26) as u8,
        ];
        let id = self
            .ns
            .add_node(ROOT, name, obj)
            .ok_or_else(|| AmlError::Other("scratch namespace full".into()))?;
        self.record_created(id);
        Ok(id)
    }

    /// Evaluate the first operand of an `Index` and report where its value
    /// lives, so the reference can address the storage in place (item 15).
    fn eval_index_source(&mut self, code: &[u8], pos: usize) -> Result<(Value, Source, usize), AmlError> {
        let b = *code.get(pos).ok_or(AmlError::Truncated(pos))?;
        if is_name_lead(b) {
            let (name, p) = parse_name(code, pos)?;
            let node = lookup(&self.ns, self.scope(), &name)
                .ok_or_else(|| AmlError::NameNotFound(self.name_of(&name)))?;
            let v = self.node_value(node)?;
            return Ok((v, Source::Node(node), p));
        }
        if let Some(slot) = slot_of(b) {
            let v = self
                .stack
                .last()
                .and_then(|f| f.values[slot].clone())
                .unwrap_or(Value::Uninitialized);
            return Ok((v, Source::Slot(slot), pos + 1));
        }
        let (v, p) = self.exec_expression(code, pos)?;
        Ok((v, Source::Ephemeral, p))
    }

    /// Build the `Index` reference from the source value, its location and the
    /// element index. A named or slot source is addressed directly; an
    /// ephemeral value is copied into a scratch node first, so a Store through
    /// the reference mutates real storage, not a copy.
    fn index_reference(&mut self, o: &Value, src: &Source, idx: u64) -> Result<Reference, AmlError> {
        match (o, src) {
            (Value::Package(_), Source::Node(n)) => Ok(Reference::Package(*n, idx)),
            (Value::Buffer(_), Source::Node(n)) => Ok(Reference::Buffer(*n, idx)),
            (Value::String(_), Source::Node(n)) => Ok(Reference::Buffer(*n, idx)),
            (Value::Package(_), Source::Slot(s)) => Ok(Reference::SlotPackage(*s, idx)),
            (Value::Buffer(_), Source::Slot(s)) => Ok(Reference::SlotBuffer(*s, idx)),
            _ => {
                // The value is not a collection we can address (or it is an
                // ephemeral one): resolve it, copy it into a scratch node, and
                // address that.
                let v = match o {
                    Value::Reference(r) => self.reference_value(r)?,
                    other => other.clone(),
                };
                let is_pkg = matches!(v, Value::Package(_));
                let obj = match v {
                    Value::Package(p) => Obj::Package(p),
                    Value::Buffer(b) => Obj::Buffer(b),
                    Value::String(s) => Obj::Buffer(s),
                    _ => return Err(AmlError::Other("index of a non-collection".into())),
                };
                let node = self.scratch_node(obj)?;
                Ok(if is_pkg {
                    Reference::Package(node, idx)
                } else {
                    Reference::Buffer(node, idx)
                })
            }
        }
    }

    fn exec_expression(&mut self, code: &[u8], pos: usize) -> Result<(Value, usize), AmlError> {
        if self.depth >= DEPTH_LIMIT {
            return Err(AmlError::MethodDepth(DEPTH_LIMIT));
        }
        self.depth += 1;
        // A drop guard (raw pointer, so the rest of self stays usable) restores
        // the depth on every return path, including the early returns below and
        // the recursive operator call at the end. One function, one frame per
        // level of expression nesting: this keeps the recursion stack small.
        struct DepthDrop(*mut usize);
        impl Drop for DepthDrop {
            fn drop(&mut self) {
                unsafe {
                    *self.0 -= 1;
                }
            }
        }
        let _dd = DepthDrop(&mut self.depth as *mut usize);

        let b = *code.get(pos).ok_or(AmlError::Truncated(pos))?;
        if b == 0x00 {
            return Ok((Value::Integer(0), pos + 1));
        }
        if b == 0x01 {
            return Ok((Value::Integer(1), pos + 1));
        }
        if b == 0xFF {
            return Ok((Value::Integer(mask(self.width)), pos + 1));
        }
        if b == 0x0A {
            let v = *code.get(pos + 1).ok_or(AmlError::Truncated(pos + 1))?;
            return Ok((Value::Integer(v as u64), pos + 2));
        }
        if b == 0x0B {
            let v = (code.get(pos + 1).copied().unwrap_or(0) as u64)
                | ((code.get(pos + 2).copied().unwrap_or(0) as u64) << 8);
            return Ok((Value::Integer(v), pos + 3));
        }
        if b == 0x0C {
            let v = (code.get(pos + 1).copied().unwrap_or(0) as u64)
                | ((code.get(pos + 2).copied().unwrap_or(0) as u64) << 8)
                | ((code.get(pos + 3).copied().unwrap_or(0) as u64) << 16)
                | ((code.get(pos + 4).copied().unwrap_or(0) as u64) << 24);
            return Ok((Value::Integer(v), pos + 5));
        }
        if b == 0x0E {
            let mut v = 0u64;
            for i in 0..8 {
                v |= (code.get(pos + 1 + i).copied().unwrap_or(0) as u64) << (8 * i);
            }
            return Ok((Value::Integer(v), pos + 9));
        }
        if b == 0x5B {
            let b2 = *code.get(pos + 1).ok_or(AmlError::Truncated(pos + 1))?;
            match b2 {
                0x1F => return self.load_table(code, pos + 2),
                0x20 => return self.load_block(code, pos + 2),
                0x23 => return self.acquire(code, pos + 2),
                0x25 => return self.wait(code, pos + 2),
                // Revision (19.6.119) is the interpreter's own.
                0x30 => return Ok((Value::Integer(6), pos + 2)),
                _ => {}
            }
        }
        if b == 0x0D {
            let mut p = pos + 1;
            let mut s = Vec::new();
            while let Some(c) = code.get(p) {
                if *c == 0 {
                    break;
                }
                s.push(*c);
                p += 1;
            }
            p += 1;
            if s.len() > self.limits.max_string_bytes {
                return Err(AmlError::StringTooLarge(s.len()));
            }
            return Ok((Value::String(s), p));
        }
        if let Some(slot) = slot_of(b) {
            return Ok((self.frame_value(slot), pos + 1));
        }
        if b == 0x11 {
            let (content, end) = pkg_region(code, pos + 1)?;
            let (size, p) = self.exec_expression(code, content)?;
            let n = to_integer(&size, 32).unwrap_or(0) as usize;
            let end = end.min(code.len());
            // The data runs from after the size expression to the package's end;
            // a malformed table can make p run past either, so clamp safely.
            let avail = (end.saturating_sub(p)).min(n).min(code.len().saturating_sub(p));
            // A buffer is as long as it says: the declared size, with the
            // data bytes copied in front and the remainder zero-filled (19.6.33).
            if n > self.limits.max_string_bytes * 64 {
                return Err(AmlError::StringTooLarge(n));
            }
            let mut buf = vec![0u8; n];
            if let Some(src) = code.get(p..p + avail) {
                buf[..avail].copy_from_slice(src);
            }
            return Ok((Value::Buffer(buf), end));
        }
        if b == 0x12 || b == 0x13 {
            let (content, end) = pkg_region(code, pos + 1)?;
            let (count, mut p) = if b == 0x12 {
                // Package (0x12): NumElements is a raw ByteData byte (20-aml
                // 20.2.5.2 and the opcode-table row `0x12 ... ByteData | Package
                // TermList`). A 10-element package carries the byte 0x0A here,
                // so no 0x0A-prefixed form is accepted.
                let c = *code.get(content).ok_or(AmlError::Truncated(content))? as usize;
                (c, content + 1)
            } else {
                let (cv, p2) = self.exec_expression(code, content)?;
                (to_integer(&cv, 32).unwrap_or(0) as usize, p2)
            };
            if count > self.limits.max_package_elems {
                return Err(AmlError::PackageTooLarge(count));
            }
            // A package may list fewer elements than it declares; the rest are
            // Uninitialized (19.6.43). Stop at the package's end, never past it.
            let mut elems = Vec::with_capacity(count);
            while p < end && elems.len() < count {
                let lead = *code.get(p).unwrap_or(&0);
                // A name element may reference a name defined later in the
                // table; keep the element present (resolved to Uninitialized at
                // build time) rather than failing the whole package (19.6.43).
                let (v, np) = if is_name_lead(lead) {
                    match self.exec_expression(code, p) {
                        Ok(r) => r,
                        Err(AmlError::NameNotFound(_)) => {
                            let (_, np) = parse_name(code, p)?;
                            (Value::Uninitialized, np)
                        }
                        Err(e) => return Err(e),
                    }
                } else {
                    self.exec_expression(code, p)?
                };
                elems.push(v);
                p = np;
            }
            while elems.len() < count {
                elems.push(Value::Uninitialized);
            }
            return Ok((Value::Package(elems), end.max(p)));
        }
        if is_name_lead(b) {
            let (name, mut p) = parse_name(code, pos)?;
            let node = lookup(&self.ns, self.scope(), &name)
                .ok_or_else(|| AmlError::NameNotFound(self.name_of(&name)))?;
            if let Obj::Method(meth) = &self.ns.nodes[node].obj {
                let meth = meth.clone();
                let mut args = Vec::with_capacity(meth.num_args as usize);
                for _ in 0..meth.num_args {
                    let (a, np) = self.exec_expression(code, p)?;
                    args.push(a);
                    p = np;
                }
                return self.invoke_node(node, &args).map(|v| (v, p));
            }
            return self.node_value(node).map(|v| (v, p));
        }
        let (op, next) = read_opcode(code, pos)?;
        self.exec_operator(op, code, next)
    }

    /// Dispatch an operator by its opcode.
    fn exec_operator(&mut self, op: u16, code: &[u8], pos: usize) -> Result<(Value, usize), AmlError> {
        // Split into per-category helpers so each match has few arms;
        // in debug builds the compiler sizes a match frame for its arms,
        // so smaller matches keep the recursion stack low (item 25).
        match op {
            0x72 | 0x74 | 0x77 | 0x79 | 0x7A | 0x78 | 0x85 | 0x75
            | 0x76 | 0x7B | 0x7C | 0x7D | 0x7E | 0x7F | 0x80 | 0x81 | 0x82 => self.exec_op_arith(op, code, pos),
            0x71 | 0x83 | 0x88 | 0x87 | 0x8E => self.exec_op_ref(op, code, pos),
            0x90 | 0x91 | 0x92 | 0x93 | 0x94 | 0x95 => self.exec_op_logic(op, code, pos),
            0x73 | 0x84 | 0x96 | 0x99 | 0x9C | 0x97 | 0x98
            | 0x9E | 0x89 | 0x9D | 0x5B12 | 0x5B28 | 0x5B29 | 0x5B33 => self.exec_op_data(op, code, pos),
            _ => Err(AmlError::BadOpcode(pos, op as u8)),
        }
    }

    fn exec_op_arith(&mut self, op: u16, code: &[u8], pos: usize) -> Result<(Value, usize), AmlError> {
        let m = mask(self.width);
        match op {
            0x72 | 0x74 | 0x77 | 0x79 | 0x7A => {
                let (a, p) = self.exec_expression(code, pos)?;
                let (b, p) = self.exec_expression(code, p)?;
                let (t, p) = self.parse_target(code, p)?;
                let ai = to_integer(&a, self.width).ok_or(AmlError::BadConversion)?;
                let bi = to_integer(&b, self.width).ok_or(AmlError::BadConversion)?;
                // ACPI integer arithmetic wraps modulo 2**width (19.3.5); use
                // wrapping ops so a 64-bit multiply or add never panics in debug.
                let r = match op {
                    0x72 => (ai.wrapping_add(bi)) & m,
                    0x74 => (ai.wrapping_sub(bi)) & m,
                    0x77 => (ai.wrapping_mul(bi)) & m,
                    // A shift by the whole width or more is zero (19.6.42/43).
                    0x79 => if bi >= self.width as u64 {
                        0
                    } else {
                        (ai << bi) & m
                    },
                    _ => if bi >= self.width as u64 { 0 } else { ai >> bi },
                };
                self.store_to(&Value::Integer(r), &t)?;
                Ok((Value::Integer(r), p))
            }
            0x78 => {
                let (a, p) = self.exec_expression(code, pos)?;
                let (b, p) = self.exec_expression(code, p)?;
                let (qt, p) = self.parse_target(code, p)?;
                let (rt, p) = self.parse_target(code, p)?;
                let ai = to_integer(&a, self.width).ok_or(AmlError::BadConversion)?;
                let bi = to_integer(&b, self.width).ok_or(AmlError::BadConversion)?;
                if bi == 0 {
                    return Err(AmlError::DivideByZero);
                }
                let q = (ai / bi) & m;
                let r = (ai % bi) & m;
                // Divide stores the remainder to the first target, the quotient
                // to the second; the expression's value is the quotient (19.6).
                self.store_to(&Value::Integer(r), &qt)?;
                self.store_to(&Value::Integer(q), &rt)?;
                Ok((Value::Integer(q), p))
            }
            0x85 => {
                let (a, p) = self.exec_expression(code, pos)?;
                let (b, p) = self.exec_expression(code, p)?;
                let (t, p) = self.parse_target(code, p)?;
                let ai = to_integer(&a, self.width).ok_or(AmlError::BadConversion)?;
                let bi = to_integer(&b, self.width).ok_or(AmlError::BadConversion)?;
                if bi == 0 {
                    return Err(AmlError::DivideByZero);
                }
                let r = (ai % bi) & m;
                self.store_to(&Value::Integer(r), &t)?;
                Ok((Value::Integer(r), p))
            }
            0x75 | 0x76 => {
                let (t, p) = self.parse_target(code, pos)?;
                let cur = self.target_integer(&t)?;
                // Wrap modulo 2**width (19.3.5): increment of Ones and
                // decrement of zero both wrap, so use wrapping ops in debug.
                let r = if op == 0x75 {
                    cur.wrapping_add(1) & m
                } else {
                    cur.wrapping_sub(1) & m
                };
                self.store_to(&Value::Integer(r), &t)?;
                Ok((Value::Integer(r), p))
            }
            0x7B | 0x7C | 0x7D | 0x7E | 0x7F => {
                let (a, p) = self.exec_expression(code, pos)?;
                let (b, p) = self.exec_expression(code, p)?;
                let (t, p) = self.parse_target(code, p)?;
                let ai = to_integer(&a, self.width).ok_or(AmlError::BadConversion)?;
                let bi = to_integer(&b, self.width).ok_or(AmlError::BadConversion)?;
                let r = match op {
                    0x7B => (ai & bi) & m,
                    0x7C => !(ai & bi) & m,
                    0x7D => (ai | bi) & m,
                    0x7E => !(ai | bi) & m,
                    _ => (ai ^ bi) & m,
                };
                self.store_to(&Value::Integer(r), &t)?;
                Ok((Value::Integer(r), p))
            }
            0x80 => {
                let (a, p) = self.exec_expression(code, pos)?;
                let (t, p) = self.parse_target(code, p)?;
                let ai = to_integer(&a, self.width).ok_or(AmlError::BadConversion)?;
                let r = !ai & m;
                self.store_to(&Value::Integer(r), &t)?;
                Ok((Value::Integer(r), p))
            }
            0x81 | 0x82 => {
                let (a, p) = self.exec_expression(code, pos)?;
                let (t, p) = self.parse_target(code, p)?;
                let ai = to_integer(&a, self.width).ok_or(AmlError::BadConversion)?;
                // FindSetLeftBit = highest set bit, FindSetRightBit = lowest;
                // both counted from 1, 0 for none.
                let r: u64 = if ai == 0 {
                    0
                } else if op == 0x81 {
                    (64u64 - 1 - ai.leading_zeros() as u64) + 1
                } else {
                    (ai.trailing_zeros() as u64) + 1
                };
                let r = r & m;
                self.store_to(&Value::Integer(r), &t)?;
                Ok((Value::Integer(r), p))
            }
            _ => Err(AmlError::BadOpcode(pos, op as u8)),
        }
    }

    fn exec_op_ref(&mut self, op: u16, code: &[u8], pos: usize) -> Result<(Value, usize), AmlError> {
        let m = mask(self.width);
        match op {
            0x71 => {
                let (t, p) = self.parse_target(code, pos)?;
                let ref_ = match &t {
                    Target::Node(n) => Reference::Named(*n),
                    _ => Reference::Named(ROOT),
                };
                Ok((Value::Reference(ref_), p))
            }
            0x83 => {
                let (a, p) = self.exec_expression(code, pos)?;
                let v = match &a {
                    Value::Reference(r) => self.reference_value(r)?,
                    _ => Err(AmlError::Other("deref of a non-reference".into()))?,
                };
                Ok((v, p))
            }
            0x88 => {
                let (o, src, p) = self.eval_index_source(code, pos)?;
                let (i, p) = self.exec_expression(code, p)?;
                let (t, p) = self.parse_target(code, p)?;
                let idx = to_integer(&i, self.width).unwrap_or(0);
                // Index answers a reference to the addressed element, so Store,
                // DerefOf and Increment work through it (19.6.74). The element
                // is addressed through real storage (a named object, a slot,
                // or a scratch node), never a copy, so writes persist (item 15).
                let r = self.index_reference(&o, &src, idx)?;
                let r = Value::Reference(r);
                self.store_to(&r, &t)?;
                Ok((r, p))
            }
            0x87 => {
                let (o, p) = self.exec_expression(code, pos)?;
                let sz = match &o {
                    Value::Buffer(b) => b.len() as u64,
                    Value::String(s) => s.len() as u64,
                    Value::Package(pkg) => pkg.len() as u64,
                    _ => 0,
                };
                Ok((Value::Integer(sz & m), p))
            }
            0x8E => {
                let (t, p) = self.parse_target(code, pos)?;
                let base_type = |this: &mut Self, r: &Reference| -> ObjectType {
                    match r {
                        // A reference to a buffer element is a Buffer Field
                        // (19.6.96); everything else answers the type of the
                        // object it points at.
                        Reference::Buffer(_, _) => ObjectType::BufferField,
                        _ => match this.reference_value(r) {
                            Ok(v) => v.object_type(),
                            Err(_) => ObjectType::Uninitialized,
                        },
                    }
                };
                let ty = match &t {
                    Target::Node(n) => self.ns.nodes[*n].obj.object_type(),
                    Target::Slot(slot) => match self.frame_value(*slot) {
                        Value::Reference(r) => base_type(self, &r),
                        v => v.object_type(),
                    },
                    Target::Debug => ObjectType::Debug,
                    Target::Null => ObjectType::Uninitialized,
                    Target::Reference(r) => base_type(self, r),
                };
                Ok((Value::Integer(object_type_code(ty)), p))
            }
            _ => Err(AmlError::BadOpcode(pos, op as u8)),
        }
    }

    fn exec_op_logic(&mut self, op: u16, code: &[u8], pos: usize) -> Result<(Value, usize), AmlError> {
        let m = mask(self.width);
        match op {
            0x90 | 0x91 => {
                let (a, p) = self.exec_expression(code, pos)?;
                let (b, p) = self.exec_expression(code, p)?;
                let av = to_integer(&a, self.width).unwrap_or(0) != 0;
                let bv = to_integer(&b, self.width).unwrap_or(0) != 0;
                let r = if op == 0x90 { av && bv } else { av || bv };
                // Logical operators answer Ones for true, 0 for false (19.6).
                Ok((Value::Integer(if r { m } else { 0 }), p))
            }
            0x92 => {
                let (a, p) = self.exec_expression(code, pos)?;
                let r = to_integer(&a, self.width).unwrap_or(0) == 0;
                Ok((Value::Integer(if r { m } else { 0 }), p))
            }
            0x93 | 0x94 | 0x95 => {
                let (a, p) = self.exec_expression(code, pos)?;
                let (b, p) = self.exec_expression(code, p)?;
                // Strings compare as text and buffers as bytes; otherwise as numbers.
                let r = self.logical_compare(op, &a, &b);
                Ok((Value::Integer(if r { m } else { 0 }), p))
            }
            _ => Err(AmlError::BadOpcode(pos, op as u8)),
        }
    }

    fn exec_op_data(&mut self, op: u16, code: &[u8], pos: usize) -> Result<(Value, usize), AmlError> {
        let m = mask(self.width);
        match op {
            0x73 | 0x84 => {
                let (a, p) = self.exec_expression(code, pos)?;
                let (b, p) = self.exec_expression(code, p)?;
                let (t, p) = self.parse_target(code, p)?;
                // ConcatRes (0x84) joins two resource buffers: the first one's
                // trailing end tag (0x79 + checksum, 2 bytes) is dropped so the
                // result carries a single end tag (19.6.30).
                let a = if op == 0x84 {
                    match &a {
                        Value::Buffer(x) if x.len() >= 2 && x[x.len() - 2] == 0x79 => {
                            Value::Buffer(x[..x.len() - 2].to_vec())
                        }
                        other => other.clone(),
                    }
                } else {
                    a
                };
                let r = self.concatenate(&a, &b)?;
                self.store_to(&r, &t)?;
                Ok((r, p))
            }
            0x96 => {
                let (a, p) = self.exec_expression(code, pos)?;
                let (t, p) = self.parse_target(code, p)?;
                let buf = to_buffer(&a, self.width).ok_or(AmlError::BadConversion)?;
                let r = Value::Buffer(buf);
                self.store_to(&r, &t)?;
                Ok((r, p))
            }
            0x99 => {
                let (a, p) = self.exec_expression(code, pos)?;
                let (t, p) = self.parse_target(code, p)?;
                // 19.6.139: a string is decimal, or hexadecimal when
                // prefixed by `0x`; a buffer contributes its first 8 bytes,
                // least significant first. A null string or zero-length
                // buffer is illegal, not zero.
                let v = match &a {
                    Value::Integer(x) => *x,
                    Value::String(s) => {
                        if s.is_empty() {
                            return Err(AmlError::BadConversion);
                        }
                        string_to_integer_decimal(s)
                    }
                    Value::Buffer(b) => {
                        buffer_to_integer(b, 8).ok_or(AmlError::BadConversion)?
                    }
                    _ => return Err(AmlError::BadConversion),
                } & mask(self.width);
                let r = Value::Integer(v);
                self.store_to(&r, &t)?;
                Ok((r, p))
            }
            0x9C => {
                let (a, p) = self.exec_expression(code, pos)?;
                let (len, p) = self.exec_expression(code, p)?;
                let (t, p) = self.parse_target(code, p)?;
                // Copy the source's bytes into a string until Length is reached
                // or a null byte; an absent or Ones length stops at the null
                // (19.6.141).
                let buf = match &a {
                    Value::Buffer(b) => b.clone(),
                    Value::String(s) => s.clone(),
                    other => to_buffer(other, self.width).unwrap_or_default(),
                };
                let limit = match &len {
                    Value::Integer(x) if *x != u64::MAX => *x as usize,
                    _ => usize::MAX,
                };
                let mut out = Vec::new();
                for &b in buf.iter() {
                    if b == 0 {
                        break;
                    }
                    out.push(b);
                    if out.len() >= limit {
                        break;
                    }
                }
                let r = Value::String(out);
                self.store_to(&r, &t)?;
                Ok((r, p))
            }
            0x97 => {
                let (a, p) = self.exec_expression(code, pos)?;
                let (t, p) = self.parse_target(code, p)?;
                // Decimal text: an integer is its decimal digits; a buffer is
                // its bytes as comma-separated decimal (19.6.134).
                let s = match &a {
                    Value::Integer(x) => Value::String(format!("{}", x).into_bytes()),
                    Value::Buffer(b) => {
                        let mut s = String::new();
                        for (i, byte) in b.iter().enumerate() {
                            if i > 0 {
                                s.push(',');
                            }
                            s.push_str(&format!("{}", byte));
                        }
                        Value::String(s.into_bytes())
                    }
                    _ => return Err(AmlError::BadConversion),
                };
                self.store_to(&s, &t)?;
                Ok((s, p))
            }
            0x98 => {
                let (a, p) = self.exec_expression(code, pos)?;
                let (t, p) = self.parse_target(code, p)?;
                let v = to_integer(&a, self.width).unwrap_or(0);
                let s = Value::String(format!("0x{:x}", v).into_bytes());
                self.store_to(&s, &t)?;
                Ok((s, p))
            }
            0x9E => {
                let (o, p) = self.exec_expression(code, pos)?;
                let (i, p) = self.exec_expression(code, p)?;
                let (l, p) = self.exec_expression(code, p)?;
                let (t, p) = self.parse_target(code, p)?;
                let idx = to_integer(&i, 32).unwrap_or(0) as usize;
                let len = to_integer(&l, 32).unwrap_or(0) as usize;
                // Mid keeps the source's kind and clips the end at the source's
                // length (19.6.67); a start past the end is empty.
                let end_of = |s: usize| (idx.saturating_add(len)).min(s);
                let r = match &o {
                    Value::String(s) => {
                        let end = end_of(s.len());
                        Value::String(if idx <= end { s[idx..end].to_vec() } else { Vec::new() })
                    }
                    Value::Buffer(b) => {
                        let end = end_of(b.len());
                        Value::Buffer(if idx <= end { b[idx..end].to_vec() } else { Vec::new() })
                    }
                    _ => Value::Buffer(Vec::new()),
                };
                self.store_to(&r, &t)?;
                Ok((r, p))
            }
            // Match (0x89): find the first element at or past StartIndex that
            // satisfies both match predicates; Ones when none does (19.6.80).
            0x89 => {
                let (pkg, p) = self.exec_expression(code, pos)?;
                // The two match predicates are raw ByteData bytes (20-aml
                // 20.2.5.2 and the opcode-table row 0x89 `TermArg ByteData
                // TermArg ByteData TermArg TermArg`): no 0x0A-prefixed form is
                // accepted.
                let m1 = *code.get(p).ok_or(AmlError::Truncated(p))? as u64;
                let p = p + 1;
                let (v1, p) = self.exec_expression(code, p)?;
                let m2 = *code.get(p).ok_or(AmlError::Truncated(p))? as u64;
                let p = p + 1;
                let (v2, p) = self.exec_expression(code, p)?;
                let (start, p) = self.exec_expression(code, p)?;
                let elems = match pkg {
                    Value::Package(e) => e.clone(),
                    _ => Vec::new(),
                };
                let starti = to_integer(&start, 32).unwrap_or(0) as usize;
                let mut found = None;
                for (k, e) in elems.iter().enumerate() {
                    if k < starti {
                        continue;
                    }
                    if match_cmp(m1, e, &v1) && match_cmp(m2, e, &v2) {
                        found = Some(k as u64);
                        break;
                    }
                }
                let r = Value::Integer(found.unwrap_or(m) & m);
                self.store_to(&r, &Target::Null)?;
                Ok((r, p))
            }
            // CopyObject (0x9D): copy the value as-is into the target, changing
            // the target's kind (unlike Store, which converts to it) (19.6.43).
            0x9D => {
                let (a, p) = self.exec_expression(code, pos)?;
                let (t, p) = self.parse_target(code, p)?;
                self.copy_to(&a, &t)?;
                Ok((a, p))
            }
            // CondRefOf (0x5B12): if the name exists, leave a reference to it in
            // the target and return 1; else leave 0 and return 0 (19.6.39).
            0x5B12 => {
                let (name, p1) = parse_name(code, pos)?;
                let (t, p) = self.parse_target(code, p1)?;
                let r = match lookup(&self.ns, self.scope(), &name) {
                    Some(node) => {
                        self.store_to(&Value::Reference(Reference::Named(node)), &t)?;
                        1
                    }
                    None => {
                        self.store_to(&Value::Integer(0), &t)?;
                        0
                    }
                };
                let r = Value::Integer(r & m);
                Ok((r, p))
            }
            0x5B28 | 0x5B29 => {
                let (a, p) = self.exec_expression(code, pos)?;
                let (t, p) = self.parse_target(code, p)?;
                let v = to_integer(&a, self.width).unwrap_or(0);
                let r = if op == 0x5B28 {
                    // FromBCD: each nibble is a decimal digit, most-significant
                    // first; leading zero nibbles contribute nothing.
                    let mut r = 0u64;
                    let mut found = false;
                    for i in (0..16).rev() {
                        let d = (v >> (4 * i)) & 0xF;
                        if !found && d == 0 {
                            continue;
                        }
                        found = true;
                        r = r.saturating_mul(10).saturating_add(d);
                    }
                    r
                } else {
                    // ToBCD: each decimal digit becomes a nibble, least-
                    // significant first.
                    let mut r = 0u64;
                    let mut pos_n = 0u32;
                    let mut x = v;
                    if x != 0 {
                        loop {
                            r |= (x % 10) << (4 * pos_n);
                            pos_n += 1;
                            x /= 10;
                            if x == 0 {
                                break;
                            }
                        }
                    }
                    r
                };
                let r = Value::Integer(r & m);
                self.store_to(&r, &t)?;
                Ok((r, p))
            }
            // Timer (19.6.134): 64 bits, 100-nanosecond period, monotonically
            // non-decreasing. The host supplies the clock in nanoseconds;
            // the interpreter converts it to 100-nanosecond ticks, so two
            // back-to-back reads may answer the same value (as the spec
            // allows) but never a smaller one.
            0x5B33 => {
                let t = (self.host.timer_ns() / 100) & mask(self.width);
                Ok((Value::Integer(t), pos))
            }
            _ => Err(AmlError::BadOpcode(pos, op as u8)),
        }
    }

    /// Concatenate two values, the type of the first dictating the conversion
    /// of the second (19.6.18).
    fn concatenate(&self, a: &Value, b: &Value) -> Result<Value, AmlError> {
        // Two operands, one target. Strings join to a string; everything else
        // (buffers, integers, mixed) joins to a buffer, integers as
        // little-endian bytes of the interpreter's width (19.6.36). A result
        // longer than the per-object string limit is an error, so a loop that
        // keeps concatenating to itself cannot run away.
        let r = concat_values(a, b, self.width);
        match &r {
            Value::String(s) => {
                if s.len() > self.limits.max_string_bytes {
                    return Err(AmlError::StringTooLarge(s.len()));
                }
            }
            Value::Buffer(s) => {
                let n = s.len();
                if n > self.limits.max_string_bytes {
                    return Err(AmlError::StringTooLarge(n));
                }
            }
            _ => {}
        }
        Ok(r)
    }

    /// Logical comparison for LEqual/LLess/LGreater (0x93/0x94/0x95). Strings
    /// compare as text and buffers as bytes; everything else as an integer.
    fn logical_compare(&self, op: u16, a: &Value, b: &Value) -> bool {
        let res = match (a, b) {
            (Value::String(sa), Value::String(sb)) => cmp_bytes(sa, sb),
            (Value::Buffer(sa), Value::Buffer(sb)) => cmp_bytes(sa, sb),
            _ => {
                let ai = to_integer(a, self.width).unwrap_or(0);
                let bi = to_integer(b, self.width).unwrap_or(0);
                if ai < bi { -1 } else if ai > bi { 1 } else { 0 }
            }
        };
        match op {
            0x93 => res == 0,
            0x94 => res > 0,
            _ => res < 0,
        }
    }

    /// The current integer value of a target (for Increment/Decrement).
    fn target_integer(&mut self, target: &Target) -> Result<u64, AmlError> {
        match target {
            Target::Null => Err(AmlError::Other("null name".into())),
            Target::Reference(r) => {
                let v = self.reference_value(r)?;
                to_integer(&v, self.width).ok_or(AmlError::BadConversion)
            }
            Target::Slot(slot) => to_integer(&self.frame_value(*slot), self.width)
                .ok_or(AmlError::BadConversion),
            Target::Node(n) => {
                if matches!(self.ns.nodes[*n].obj, Obj::Field(_)) {
                    Err(AmlError::FieldAccess("cannot increment a field"))
                } else {
                    to_integer(&self.node_value(*n)?, self.width).ok_or(AmlError::BadConversion)
                }
            }
            Target::Debug => Ok(0),
        }
    }

    // -----------------------------------------------------------------------
    // Field access
    // -----------------------------------------------------------------------

    /// Read a field object's integer value.
    /// The access-width-aligned window of bytes that a field reads or writes:
    /// the region (or buffer) is touched only in units of the field's access
    /// width, aligned down to that width, so the device sees exactly the
    /// access the table asked for (19.6.27).
    fn field_window(&self, f: &Field) -> (u32, u32) {
        let aw = f.access_width().max(1);
        let byte_start = f.bit_offset / 8;
        // A damaged table can carry a bit offset or length whose sum
        // overflows; saturate so the window stays computable and the guard
        // below can reject it.
        let byte_end = (f.bit_offset.saturating_add(f.bit_len).saturating_add(7)) / 8;
        let aw_start = (byte_start / aw) * aw;
        let aw_end = ((byte_end + aw - 1) / aw) * aw;
        (aw_start, aw_end)
    }

    /// Whether a field's access window is addressable: a valid field's window
    /// always starts at or before its first bit, ends at or after it, and is
    /// no longer than a generous multiple of one access (a damaged table's
    /// window arithmetic can overflow or grow without bound, and neither may
    /// be executed or allocated).
    fn window_ok(&self, aw_start: u32, aw_end: u32, f: &Field) -> bool {
        (aw_start as u64) * 8 <= (f.bit_offset as u64) + 7
            && (aw_end as u64) * 8 >= (f.bit_offset as u64)
            && aw_end >= aw_start
            && aw_end - aw_start <= 4096
    }

    /// Read a field object, returning an Integer when it fits in 64 bits and
    /// a Buffer when it is wider, exactly as the spec's implicit conversions
    /// require (a field longer than 8 bytes is a Buffer, 19.6.27).
    fn read_field_node(&mut self, node: NodeId) -> Result<Value, AmlError> {
        let f: Field = match &self.ns.nodes[node].obj {
            Obj::Field(f) => f.clone(),
            _ => return Err(AmlError::FieldAccess("not a field")),
        };
        // Index and bank fields first drive their select field, then read the
        // data field (which carries its own access and width).
        if let FieldKind::Index { index, .. } = &f.kind {
            self.write_field_node(*index, (f.bit_offset / 8) as u64)?;
        }
        if let FieldKind::Bank { bank, .. } = &f.kind {
            self.write_field_node(*bank, f.select_value)?;
        }
        let (aw_start, aw_end) = self.field_window(&f);
        if !self.window_ok(aw_start, aw_end, &f) {
            return Err(AmlError::FieldAccess("field window out of range"));
        }
        let n_read = (aw_end - aw_start) as usize;
        let rel_bit = f.bit_offset - aw_start * 8; // field's first bit in the window
        let bytes = match &f.kind {
            FieldKind::Region(region) => self.region_bytes(*region, aw_start, n_read, f.access_width())?.0,
            FieldKind::Buffer(base) => self.buffer_bytes(*base, aw_start, n_read)?.0,
            FieldKind::Index { data, .. } => return self.read_field_node(*data),
            FieldKind::Bank { region, .. } => self.region_bytes(*region, aw_start, n_read, f.access_width())?.0,
        };
        // A field wider than the interpreter's integer, or one declared
        // BufferAcc, answers a buffer; the rest answer integers (Table 19.7).
        if f.bit_len > self.width || matches!(f.access, Access::Buffer { .. }) {
            let n_bytes = ((f.bit_len + 7) / 8) as usize;
            let mut buf = vec![0u8; n_bytes];
            for i in 0..n_bytes {
                buf[i] = bits_get(&bytes, (rel_bit as u64) + (i as u64) * 8, 8) as u8;
            }
            Ok(Value::Buffer(buf))
        } else {
            Ok(Value::Integer(bits_get(&bytes, rel_bit as u64, f.bit_len as u64) & mask(self.width)))
        }
    }

    /// Write an integer value to a field object, touching only the
    /// access-width-aligned window the field declares (19.6.27). The value is
    /// zero-extended to the field's width (19.6.130).
    fn write_field_node(&mut self, node: NodeId, val: u64) -> Result<(), AmlError> {
        let f: Field = match &self.ns.nodes[node].obj {
            Obj::Field(f) => f.clone(),
            _ => return Err(AmlError::FieldAccess("not a field")),
        };
        if let FieldKind::Index { index, data } = &f.kind {
            self.write_field_node(*index, (f.bit_offset / 8) as u64)?;
            return self.write_field_node(*data, val & mask(self.width));
        }
        if let FieldKind::Bank { bank, .. } = &f.kind {
            self.write_field_node(*bank, f.select_value)?;
        }
        // Integer into a field: zero-extend to the field's width (19.6.130).
        let n = ((f.bit_len + 7) / 8).max(1) as usize;
        let mut buf = vec![0u8; n];
        let mut v = val & mask(self.width);
        for b in buf.iter_mut() {
            *b = v as u8;
            v >>= 8;
        }
        self.write_field_bits(node, &f, &buf)
    }

    /// Write a buffer value to a field object: a buffer smaller than the
    /// field is zero-extended, a larger one truncated on the high bits
    /// (Table 19.7, buffer to field).
    fn write_field_bytes(&mut self, node: NodeId, val: &[u8]) -> Result<(), AmlError> {
        let f: Field = match &self.ns.nodes[node].obj {
            Obj::Field(f) => f.clone(),
            _ => return Err(AmlError::FieldAccess("not a field")),
        };
        if let FieldKind::Index { index, data } = &f.kind {
            self.write_field_node(*index, (f.bit_offset / 8) as u64)?;
            return self.write_field_bytes(*data, val);
        }
        if let FieldKind::Bank { bank, .. } = &f.kind {
            self.write_field_node(*bank, f.select_value)?;
        }
        let n = ((f.bit_len + 7) / 8).max(1) as usize;
        let mut buf = vec![0u8; n];
        let take = val.len().min(n);
        buf[..take].copy_from_slice(&val[..take]);
        self.write_field_bits(node, &f, &buf)
    }

    /// The core field write: `buf` holds the field's bits, LSB-first, already
    /// zero-extended or truncated to the field's width. It reads the
    /// access-width-aligned window the field declares (honouring the update
    /// rule for the surrounding bits, 19.6.27), applies the new bits, and
    /// writes the window back through the host in chunks no wider than the
    /// field's own access type: a device register answers only to that width
    /// (19.6.1).
    fn write_field_bits(&mut self, _node: NodeId, f: &Field, buf: &[u8]) -> Result<(), AmlError> {
        let aw = f.access_width().max(1);
        let (aw_start, aw_end) = self.field_window(f);
        if !self.window_ok(aw_start, aw_end, f) {
            return Err(AmlError::FieldAccess("field window out of range"));
        }
        let n_read = (aw_end - aw_start) as usize;
        let rel_bit = f.bit_offset - aw_start * 8;
        // A field that fills its whole access window is written directly; a
        // partial field leaves its surrounding bits to the update rule
        // (19.6.27): preserve reads them back, zeros and ones force them.
        let full = rel_bit == 0 && f.bit_len == aw * 8;
        let mut bytes = if full {
            vec![0u8; n_read.max(1)] // content overwritten by bits_set_bytes below
        } else {
            match f.update {
                Update::Zeros => vec![0u8; n_read],
                Update::Ones => vec![0xffu8; n_read],
                Update::Preserve => match &f.kind {
                    FieldKind::Buffer(b) => self.buffer_bytes(*b, aw_start, n_read)?.0,
                    FieldKind::Region(r) | FieldKind::Bank { region: r, .. } => {
                        self.region_bytes(*r, aw_start, n_read, f.access_width())?.0
                    }
                    _ => vec![0u8; n_read],
                },
            }
        };
        bits_set_bytes(&mut bytes, rel_bit as u64, buf, f.bit_len as u64);
        match &f.kind {
            FieldKind::Region(r) | FieldKind::Bank { region: r, .. } => {
                self.region_write(*r, aw_start, &bytes, aw)
            }
            FieldKind::Buffer(b) => self.buffer_store(*b, aw_start, &bytes),
            FieldKind::Index { .. } => Ok(()), // handled above
        }
    }

    /// The `n` bytes of a region's address space starting at `region.address +
    /// byte_off`, read through the host in accesses of `width` bytes, the
    /// field's own access type: a device register answers only to its width.
    fn region_bytes(&mut self, region: NodeId, byte_off: u32, n: usize, width: u32) -> Result<(Vec<u8>, u64), AmlError> {
        let r: Region = match &self.ns.nodes[region].obj {
            Obj::Region(r) => r.clone(),
            _ => return Err(AmlError::FieldAccess("not a region")),
        };
        // The access must stay inside the region the table declared; a field
        // running past the end is a bad table, reported, not read out of
        // bounds. A damaged table can also carry an address whose sum with
        // the offset overflows; that is an error, never a wrapped address.
        let end_addr = r.address
            .checked_add(byte_off as u64)
            .ok_or(AmlError::FieldAccess("region address overflow"))?;
        if n == 0 {
            return Ok((Vec::new(), end_addr));
        }
        if byte_off as u64 + n as u64 > r.length as u64 {
            return Err(AmlError::FieldAccess("field past region end"));
        }
        let addr = match r.space {
            Space::PciConfig => {
                // Address the parent device's configuration space: the
                // region's offset operand is the base in it, so the config
                // offset is base plus field offset (19-asl 19.6.31: a
                // PCI_Config region at 0x50 reads from config offset 0x50).
                self.pci_address(region, end_addr)
                    .ok_or(AmlError::FieldAccess("no pci device for region"))?
            }
            _ => end_addr,
        };
        // Chunk the read to the field's declared access width, no wider
        // than the space allows: qword elsewhere, dword for PCI config.
        let w = (width.max(1) as usize).min(8);
        let w = if r.space == Space::PciConfig { w.min(4) } else { w };
        let mut buf = vec![0u8; n];
        for (i, unit) in buf.chunks_mut(w).enumerate() {
            let at = if r.space == Space::PciConfig {
                // The whole chunk must stay inside the 4 KiB configuration
                // space of the packed device: crossing the boundary would
                // wrap the offset into the device bits, so it is a refusal.
                let base = addr & 0xFFF;
                let off = base
                    .checked_add(i as u64 * w as u64)
                    .filter(|o| o + w as u64 <= 0x1000)
                    .ok_or(AmlError::FieldAccess("config space boundary"))?;
                (addr & !0xFFF) | off
            } else {
                addr
                    .checked_add(i as u64 * w as u64)
                    .ok_or(AmlError::FieldAccess("region address overflow"))?
            };
            if !self.host.region_read(r.space, at, unit) {
                return Err(AmlError::FieldAccess("region read failed"));
            }
        }
        Ok((buf, addr))
    }

    /// Write `data` at `region.address + byte_off` in chunks no wider than
    /// the field's access width; a PCI_Config write targets the parent
    /// device's configuration space (the region's offset operand is the base
    /// in it), one chunk at a time.
    fn region_write(
        &mut self,
        region: NodeId,
        byte_off: u32,
        data: &[u8],
        width: u32,
    ) -> Result<(), AmlError> {
        let r: Region = match &self.ns.nodes[region].obj {
            Obj::Region(r) => r.clone(),
            _ => return Err(AmlError::FieldAccess("not a region")),
        };
        let w = (width.max(1) as usize).min(8);
        let w = if r.space == Space::PciConfig { w.min(4) } else { w };
        for (i, chunk) in data.chunks(w).enumerate() {
            let off = i as u64 * w as u64;
            let at = if r.space == Space::PciConfig {
                // The config-space offset is the region's base plus the field
                // offset; pci_address refuses an offset past the 4 KiB space.
                let total = (r.address as u64)
                    .checked_add(byte_off as u64)
                    .and_then(|a| a.checked_add(off))
                    .ok_or(AmlError::FieldAccess("region address overflow"))?;
                self.pci_address(region, total)
                    .ok_or(AmlError::FieldAccess("no pci device for region"))?
            } else {
                r.address
                    .checked_add(byte_off as u64 + off)
                    .ok_or(AmlError::FieldAccess("region address overflow"))?
            };
            if !self.host.region_write(r.space, at, chunk) {
                return Err(AmlError::FieldAccess("region write failed"));
            }
        }
        Ok(())
    }

    /// The `n` bytes of a buffer/string base starting at `byte_off`.
    fn buffer_bytes(&self, base: NodeId, byte_off: u32, n: usize) -> Result<(Vec<u8>, u64), AmlError> {
        let data: Vec<u8> = match &self.ns.nodes[base].obj {
            Obj::Buffer(b) => b.clone(),
            Obj::String(s) => s.clone(),
            _ => return Err(AmlError::FieldAccess("not a buffer base")),
        };
        // A field never reads more than the largest region the spec allows;
        // a damaged table's window may not make this allocate beyond it.
        let n = n.min(1 << 16);
        let start = byte_off as usize;
        if start >= data.len() {
            return Ok((vec![0u8; n], byte_off as u64));
        }
        let take = (data.len() - start).min(n);
        let mut out = vec![0u8; n];
        out[..take].copy_from_slice(&data[start..start + take]);
        Ok((out, byte_off as u64))
    }

    /// Store `n` bytes into a buffer/string base at `byte_off`, growing it if
    /// needed.
    fn buffer_store(&mut self, base: NodeId, byte_off: u32, data: &[u8]) -> Result<(), AmlError> {
        let start = byte_off as usize;
        let n = data.len();
        match &mut self.ns.nodes[base].obj {
            Obj::Buffer(b) => {
                while b.len() < start + n {
                    b.push(0);
                }
                b[start..start + n].copy_from_slice(data);
                Ok(())
            }
            Obj::String(s) => {
                while s.len() < start + n {
                    s.push(0);
                }
                s[start..start + n].copy_from_slice(data);
                Ok(())
            }
            _ => Err(AmlError::FieldAccess("not a buffer base")),
        }
    }

}

// ---------------------------------------------------------------------------
// Free helpers
// ---------------------------------------------------------------------------

/// The access type from bits 0-3 of a FieldFlags or AccessType byte
/// (20-aml): 0 AnyAcc, 1 ByteAcc, 2 WordAcc, 3 DWordAcc, 4 QWordAcc,
/// 5 BufferAcc, 6+ reserved.
fn access_from_flags(f: u8) -> Access {
    match f {
        0 => Access::Undefined,
        1 => Access::Byte,
        2 => Access::Word,
        3 => Access::DWord,
        4 => Access::QWord,
        // BufferAcc with no declared width: the field's own width applies.
        5 => Access::Buffer { width: 0 },
        _ => Access::Undefined,
    }
}

/// Lexicographic byte comparison (shorter is less when it is a prefix).
fn cmp_bytes(a: &[u8], b: &[u8]) -> i32 {
    let n = a.len().min(b.len());
    for i in 0..n {
        if a[i] != b[i] {
            return if a[i] < b[i] { -1 } else { 1 };
        }
    }
    if a.len() < b.len() { -1 } else if a.len() > b.len() { 1 } else { 0 }
}

/// The byte form of a value for concatenation: strings and buffers as their
/// bytes, integers as little-endian bytes of the interpreter's width.
fn concat_bytes(v: &Value, width: u32) -> Vec<u8> {
    match v {
        Value::String(s) => s.clone(),
        Value::Buffer(b) => b.clone(),
        Value::Integer(i) => integer_to_buffer(*i, width),
        _ => Vec::new(),
    }
}

/// Concat (19.6.36): strings join to a string; everything else (buffers,
/// integers, mixed) joins to a buffer.
fn concat_values(a: &Value, b: &Value, width: u32) -> Value {
    let mut out = concat_bytes(a, width);
    out.extend(concat_bytes(b, width));
    match (a, b) {
        (Value::String(_), Value::String(_)) => Value::String(out),
        _ => Value::Buffer(out),
    }
}

/// The match predicates of the Match operator (19.6.80): 1 MEQ, 2 MLE, 3 MLT,
/// 4 MGE, 5 MGT, 6 MTR (a no-op predicate, always true). 0 is also treated as
/// no constraint.
fn match_cmp(op: u64, elem: &Value, value: &Value) -> bool {
    let c = val_cmp(elem, value);
    match op {
        0 | 6 => true,
        1 => c == 0,
        2 => c <= 0,
        3 => c < 0,
        4 => c >= 0,
        5 => c > 0,
        _ => true,
    }
}

fn val_cmp(a: &Value, b: &Value) -> i32 {
    match (a, b) {
        (Value::Integer(x), Value::Integer(y)) => {
            if x < y { -1 } else if x > y { 1 } else { 0 }
        }
        (Value::String(x), Value::String(y)) => cmp_bytes(x, y),
        (Value::Buffer(x), Value::Buffer(y)) => cmp_bytes(x, y),
        _ => {
            let ai = to_integer(a, 64).unwrap_or(0);
            let bi = to_integer(b, 64).unwrap_or(0);
            if ai < bi { -1 } else if ai > bi { 1 } else { 0 }
        }
    }
}

/// The numeric object-type codes returned by the ObjectType operator
/// (19-asl Table 19.36): 0 Uninitialized, 1 Integer, 2 String, 3 Buffer,
/// 4 Package, 5 Field Unit, 6 Device, 7 Event, 8 Method, 9 Mutex,
/// 10 Operation Region, 11 Power Resource, 12 Reserved, 13 Thermal Zone,
/// 14 Buffer Field, 15 Reserved, 16 Debug Object, 17+ Reserved. Types with
/// no entry in the table (processors, index and bank fields) answer as a
/// field unit or typeless, never as a reserved value.
fn object_type_code(t: ObjectType) -> u64 {
    match t {
        ObjectType::Uninitialized => 0,
        ObjectType::Integer | ObjectType::IntegerConstant => 1,
        ObjectType::String => 2,
        ObjectType::Buffer => 3,
        ObjectType::Package => 4,
        ObjectType::FieldUnit | ObjectType::IndexField | ObjectType::BankField => 5,
        ObjectType::Device => 6,
        ObjectType::Event => 7,
        ObjectType::Method => 8,
        ObjectType::Mutex => 9,
        ObjectType::OperationRegion => 10,
        ObjectType::PowerResource => 11,
        // The table reserves 12: a processor has no code of its own.
        ObjectType::Processor => 0,
        ObjectType::ThermalZone => 13,
        ObjectType::BufferField => 14,
        // 15 is reserved; the debug object is 16.
        ObjectType::Debug => 16,
        ObjectType::ObjectReference => 0,
    }
}

/// Convert a value into the `Obj` it becomes when stored in a name.
fn value_to_obj(v: &Value, width: u32) -> Result<Obj, AmlError> {
    Ok(match v {
        Value::Integer(x) => Obj::Integer(x & mask(width)),
        Value::String(s) => {
            if s.len() > 0x10000 {
                return Err(AmlError::StringTooLarge(s.len()));
            }
            Obj::String(s.clone())
        }
        Value::Buffer(b) => Obj::Buffer(b.clone()),
        Value::Package(p) => Obj::Package(p.clone()),
        Value::Reference(r) => Obj::Ref(r.clone()),
        Value::Uninitialized => Obj::Uninitialized,
    })
}

fn clone_field_kind(k: &FieldKind) -> FieldKind {
    k.clone()
}

/// A printable path for a parsed name.
fn name_path_str(name: &Name, ns: &Namespace) -> String {
    let mut s = String::new();
    if name.absolute {
        s.push('\\');
    }
    for _ in 0..name.parents {
        s.push('^');
    }
    for (i, seg) in name.segs.iter().take(name.segs_len).enumerate() {
        if i > 0 {
            s.push('.');
        }
        s.push_str(string_of(seg));
    }
    let _ = ns;
    s
}

