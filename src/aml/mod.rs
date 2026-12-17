//! A small, safe AML interpreter for the Wyse 5070 ACPI interpreter.
//!
//! Written from the ACPI 6.4 specification, chapters 19 (ASL semantics) and
//! 20 (AML encoding), plus 05-model 5.3 (the namespace) and 5.5.2 (control
//! methods). The only inputs are the raw bytes of the DSDT/SSDT tables, read
//! through the `Host` seam; the only outputs are integer/string values, field
//! reads, and method return values. No code from any other ACPI implementation
//! was consulted.
//!
//! This module is pure `no_std` + `alloc`. The `Host` trait is the only seam
//! to the outside: it provides operation-region byte access (read/write for
//! System Memory and System IO), and it is implemented by the kernel (identity
//! map / port I/O) in the shell and by a synthetic buffer in the host tests.
//!
//! Safety: every length, offset, PkgLength boundary, name resolution, iteration
//! and nesting is bounds-checked. A malformed table produces an `AmlError`,
//! never a panic or an out-of-bounds read. The limits in `Limits` cap the
//! method call stack, the total number of While iterations per invocation, the
//! number of objects in the namespace, the nesting depth, string/buffer sizes,
//! and the total bytes of all living objects, so a pathological or malicious
//! table cannot exhaust the machine.

mod data;
mod exec;
mod ns;
#[cfg(all(feature = "wyse", target_arch = "x86_64"))]
mod host;

#[cfg(all(feature = "wyse", target_arch = "x86_64"))]
pub use host::KernelHost;

pub use data::{format_value, NameSeg, NodeId, Obj, Space, Value, ROOT};
pub use ns::{string_of, Namespace};

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

/// The single seam to the outside world: access to operation-region bytes.
/// The kernel implements it (identity-mapped System Memory, port I/O for
/// System IO, a refusal for the other spaces); the host tests implement it
/// over a synthetic buffer. No other path reaches hardware, so the
/// interpreter can be kept pure and safe.
pub trait Host {
    /// Read `out.len()` bytes of the region at `addr` into `out`. Returns
    /// `true` on success.
    fn region_read(&mut self, space: Space, addr: u64, out: &mut [u8]) -> bool;
    /// Write `data` to the region at `addr`. Returns `true` on success.
    fn region_write(&mut self, space: Space, addr: u64, data: &[u8]) -> bool;
    /// How many region writes this host has refused so far. Defaults to zero;
    /// a host that counts its refusals overrides it.
    fn write_count(&self) -> u64 {
        0
    }
    /// How many region reads this host has refused so far. Defaults to zero.
    fn read_count(&self) -> u64 {
        0
    }
    /// The clock of the Timer operator, in nanoseconds; it never goes back.
    fn timer_ns(&self) -> u64 {
        0
    }
    /// Wait for at most 255 microseconds without giving the processor up. False when it was not done.
    fn stall_us(&mut self, _us: u64) -> bool {
        false
    }
    /// Wait for so many milliseconds. False when it was not done: the method then ends with an error.
    fn sleep_ms(&mut self, _ms: u64) -> bool {
        false
    }
}

/// A host with no hardware: every region access fails. Used by the pure host
/// tests and as the default, so that a method that touches a region reports a
/// clean fatal error instead of doing anything unsafe.
pub struct NoHost;
impl Host for NoHost {
    fn region_read(&mut self, _space: Space, _addr: u64, _out: &mut [u8]) -> bool {
        false
    }
    fn region_write(&mut self, _space: Space, _addr: u64, _data: &[u8]) -> bool {
        false
    }
    fn write_count(&self) -> u64 {
        0
    }
}

