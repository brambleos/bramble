//! The ACPI namespace: a flat arena of nodes with the name-resolution rules.
//!
//! Written from ACPI 6.4: 05-model 5.3 (ACPI namespace: the hierarchical
//! namespace, the single-segment search-upward rule, absolute and relative
//! paths, the predefined root scopes, object lifetimes) and 20.2.3 (NameString:
//! NameSeg, the dual/multi prefixes, the `^` and `\` prefix chars).
//!
//! The arena is flat (`Vec<Node>`) so the namespace itself is iterative; the
//! depth limit is enforced by the callers (the parser and the evaluator), which
//! track how deep they recurse. Node `0` is the root scope.

use alloc::string::String;
use alloc::vec::Vec;

use super::data::{NameSeg, NodeId, Obj, ROOT};

/// ASCII-fold one name byte for the case-insensitive comparison: only letters
/// are folded, so digits and the underscore padding are compared exactly.
fn fold(c: u8) -> u8 {
    if (b'A'..=b'Z').contains(&c) {
        c | 0x20
    } else {
        c
    }
}

/// Case-insensitive name-segment equality. ACPI names are case-insensitive
/// (05-model 5.2), so `_s5` matches the stored `_S5` even though the AML
/// encodes the method with a capital `S`.
fn segs_ci_eq(a: &NameSeg, b: &NameSeg) -> bool {
    (0..4).all(|i| fold(a[i]) == fold(b[i]))
}

/// A node of the namespace: a 32-bit name, the object it holds, its parent
/// (for the search-upward rule) and its children (the scope below it).
#[derive(Clone, Debug)]
pub struct Node {
    pub name: NameSeg,
    pub obj: Obj,
    pub parent: NodeId,
    pub children: Vec<NodeId>,
}

/// The namespace: an arena of nodes. Node `0` is the root scope.
#[derive(Clone, Debug)]
pub struct Namespace {
    pub nodes: Vec<Node>,
    /// The number of nodes created, guarded against an unbounded table.
    pub max_nodes: usize,
    /// Aliases: (parent, alias-name, target-node). An alias name resolves to
    /// the same node as its target, so a store through either name reaches the
    /// one underlying object (05-model 5.3.2).
    pub aliases: Vec<(NodeId, NameSeg, NodeId)>,
}

impl Namespace {
    /// An empty namespace with the root scope and the predefined root scopes
    /// (05-model 5.3.1: `\GPE`, `\PR`, `\SB`, `\SI`, `\TZ`).
    pub fn new(max_nodes: usize) -> Self {
        let mut ns = Namespace {
            nodes: Vec::new(),
            max_nodes,
            aliases: Vec::new(),
        };
        // Bootstrap the root scope directly as node 0 (it has no parent to add
        // it under); then the predefined root scopes as its children.
        ns.nodes.push(Node {
            name: [b'_', b'R', b'T', b'_'],
            obj: Obj::Scope,
            parent: ROOT,
            children: Vec::new(),
        });
        for n in [b"_GPE", b"_PR_", b"_SB_", b"_SI_", b"_TZ_"] {
            let _ = ns.add_node(ROOT, [n[0], n[1], n[2], n[3]], Obj::Scope);
        }
        ns
    }

    /// Add a node as a child of `parent`, returning its id. `None` when the
    /// arena has reached its limit, or when the child already exists there
    /// (a name collision on load is fatal, 05-model 5.3).
    pub fn add_node(&mut self, parent: NodeId, name: NameSeg, obj: Obj) -> Option<NodeId> {
        let collision = self
            .nodes
            .get(parent)
            .map(|p| p.children.iter().any(|&c| self.nodes[c].name == name))
            .unwrap_or(true);
        if collision {
            return None;
        }
        if self.nodes.len() >= self.max_nodes {
            return None;
        }
        let id = self.nodes.len();
        self.nodes.push(Node {
            name,
            obj,
            parent,
            children: Vec::new(),
        });
        self.nodes[parent].children.push(id);
        Some(id)
    }

    /// The parent of a node, or `None` for the root (which has no parent).
    pub fn parent(&self, node: NodeId) -> Option<NodeId> {
        if node == ROOT {
            None
        } else {
            Some(self.nodes[node].parent)
        }
    }

    /// The child of `node` with this name segment, compared case-insensitively
    /// (ACPI names are case-insensitive, 05-model 5.2), or `None`. An alias
    /// name resolves to the node it was declared from, sharing the object.
    pub fn child(&self, node: NodeId, name: &NameSeg) -> Option<NodeId> {
        for &(parent, ref an, target) in &self.aliases {
            if parent == node && segs_ci_eq(an, name) {
                return Some(target);
            }
        }
        let node = self.nodes.get(node)?;
        node.children.iter().find(|&&c| segs_ci_eq(&self.nodes[c].name, name)).copied()
    }

