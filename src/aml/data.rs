//! AML data model: runtime values, namespace objects and the type conversions.
//!
//! Written from ACPI 6.4:
//!   19.3  Data types (Table 19.5), 19.3.5 data-type conversion (Table 19.6),
//!   19.6.8 Store / CopyObject, 19.6.74 Index, 19.6.18 Concatenate,
//!   05-model 5.2 objects, 5.3 namespace, 20.2.2 data objects.
//!
//! Everything here is pure: no I/O, no hardware, only `alloc`. A value is the
//! data a name, argument, local, field or expression carries; an object is
//! what a namespace node holds (a value, or a structural object such as a
//! device, method, region or field).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
#[cfg(test)]
use alloc::vec;

/// A single 32-bit name segment: four ASCII bytes. The first byte is
/// A-Z or `_`; the rest are A-Z, 0-9 or `_` (05-model 5.3).
pub type NameSeg = [u8; 4];

/// Encode a short name (up to four characters) as a four-byte name segment,
/// padding the tail with underscores as an ASL compiler does.
pub fn seg4(s: &str) -> NameSeg {
    let mut seg = [b'_'; 4];
    for (i, c) in s.bytes().take(4).enumerate() {
        seg[i] = c;
    }
    seg
}

/// An index into the namespace arena. Node `0` is the root scope.
pub type NodeId = usize;

pub const ROOT: NodeId = 0;

// ---------------------------------------------------------------------------
// Runtime values
// ---------------------------------------------------------------------------

/// The data a value carries. Integers are held as `u64` and masked to the
/// interpreter's width (32 or 64) by the evaluator; here they are raw.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Integer(u64),
    /// ASCII bytes, stored without the null terminator (added on output).
    String(Vec<u8>),
    Buffer(Vec<u8>),
    Package(Vec<Value>),
    /// A reference produced by RefOf / Index / CondRefOf / DerefOf.
    Reference(Reference),
    /// A name that exists but holds no value yet: locals and unused arguments
    /// at method entry, and package elements that were never written.
    Uninitialized,
}

impl Value {
    /// The object type of this value, mirroring Table 19.5.
    pub fn object_type(&self) -> ObjectType {
        match self {
            Value::Integer(_) => ObjectType::Integer,
            Value::String(_) => ObjectType::String,
            Value::Buffer(_) => ObjectType::Buffer,
            Value::Package(_) => ObjectType::Package,
            Value::Reference(_) => ObjectType::ObjectReference,
            Value::Uninitialized => ObjectType::Uninitialized,
        }
    }
}

/// A reference to an object, as produced by the reference operators.
///
/// Targets are held by node id (not by copied value) so that a write through
/// the reference reaches the real object: a `Named` reference addresses a
/// named object; `PackageElement` and `BufferElement` address an element of a
/// named package, buffer or string.
#[derive(Clone, Debug, PartialEq)]
pub enum Reference {
    /// RefOf of a named object: points at the object itself.
    Named(NodeId),
    /// Index into a package (named, scratch or local-backed): element `index`.
    Package(NodeId, u64),
    /// Index into a buffer (named or scratch): byte `index`.
    Buffer(NodeId, u64),
    /// Index into a package held in a local/argument slot: element `index`.
    SlotPackage(usize, u64),
    /// Index into a buffer held in a local/argument slot: byte `index`.
    SlotBuffer(usize, u64),
}

// ---------------------------------------------------------------------------
// The object type an object or value has
// ---------------------------------------------------------------------------

/// The object type a namespace object or value has (Table 19.5 / 19.6 and the
/// ObjectType keywords). Used by `ObjectType` and by the conversion rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectType {
    Uninitialized,
    Integer,
    /// A 32-bit integer constant (Zero, One, Ones); storing to it is a no-op.
    IntegerConstant,
    String,
    Buffer,
    BufferField,
    IndexField,
    BankField,
    Package,
    ObjectReference,
    Debug,
    Device,
    Event,
    FieldUnit,
    Method,
    Mutex,
    OperationRegion,
    PowerResource,
    Processor,
    ThermalZone,
}

// ---------------------------------------------------------------------------
// Namespace objects
// ---------------------------------------------------------------------------