/// The safety limits. Defaults are chosen so a normal desktop DSDT (a few
/// hundred objects, a method nesting of a few levels, a while loop of a few
/// hundred iterations) runs comfortably, while a pathological table is stopped
/// before it can exhaust the machine.
pub struct Limits {
    /// Maximum method call-stack depth (nested method invocations).
    pub method_depth: usize,
    /// Maximum total number of While-loop iterations across one top-level
    /// invocation (the "iteration bound" from the task).
    pub max_iterations: u64,
    /// The longest one top-level invocation may stall: it holds its core meanwhile.
    pub max_stall_us: u64,
    /// Maximum number of objects in the namespace arena (the "object count
    /// cap" from the task).
    pub max_objects: usize,
    /// Maximum namespace nesting depth (scopes within scopes).
    pub max_ns_depth: usize,
    /// Maximum length of a single string or buffer in bytes.
    pub max_string_bytes: usize,
    /// Maximum number of elements in a single package.
    pub max_package_elems: usize,
    /// Maximum total bytes held by all living objects at once: the payload of
    /// every string, buffer, package, method body and arena slot, counted
    /// while the objects are alive. A loop that keeps making bigger objects
    /// (a While that concatenates onto itself, a loop that indexes an
    /// ephemeral package into fresh scratch nodes) is stopped here, before it
    /// can exhaust the machine. One megabyte is plenty for a real machine's
    /// tables and leaves no room for a runaway.
    pub max_object_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            method_depth: 32,
            max_iterations: 1_000_000,
            max_stall_us: 1_000,
            max_objects: 65_536,
            max_ns_depth: 64,
            max_string_bytes: 1_024,
            max_package_elems: 1_024,
            max_object_bytes: 1 << 20,
        }
    }
}

/// An interpreter error: a clean, reportable failure, never a panic.
#[derive(Clone, Debug)]
pub enum AmlError {
    /// The table or a sub-structure ran out of bytes at offset `0`.
    Truncated(usize),
    /// A PkgLength claimed a region past the end of its container or table.
    BadPkgLength(usize),
    /// An unknown or invalid opcode at offset `0`.
    BadOpcode(usize, u8),
    /// A name could not be resolved (path shown).
    NameNotFound(String),
    /// A fatal error (the ACPI `Fatal` operator) was reached: the ACPI error
    /// number and the detail value.
    Fatal(u32, u32),
    /// The method call stack exceeded the depth limit.
    MethodDepth(usize),
    /// The total number of While iterations exceeded the bound.
    Iterations(u64),
    /// The namespace object count exceeded the cap.
    TooManyObjects,
    /// The namespace nesting depth exceeded the limit.
    NamespaceDepth(usize),
    /// A string or buffer exceeded the size limit.
    StringTooLarge(usize),
    /// The total bytes of all living objects exceeded the memory budget.
    MemoryBudget(usize),
    /// A package exceeded the element limit.
    PackageTooLarge(usize),
    /// A field or region access failed (the region is not readable here).
    FieldAccess(&'static str),
    /// A type conversion that Table 19.6 marks impossible.
    BadConversion,
    /// The method asks for a wait (in microseconds) that cannot be made here.
    MustWait(u64),
    /// Division by zero (Divide operator).
    DivideByZero,
    /// A method was invoked with the wrong number of arguments.
    BadArgCount(usize, usize),
    /// A general, message-only failure (used for a few structural cases).
    Other(String),
}

impl AmlError {
    /// A one-line human description of this error.
    pub fn describe(&self) -> String {
        match self {
            AmlError::Truncated(off) => alloc::format!("table truncated at byte {:#x}", off),
            AmlError::BadPkgLength(off) => alloc::format!(
                "invalid package length at byte {:#x} (out of bounds)",
                off
            ),
            AmlError::BadOpcode(off, op) => {
                alloc::format!("unknown opcode {:#04x} at byte {:#x}", op, off)
            }
            AmlError::NameNotFound(p) => alloc::format!("name not found: {}", p),
            AmlError::Fatal(n, d) => {
                alloc::format!(
                    "ACPI fatal {} ({}), detail {:#x}",
                    fatal_name(*n),
                    fatal_class(*n),
                    d
                )
            }
            AmlError::MethodDepth(d) => alloc::format!(
                "method call depth {} exceeds the limit",
                d
            ),
            AmlError::Iterations(n) => alloc::format!(
                "while loop exceeded {} iterations",
                n
            ),
            AmlError::TooManyObjects => "namespace object cap exceeded".into(),
            AmlError::NamespaceDepth(d) => alloc::format!("namespace depth {} exceeds the limit", d),
            AmlError::StringTooLarge(n) => alloc::format!("string/buffer of {} bytes exceeds the limit", n),
            AmlError::MemoryBudget(n) => alloc::format!(
                "object memory budget of {} bytes exceeded",
                n
            ),
            AmlError::PackageTooLarge(n) => alloc::format!("package of {} elements exceeds the limit", n),
            AmlError::FieldAccess(w) => alloc::format!("field access failed: {}", w),
            AmlError::BadConversion => "impossible type conversion".into(),
            AmlError::MustWait(us) => alloc::format!("it has to wait for {us} microseconds, which is not possible here"),
            AmlError::DivideByZero => "division by zero".into(),
            AmlError::BadArgCount(got, want) => alloc::format!(
                "wrong argument count: got {}, method takes {}",
                got, want
            ),
            AmlError::Other(m) => m.clone(),
        }
    }
}

fn fatal_class(n: u32) -> &'static str {
    match n {
        0 | 1 | 2 => "hardware",
        3 | 4 | 5 => "system",
        _ => "firmware",
    }
}