    /// Record an alias: `name` under `parent` resolves to `target`'s object.
    pub fn add_alias(&mut self, parent: NodeId, name: NameSeg, target: NodeId) {
        self.aliases.push((parent, name, target));
    }

    /// The full path of a node, for reporting: `\A.B.C`, or `?` if the node
    /// is unknown.
    pub fn path(&self, node: NodeId) -> String {
        let mut parts: Vec<&[u8; 4]> = Vec::new();
        let mut cur = Some(node);
        let mut depth = 0;
        while let Some(n) = cur {
            if n == ROOT {
                break;
            }
            parts.push(&self.nodes[n].name);
            cur = self.parent(n);
            depth += 1;
            if depth > 1024 {
                break;
            }
        }
        parts.reverse();
        let mut s = alloc::string::String::from("\\");
        for (i, p) in parts.iter().enumerate() {
            if i > 0 {
                s.push('.');
            }
            s.push_str(&string_of(p));
        }
        if s == "\\" {
            s.push('?');
        }
        s
    }
}

/// The maximum number of name segments a parsed path may hold. Longer paths
/// are rejected as a safety bound (no real ACPI name approaches this).
pub const MAX_NAME_SEGS: usize = 8;

/// A parsed name path, from the AML `NameString` encodings (20.2.3). Segments
/// are stored inline so a name is a cheap value with no borrow or allocation.
#[derive(Clone, Copy, Debug)]
pub struct Name {
    /// Leading parent prefixes (`^`), before the segments.
    pub parents: u32,
    /// True for an absolute path (a leading `\`).
    pub absolute: bool,
    /// The name segments, in order.
    pub segs: [NameSeg; MAX_NAME_SEGS],
    /// The number of valid segments in `segs`.
    pub segs_len: usize,
}

impl Name {
    /// The valid segments.
    pub fn segs_iter(&self) -> &[NameSeg] {
        &self.segs[..self.segs_len]
    }

    /// The final segment (the name to create), or `None` for an empty path.
    pub fn last_seg(&self) -> Option<&NameSeg> {
        self.segs_iter().last()
    }
}

/// The name `n` resolved against `current`, with the search-upward rule:
/// a single-segment relative path (no `\` and no `^`) is looked up in the
/// current scope, then each parent, up to the root (05-model 5.3). Any other
/// shape is resolved strictly relative to the current scope, or from the
/// root when absolute.
pub fn lookup(ns: &Namespace, current: NodeId, n: &Name) -> Option<NodeId> {
    if n.segs_len == 1 && !n.absolute && n.parents == 0 {
        let mut node = current;
        loop {
            if let Some(c) = ns.child(node, &n.segs[0]) {
                return Some(c);
            }
            match ns.parent(node) {
                Some(p) => node = p,
                None => return None,
            }
        }
    }
    strict_resolve(ns, current, n)
}

/// Resolve a name path strictly: the base is the root when absolute, else the
/// current scope; the leading `^` prefixes move up from the base; each segment
/// then descends, and every intermediate segment must already exist.
pub fn strict_resolve(ns: &Namespace, current: NodeId, n: &Name) -> Option<NodeId> {
    let mut node = if n.absolute { ROOT } else { current };
    for _ in 0..n.parents {
        // A parent reference at the root clamps there (as ACPICA does): a path
        // cannot go above the root scope, it stays at the root.
        node = ns.parent(node).unwrap_or(node);
    }
    for seg in n.segs_iter() {
        node = ns.child(node, seg)?;
    }
    Some(node)
}

/// The scope a new object named `n` would be created in, or `None` when the
/// parent path does not resolve. A single-segment relative path (no `\`, no
/// `^`) is created in the current scope; anything else must have its parent
/// path present already (05-model 5.3: an intermediate segment that does not
/// exist is a fatal error).
pub fn create_parent_scope(ns: &Namespace, current: NodeId, n: &Name) -> Option<NodeId> {
    if n.segs_len == 0 {
        return None;
    }
    if n.segs_len == 1 && !n.absolute && n.parents == 0 {
        return Some(current);
    }
    // Resolve the prefix plus every segment except the last, which is the one
    // that will be created.
    let mut n2 = *n;
    n2.segs_len -= 1;
    strict_resolve(ns, current, &n2)
}

/// Format a name segment, trimming the trailing underscores an ASL compiler
/// pads short names with.
pub fn string_of(seg: &NameSeg) -> &str {
    let end = (0..4).rev().find(|&i| seg[i] != b'_').map(|i| i + 1).unwrap_or(4);
    core::str::from_utf8(&seg[..end]).unwrap_or("????")
}