/// What a namespace node holds. Scopes (Scope/Device/Processor/ThermalZone/
/// PowerResource) own child nodes; data objects (Integer/String/Buffer/
/// Package/Ref) are rewritten by Store; the rest are fixed-type objects.
#[derive(Clone, Debug)]
pub enum Obj {
    // Scope-like objects; their children live below this node in the arena.
    Scope,
    Device,
    Processor { id: u32, pblk_addr: u32, pblk_len: u8 },
    ThermalZone,
    PowerResource { level: u8, order: u16 },

    // Structural, fixed-type objects.
    Method(Method),
    Mutex { sync_level: u8 },
    /// An event and the signals nobody has waited for yet (19.6.123).
    Event { signals: u64 },
    Region(Region),
    Field(Field),
    External,

    // Data objects: the value a name carries, rewritable by Store.
    Integer(u64),
    String(Vec<u8>),
    Buffer(Vec<u8>),
    Package(Vec<Value>),
    /// A reference stored in a name (a `Store (RefOf (X), Y)` result).
    Ref(Reference),

    // A name that has been created but not given a value.
    Uninitialized,
}

impl Obj {
    /// The object type of this object (for the `ObjectType` operator).
    /// A plain scope has no type of its own: the spec assigns no type code
    /// to it (19.6.96), so it answers as typeless, like Uninitialized.
    pub fn object_type(&self) -> ObjectType {
        match self {
            Obj::Scope => ObjectType::Uninitialized,
            Obj::Device => ObjectType::Device,
            Obj::Processor { .. } => ObjectType::Processor,
            Obj::ThermalZone => ObjectType::ThermalZone,
            Obj::PowerResource { .. } => ObjectType::PowerResource,
            Obj::Method(_) => ObjectType::Method,
            Obj::Mutex { .. } => ObjectType::Mutex,
            Obj::Event { .. } => ObjectType::Event,
            Obj::Region(_) => ObjectType::OperationRegion,
            // A field is a Field Unit; a field created into a buffer is a
            // Buffer Field (19-asl 19.6.63, Table 19.5).
            Obj::Field(f) => match f.kind {
                FieldKind::Buffer(_) => ObjectType::BufferField,
                _ => ObjectType::FieldUnit,
            },
            Obj::External => ObjectType::Uninitialized,
            Obj::Integer(_) => ObjectType::Integer,
            Obj::String(_) => ObjectType::String,
            Obj::Buffer(_) => ObjectType::Buffer,
            Obj::Package(_) => ObjectType::Package,
            Obj::Ref(_) => ObjectType::ObjectReference,
            Obj::Uninitialized => ObjectType::Uninitialized,
        }
    }

    /// Whether this object can hold a data value rewritten by Store.
    pub fn is_data(&self) -> bool {
        matches!(
            self,
            Obj::Integer(_) | Obj::String(_) | Obj::Buffer(_) | Obj::Package(_) | Obj::Ref(_) | Obj::Uninitialized
        )
    }

    /// The object type a value stored into this object must be converted to.
    /// Returns the conversion target for an implicit result conversion, or
    /// `None` when no fixed type is declared (locals, arguments, Uninitialized)
    /// and the value is stored as-is. `width` is the interpreter's integer
    /// width in bits: it decides whether a field is an integer or a buffer.
    pub fn store_target(&self, width: u32) -> Option<ConvertTarget> {
        match self {
            Obj::Integer(_) => Some(ConvertTarget::Integer),
            Obj::String(_) => Some(ConvertTarget::String),
            Obj::Buffer(_) => Some(ConvertTarget::Buffer),
            Obj::Package(_) => Some(ConvertTarget::Package),
            Obj::Ref(_) => Some(ConvertTarget::Reference),
            Obj::Field(f) => Some(f.store_target(width)),
            // Locals, arguments, Uninitialized, and structural objects store
            // with no conversion (or are not Store targets at all).
            _ => None,
        }
    }
}

/// The object type a conversion must produce.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConvertTarget {
    Integer,
    String,
    Buffer,
    Package,
    Reference,
}