fn fatal_name(n: u32) -> &'static str {
    match n {
        0 => "hardware error",
        1 => "reserved",
        2 => "reserved",
        3 => "reserved",
        4 => "invalid hardware access",
        5 => "unsuccessful control-method execution",
        _ => "out of range",
    }
}

/// A control-method invocation frame: its scope, its seven arguments and eight
/// locals, and the named objects created during this invocation (which are
/// destroyed when the method returns, 05-model 5.5.2.4.2).
/// A fresh array of fifteen unset slots (args 0-6, locals 7-14). Written out
/// explicitly because `Value` is not `Copy`, so `[None; 15]` is not allowed.
fn empty_slots() -> [Option<Value>; 15] {
    [
        None, None, None, None, None, None,
        None, None, None, None, None, None,
        None, None, None,
    ]
}

struct Frame {
    scope: NodeId,
    values: [Option<Value>; 15],
    created: Vec<NodeId>,
    /// When true (a real method), `created` is destroyed on return; when false
    /// (load), created objects are permanent static objects.
    dynamic: bool,
}

impl Frame {
    fn new(scope: NodeId, dynamic: bool) -> Self {
        Frame {
            scope,
            values: empty_slots(),
            created: Vec::new(),
            dynamic,
        }
    }

}
/// The AML interpreter: a namespace, a host, the safety limits and the method
/// call stack.
pub struct Interpreter {
    pub ns: Namespace,
    pub host: Box<dyn Host>,
    pub width: u32,
    pub limits: Limits,
    stack: Vec<Frame>,
    /// The total number of While iterations made by the current top-level
    /// invocation (reset on each top-level call).
    iter_count: u64,
    /// The current iteration budget for the top-level invocation.
    iter_budget: u64,
    /// The microseconds it has stalled, against `Limits::max_stall_us`.
    stalled_us: u64,
    /// The current recursion depth: the number of open term-list and
    /// expression evaluation contexts. One counter for both, so a nested
    /// method, a nested scope and a nested expression all share the budget.
    /// Kept far below the thread-stack overflow point, so a pathological table
    /// reports an error instead of stopping the machine.
    depth: usize,
    /// When set, stores are measured but not made: used to find a While body's
    /// start without the predicate's side effects (a decrement pred must not
    /// be applied before the loop runs).
    dry_run: bool,
    /// Errors collected during a robust load (offset, reason), for the
    /// `acpi` command to report (item 28).
    pub(crate) load_errors: Vec<(usize, AmlError)>,
    /// Counter for scratch nodes created to hold an ephemeral package or
    /// buffer that an `Index` reference must address (item 15).
    scratch_next: u32,
    /// The current bytes held by all living objects (the memory budget
    /// counter, `Limits::max_object_bytes`): charged when an object enters
    /// live storage, uncharged when it leaves it.
    obj_bytes: usize,
}

impl Interpreter {
    /// The current bytes held by all living objects (the memory-budget
    /// counter). A loaded table's footprint as seen by the budget.
    pub fn object_bytes(&self) -> usize {
        self.obj_bytes
    }
}

/// The cap on the recursion depth: how many nested term-list and expression
/// contexts may be open at once. Chosen well under the overflow point of the
/// stack the `acpi` command runs on (measured: one level of nested method
/// evaluation costs a few kilobytes, and the command's stack is in the
/// hundreds of kilobytes; a depth of 96 leaves far more than half free).
const DEPTH_LIMIT: usize = 48;

impl Interpreter {
    /// Create an interpreter with the given integer width (32 or 64) and
    /// limits. `host` is moved into the interpreter and used for region
    /// access.
    pub fn new(host: Box<dyn Host>, width: u32, limits: Limits) -> Self {
        Interpreter {
            ns: Namespace::new(limits.max_objects),
            host,
            width,
            limits,
            stack: Vec::new(),
            iter_count: 0,
            iter_budget: 0,
            depth: 0,
            dry_run: false,
            load_errors: Vec::new(),
            scratch_next: 0,
            obj_bytes: 0,
            stalled_us: 0,
        }
    }