/// A control method: its declared arity, serialization rule and the raw AML
/// term list that is executed, lazily, each time the method is invoked.
#[derive(Clone, Debug)]
pub struct Method {
    /// Number of arguments, 0-7.
    pub num_args: u8,
    /// The Serialize rule: when set, the method takes an implicit mutex.
    pub serialized: bool,
    /// The synchronization level, 0-15 (from the method flags).
    pub sync_level: u8,
    /// The raw term list, from the byte after the method flags to the end of
    /// the method's PkgLength. Executed on invocation.
    pub body: Vec<u8>,
    /// The offset of the method's opcode in its table, for error reporting.
    pub offset: usize,
}

/// An operation region: a named window of an address space (05-model
/// 5.5.2.4.1). `space` is the region-space identifier; `address` and
/// `length` are the values of the region's Offset and Length terms, evaluated
/// at load time.
#[derive(Clone, Debug)]
pub struct Region {
    pub space: Space,
    pub address: u64,
    pub length: u32,
}

/// The address spaces an operation region may cover, under the numbers the
/// table gives them (20-aml 20.2.5.2, RegionSpace). The numbers the
/// specification does not assign stay apart from the ones it does: a region
/// over an unknown space is refused when it is read, never taken for memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Space {
    SystemMemory = 0,
    SystemIO = 1,
    PciConfig = 2,
    EmbeddedControl = 3,
    Smbus = 4,
    Cmos = 5,
    PciBarTarget = 6,
    Ipmi = 7,
    GeneralPurposeIo = 8,
    GenericSerialBus = 9,
    Pcc = 0x0A,
    Oem = 0x80,
    Unknown = 0xFF,
}

impl Space {
    /// The space a region's number names. 0x80 and above are the maker's own.
    pub fn from_id(id: u8) -> Space {
        match id {
            0 => Space::SystemMemory,
            1 => Space::SystemIO,
            2 => Space::PciConfig,
            3 => Space::EmbeddedControl,
            4 => Space::Smbus,
            5 => Space::Cmos,
            6 => Space::PciBarTarget,
            7 => Space::Ipmi,
            8 => Space::GeneralPurposeIo,
            9 => Space::GenericSerialBus,
            0x0A => Space::Pcc,
            0x80..=0xFF => Space::Oem,
            _ => Space::Unknown,
        }
    }
}

/// The access-width and lock/update rules of a field (19.6.27 Field).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// AnyAcc: the reader chooses (see `Field::access_width`).
    Undefined,
    Byte,
    Word,
    DWord,
    QWord,
    /// BufferAcc: the field is accessed as a buffer. `width` is the number of
    /// bytes per access from the field's AccessField attribute (0 when the
    /// table declared none, in which case the field's own width is used).
    Buffer { width: u32 },
}