    /// Charge `n` bytes against the object memory budget, returning an error
    /// when the living total would pass it. The counter only ever rises on a
    /// charge and falls on the matching uncharge, so a table can never hold
    /// more than the budget of live object bytes, and never panics on it.
    fn charge(&mut self, n: usize) -> Result<(), AmlError> {
        let t = self
            .obj_bytes
            .checked_add(n)
            .ok_or_else(|| AmlError::MemoryBudget(self.limits.max_object_bytes))?;
        if t > self.limits.max_object_bytes {
            return Err(AmlError::MemoryBudget(self.limits.max_object_bytes));
        }
        self.obj_bytes = t;
        Ok(())
    }

    /// Give back `n` bytes of object memory (saturating: an over-release
    /// cannot make the counter negative).
    fn uncharge(&mut self, n: usize) {
        self.obj_bytes = self.obj_bytes.saturating_sub(n);
    }

    /// The integer width in bits (32 or 64).
    pub fn width(&self) -> u32 {
        self.width
    }

    /// The current scope: the top method's scope, or the root during load.
    fn scope(&self) -> NodeId {
        self.stack.last().map(|f| f.scope).unwrap_or(ROOT)
    }

    /// What one call from outside may use up. A call from inside a method goes on with the rest of its caller's.
    pub(super) fn fresh_budget(&mut self) {
        if self.stack.is_empty() {
            self.iter_count = 0;
            self.iter_budget = self.limits.max_iterations;
            self.stalled_us = 0;
            self.depth = 0;
        }
    }

    /// Push a frame, returning an error if the method depth limit is hit.
    fn push_frame(&mut self, scope: NodeId, dynamic: bool) -> Result<(), AmlError> {
        if dynamic && self.stack.len() >= self.limits.method_depth {
            return Err(AmlError::MethodDepth(self.limits.method_depth));
        }
        self.stack.push(Frame::new(scope, dynamic));
        Ok(())
    }

    /// Pop the current frame, destroying any named objects it created (when
    /// it is a dynamic method frame) and giving back the bytes the frame's
    /// slot values held in the object memory budget.
    fn pop_frame(&mut self) {
        if let Some(f) = self.stack.pop() {
            if f.dynamic {
                for id in &f.created {
                    self.destroy_node(*id);
                }
            }
            for v in f.values.iter().flatten() {
                self.uncharge(exec::value_bytes(v));
            }
        }
    }

    /// Destroy a node created by a method: give its bytes back to the object
    /// memory budget, clear its value and remove it from its parent's
    /// children, so the name no longer resolves.
    fn destroy_node(&mut self, id: NodeId) {
        let parent = self.ns.nodes.get(id).map(|n| n.parent);
        if let Some(p) = parent {
            if let Some(slot) = self.ns.nodes[p].children.iter().position(|&c| c == id) {
                self.ns.nodes[p].children.swap_remove(slot);
            }
        }
        if let Some(n) = self.ns.nodes.get_mut(id) {
            let bytes = exec::NODE_BYTES + exec::obj_bytes(&n.obj);
            n.obj = Obj::Uninitialized;
            self.uncharge(bytes);
        }
    }

    /// The value of an argument or local by slot index (0-6 args, 7-14
    /// locals), or `Uninitialized` when unset (05-model 5.5.2.4.2: a local or
    /// unused argument read before it is set is an Uninitialized object).
    fn frame_value(&self, slot: usize) -> Value {
        if slot < 15 {
            if let Some(v) = self.stack.last().and_then(|f| f.values[slot].clone()) {
                return v;
            }
        }
        Value::Uninitialized
    }

    /// Record a dynamically-created node in the current frame for later
    /// destruction on method return.
    fn record_created(&mut self, id: NodeId) {
        if let Some(f) = self.stack.last_mut() {
            if f.dynamic {
                f.created.push(id);
            }
        }
    }

    /// Load one ACPI table (a DSDT or SSDT): skip the 36-byte standard header,
    /// then load the term list into the namespace, robustly: a bad piece is
    /// skipped past its PkgLength and the rest of the table still loads
    /// (item 28).
    pub fn load(&mut self, table: &[u8]) -> Result<(), AmlError> {
        if table.len() < 36 {
            return Err(AmlError::Truncated(table.len()));
        }
        let code = &table[36..];
        self.fresh_budget();
        // A non-dynamic root frame so scope-like definitions have a scope to
        // read `dynamic` from; the top level is the root scope itself.
        let pushed = self.push_frame(ROOT, false).is_ok();
        let r = self.load_top(code);
        if pushed {
            self.pop_frame();
        }
        r
    }
}