impl Access {
    /// The byte width this access implies (0 when undefined or untyped).
    pub fn width(self) -> u32 {
        match self {
            Access::Byte => 1,
            Access::Word => 2,
            Access::DWord => 4,
            Access::QWord => 8,
            Access::Buffer { width } => width,
            Access::Undefined => 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lock {
    None,
    NoLock,
    OneLock,
    TwoLock,
    OneOneLock,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Update {
    /// Bits outside the field's access width are left unchanged (default).
    Preserve,
    /// Bits outside the field's access width are set to 1.
    Ones,
    /// Bits outside the field's access width are cleared to 0.
    Zeros,
}

/// A field: a bit-aligned window over an operation region, index field, bank
/// field or buffer, with its access, lock and update rules.
#[derive(Clone, Debug)]
pub struct Field {
    pub kind: FieldKind,
    /// The offset of the field within its base, in bits.
    pub bit_offset: u32,
    /// The length of the field in bits.
    pub bit_len: u32,
    pub access: Access,
    pub lock: Lock,
    pub update: Update,
    /// For a bank field: the bank value written to the bank-select register
    /// before each access. Zero for all other kinds.
    pub select_value: u64,
}

/// What a field is declared over (19.6.27/19.6.44/19.6.8/19.6.35-38).
#[derive(Clone, Debug)]
pub enum FieldKind {
    /// `Field (region, ...)`: over an operation region node.
    Region(NodeId),
    /// `IndexField (index, data, ...)`: an index/data register pair. The field
    /// is read from the `data` field after writing the field's byte offset to
    /// the `index` field.
    Index { index: NodeId, data: NodeId },
    /// `BankField (region, bank, bankvalue, ...)`: over a region node, the
    /// bank written to the `bank` select field before each access.
    Bank { bank: NodeId, region: NodeId },
    /// `Create*Field (buffer, ...)`: over a named buffer node.
    Buffer(NodeId),
}

impl Field {
    /// The conversion target of a value stored into this field (Table 19.7):
    /// a field wider than the interpreter's integer, or one declared
    /// BufferAcc, is a buffer; everything else is an integer.
    pub fn store_target(&self, width: u32) -> ConvertTarget {
        match self.access {
            Access::Buffer { .. } => ConvertTarget::Buffer,
            _ => {
                if self.bit_len > width {
                    ConvertTarget::Buffer
                } else {
                    ConvertTarget::Integer
                }
            }
        }
    }

    /// The width of one access in bytes: the declared one, or for a field
    /// that leaves it open (AnyAcc, or a BufferAcc with no declared width)
    /// the field's own width when it is a whole, aligned unit, and single
    /// bytes when it is not.
    pub fn access_width(&self) -> u32 {
        match self.access {
            Access::Undefined | Access::Buffer { width: 0 } => match self.bit_len {
                16 | 32 | 64 if self.bit_offset % self.bit_len == 0 => self.bit_len / 8,
                _ => 1,
            },
            a => a.width(),
        }
    }
}

// ---------------------------------------------------------------------------
// Conversions (Table 19.6)
// ---------------------------------------------------------------------------
//
// `width` is the interpreter's integer width in bits (32 or 64). Conversions
// that are impossible return `None`, which the caller turns into a fatal
// error; storing any value into an Integer Constant is a no-op, never an
// error (Table 19.6).

/// Convert a value to an integer (Table 19.7). An integer passes through
/// (masked). A string is a hexadecimal constant, most-significant digit
/// first, ending at the first non-hex character, end-of-string, or when the
/// size of the integer is reached (8 characters for 32-bit integers, 16 for
/// 64-bit); a `0x` prefix is not allowed; converting a zero-length string is
/// not allowed. A buffer is read little-endian, least-significant byte
/// first, up to the size of the integer (4 bytes for 32-bit, 8 for 64-bit);
/// a zero-length buffer is not allowed. Anything else is impossible.
pub fn to_integer(v: &Value, width: u32) -> Option<u64> {
    let m = mask(width);
    match v {
        Value::Integer(x) => Some(x & m),
        Value::String(s) => {
            if s.is_empty() {
                None
            } else {
                Some(string_to_integer(s, (width / 4) as usize) & m)
            }
        }
        Value::Buffer(b) => buffer_to_integer(b, (width / 8) as usize).map(|x| x & m),
        Value::Package(_) => None,
        Value::Reference(_) => None,
        Value::Uninitialized => None,
    }
}

/// Convert a value to a string (Table 19.7). An integer becomes a string of
/// hexadecimal ASCII characters: 8 characters for 32-bit integers, 16 for
/// 64-bit, zero-padded on the left. A buffer becomes a string of
/// two-character hexadecimal numbers, each separated by a space (a
/// zero-length buffer becomes a zero-length string). A string passes
/// through unchanged.
pub fn to_string(v: &Value, width: u32) -> Option<Vec<u8>> {
    match v {
        Value::Integer(x) => {
            let n = (width / 4) as usize;
            Some(format!("{:0width$X}", x, width = n).into_bytes())
        }
        Value::String(s) => Some(s.clone()),
        Value::Buffer(b) => Some(hex_pairs(b)),
        _ => None,
    }
}

/// A buffer as a string of two-character hex numbers separated by spaces
/// (Table 19.7, buffer to string).
pub fn hex_pairs(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len() * 3);
    for (i, &byte) in b.iter().enumerate() {
        if i > 0 {
            out.push(b' ');
        }
        out.extend_from_slice(format!("{:02X}", byte).as_bytes());
    }
    out
}

/// Convert a value to a buffer (Table 19.7). An integer becomes
/// little-endian bytes of the integer width (4 for 32-bit, 8 for 64-bit).
/// A string is copied byte for byte, including the null terminator; a null
/// (zero-length) string becomes a zero-length buffer. A buffer passes
/// through unchanged.
pub fn to_buffer(v: &Value, width: u32) -> Option<Vec<u8>> {
    match v {
        Value::Integer(x) => Some(integer_to_buffer(*x, width)),
        Value::String(s) => {
            let mut out = s.clone();
            if !s.is_empty() {
                out.push(0);
            }
            Some(out)
        }
        Value::Buffer(b) => Some(b.clone()),
        _ => None,
    }
}

/// The implicit result conversion for a Store: convert the source value into
/// the object type of the target, per Table 19.6. Returns the converted value.
pub fn implicit_result(src: &Value, target: ConvertTarget, width: u32) -> Option<Value> {
    match target {
        ConvertTarget::Integer => to_integer(src, width).map(Value::Integer),
        ConvertTarget::String => to_string(src, width).map(Value::String),
        ConvertTarget::Buffer => to_buffer(src, width).map(Value::Buffer),
        ConvertTarget::Package => match src {
            Value::Package(p) => Some(Value::Package(p.clone())),
            _ => None,
        },
        ConvertTarget::Reference => match src {
            Value::Reference(r) => Some(Value::Reference(r.clone())),
            _ => None,
        },
    }
}

/// The implicit String to Integer conversion (Table 19.7): the string is a
/// hexadecimal constant, read most-significant digit first, ending at the
/// first non-hex character, end-of-string, or when the size of the integer
/// is reached (`max_digits`: 8 for 32-bit integers, 16 for 64-bit). A `0x`
/// prefix is not allowed (the 'x' simply ends the parse).
pub fn string_to_integer(s: &[u8], max_digits: usize) -> u64 {
    let mut v = 0u64;
    for &c in s.iter().take(max_digits) {
        match hex_digit(c) {
            Some(d) => v = v.wrapping_mul(16).wrapping_add(d),
            None => break,
        }
    }
    v
}

/// `ToInteger` (19.6.139): a string is a decimal constant, or a hexadecimal
/// one when prefixed by `0x`. Unlike the implicit rule above, a `0x` prefix
/// is what makes it hex.
pub fn string_to_integer_decimal(s: &[u8]) -> u64 {
    if s.len() >= 2 && s[0] == b'0' && (s[1] == b'x' || s[1] == b'X') {
        let mut v = 0u64;
        for &c in &s[2..] {
            match hex_digit(c) {
                Some(d) => v = v.wrapping_mul(16).wrapping_add(d),
                None => break,
            }
        }
        return v;
    }
    let mut v = 0u64;
    for &c in s {
        if c < b'0' || c > b'9' {
            break;
        }
        v = v.wrapping_mul(10).wrapping_add((c - b'0') as u64);
    }
    v
}

fn hex_digit(c: u8) -> Option<u64> {
    match c {
        b'0'..=b'9' => Some((c - b'0') as u64),
        b'a'..=b'f' => Some((c - b'a') as u64 + 10),
        b'A'..=b'F' => Some((c - b'A') as u64 + 10),
        _ => None,
    }
}

/// Read a buffer as a little-endian integer over its first `max_bytes`
/// bytes (Table 19.7: up to the size of an integer). A zero-length buffer
/// converts to nothing.
pub fn buffer_to_integer(b: &[u8], max_bytes: usize) -> Option<u64> {
    if b.is_empty() {
        return None;
    }
    let mut v = 0u64;
    let mut i = 0usize;
    while i < b.len() && i < max_bytes && i < 8 {
        v |= (b[i] as u64) << (8 * i);
        i += 1;
    }
    Some(v)
}

/// Write an integer as little-endian bytes of the given width (4 for 32-bit,
/// 8 for 64-bit).
pub fn integer_to_buffer(x: u64, width: u32) -> Vec<u8> {
    let n = (width / 8) as usize;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        out.push((x >> (8 * i)) as u8);
    }
    out
}

/// Mask an integer to the interpreter's width: the low 32 bits when the width
/// is 32, all 64 when it is 64.
pub fn mask(width: u32) -> u64 {
    if width <= 32 {
        0xFFFF_FFFF
    } else {
        u64::MAX
    }
}

/// Format a value for `acpi eval` output: integers in decimal, strings as
/// their text, buffers in hex, packages recursively.
pub fn format_value(v: &Value, out: &mut String) {
    match v {
        Value::Integer(x) => out.push_str(&format!("{}", x)),
        Value::String(s) => {
            for &c in s {
                out.push(c as char);
            }
        }
        Value::Buffer(b) => {
            out.push('[');
            for (i, &byte) in b.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&format!("{}", byte));
            }
            out.push(']');
        }
        Value::Package(p) => {
            out.push('{');
            for (i, e) in p.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                format_value(e, out);
            }
            out.push('}');
        }
        Value::Reference(_) => out.push_str("<ref>"),
        Value::Uninitialized => out.push_str("<uninitialized>"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_width_mask() {
        assert_eq!(mask(32), 0xFFFF_FFFF);
        assert_eq!(mask(64), u64::MAX);
        assert_eq!(to_integer(&Value::Integer(1), 32), Some(1));
        assert_eq!(to_integer(&Value::Integer(1), 64), Some(1));
    }

    #[test]
    fn string_integer_roundtrip() {
        // 19.6: a string is read as a hexadecimal constant, stopping at the
        // first non-hex character or when the integer's size is reached;
        // a "0x" prefix is not allowed (the 'x' stops the parse, leaving
        // the leading zero).
        assert_eq!(string_to_integer(b"5678", 16), 0x5678);
        assert_eq!(string_to_integer(b"0x10", 16), 0); // '0' then stops at 'x'
        assert_eq!(string_to_integer(b"0X10", 16), 0);
        assert_eq!(string_to_integer(b"12ab", 16), 0x12ab);
        // 32-bit integers stop at eight hex characters, 64-bit at sixteen
        // (Table 19.7).
        assert_eq!(string_to_integer(b"FFFFFFFFFFFFFFFF", 8), 0xFFFF_FFFF);
        assert_eq!(string_to_integer(b"FFFFFFFFFFFFFFFF", 16), 0xFFFF_FFFF_FFFF_FFFF);
        assert_eq!(string_to_integer(b"0123456789AB", 8), 0x0123_4567);
        assert_eq!(string_to_integer(b"", 16), 0);
    }

    #[test]
    fn buffer_integer_little_endian() {
        assert_eq!(buffer_to_integer(&[0x12, 0x34, 0x56, 0x78], 8), Some(0x7856_3412));
        // 32-bit integers take only the first four bytes (Table 19.7).
        assert_eq!(buffer_to_integer(&[0x12, 0x34, 0x56, 0x78, 0xAA], 4), Some(0x7856_3412));
        // A zero-length buffer converts to nothing (Table 19.7).
        assert_eq!(buffer_to_integer(&[], 8), None);
        assert_eq!(integer_to_buffer(0x1234, 32), vec![0x34, 0x12, 0, 0]);
    }

    #[test]
    fn implicit_string_form_of_table_19_7() {
        // An integer to a string: hex ASCII, zero-padded to the integer size.
        assert_eq!(to_string(&Value::Integer(0x5678), 32), Some(b"00005678".to_vec()));
        assert_eq!(to_string(&Value::Integer(0x5678), 64), Some(b"0000000000005678".to_vec()));
        // A buffer to a string: two-character hex numbers, space separated.
        assert_eq!(to_string(&Value::Buffer(vec![0x0A, 0xBB]), 64), Some(b"0A BB".to_vec()));
        assert_eq!(to_string(&Value::Buffer(vec![]), 64), Some(b"".to_vec()));
        // A string to a buffer: byte for byte, including the null terminator.
        assert_eq!(to_buffer(&Value::String(b"AB".to_vec()), 64), Some(vec![b'A', b'B', 0]));
        assert_eq!(to_buffer(&Value::String(b"".to_vec()), 64), Some(vec![]));
        // A zero-length string to an integer is not allowed (Table 19.7).
        assert_eq!(to_integer(&Value::String(b"".to_vec()), 64), None);
        // A zero-length buffer to an integer is not allowed (Table 19.7).
        assert_eq!(to_integer(&Value::Buffer(vec![]), 64), None);
    }
}
