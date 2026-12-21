use alloc::vec;
use alloc::vec::Vec;

pub fn has_glob(s: &str) -> bool {
    s.contains(['*', '?', '['])
}

fn class(p: &[u8], c: u8, fold: bool) -> Option<(bool, usize)> {
    let mut i = 1;
    let negate = matches!(p.get(i), Some(b'!') | Some(b'^'));
    if negate {
        i += 1;
    }
    let mut matched = false;
    let mut first = true;
    while i < p.len() && (first || p[i] != b']') {
        first = false;
        if p[i] == b'['
            && p.get(i + 1) == Some(&b':')
            && let Some(len) = p[i + 2..].windows(2).position(|w| w == b":]")
        {
            let name = &p[i + 2..i + 2 + len];
            let hit = match name {
                b"alpha" => c.is_ascii_alphabetic(),
                b"digit" => c.is_ascii_digit(),
                b"alnum" => c.is_ascii_alphanumeric(),
                b"upper" => c.is_ascii_uppercase() || (fold && c.is_ascii_lowercase()),
                b"lower" => c.is_ascii_lowercase() || (fold && c.is_ascii_uppercase()),
                b"space" => c.is_ascii_whitespace(),
                b"blank" => c == b' ' || c == b'\t',
                b"punct" => c.is_ascii_punctuation(),
                b"xdigit" => c.is_ascii_hexdigit(),
                _ => false,
            };
            matched |= hit;
            i += len + 4;
            continue;
        }
        let lo = p[i];
        let (hi, step) = if p.get(i + 1) == Some(&b'-') && p.get(i + 2).is_some_and(|&h| h != b']') {
            (p[i + 2], 3)
        } else {
            (lo, 1)
        };
        let hit = |x: u8| lo <= x && x <= hi;
        if hit(c) || (fold && (hit(c.to_ascii_lowercase()) || hit(c.to_ascii_uppercase()))) {
            matched = true;
        }
        i += step;
    }
    if i >= p.len() {
        return None;
    }
    Some((matched != negate, i + 1))
}

pub fn glob(pattern: &str, name: &str) -> bool {
    if name.starts_with('.') && !pattern.starts_with('.') {
        return false;
    }
    matches(pattern.as_bytes(), name.as_bytes(), false)
}

pub fn matches(p: &[u8], n: &[u8], fold: bool) -> bool {
    let (mut pi, mut ni) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        let step = match p.get(pi) {
            Some(b'*') => {
                star = Some((pi, ni));
                pi += 1;
                continue;
            }
            Some(b'?') => Some(1),
            Some(b'[') => match class(&p[pi..], n[ni], fold) {
                Some((true, used)) => Some(used),
                Some((false, _)) => None,
                None => (n[ni] == b'[').then_some(1),
            },
            Some(&c) => (c == n[ni] || (fold && c.eq_ignore_ascii_case(&n[ni]))).then_some(1),
            None => None,
        };
        match (step, star) {
            (Some(used), _) => {
                pi += used;
                ni += 1;
            }
            (None, Some((sp, sn))) => {
                pi = sp + 1;
                ni = sn + 1;
                star = Some((sp, sn + 1));
            }
            (None, None) => return false,
        }
    }
    p[pi..].iter().all(|&c| c == b'*')
}

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
// ---------------------------------------------------------------------------
// Regex
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Bre,
    Ere,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Grep,
    Sed,
}

/// How deep groups may nest. The parser, and everything that walks what it
/// made, goes deeper for every level, and this runs on the kernel's stack.
const MAX_NEST: usize = 32;

/// How many instructions a machine may be. A counted repetition is lowered by
/// writing it out, so a short pattern can ask for a huge machine:
/// `((a{255}){255}){255}` would want sixteen million instructions. The cost is
/// worked out before anything is built.
const MAX_STATES: usize = 6000;

/// How many steps the backtracking matcher may take over a whole line. It is
/// only used when the pattern has back references, and without a limit it can
/// go on for the rest of the afternoon.
const BT_TOTAL: usize = 1 << 21;

pub struct Regex {
    kind: Kind,
}

enum Kind {
    /// Empty pattern: matches the empty string at every position (grep "").
    Empty,
    /// Fixed literal (grep -F).
    Plain {
        pat: Vec<u8>,
        fold: bool,
    },
    Pat {
        m: Machine,
        mode: Mode,
        tool: Tool,
        fold: bool,
        caps: bool,
    },
}

impl Regex {
    /// grep constructor: `extended` selects ERE, otherwise BRE.
    pub fn new(pattern: &str, fold: bool, fixed: bool, extended: bool) -> Result<Self, &'static str> {
        Self::for_tool(
            pattern,
            fold,
            fixed,
            if extended { Mode::Ere } else { Mode::Bre },
            Tool::Grep,
            false,
        )
    }

    /// sed (and other) constructor with tool-specific escape semantics.
    pub fn for_tool(
        pattern: &str,
        fold: bool,
        fixed: bool,
        mode: Mode,
        tool: Tool,
        caps: bool,
    ) -> Result<Self, &'static str> {
        if fixed {
            return Ok(Regex {
                kind: Kind::Plain {
                    pat: pattern.as_bytes().to_vec(),
                    fold,
                },
            });
        }
        if pattern.is_empty() && tool == Tool::Grep {
            return Ok(Regex { kind: Kind::Empty });
        }
        let mut p = Parser::new(pattern.as_bytes(), mode, tool);
        let a = p.parse()?;
        let ngroups = p.ngroups;
        if machine_cost(&a) > MAX_STATES {
            return Err("regular expression too big");
        }
        let m = lower(a, ngroups, fold, tool == Tool::Sed);
        Ok(Regex {
            kind: Kind::Pat {
                m,
                mode,
                tool,
                fold,
                caps,
            },
        })
    }

    pub fn mode(&self) -> Option<Mode> {
        match &self.kind {
            Kind::Pat { mode, .. } => Some(*mode),
            _ => None,
        }
    }

    pub fn ngroups(&self) -> usize {
        match &self.kind {
            Kind::Pat { m, .. } => m.ngroups,
            _ => 0,
        }
    }

    /// Install the check the tools make between lines, so that a long line
    /// gives way too: the matcher calls the same thing `sed_run` and
    /// `grep_input` call between lines every 64 Ki steps over the line, and
    /// on a true return stops. The borrow must live as long as matches run
    /// through this pattern, which is the span a caller holds its poll for.
    pub fn attach_yield<P: FnMut() -> bool>(&self, poll: &mut P) {
        if let Kind::Pat { m, .. } = &self.kind {
            m.poll.set(Some(RawPoll {
                data: poll as *mut P as *mut (),
                call: raw_poll::<P>,
            }));
        }
    }

    /// Whether the pattern can match the empty string.
    pub fn can_match_empty(&self) -> bool {
        match &self.kind {
            Kind::Empty => true,
            Kind::Pat { m, .. } => m.can_empty,
            Kind::Plain { pat, .. } => pat.is_empty(),
        }
    }

    /// First match anywhere in `t`; returns (start, end) or None.
    #[allow(dead_code)]
    /// Whether a match attempt with back references ran out of its budget.
    pub fn over(&self) -> bool {
        match &self.kind {
            Kind::Pat { m, .. } => m.over.get(),
            _ => false,
        }
    }

    pub fn machine_debug(&self) -> String {
        match &self.kind {
            Kind::Pat { m, .. } => m.debug_dump(),
            _ => String::new(),
        }
    }

    pub fn find(&self, t: &[u8]) -> Option<(usize, usize)> {
        self.matches_from(t, 0)
    }

    /// Next match starting at or after `from`; returns (start, end).
    /// Zero-width matches are reported; callers that must suppress them
    /// (grep -o) do so.
    pub fn matches_from(&self, t: &[u8], from: usize) -> Option<(usize, usize)> {
        // Past the end there is nothing, not even an empty match: a caller that steps one on
        // after an empty match ends here, and would go on for ever otherwise.
        if from > t.len() {
            return None;
        }
        match &self.kind {
            Kind::Empty => Some((from, from)),
            Kind::Plain { pat, fold } => fixed_find(pat, t, from, *fold).map(|s| (s, s + pat.len())),
            Kind::Pat { m, fold, .. } => {
                if m.has_bkref {
                    bt_search(m, t, from, *fold).map(|(s, e, _)| (s, e))
                } else {
                    nfa_run(m, t, from, *fold, false).map(|(s, e, _)| (s, e))
                }
            }
        }
    }

    /// Leftmost-longest match with group spans (spans only when requested).
    /// Unmatched groups are (usize::MAX, usize::MAX); matched-empty are
    /// (p, p).
    pub fn match_with_caps(
        &self,
        t: &[u8],
        from: usize,
    ) -> Option<(usize, usize, Option<Vec<(usize, usize)>>)> {
        if from > t.len() {
            return None;
        }
        match &self.kind {
            Kind::Empty => Some((from, from, None)),
            Kind::Plain { pat, fold } => fixed_find(pat, t, from, *fold).map(|s| (s, s + pat.len(), None)),
            Kind::Pat { m, fold, caps, .. } => {
                let (s, e, g) = if m.has_bkref {
                    bt_search(m, t, from, *fold)?
                } else {
                    nfa_run(m, t, from, *fold, true)?
                };
                Some((s, e, if *caps { Some(g.into_vec()) } else { None }))
            }
        }
    }
}

/// A word byte: ASCII alphanumeric or `_`.
#[inline]
pub fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Whether a grep -w match must hold at this (s, e) range.
pub fn word_match_ok(line: &[u8], s: usize, e: usize) -> bool {
    if e <= s {
        return false;
    }
    let left = s == 0 || !is_word(line[s - 1]);
    let right = e == line.len() || !is_word(line[e]);
    left && right
}

/// The flag set shared by the shell `grep` command and the host test
/// harness so both behave exactly like BSD grep 2.6.0.
#[derive(Clone, Copy, Default)]
pub struct GrepFlags<'a> {
    pub invert: bool, // -v
    pub only_match: bool, // -o
    pub line_no: bool, // -n
    pub whole: bool, // -x
    pub word: bool, // -w
    pub count: bool, // -c
    pub quiet: bool, // -q
    pub list: bool, // -l
    pub no_match: bool, // -L
    /// Stop after this many selected lines (or matches, with -o).
    pub max: Option<usize>,
    /// File name prefix, or empty for none.
    pub prefix: &'a str,
}

/// The result of scanning one input with the selected patterns.
pub struct GrepResult {
    /// A line was selected, or (with -o) a match was found — this is what
    /// drives the exit status, even when -o suppresses empty matches.
    pub matched: bool,
    /// Lines selected (with -c), or lines holding a match (with -o).
    pub count: usize,
    /// Output bytes for this input.
    pub out: Vec<u8>,
    /// Stop reading this input (-q reached a selection, or the -m limit).
    pub stop: bool,
    /// `-q` reached a selection: the run has its answer and wants nothing else,
    /// not the rest of the files and not another line of output.
    pub quit: bool,
}

fn push_usize(out: &mut Vec<u8>, n: usize) {
    if n == 0 {
        out.push(b'0');
        return;
    }
    let mut d = [0u8; 12];
    let mut i = 12;
    let mut n = n;
    while n > 0 {
        i -= 1;
        d[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    out.extend_from_slice(&d[i..]);
}

/// Scan one input (as BSD grep does on a file or stdin) with the compiled
/// patterns. `poll` is called every 4096 lines; a true return stops the
/// scan (`stop` is set).
pub fn grep_input<'a>(
    res: &[&Regex],
    f: &GrepFlags<'a>,
    data: &[u8],
    mut poll: impl FnMut() -> bool,
) -> GrepResult {
    let mut r = GrepResult {
        matched: false,
        count: 0,
        out: Vec::new(),
        stop: false,
        quit: false,
    };
    if data.is_empty() {
        return r;
    }
    // `-m 0`: BSD grep hands the file out as it stands, with the prefixes the
    // options asked for, and says nothing matched. The count and the exit
    // status follow that, so `-c` gives 0 and `-L` names the file.
    if f.max == Some(0) {
        let body = data.strip_suffix(b"\n").unwrap_or(data);
        for (i, line) in body.split(|&b| b == b'\n').enumerate() {
            if i % 4096 == 4095 && poll() {
                r.stop = true;
                break;
            }
            if f.prefix != "" {
                r.out.extend_from_slice(f.prefix.as_bytes());
                r.out.push(b'-');
            }
            if f.line_no {
                push_usize(&mut r.out, i + 1);
                r.out.push(b'-');
            }
            r.out.extend_from_slice(line);
            r.out.push(b'\n');
        }
        return r;
    }
    let body = data.strip_suffix(b"\n").unwrap_or(data);
    for (i, line) in body.split(|&b| b == b'\n').enumerate() {
        if i % 4096 == 4095 && poll() {
            r.stop = true;
            break;
        }
        // A line matches when any pattern does, subject to -x and -w.
        let mut any = false;
        for rr in res {
            let mut hit = false;
            if f.only_match && !f.invert {
                // Print every non-empty match on its own line, as in BSD
                // grep; with -c the line is only counted.
                let mut found = false;
                let mut from = 0usize;
                while let Some((s, e)) = rr.matches_from(line, from) {
                    let ok = if f.whole {
                        s == 0 && e == line.len()
                    } else if f.word {
                        word_match_ok(line, s, e)
                    } else {
                        true
                    };
                    if ok {
                        if e > s {
                            if f.count {
                                hit = true;
                                break;
                            }
                            if f.prefix != "" {
                                r.out.extend_from_slice(f.prefix.as_bytes());
                                r.out.push(b':');
                            }
                            if f.line_no {
                                push_usize(&mut r.out, i + 1);
                                r.out.push(b':');
                            }
                            r.out.extend_from_slice(&line[s..e]);
                            r.out.push(b'\n');
                            found = true;
                        } else {
                            // Empty matches are found (exit status) but
                            // never printed.
                            found = true;
                        }
                    }
                    from = if e > s { e } else { s + 1 };
                }
                hit = hit || found;
            } else {
                // With -w a match that is not a whole word does not settle the
                // line: the next match in it is tried, as `grep -w foo` on
                // "foobar foo" shows. -x wants the whole line.
                let mut from = 0usize;
                while let Some((s, e)) = rr.matches_from(line, from) {
                    hit = if f.whole {
                        s == 0 && e == line.len()
                    } else if f.word {
                        word_match_ok(line, s, e)
                    } else {
                        true
                    };
                    if hit {
                        break;
                    }
                    from = if e > s { e } else { s + 1 };
                    if from > line.len() {
                        break;
                    }
                }
            }
            if hit {
                any = true;
                break;
            }
        }
        let want = any != f.invert;
        if !want {
            continue;
        }
        r.matched = true;
        r.count += 1;
        if f.quiet {
            r.stop = true;
            r.quit = true;
            break;
        }
        if let Some(m) = f.max {
            if r.count >= m {
                r.stop = true;
            }
        }
        if f.list || f.no_match || f.count {
            // -l stops at the first hit of a file, and -c and -m stop the count.
            if r.stop {
                break;
            }
            continue;
        }
        // -v -o prints the whole selected line (BSD); plain -o already
        // printed its matches above.
        if f.only_match && !f.invert {
            if r.stop {
                break;
            }
            continue;
        }
        if f.prefix != "" {
            r.out.extend_from_slice(f.prefix.as_bytes());
            r.out.push(b':');
        }
        if f.line_no {
            push_usize(&mut r.out, i + 1);
            r.out.push(b':');
        }
        r.out.extend_from_slice(line);
        r.out.push(b'\n');
        if r.stop {
            break;
        }
    }
    r
}

fn fixed_find(pat: &[u8], t: &[u8], from: usize, fold: bool) -> Option<usize> {
    if pat.is_empty() {
        return (from <= t.len()).then_some(from);
    }
    if t.len() < pat.len() {
        return None;
    }
    let last = t.len() - pat.len();
    if from > last {
        return None;
    }
    let fb = pat[0];
    let mut i = from;
    while i <= last {
        let hit = if fold && fb.is_ascii_alphabetic() {
            t[i].to_ascii_lowercase() == fb.to_ascii_lowercase()
        } else {
            t[i] == fb
        };
        if hit {
            let mut k = 1;
            while k < pat.len() {
                let ok = if fold && pat[k].is_ascii_alphabetic() {
                    t[i + k].to_ascii_lowercase() == pat[k].to_ascii_lowercase()
                } else {
                    t[i + k] == pat[k]
                };
                if !ok {
                    break;
                }
                k += 1;
            }
            if k == pat.len() {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

// ---------------------------------------------------------------------------
// Parser
// ---------------------------------------------------------------------------

#[derive(Clone)]
enum A {
    Lit(u8),
    Class {
        items: Vec<(u8, u8)>,
        neg: bool,
    },
    Any {
        /// Sed holds a whole pattern space in one string, newlines included,
        /// so there a `.` covers a newline that `N` put in. Grep hands the
        /// matcher one line at a time and never sees one.
        dot_all: bool,
    },
    /// Empty alternative (from `()`); matches the empty string.
    Empty,
    AStart,
    AEnd,
    /// Word-boundary assertion: `not = false` is \b (a boundary must
    /// exist), `not = true` is \B (no boundary).
    Bnd(bool),
    /// \<: word byte here, non-word (or line start) before.
    WbStart,
    /// \>: word byte before, non-word (or line end) here.
    WbEnd,
    /// Word-byte class: `not = false` is \w, `not = true` is \W.
    WbByte(bool),
    Seq(Vec<A>),
    Alt(Vec<A>),
    Grp(usize, Box<A>),
    Rep {
        lo: usize,
        hi: Option<usize>,
        inner: Box<A>,
    },
    BkRef(usize),
}

struct Level {
    /// Unique id of this alternation level.
    id: usize,
    /// Start position of each branch.
    branches: Vec<usize>,
    /// Current branch index.
    cur: usize,
}

struct RefRec {
    n: usize,
    pos: usize,
    level: usize,
    branch: usize,
}

struct GroupRec {
    idx: usize,
    open: usize,
    close: Option<usize>,
    level: usize,
    branch: usize,
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    mode: Mode,
    tool: Tool,
    ngroups: usize,
    groups: Vec<GroupRec>,
    levels: Vec<Level>,
    next_level_id: usize,
    refs: Vec<RefRec>,
    /// How deep inside groups the parser is.
    depth: usize,
}

impl<'a> Parser<'a> {
    fn new(s: &'a [u8], mode: Mode, tool: Tool) -> Self {
        Parser {
            s,
            i: 0,
            mode,
            tool,
            ngroups: 0,
            groups: Vec::new(),
            levels: vec![Level {
                id: 0,
                branches: vec![0],
                cur: 0,
            }],
            next_level_id: 1,
            refs: Vec::new(),
            depth: 0,
        }
    }

    fn parse(&mut self) -> Result<A, &'static str> {
        let a = self.parse_alt()?;
        if self.i != self.s.len() {
            let c = self.s[self.i];
            return Err(match c {
                b')' => "parentheses not balanced",
                b'*' | b'?' | b'+' => "repetition-operator operand invalid",
                b'\\' if self.s.get(self.i + 1) == Some(&b'(') => "parentheses not balanced",
                b'\\' if self.s.get(self.i + 1) == Some(&b'{') => "braces not balanced",
                b'{' => "braces not balanced",
                _ => "empty (sub)expression",
            });
        }
        self.validate_refs()?;
        Ok(a)
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn validate_refs(&self) -> Result<(), &'static str> {
        for r in &self.refs {
            let g = match self.groups.iter().find(|g| g.idx == r.n - 1) {
                Some(g) => g,
                None => return Err("invalid backreference number"),
            };
            let close = match g.close {
                Some(c) => c,
                None => return Err("invalid backreference number"),
            };
            if g.open >= r.pos || close >= r.pos {
                return Err("invalid backreference number");
            }
        }
        Ok(())
    }

    /// Position where the current alternation branch started.
    fn branch_seq_start(&self) -> usize {
        let l = self.levels.last().unwrap();
        l.branches[l.cur.min(l.branches.len() - 1)]
    }

    /// Whether no operand yet exists in the current branch (i.e. a
    /// quantifier or `\|` here would have nothing to bind to).
    fn no_operand(&self) -> bool {
        self.i == self.branch_seq_start()
    }

    fn is_alt(&self) -> bool {
        match self.peek() {
            Some(b'|') => self.mode == Mode::Ere,
            Some(b'\\') => {
                if self.s.get(self.i + 1) != Some(&b'|') {
                    return false;
                }
                // BSD: `\|` is an alternation operator in grep in BRE only,
                // and only when it follows an operand; at the start of a
                // branch it is a literal `|`. In an ERE the backslash means
                // the bar itself, and in sed it always does.
                match (self.mode, self.tool) {
                    (Mode::Bre, Tool::Grep) => !self.no_operand(),
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn is_close(&self) -> bool {
        match self.peek() {
            Some(b')') => self.mode == Mode::Ere && self.levels.len() > 1,
            Some(b'\\') => {
                self.mode == Mode::Bre && self.s.get(self.i + 1) == Some(&b')') && self.levels.len() > 1
            }
            _ => false,
        }
    }

    fn parse_alt(&mut self) -> Result<A, &'static str> {
        let mut parts = Vec::new();
        let l = self.levels.last_mut().unwrap();
        if l.branches.is_empty() {
            l.branches.push(self.i);
            l.cur = 0;
        }
        parts.push(self.parse_seq()?);
        let mut saw_alt = false;
        while self.is_alt() {
            if self.peek() == Some(b'|') {
                self.i += 1;
            } else {
                self.i += 2;
            }
            saw_alt = true;
            let l = self.levels.last_mut().unwrap();
            l.branches.push(self.i);
            l.cur = l.branches.len() - 1;
            let p = self.parse_seq()?;
            if matches!(&p, A::Empty) {
                return Err("empty (sub)expression");
            }
            parts.push(p);
        }
        if saw_alt && matches!(&parts[0], A::Empty) {
            return Err("empty (sub)expression");
        }
        if parts.len() == 1 {
            Ok(parts.pop().unwrap())
        } else {
            Ok(A::Alt(parts))
        }
    }

    fn parse_seq(&mut self) -> Result<A, &'static str> {
        let mut items = Vec::new();
        loop {
            if self.peek().is_none() || self.is_close() || self.is_alt() {
                return finish_seq(items);
            }
            let atom = self.parse_atom()?;
            let atom = self.peek_quant(atom)?;
            items.push(atom);
        }
    }

    fn parse_atom(&mut self) -> Result<A, &'static str> {
        let c = self.s[self.i];
        match c {
            b'(' if self.mode == Mode::Ere => {
                let open = self.i;
                self.i += 1;
                self.parse_group_body(open)
            }
            b'\\' if self.mode == Mode::Bre && self.s.get(self.i + 1) == Some(&b'(') => {
                let open = self.i;
                self.i += 2;
                self.parse_group_body(open)
            }
            b'\\' if self.mode == Mode::Bre && self.s.get(self.i + 1) == Some(&b'{') => {
                // Standalone BRE `\{...\}`: interval with no operand.
                let r = scan_interval(self.s, self.i + 1, true);
                match r {
                    Interval::Ok { end, .. } => {
                        self.i = end;
                        Err("repetition-operator operand invalid")
                    }
                    Interval::Err { msg, end } => {
                        self.i = end;
                        Err(msg)
                    }
                    Interval::Lit { end } => {
                        self.i = end;
                        Ok(A::Lit(b'{'))
                    }
                }
            }
            b'\\' => {
                let c2 = match self.s.get(self.i + 1) {
                    Some(c) => *c,
                    None => return Err("trailing backslash (\\)"),
                };
                let at = self.i;
                self.i += 2;
                self.escape(c2, at)
            }
            b'^' => {
                // In an ERE the assertion is an atom wherever it turns up, so
                // `x^y` cannot match `x^y`. A BRE keeps it ordinary except
                // where it leads the RE or a `\(` subexpression.
                let at_start = self.mode == Mode::Ere || self.no_operand();
                self.i += 1;
                if at_start {
                    Ok(A::AStart)
                } else {
                    Ok(A::Lit(b'^'))
                }
            }
            b'$' => {
                self.i += 1;
                let at_end = self.mode == Mode::Ere
                    || self.peek().is_none()
                    || self.is_close();
                if at_end {
                    Ok(A::AEnd)
                } else {
                    Ok(A::Lit(b'$'))
                }
            }
            b'.' => {
                self.i += 1;
                Ok(A::Any { dot_all: self.tool == Tool::Sed })
            }
            b'[' => self.parse_bracket(),
            b'{' if self.mode == Mode::Ere => {
                // A brace with no preceding operand.
                let r = scan_interval(self.s, self.i, false);
                match r {
                    Interval::Ok { end, .. } => {
                        self.i = end;
                        Err("repetition-operator operand invalid")
                    }
                    Interval::Err { msg, end } => {
                        self.i = end;
                        Err(msg)
                    }
                    Interval::Lit { end } => {
                        self.i = end;
                        Ok(A::Lit(b'{'))
                    }
                }
            }
            b'*' | b'?' | b'+' if self.no_operand() => {
                if self.mode == Mode::Ere {
                    Err("repetition-operator operand invalid")
                } else {
                    // BSD: a leading `*` (and `?`/`+` in BRE) is literal.
                    self.i += 1;
                    Ok(A::Lit(c))
                }
            }
            _ => {
                self.i += 1;
                Ok(A::Lit(c))
            }
        }
    }

    /// Open bookkeeping after the opening parenthesis has been consumed.
    /// Groups nest, and nesting costs a stack frame three deep each
    /// (`parse_alt` -> `parse_seq` -> `parse_atom` -> here). This runs in the
    /// kernel, where the stack is small and overflow stops the computer, so the
    /// depth is capped and the user is told.
    fn parse_group_body(&mut self, open: usize) -> Result<A, &'static str> {
        if self.depth >= MAX_NEST {
            return Err("parentheses nested too deep");
        }
        self.depth += 1;
        let r = self.group_body(open);
        self.depth -= 1;
        r
    }

    fn group_body(&mut self, open: usize) -> Result<A, &'static str> {
        let idx = self.ngroups;
        self.ngroups += 1;
        let level = self.levels.last().unwrap();
        self.groups.push(GroupRec {
            idx,
            open,
            close: None,
            level: level.id,
            branch: level.cur,
        });
        self.levels.push(Level {
            id: self.next_level_id,
            branches: vec![self.i],
            cur: 0,
        });
        self.next_level_id += 1;
        let inner = if self.is_close() {
            // `()` matches the empty string.
            A::Empty
        } else {
            self.parse_alt()?
        };
        if self.is_close() {
            let close = self.i;
            self.i += if self.mode == Mode::Ere { 1 } else { 2 };
            let g = self.groups.iter_mut().find(|g| g.idx == idx).unwrap();
            g.close = Some(close);
            self.levels.pop();
            Ok(A::Grp(idx, Box::new(inner)))
        } else {
            Err("parentheses not balanced")
        }
    }


    /// Bracket expression starting at `[` (current position).
    fn parse_bracket(&mut self) -> Result<A, &'static str> {
        let start = self.i;
        let mut i = start + 1;
        let neg = i < self.s.len() && (self.s[i] == b'^' || self.s[i] == b'!');
        if neg {
            i += 1;
        }
        let mut items: Vec<(u8, u8)> = Vec::new();
        // (is_range_end, byte) of the previous member.
        let mut prev: (bool, Option<u8>) = (false, None);
        if i < self.s.len() && self.s[i] == b']' {
            // First ']' is a literal member.
            items.push((b']', b']'));
            prev = (false, Some(b']'));
            i += 1;
        }
        let first = i;
        while i < self.s.len() && self.s[i] != b']' {
            let c = self.s[i];
            if c == b'\\' {
                // BSD: a backslash inside a bracket expression is a
                // literal member (it never escapes the following byte,
                // so `\]` adds a backslash and the `]` still closes).
                if i + 1 >= self.s.len() {
                    return Err("brackets ([ ]) not balanced");
                }
                items.push((b'\\', b'\\'));
                prev = (false, Some(b'\\'));
                i += 1;
            } else if self.s[i..].starts_with(b"[:") {
                let end = match self
                    .s[i..]
                    .windows(2)
                    .position(|w| w == b":]")
                {
                    Some(e) => i + e,
                    None => return Err("invalid character class"),
                };
                let name = &self.s[i + 2..end];
                let ranges = class_ranges(name);
                match ranges {
                    Some(r) => {
                        items.extend(r);
                        prev = (true, None);
                    }
                    None => return Err("invalid character class"),
                }
                i = end + 2;
            } else if c == b'-' && matches!(prev, (false, Some(_))) && i > first {
                // A dash is a range operator only between two plain
                // members. BSD rejects a dash right after a range end
                // or after another dash.
                match (i + 1) < self.s.len() && self.s[i + 1] != b']' {
                    false => {
                        // Trailing dash: literal.
                        items.push((c, c));
                        prev = (false, Some(c));
                        i += 1;
                    }
                    true => {
                        let p = prev.1.unwrap();
                        let hi = self.s[i + 1];
                        if p > hi {
                            return Err("invalid character range");
                        }
                        items.push((p, hi));
                        prev = (true, Some(hi)); // range end
                        i += 2;
                    }
                }
            } else {
                if c == b'-' && matches!(prev, (true, Some(_))) {
                    // A dash right after a range end: BSD rejects.
                    return Err("invalid character range");
                }
                items.push((c, c));
                if c == b'-' {
                    prev = (true, Some(c)); // a dash can't continue a range
                } else {
                    prev = (false, Some(c));
                }
                i += 1;
            }
        }
        if i >= self.s.len() {
            return Err("brackets ([ ]) not balanced");
        }
        self.i = i + 1;
        Ok(A::Class { items, neg })
    }

    /// Apply a quantifier (if any) to `atom`.
    fn peek_quant(&mut self, atom: A) -> Result<A, &'static str> {
        // A quantifier directly after a zero-width atom is an error in BSD
        // (`grep -E '^*'` -> "repetition-operator operand invalid").
        let zero_width = matches!(
            &atom,
            A::AStart | A::AEnd | A::Bnd(_) | A::WbStart | A::WbEnd | A::Empty
        );
        if zero_width {
            let c = self.peek();
            let is_q = c == Some(b'*')
                || (self.mode == Mode::Ere
                    && (c == Some(b'?') || c == Some(b'+') || c == Some(b'{')))
                || (c == Some(b'\\')
                    && self.mode == Mode::Bre
                    && matches!(
                        self.s.get(self.i + 1),
                        Some(b'*') | Some(b'?') | Some(b'+') | Some(b'{')
                    ));
            if is_q {
                if c == Some(b'\\') {
                    self.i += 2;
                } else {
                    self.i += 1;
                }
                return Err("repetition-operator operand invalid");
            }
            return Ok(atom);
        }
        let mut atom = atom;
        loop {
            let c = match self.peek() {
                None => return Ok(atom),
                Some(c) => c,
            };
            let already = matches!(&atom, A::Rep { .. });
            match c {
                b'*' if self.mode == Mode::Bre && self.no_operand() => {
                    // No operand: a bare `*` is literal; the next parse
                    // iteration consumes it as an atom (so `**` = a
                    // literal `*` followed by a quantified `*`).
                    return Ok(atom);
                }
                b'*' => {
                    self.i += 1;
                    if already {
                        return Err("repetition-operator operand invalid");
                    }
                    atom = A::Rep {
                        lo: 0,
                        hi: None,
                        inner: Box::new(atom),
                    };
                }
                b'?' if self.mode == Mode::Ere => {
                    self.i += 1;
                    if already {
                        // `X?` on an already-quantified X is a no-op.
                        return Ok(atom);
                    }
                    atom = A::Rep {
                        lo: 0,
                        hi: Some(1),
                        inner: Box::new(atom),
                    };
                }
                b'+' if self.mode == Mode::Ere => {
                    self.i += 1;
                    if already {
                        return Err("repetition-operator operand invalid");
                    }
                    atom = A::Rep {
                        lo: 1,
                        hi: None,
                        inner: Box::new(atom),
                    };
                }
                // BSD grep BRE: `\?` / `\+` are quantifiers; in sed they
                // are literal. `\*` is always a literal asterisk (handled
                // by the escape path in parse_atom).
                b'\\'
                    if self.mode == Mode::Bre
                        && self.tool != Tool::Sed
                        && (self.s.get(self.i + 1) == Some(&b'?')
                            || self.s.get(self.i + 1) == Some(&b'+')) =>
                {
                    let q = self.s[self.i + 1];
                    if already && q == b'?' {
                        // A `\?` where a quantifier would not fit is the
                        // character itself, so leave it for the atom reader
                        // instead of swallowing it.
                        return Ok(atom);
                    }
                    self.i += 2;
                    if already {
                        return Err("repetition-operator operand invalid");
                    }
                    atom = if q == b'?' {
                        A::Rep {
                            lo: 0,
                            hi: Some(1),
                            inner: Box::new(atom),
                        }
                    } else {
                        A::Rep {
                            lo: 1,
                            hi: None,
                            inner: Box::new(atom),
                        }
                    };
                }
                b'{' if self.mode == Mode::Ere => {
                    let r = scan_interval(self.s, self.i, false);
                    match r {
                        Interval::Ok { lo, hi, end } => {
                            self.i = end;
                            if already {
                                return Err("repetition-operator operand invalid");
                            }
                            atom = A::Rep {
                                lo,
                                hi,
                                inner: Box::new(atom),
                            };
                        }
                        Interval::Err { msg, end } => {
                            self.i = end;
                            return Err(msg);
                        }
                        // Not an interval. Leave the brace in place and let
                        // the atom reader take it as an ordinary character,
                        // so the operator after it repeats the brace and not
                        // the operand we came in with.
                        Interval::Lit { .. } => {
                            return Ok(atom);
                        }
                    }
                }
                b'\\' if self.mode == Mode::Bre && self.s.get(self.i + 1) == Some(&b'{') => {
                    let r = scan_interval(self.s, self.i + 1, true);
                    match r {
                        Interval::Ok { lo, hi, end } => {
                            self.i = end;
                            if already {
                                return Err("repetition-operator operand invalid");
                            }
                            atom = A::Rep {
                                lo,
                                hi,
                                inner: Box::new(atom),
                            };
                        }
                        Interval::Err { msg, end } => {
                            self.i = end;
                            return Err(msg);
                        }
                        Interval::Lit { .. } => {
                            return Ok(atom);
                        }
                    }
                }
                _ => return Ok(atom),
            }
        }
    }

    fn escape(&mut self, c2: u8, at: usize) -> Result<A, &'static str> {
        // BRE: `\)` with no matching open group is an error (a bare `)` is
        // always a literal in BRE; `\)` is the group closer).
        if self.mode == Mode::Bre && c2 == b')' {
            return Err("parentheses not balanced");
        }
        let a = if self.tool == Tool::Sed {
            // sed: only `\n` `\t` `\\` expand in the pattern (and `\1`-`
            // \9` in BRE); everything else is the literal byte. `\r` `\a`
            // `\b` `\f` `\v` are literal in sed patterns (they only expand
            // in the replacement, which is handled by the sed command).
            match c2 {
                b'\\' => A::Lit(b'\\'),
                b'n' => A::Lit(b'\n'),
                b't' => A::Lit(b'\t'),
                b'1'..=b'9' if self.mode == Mode::Bre => self.backref(c2, at),
                _ => A::Lit(c2),
            }
        } else if self.mode == Mode::Bre {
            // BSD grep BRE: control escapes expand, `\b`/`\B` are word
            // boundaries, `\<`/`\>` mark word start/end.
            match c2 {
                b'\\' => A::Lit(b'\\'),
                b'a' => A::Lit(0x07),
                b'f' => A::Lit(0x0C),
                b'n' => A::Lit(b'\n'),
                b'r' => A::Lit(b'\r'),
                b't' => A::Lit(b'\t'),
                b'b' => A::Bnd(false),
                b'B' => A::Bnd(true),
                b'<' => A::WbStart,
                b'>' => A::WbEnd,
                b'w' => A::WbByte(false),
                b'W' => A::WbByte(true),
                b'1'..=b'9' => self.backref(c2, at),
                _ => A::Lit(c2),
            }
        } else {
            // BSD grep ERE: same control escapes and `\b`/`\B`/`\w`/`\W`;
            // `\<`/`\>` are literal.
            match c2 {
                b'\\' => A::Lit(b'\\'),
                b'a' => A::Lit(0x07),
                b'f' => A::Lit(0x0C),
                b'n' => A::Lit(b'\n'),
                b'r' => A::Lit(b'\r'),
                b't' => A::Lit(b'\t'),
                b'b' => A::Bnd(false),
                b'B' => A::Bnd(true),
                b'w' => A::WbByte(false),
                b'W' => A::WbByte(true),
                b'1'..=b'9' => self.backref(c2, at),
                _ => A::Lit(c2),
            }
        };
        Ok(a)
    }

    fn backref(&mut self, c2: u8, at: usize) -> A {
        let n = (c2 - b'0') as usize;
        let lvl = self.levels.last().unwrap();
        self.refs.push(RefRec {
            n,
            pos: at,
            level: lvl.id,
            branch: lvl.cur,
        });
        A::BkRef(n - 1)
    }
}

fn class_ranges(name: &[u8]) -> Option<Vec<(u8, u8)>> {
    let mk = |lo: u8, hi: u8| (lo, hi);
    Some(match name {
        b"alpha" => vec![mk(b'a', b'z'), mk(b'A', b'Z')],
        b"digit" => vec![mk(b'0', b'9')],
        b"alnum" => vec![mk(b'a', b'z'), mk(b'A', b'Z'), mk(b'0', b'9')],
        b"upper" => vec![mk(b'A', b'Z')],
        b"lower" => vec![mk(b'a', b'z')],
        b"space" => vec![
            mk(b' ', b' '),
            mk(b'\t', b'\t'),
            mk(b'\n', b'\n'),
            mk(b'\x0B', b'\x0B'),
            mk(b'\x0C', b'\x0C'),
            mk(b'\r', b'\r'),
        ],
        b"blank" => vec![mk(b' ', b' '), mk(b'\t', b'\t')],
        b"cntrl" => vec![mk(0x00, 0x1F), mk(0x7F, 0x7F)],
        b"punct" => vec![mk(b'!', b'/'), mk(b':', b'@'), mk(b'[', b'`'), mk(b'{', b'~')],
        b"xdigit" => vec![mk(b'0', b'9'), mk(b'a', b'f'), mk(b'A', b'F')],
        b"word" => vec![mk(b'a', b'z'), mk(b'A', b'Z'), mk(b'0', b'9'), mk(b'_', b'_')],
        b"graph" => vec![mk(0x21, 0x7E)],
        b"print" => vec![mk(0x20, 0x7E)],
        b"ascii" => vec![mk(0x00, 0x7F)],
        _ => return None,
    })
}

fn finish_seq(mut items: Vec<A>) -> Result<A, &'static str> {
    if items.is_empty() {
        // Empty branches are diagnosed by the caller; an empty group
        // body (`()`) is a valid empty match.
        Ok(A::Empty)
    } else if items.len() == 1 {
        Ok(items.pop().unwrap())
    } else {
        Ok(A::Seq(items))
    }
}

/// Scan a `{...}` interval starting at `s[start] == '{'`.
enum Interval {
    /// Well-formed `{m}`, `{m,}` or `{m,n}`.
    Ok {
        lo: usize,
        hi: Option<usize>,
        end: usize,
    },
    /// Malformed; `end` is where parsing may resume.
    Err {
        msg: &'static str,
        end: usize,
    },
    /// Not an interval at all; treat the `{` as a literal.
    Lit {
        end: usize,
    },
}

/// Scan an interval starting at `start` (the `{` position). BSD rules:
/// `{m}` / `{m,}` / `{m,n}` are intervals when m, n <= 255 and m <= n;
/// `{,n}`, `{}`, and `{x...}` are a literal `{` (one byte consumed);
/// malformed text after the numbers is an error.
fn scan_interval(s: &[u8], start: usize, close_esc: bool) -> Interval {
    /// Match the terminator: `}` (ERE) or `\}` (BRE); returns end.
    fn is_close(s: &[u8], i: usize, esc: bool) -> Option<usize> {
        if esc {
            if i + 1 < s.len() && s[i] == b'\\' && s[i + 1] == b'}' {
                return Some(i + 2);
            }
        } else if i < s.len() && s[i] == b'}' {
            return Some(i + 1);
        }
        None
    }
    let mut i = start + 1;
    let mut lo: u32 = 0;
    let mut nd = 0;
    while i < s.len() && s[i].is_ascii_digit() {
        nd += 1;
        lo = (lo * 10 + (s[i] - b'0') as u32).min(999_999);
        i += 1;
    }
    if nd == 0 && close_esc && i < s.len() && s[i] == b',' {
        // BRE `{,n}`: BSD rejects (ERE keeps it literal).
        return Interval::Err {
            msg: "invalid repetition count(s)",
            end: start + 1,
        };
    }
    if nd == 0 {
        return Interval::Lit { end: start + 1 };
    }
    if let Some(end) = is_close(s, i, close_esc) {
        if lo > 255 {
            return Interval::Err {
                msg: "maximum repetition exceeds 255",
                end,
            };
        }
        return Interval::Ok {
            lo: lo as usize,
            hi: Some(lo as usize),
            end,
        };
    }
    if i < s.len() && s[i] == b',' {
        i += 1;
        let mut h: u32 = 0;
        let mut nd2 = 0;
        while i < s.len() && s[i].is_ascii_digit() {
            nd2 += 1;
            h = (h * 10 + (s[i] - b'0') as u32).min(999_999);
            i += 1;
        }
        if let Some(end) = is_close(s, i, close_esc) {
            if lo > 255 || (nd2 > 0 && h > 255) {
                return Interval::Err {
                    msg: "maximum repetition exceeds 255",
                    end,
                };
            }
            if nd2 > 0 && h < lo {
                return Interval::Err {
                    msg: "invalid repetition count(s)",
                    end,
                };
            }
            return Interval::Ok {
                lo: lo as usize,
                hi: if nd2 == 0 { None } else { Some(h as usize) },
                end,
            };
        }
        if s[i..].iter().any(|&c| c == b'}') {
            return Interval::Err {
                msg: "invalid repetition count(s)",
                end: i.min(s.len()),
            };
        }
        return Interval::Err {
            msg: "braces not balanced",
            end: i.min(s.len()),
        };
    }
    if s[i..].iter().any(|&c| c == b'}') {
        Interval::Err {
            msg: "invalid repetition count(s)",
            end: i.min(s.len()),
        }
    } else {
        Interval::Err {
            msg: "braces not balanced",
            end: i.min(s.len()),
        }
    }
}
// ---------------------------------------------------------------------------
// Lowering: AST -> flat instruction list
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
#[derive(Debug)]
enum I {
    Lit(u8),
    /// A byte set (negation lives in `Machine::classes`).
    Class {
        idx: usize,
    },
    Any {
        dot_all: bool,
    },
    AStart,
    AEnd,
    Bnd(bool),
    WbStart,
    WbEnd,
    WbByte(bool),
    Split {
        a: usize,
        b: usize,
    },
    /// Zero-width fall-through (a true no-op; never a branch).
    Eps,
    GOpen {
        grp: usize,
    },
    GClose {
        grp: usize,
    },
    BkRef {
        grp: usize,
    },
    Match,
}

pub struct Machine {
    v: Vec<I>,
    classes: Vec<(Box<[u8]>, bool)>,
    first: First,
    can_empty: bool,
    ngroups: usize,
    consumes: bool,
    has_bkref: bool,
    /// Index of the unique terminal instruction.
    terminal: usize,
    /// A pattern with no branch in it: one literal run, maybe with ranges and
    /// anchors. Trying a start in such a machine cannot cost more than the
    /// pattern length, so walking the line once from every position is the
    /// cheap thing to do and the reachability pass below would only add a
    /// second walk.
    simple: bool,
    /// Set when a pattern with back references gave up because matching it
    /// would have taken more steps than the engine allows. The tool reports
    /// the pattern rather than answering it wrongly.
    over: core::cell::Cell<bool>,
    /// For every instruction, the groups whose span a back reference still
    /// reachable from it can look at, one bit per group. Two arrivals at one
    /// instruction and one position differ whenever these spans differ, and
    /// the back-tracking memo keys on them and nothing else.
    live_groups: Vec<u64>,
    /// For every instruction: the id (1-based) of the repetition it belongs
    /// to when that repetition sits in a later, non-empty arm of an
    /// alternation, else 0. See `late_jump`.
    opof: Vec<u16>,
    /// For every instruction: true when it is a `.` standing in an
    /// alternation arm that holds nothing but dots. A match ending on one of
    /// these is the kind the BSD matcher pulls forward; see `late_jump`.
    puredot: Vec<bool>,
    /// True when any instruction carries an eligible `opof` id.
    late_present: bool,
    /// The pass's shortcut through the zero-width instructions: for each
    /// instruction, the handful of instructions a walk standing here can
    /// reach without taking a byte, with every unconditional hop already
    /// crossed. `seg_off` and `seg_cnt` say where each instruction's list
    /// sits in `seg`. Empty when the lists did not fit the budget, and the
    /// pass then walks instruction by instruction as it always did.
    seg: Vec<u32>,
    seg_off: Vec<u32>,
    seg_cnt: Vec<u8>,
    /// The between-line yield check the tool installed, if any.
    poll: core::cell::Cell<Option<RawPoll>>,
}

/// The caller's between-line check, with its closure type erased: the same
/// thing `sed_run` and `grep_input` call between lines. The matcher calls it
/// every 64 Ki steps over a line, and a true return stops the search.
#[derive(Clone, Copy)]
struct RawPoll {
    data: *mut (),
    call: unsafe fn(*mut ()) -> bool,
}

unsafe fn raw_poll<P: FnMut() -> bool>(data: *mut ()) -> bool {
    // SAFETY: `Regex::attach_yield` stored the address of a live `&mut P`
    // borrow, and the caller keeps that borrow alive for as long as matches
    // run through this machine, which is the span it owns the poll for.
    unsafe { (*(data as *mut P))() }
}

impl Machine {
    /// Whether a check is installed and says the line must give way now.
    #[inline]
    fn poll_now(&self) -> bool {
        match self.poll.get() {
            Some(p) => unsafe { (p.call)(p.data) },
            None => false,
        }
    }

    /// Count one step, and on every 64 Ki-th of them ask the installed check.
    #[inline]
    fn gave_way(&self, steps: &mut u32) -> bool {
        if self.poll.get().is_none() {
            return false;
        }
        *steps = steps.wrapping_add(1);
        (*steps & 0xFFFF) == 0 && self.poll_now()
    }
}

struct Lower {
    v: Vec<I>,
    classes: Vec<(Box<[u8]>, bool)>,
    fold: bool,
    /// `.` also covers a newline, which is how sed sees a pattern space.
    dot_all: bool,
    /// True while lowering an arm of an alternation that comes after the
    /// first and cannot match empty: a repetition lowered inside such an
    /// arm can make the matcher jump its match forward (see `late_jump`).
    late_br: bool,
    /// Instruction ranges of the repetitions found, kept only when they
    /// qualify: (first, last). `lower` flattens these into `opof`.
    ops: Vec<(usize, usize)>,
    /// True while lowering an alternation arm that is nothing but dots:
    /// the dots recorded below can pull a match over them.
    pd: bool,
    /// The instructions of the pure-dot dots found.
    pd_list: Vec<usize>,
}

/// Whether the alternation arm is nothing but plain `.`s in a row.
fn pure_branch(a: &A) -> bool {
    match a {
        A::Any { .. } => true,
        A::Seq(items) => items.iter().all(|x| pure_branch(x)),
        _ => false,
    }
}

/// Whether every match of `a` consumes at least one byte.
fn a_nonempty(a: &A) -> bool {
    match a {
        A::Lit(_) | A::Class { .. } | A::Any { .. } | A::WbByte(_) => true,
        A::Seq(items) => items.iter().any(a_nonempty),
        A::Alt(parts) => parts.iter().all(a_nonempty),
        A::Grp(_, inner) => a_nonempty(inner),
        A::Rep { lo, inner, .. } => *lo >= 1 && a_nonempty(inner),
        _ => false,
    }
}

/// How big the machine for this expression will be, counted in instructions and
/// without building any of it. Multiplication saturates, because the answer only
/// has to be bigger than the limit to matter.
fn machine_cost(a: &A) -> usize {
    let mut total = 0usize;
    let mut stack: Vec<(&A, usize)> = Vec::with_capacity(16);
    stack.push((a, 1));
    while let Some((n, m)) = stack.pop() {
        match n {
            A::Seq(v) | A::Alt(v) => {
                total = total.saturating_add(2 * m);
                stack.extend(v.iter().map(|c| (c, m)));
            }
            A::Grp(_, b) => {
                total = total.saturating_add(4 * m);
                stack.push((b, m));
            }
            A::Rep { lo, hi, inner } => {
                // `x*` and `x+` are a loop, so one copy; `{m,n}` and `{m,}` are
                // written out, so that many.
                let copies = match hi {
                    Some(h) => *h,
                    None => *lo,
                }
                .max(1);
                total = total.saturating_add(6 * m);
                stack.push((inner, m.saturating_mul(copies)));
            }
            A::Class { items, .. } => {
                total = total.saturating_add(m.saturating_mul(4 + items.len()));
            }
            _ => total = total.saturating_add(4 * m),
        }
        if total > MAX_STATES {
            return total;
        }
    }
    total
}

fn lower(a: A, ngroups: usize, fold: bool, dot_all: bool) -> Machine {
    let mut l = Lower {
        v: Vec::new(),
        classes: Vec::new(),
        fold,
        dot_all,
        late_br: false,
        ops: Vec::new(),
        pd: false,
        pd_list: Vec::new(),
    };
    let (_s, terminal) = lower_expr(&mut l, a);
    let v = l.v;
    let classes = l.classes;
    // Flatten the qualified repetition ranges into one id per instruction.
    // Ranges were recorded innermost first, so the first writer wins and an
    // instruction inside two repetitions belongs to the smaller one.
    let mut opof: Vec<u16> = vec![0u16; v.len()];
    let late_present = !l.ops.is_empty();
    for (id, (s0, e0)) in l.ops.into_iter().enumerate() {
        let id = id as u16 + 1;
        for k in (s0)..=(e0.min(v.len() - 1)) {
            if opof[k] == 0 {
                opof[k] = id;
            }
        }
    }
    let mut puredot: Vec<bool> = vec![false; v.len()];
    for ip in l.pd_list {
        if ip < puredot.len() {
            puredot[ip] = true;
        }
    }
    let mut m = Machine {
        v,
        classes,
        first: First::Any,
        can_empty: false,
        ngroups,
        consumes: false,
        has_bkref: false,
        terminal,
        simple: false,
        over: core::cell::Cell::new(false),
        live_groups: Vec::new(),
        opof,
        puredot,
        late_present,
        seg: Vec::new(),
        seg_off: Vec::new(),
        seg_cnt: Vec::new(),
        poll: core::cell::Cell::new(None),
    };
    m.has_bkref = m.v.iter().any(|i| matches!(i, I::BkRef { .. }));
    if !m.has_bkref {
        let (seg, seg_off, seg_cnt) = build_seg(&m.v);
        m.seg = seg;
        m.seg_off = seg_off;
        m.seg_cnt = seg_cnt;
    }
    m.simple = !m.has_bkref && !m.v.iter().any(|i| matches!(i, I::Split { .. }));
    m.can_empty = can_empty_at(&m.v, 0, m.terminal);
    m.consumes = m.v.iter().any(|i| matches!(
        i,
        I::Lit(_) | I::Class { .. } | I::Any { .. } | I::BkRef { .. } | I::WbByte(_)
    ));
    if m.has_bkref {
        m.live_groups = compute_live_groups(&m.v);
    }
    if !m.can_empty {
        m.first = first_bytes(&m.v, m.terminal, fold, &m.classes);
    }
    m
}

/// For every instruction, the groups a back reference reachable from it can
/// read. A back reference reads its own group and goes on, so the sets run
/// backwards from every `\N` through every way out of the instruction; they
/// only grow, and repeating the sweep until nothing changes ends after at
/// most a round per instruction.
fn compute_live_groups(v: &[I]) -> Vec<u64> {
    let n = v.len();
    let mut live = vec![0u64; n];
    let mut changed = true;
    while changed {
        changed = false;
        for q in (0..n).rev() {
            let mut l = match v[q] {
                I::Split { a, b } => succ(&live, a) | succ(&live, b),
                I::BkRef { grp } => {
                    let own = if grp < 9 { 1u64 << grp } else { 1u64 << 9 };
                    own | succ(&live, q + 1)
                }
                I::Match => 0,
                _ => succ(&live, q + 1),
            };
            l &= (1u64 << 10) - 1;
            if l != live[q] {
                live[q] = l;
                changed = true;
            }
        }
    }
    live
}

#[inline]
fn succ(live: &[u64], q: usize) -> u64 {
    *live.get(q).unwrap_or(&0)
}

/// Lower `a` appended to `l.v`; returns (start, end) where `end` is the
/// terminal of this sub-expression (a Match slot, to be relinked by the
/// enclosing construct).
fn lower_expr(l: &mut Lower, a: A) -> (usize, usize) {
    match a {
        A::Lit(c) => {
            let s = l.v.len();
            l.v.push(I::Lit(c));
            l.v.push(I::Match);
            (s, s + 1)
        }
        A::Class { items, neg } => {
            let mut set: Vec<u8> = (0..=255u16)
                .filter(|&b| {
                    let b = b as u8;
                    items.iter().any(|&(lo, hi)| lo <= hi && lo <= b && b <= hi)
                })
                .map(|b| b as u8)
                .collect();
            if l.fold {
                let mut ex = set.clone();
                for &b in &set {
                    ex.push(b.to_ascii_lowercase());
                    ex.push(b.to_ascii_uppercase());
                }
                set = ex;
            }
            set.sort_unstable();
            set.dedup();
            let idx = l.classes.len();
            l.classes.push((set.into_boxed_slice(), neg));
            let s = l.v.len();
            l.v.push(I::Class { idx });
            l.v.push(I::Match);
            (s, s + 1)
        }
        A::Any { dot_all } => {
            let s = l.v.len();
            l.v.push(I::Any { dot_all });
            l.v.push(I::Match);
            if l.pd {
                l.pd_list.push(s);
            }
            (s, s + 1)
        }
        A::AStart => {
            let s = l.v.len();
            l.v.push(I::AStart);
            l.v.push(I::Match);
            (s, s + 1)
        }
        A::AEnd => {
            let s = l.v.len();
            l.v.push(I::AEnd);
            l.v.push(I::Match);
            (s, s + 1)
        }
        A::Bnd(n) => {
            let s = l.v.len();
            l.v.push(I::Bnd(n));
            l.v.push(I::Match);
            (s, s + 1)
        }
        A::WbStart => {
            let s = l.v.len();
            l.v.push(I::WbStart);
            l.v.push(I::Match);
            (s, s + 1)
        }
        A::WbEnd => {
            let s = l.v.len();
            l.v.push(I::WbEnd);
            l.v.push(I::Match);
            (s, s + 1)
        }
        A::WbByte(n) => {
            let s = l.v.len();
            l.v.push(I::WbByte(n));
            l.v.push(I::Match);
            (s, s + 1)
        }
        A::BkRef(grp) => {
            let s = l.v.len();
            l.v.push(I::BkRef { grp });
            l.v.push(I::Match);
            (s, s + 1)
        }
        A::Empty => {
            let s = l.v.len();
            l.v.push(I::Match);
            (s, s)
        }
        A::Seq(items) => {
            let s = l.v.len();
            let mut last_e = s;
            for (i, it) in items.iter().enumerate() {
                let (_s2, e2) = lower_expr(l, it.clone());
                last_e = e2;
                if i + 1 < items.len() {
                    // Intermediate terminal: fall through.
                    l.v[e2] = I::Eps;
                }
            }
            (s, last_e)
        }
        A::Grp(idx, inner) => {
            let s = l.v.len();
            l.v.push(I::GOpen { grp: idx });
            let (_s2, e2) = lower_expr(l, *inner);
            // Replace the inner terminal with GClose, then a new Match.
            l.v[e2] = I::GClose { grp: idx };
            l.v.push(I::Match);
            (s, e2 + 1)
        }
        A::Alt(mut parts) => {
            if parts.len() == 1 {
                return lower_expr(l, parts.pop().unwrap());
            }
            let n = parts.len();
            let entry = l.v.len();
            // Placeholder entry split (fixed below).
            l.v.push(I::Split {
                a: entry + 1,
                b: entry + 1,
            });
            // Branch-selection chain: placeholder splits, patched after
            // the parts are lowered. Kept BEFORE the parts so that the
            // Alt's terminal (a dedicated Match after the last part) is
            // the last instruction of this construct — safe for Grp/Rep
            // to overwrite.
            let mut chain = Vec::new();
            for _ in 1..n {
                let j = l.v.len();
                l.v.push(I::Split {
                    a: j + 1,
                    b: j + 1,
                });
                chain.push(j);
            }
            let mut part_starts = Vec::new();
            let mut part_ends = Vec::new();
            let outer_late = l.late_br;
            let outer_pd = l.pd;
            for (k, p) in parts.iter().enumerate() {
                // A repetition in a later arm that cannot match empty can
                // pull a match forward; see `late_jump`.
                l.late_br = k >= 1 && a_nonempty(p);
                l.pd = pure_branch(p);
                let (s, e) = lower_expr(l, p.clone());
                part_starts.push(s);
                part_ends.push(e);
            }
            l.late_br = outer_late;
            l.pd = outer_pd;
            // Dedicated merge terminal: every part jumps here.
            let terminal = l.v.len();
            l.v.push(I::Match);
            for e in &part_ends {
                l.v[*e] = I::Split {
                    a: terminal,
                    b: terminal,
                };
            }
            // Patch the chain: chain[k-1] selects part k, then falls
            // through to chain[k] (or the last part for the final chain).
            for (k, j) in chain.iter().enumerate() {
                let part_k = k + 1;
                l.v[*j] = I::Split {
                    a: part_starts[part_k],
                    b: if part_k + 1 < n {
                        chain[part_k]
                    } else {
                        part_starts[n - 1]
                    },
                };
            }
            l.v[entry] = I::Split {
                a: part_starts[0],
                b: if n > 2 { chain[0] } else { part_starts[1] },
            };
            (entry, terminal)
        }
        A::Rep { lo, hi, inner } => {
            // Only repetitions that can run two or more times qualify; the
            // arm test rode in on `late_br`.
            let elig = l.late_br && hi.map_or(true, |h| h >= 2);
            let start_ip = l.v.len();
            let r = match (lo, hi) {
            (0, None) => {
                // a*
                let entry = l.v.len();
                l.v.push(I::Split {
                    a: entry + 1,
                    b: entry + 1,
                });
                let (s, e) = lower_expr(l, *inner);
                let t = l.v.len();
                l.v.push(I::Match);
                l.v[entry] = I::Split {
                    a: s,
                    b: t,
                };
                l.v[e] = I::Split {
                    a: s,
                    b: t,
                };
                (entry, t)
            }
            (0, Some(1)) => {
                // a?
                let entry = l.v.len();
                l.v.push(I::Split {
                    a: entry + 1,
                    b: entry + 1,
                });
                let (s, e) = lower_expr(l, *inner);
                let t = l.v.len();
                l.v.push(I::Match);
                l.v[entry] = I::Split {
                    a: s,
                    b: t,
                };
                l.v[e] = I::Eps;
                (entry, t)
            }
            (1, None) => {
                // a+
                let (s, e) = lower_expr(l, *inner);
                let jump = l.v.len();
                l.v.push(I::Split {
                    a: s,
                    b: jump + 1,
                });
                let t = l.v.len();
                l.v.push(I::Match);
                l.v[e] = I::Split {
                    a: s,
                    b: jump,
                };
                (s, t)
            }
            (_, None) => {
                // Unbounded {m,}: m copies; the loop point returns to the
                // LAST copy, so one loop iteration is exactly one extra
                // copy (returning to the first copy would re-run the
                // forced copies and desynchronize the machine).
                let m = lo.max(1);
                let entry = l.v.len();
                if lo == 0 {
                    l.v.push(I::Split {
                        a: entry + 1,
                        b: entry + 1,
                    });
                }
                let body_start = l.v.len();
                let mut starts: Vec<usize> = Vec::new();
                let mut ends: Vec<usize> = Vec::new();
                for _ in 0..m {
                    let (s, e) = lower_expr(l, (*inner).clone());
                    starts.push(s);
                    ends.push(e);
                }
                let loop_pt = l.v.len();
                let t = l.v.len() + 1;
                l.v.push(I::Split {
                    a: starts[m - 1],
                    b: t,
                });
                l.v.push(I::Match);
                for (k, &e) in ends.iter().enumerate() {
                    let k1 = k + 1;
                    // Copies are laid out back-to-back: the instruction
                    // right after copy k's end starts copy k+1.
                    let next = if k + 1 < m { e + 1 } else { loop_pt };
                    if k1 < lo {
                        // Forced continuation; straight to the next copy
                        // (k1 < lo <= m here).
                        l.v[e] = I::Eps;
                    } else {
                        l.v[e] = I::Split {
                            a: next,
                            b: t,
                        };
                    }
                }
                if lo == 0 {
                    l.v[entry] = I::Split {
                        a: body_start,
                        b: t,
                    };
                }
                (if lo == 0 { entry } else { body_start }, t)
            }
            _ => {
                // Finite {m,n}; n = 0 possible ({0,0} matches empty).
                let n = hi.unwrap_or(255);
                if n == 0 {
                    let entry = l.v.len();
                    l.v.push(I::Eps);
                    let t = l.v.len();
                    l.v.push(I::Match);
                    l.v[entry] = I::Eps;
                    return (entry, t);
                }
                let entry = l.v.len();
                if lo == 0 {
                    l.v.push(I::Split {
                        a: entry + 1,
                        b: entry + 1,
                    });
                }
                let body_start = l.v.len();
                let mut ends: Vec<usize> = Vec::new();
                for _ in 0..n {
                    let (_s, e) = lower_expr(l, (*inner).clone());
                    ends.push(e);
                }
                let t = l.v.len();
                l.v.push(I::Match);
                for (k, &e) in ends.iter().enumerate() {
                    let k1 = k + 1;
                    // The instruction right after this copy's end starts the
                    // next copy.
                    let next = e + 1;
                    if k1 < lo {
                        // Must take the next copy (straight through).
                        l.v[e] = I::Eps;
                    } else if k1 == n {
                        // Last copy; the terminal is right behind it.
                        l.v[e] = I::Eps;
                    } else {
                        // Stop here or take the next copy.
                        l.v[e] = I::Split {
                            a: t,
                            b: next,
                        };
                    }
                }
                if lo == 0 {
                    l.v[entry] = I::Split {
                        a: body_start,
                        b: t,
                    };
                }
                (if lo == 0 { entry } else { body_start }, t)
            }
            };
            if elig {
                l.ops.push((start_ip, r.1));
            }
            r
        }
    }
}

fn can_empty_at(v: &[I], from: usize, terminal: usize) -> bool {
    if from >= v.len() {
        return false;
    }
    let n = v.len();
    let mut seen = vec![false; n];
    let mut stack = vec![from];
    while let Some(p) = stack.pop() {
        if p >= n || seen[p] {
            continue;
        }
        seen[p] = true;
        if p == terminal {
            return true;
        }
        match v[p] {
            I::AStart | I::AEnd | I::Bnd(_) | I::WbStart | I::WbEnd | I::GOpen { .. } | I::GClose { .. } | I::Eps => {
                stack.push(p + 1);
            }
            I::Split { a, b } => {
                stack.push(a);
                stack.push(b);
            }
            _ => {}
        }
    }
    false
}

/// Which bytes a match can begin with. A branch whose arms begin with
/// different letters left this empty before, which is why an alternation
/// looked at every position in the line; the set below is the man page's own
/// advice and nothing cleverer than it. `Any` is always safe, because the
/// value only ever decides where a start cannot be.
#[derive(Clone, Debug, PartialEq)]
enum First {
    Any,
    One(u8),
    Set(Box<[u64; 4]>),
}

impl First {
    fn is_any(&self) -> bool {
        matches!(self, First::Any)
    }

    /// Whether a match may begin with this byte.
    #[inline]
    fn ok(&self, b: u8, fold: bool) -> bool {
        match self {
            First::Any => true,
            First::One(c) => byte_ok(*c, b, fold),
            First::Set(bits) => (bits[(b >> 6) as usize] >> (b & 63)) & 1 == 1,
        }
    }
}

/// Past this many possible first letters the test is not worth its cost, so the
/// prefilter is dropped rather than kept wide.
const FIRST_WIDE: u32 = 128;

/// The bytes a match can begin with, counted from the instruction list.
fn first_bytes(v: &[I], terminal: usize, fold: bool, classes: &[(Box<[u8]>, bool)]) -> First {
    fn put(bits: &mut [u64; 4], count: &mut u32, b: u8, fold: bool) {
        let set = |bits: &mut [u64; 4], count: &mut u32, b: u8| {
            let w = (b >> 6) as usize;
            let m = 1u64 << (b & 63);
            if bits[w] & m == 0 {
                bits[w] |= m;
                *count += 1;
            }
        };
        set(bits, count, b);
        if fold && b.is_ascii_alphabetic() {
            let c = if b.is_ascii_lowercase() { b - 32 } else { b + 32 };
            set(bits, count, c);
        }
    }
    let mut bits = [0u64; 4];
    let mut count = 0u32;
    let n = v.len();
    let mut seen = vec![false; n];
    let mut stack = vec![0usize];
    while let Some(p) = stack.pop() {
        if p >= n || seen[p] {
            continue;
        }
        seen[p] = true;
        match v[p] {
            I::AStart
            | I::AEnd
            | I::Bnd(_)
            | I::WbStart
            | I::WbEnd
            | I::GOpen { .. }
            | I::GClose { .. }
            | I::Eps => stack.push(p + 1),
            I::Split { a, b } => {
                stack.push(a);
                stack.push(b);
            }
            I::Lit(c) => put(&mut bits, &mut count, c, fold),
            I::Class { idx } => {
                let (set, neg) = &classes[idx];
                for b in 0..=255u32 {
                    if class_hit(set, *neg, b as u8) {
                        put(&mut bits, &mut count, b as u8, fold);
                    }
                }
            }
            I::Any { dot_all } => {
                for b in 0..=255u32 {
                    if dot_all || b != 10 {
                        put(&mut bits, &mut count, b as u8, fold);
                    }
                }
            }
            I::WbByte(not) => {
                for b in 0..=255u32 {
                    if is_word(b as u8) != not {
                        put(&mut bits, &mut count, b as u8, fold);
                    }
                }
            }
            I::BkRef { .. } => return First::Any,
            I::Match => {
                if p == terminal {
                    // A way to the end that took no byte at all: no prefilter.
                    return First::Any;
                }
            }
        }
        if count > FIRST_WIDE {
            return First::Any;
        }
    }
    let mut only: Option<u8> = None;
    for b in 0..=255u32 {
        let b = b as u8;
        if bits[(b >> 6) as usize] >> (b & 63) & 1 == 1 {
            if only.is_some() {
                return First::Set(Box::new(bits));
            }
            only = Some(b);
        }
    }
    match only {
        Some(b) => First::One(b),
        None => First::Any,
    }
}

// ---------------------------------------------------------------------------
// Epsilon-closure helpers
// ---------------------------------------------------------------------------

#[inline]
fn at_bnd(t: &[u8], p: usize) -> bool {
    let before = p > 0 && is_word(t[p - 1]);
    let after = p < t.len() && is_word(t[p]);
    before != after
}

#[inline]
fn at_wb_start(t: &[u8], p: usize) -> bool {
    p < t.len() && is_word(t[p]) && (p == 0 || !is_word(t[p - 1]))
}

#[inline]
fn at_wb_end(t: &[u8], p: usize) -> bool {
    p > 0 && is_word(t[p - 1]) && (p == t.len() || !is_word(t[p]))
}

#[inline]
fn at_word_byte(t: &[u8], p: usize) -> bool {
    p < t.len() && is_word(t[p])
}

fn class_hit(set: &[u8], neg: bool, b: u8) -> bool {
    set.contains(&b) != neg
}


fn nfa_closure_step(
    q: usize,
    pos: usize,
    stack: &mut Vec<(usize, Groups)>,
    v: &[I],
    t: &[u8],
    gq: Groups,
) {
    match v[q] {
        I::AStart => {
            if pos == 0 {
                stack.push((q + 1, gq));
            }
        }
        I::AEnd => {
            if pos == t.len() {
                stack.push((q + 1, gq));
            }
        }
        I::Bnd(not) => {
            if at_bnd(t, pos) != not {
                stack.push((q + 1, gq));
            }
        }
        I::WbStart => {
            if at_wb_start(t, pos) {
                stack.push((q + 1, gq));
            }
        }
        I::WbEnd => {
            if at_wb_end(t, pos) {
                stack.push((q + 1, gq));
            }
        }
        I::GOpen { grp } => {
            let mut g2 = gq;
            if grp < g2.len() {
                g2[grp] = (pos, pos);
            }
            stack.push((q + 1, g2));
        }
        I::GClose { grp } => {
            let mut g2 = gq;
            if grp < g2.len() {
                g2[grp] = (g2[grp].0, pos);
            }
            stack.push((q + 1, g2));
        }
        I::Split { a, b } => {
            stack.push((a, gq.clone()));
            stack.push((b, gq));
        }
        I::Eps => {
            stack.push((q + 1, gq));
        }
        _ => {}
    }
}

/// A Bt-executor frame: a position, an instruction, and group spans.
pub(crate) struct BtFrame {
    pub pos: usize,
    pub ip: usize,
    pub g: Groups,
}

/// Epsilon closure for the backtracking executor. Frames go on the run's
/// stack; an arrival the memo says was expanded already — the same
/// instruction at the same position with the same live group spans — is not
/// put there twice.
fn closure_bt(run: &mut BtRun, m: &Machine, p0: usize, pos: usize, g0: Groups) {
    let n = run.v.len();
    run.clo_stamp = run.clo_stamp.wrapping_add(1);
    if run.clo_stamp == 0 {
        for x in run.clo_seen.iter_mut() {
            *x = 0;
        }
        run.clo_stamp = 1;
    }
    let stamp = run.clo_stamp;
    run.clo_stack.push((p0, g0));
    while let Some((q, gq)) = run.clo_stack.pop() {
        if q >= n || run.clo_seen[q] == stamp || run.memo.probe(m, q, pos, &gq) {
            continue;
        }
        run.clo_seen[q] = stamp;
        run.stack.push(BtFrame {
            pos,
            ip: q,
            g: gq.clone(),
        });
        nfa_closure_step(q, pos, &mut run.clo_stack, run.v, run.t, gq);
    }
}

// ---------------------------------------------------------------------------
// NFA executor (no back-references). One start position at a time: the
// first start with any match wins (leftmost), with its longest end.
// ---------------------------------------------------------------------------

/// A group vector pair, as the matcher carries them.
/// The group spans a walk carries, six of them living inside the walk's
/// own frame: with a pattern of a few groups the whole thread is one value,
/// and the back tracker's per-byte cost stops being a malloc and a free.
/// Past six the machine is wider than this, and the spans go on the heap.
pub(crate) enum Groups {
    Inline { n: u8, v: [(usize, usize); GROUPS_INLINE] },
    Outer(Vec<(usize, usize)>),
}

const GROUPS_INLINE: usize = 6;

impl Groups {
    /// All groups unmatched, which is what a walk begins with.
    fn new(count: usize) -> Groups {
        if count <= GROUPS_INLINE {
            Groups::Inline { n: count as u8, v: [(usize::MAX, usize::MAX); GROUPS_INLINE] }
        } else {
            Groups::Outer(vec![(usize::MAX, usize::MAX); count])
        }
    }

    fn into_vec(self) -> Vec<(usize, usize)> {
        match self {
            Groups::Inline { n, v } => v[..n as usize].to_vec(),
            Groups::Outer(x) => x,
        }
    }
}

impl Clone for Groups {
    fn clone(&self) -> Groups {
        match self {
            Groups::Inline { n, v } => Groups::Inline { n: *n, v: *v },
            Groups::Outer(x) => Groups::Outer(x.clone()),
        }
    }
}

impl core::ops::Deref for Groups {
    type Target = [(usize, usize)];
    fn deref(&self) -> &[(usize, usize)] {
        match self {
            Groups::Inline { n, v } => &v[..*n as usize],
            Groups::Outer(x) => x,
        }
    }
}

impl core::ops::DerefMut for Groups {
    fn deref_mut(&mut self) -> &mut [(usize, usize)] {
        match self {
            Groups::Inline { n, v } => &mut v[..*n as usize],
            Groups::Outer(x) => x,
        }
    }
}

/// Whether group vector `x` is the one POSIX prefers over `y`: the longest first
/// group, then the longest second, and so on.
fn vec_better(x: &[(usize, usize)], y: &[(usize, usize)]) -> bool {
    for (a, b) in x.iter().zip(y.iter()) {
        let ka = if a.0 == usize::MAX { 0 } else { a.1 - a.0 };
        let kb = if b.0 == usize::MAX { 0 } else { b.1 - b.0 };
        if ka != kb {
            return ka > kb;
        }
    }
    false
}

/// The epsilon closure of the states of `m` reachable at `pos`, for
/// `may_match`: instructions only, no group spans.
fn reach_closure(
    m: &Machine,
    t: &[u8],
    pos: usize,
    seeds: &[usize],
    live: &mut Vec<usize>,
    stack: &mut Vec<usize>,
    seen: &mut Vec<u32>,
    stamp: &mut u32,
) {
    // One stamp per position: the states reached by the byte just taken are a
    // different set from the ones seeded at the position before it, even though
    // they are the same instructions.
    if *stamp == u32::MAX {
        for x in seen.iter_mut() {
            *x = 0;
        }
        *stamp = 0;
    }
    *stamp += 1;
    let stamp = *stamp;
    let v = &m.v;
    let n = t.len();
    stack.extend(seeds.iter().copied());
    {
        while let Some(x) = stack.pop() {
            if x >= v.len() || seen[x] == stamp {
                continue;
            }
            seen[x] = stamp;
            live.push(x);
            match v[x] {
                I::AStart => {
                    if pos == 0 {
                        stack.push(x + 1);
                    }
                }
                I::AEnd => {
                    if pos == n {
                        stack.push(x + 1);
                    }
                }
                I::Bnd(not) => {
                    if at_bnd(t, pos) != not {
                        stack.push(x + 1);
                    }
                }
                I::WbStart => {
                    if at_wb_start(t, pos) {
                        stack.push(x + 1);
                    }
                }
                I::WbEnd => {
                    if at_wb_end(t, pos) {
                        stack.push(x + 1);
                    }
                }
                I::GOpen { .. } | I::GClose { .. } | I::Eps => {
                    stack.push(x + 1);
                }
                I::Split { a, b } => {
                    stack.push(a);
                    stack.push(b);
                }
                I::BkRef { .. } => {
                    stack.push(x + 1);
                }
                _ => {}
            }
        }
    }
}

/// Whether the machine can match anything, anywhere in this part of the line.
///
/// Every position is seeded, no group spans are kept and no thread is stored
/// twice, so this is one reachability walk of the line, whatever the pattern.
/// It answers no only when nothing matches, which is the case that would
/// otherwise be answered by trying a start at every position — `(a|a)*b` on a
/// line of nothing but `a` would look at a hundred thousand starts, each
/// running to the end of the line. Where it says yes the real matcher runs, so
/// a pattern with back references may be thought possible here and fail there.
fn may_match(m: &Machine, t: &[u8], from: usize, fold: bool) -> bool {
    let n = t.len();
    let v = &m.v;
    let terminal = m.terminal;
    let mut live: Vec<usize> = Vec::new();
    let mut next: Vec<usize> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    let mut seen: Vec<u32> = vec![0u32; v.len()];
    let mut stamp = 0u32;
    let mut steps = 0u32;
    let mut pos = from.min(n);
    loop {
        if m.gave_way(&mut steps) {
            return false;
        }
        if stamp == u32::MAX {
            for x in seen.iter_mut() {
                *x = 0;
            }
            stamp = 0;
        }
        stamp += 1;
        // Seed here, unless the first byte says no start here can work.
        let may = m.first.is_any() || (pos < n && m.first.ok(t[pos], fold));
        let seeds = [0usize];
        if may {
            reach_closure(m, t, pos, &seeds, &mut live, &mut stack, &mut seen, &mut stamp);
        }
        if live.iter().any(|&q| q == terminal) {
            return true;
        }
        if pos == n {
            return false;
        }
        next.clear();
        for i in 0..live.len() {
            let q = live[i];
            let ok = match v[q] {
                I::Lit(c) => {
                    if fold && c.is_ascii_alphabetic() {
                        t[pos].to_ascii_lowercase() == c.to_ascii_lowercase()
                    } else {
                        t[pos] == c
                    }
                }
                I::Class { idx } => {
                    let (set, nneg) = &m.classes[idx];
                    class_hit(set, *nneg, t[pos])
                }
                I::Any { dot_all } => dot_all || t[pos] != b'\n',
                I::WbByte(not) => at_word_byte(t, pos) != not,
                I::BkRef { .. } => true,
                _ => false,
            };
            if ok {
                if matches!(v[q], I::BkRef { .. }) {
                    next.push(q);
                }
                next.push(q + 1);
            }
        }
        live.clear();
        pos += 1;
        reach_closure(m, t, pos, &next, &mut live, &mut stack, &mut seen, &mut stamp);
        if live.iter().any(|&q| q == terminal) {
            return true;
        }
    }
}

/// Add the epsilon closure of `ip` to `threads`, keeping one group vector per
/// instruction: the one POSIX prefers. Two derivations reaching the same
/// instruction with the same spans are one thread, which is what stops `(a|a)*`
/// from doubling the work at every character.
#[allow(clippy::too_many_arguments)]
fn closure_add(
    threads: &mut Vec<(usize, Groups)>,
    seen: &mut Vec<u32>,
    stamp: &mut u32,
    stack: &mut Vec<(usize, Groups)>,
    ip: usize,
    pos: usize,
    v: &[I],
    t: &[u8],
    g: Groups,
) {
    let n = v.len();
    if seen.len() < n {
        seen.resize(n, 0);
    }
    if *stamp == u32::MAX {
        for x in seen.iter_mut() {
            *x = 0;
        }
        *stamp = 0;
    }
    *stamp += 1;
    let my = *stamp;
    stack.push((ip, g));
    while let Some((q, gq)) = stack.pop() {
        if q >= n || seen[q] == my {
            continue;
        }
        seen[q] = my;
        match threads.iter().position(|x| x.0 == q) {
            Some(i) => {
                if vec_better(&gq, &threads[i].1) {
                    threads[i].1 = gq.clone();
                }
            }
            None => threads.push((q, gq.clone())),
        }
        nfa_closure_step(q, pos, stack, v, t, gq);
    }
}

/// Where the machine goes from here with one byte taken.
fn step_one(th: &(usize, Groups), v: &[I], m: &Machine, t: &[u8], pos: usize, fold: bool) -> Option<(usize, Groups)> {
    let ok = match v[th.0] {
        I::Lit(c) => {
            if fold && c.is_ascii_alphabetic() {
                t[pos].to_ascii_lowercase() == c.to_ascii_lowercase()
            } else {
                t[pos] == c
            }
        }
        I::Class { idx } => {
            let (set, nneg) = &m.classes[idx];
            class_hit(set, *nneg, t[pos])
        }
        I::Any { dot_all } => dot_all || t[pos] != b'\n',
        I::WbByte(not) => at_word_byte(t, pos) != not,
        I::BkRef { .. } => true,
        _ => false,
    };
    if ok {
        Some((th.0 + 1, th.1.clone()))
    } else {
        None
    }
}

/// Match a machine that has no branch in it, which is to say a plain sequence
/// of bytes, ranges and anchors.
///
/// There is exactly one way such a machine can match from a given position, so
/// the thread machinery is pure cost: one walk of the instruction list per
/// start, with no vectors to build. The first byte of the pattern is searched
/// for a byte at a time, which is what makes `grep alpha` a scan of the line
/// and not a search of the machine.
fn simple_run(
    m: &Machine,
    t: &[u8],
    from: usize,
    fold: bool,
    caps: bool,
) -> Option<(usize, usize, Groups)> {
    let n = t.len();
    let v = &m.v;
    let g0: Groups = if caps {
        Groups::new(m.ngroups.max(1))
    } else {
        Groups::new(0)
    };
    let mut pos = from.min(n);
    let mut steps = 0u32;
    loop {
        if m.gave_way(&mut steps) {
            return None;
        }
        if !m.first.is_any() {
            // The machine takes a byte to begin with, so a position whose byte
            // cannot start it is passed over, and the end of the line holds no
            // start at all.
            while pos < n && !m.first.ok(t[pos], fold) {
                pos += 1;
            }
            if pos == n {
                return None;
            }
        } else if pos > n {
            return None;
        }
        let mut g = g0.clone();
        let mut ip = 0usize;
        let mut p = pos;
        let mut ok = true;
        while ip < v.len() {
            match v[ip] {
                I::Lit(c) => {
                    if p < n
                        && (t[p] == c
                            || (fold && c.is_ascii_alphabetic()
                                && t[p].to_ascii_lowercase() == c.to_ascii_lowercase()))
                    {
                        p += 1;
                    } else {
                        ok = false;
                    }
                }
                I::Class { idx } => {
                    let (set, nneg) = &m.classes[idx];
                    if p < n && class_hit(set, *nneg, t[p]) {
                        p += 1;
                    } else {
                        ok = false;
                    }
                }
                I::Any { dot_all } => {
                    if p < n && (dot_all || t[p] != b'\n') {
                        p += 1;
                    } else {
                        ok = false;
                    }
                }
                I::WbByte(not) => {
                    if p < n && at_word_byte(t, p) != not {
                        p += 1;
                    } else {
                        ok = false;
                    }
                }
                I::AStart => {
                    if p != 0 {
                        ok = false;
                    }
                }
                I::AEnd => {
                    if p != n {
                        ok = false;
                    }
                }
                I::Bnd(not) => {
                    if at_bnd(t, p) == not {
                        ok = false;
                    }
                }
                I::WbStart => {
                    if !at_wb_start(t, p) {
                        ok = false;
                    }
                }
                I::WbEnd => {
                    if !at_wb_end(t, p) {
                        ok = false;
                    }
                }
                I::GOpen { grp } => {
                    if grp < g.len() {
                        g[grp] = (p, p);
                    }
                }
                I::GClose { grp } => {
                    if grp < g.len() {
                        g[grp] = (g[grp].0, p);
                    }
                }
                I::Eps => {}
                I::Match => {}
                // A branch or a back reference is not simple, and the caller
                // does not come here for those.
                I::Split { .. } | I::BkRef { .. } => ok = false,
            }
            if !ok {
                break;
            }
            if matches!(v[ip], I::Match) {
                return Some((pos, p, if caps { g } else { g0.clone() }));
            }
            ip += 1;
        }
        pos += 1;
    }
}

/// The matcher for a pattern with no back references.
///
/// One pass over the line decides the span: every start that is still
/// possible walks along with the byte, one entry per instruction, the
/// smallest start winning, a new start seeded at every position while no
/// match has been found. Once a match is seen the later starts are dropped
/// and none are seeded, so what is left is the leftmost start and how far it
/// can reach. The cost is the line times the instructions, whatever the
/// line: `a*b` on a line of a's is one walk of it, not ten thousand.
///
/// A caller that wants group spans gets a second run over just the span that
/// was found, from the start that won, with the group-carrying code: only
/// sed pays for the vectors, and only once.
fn nfa_run(
    m: &Machine,
    t: &[u8],
    from: usize,
    fold: bool,
    caps: bool,
) -> Option<(usize, usize, Groups)> {
    if m.simple {
        // One literal run: the walk over the line is already one pass over
        // it, and a cheap reachability pass would only walk it twice.
        if !may_match(m, t, from, fold) {
            return None;
        }
        return simple_run(m, t, from, fold, caps);
    }
    // One cheap reachability walk first, without starts or spans: it is
    // exact when there are no back references to stretch, and a line the
    // pattern cannot match at all is then answered by the walk that costs
    // least. The full pass only runs on lines that pay for it.
    if !may_match(m, t, from, fold) {
        return None;
    }
    let (s0, e0, tag) = nfa_pass(m, t, from, fold)?;
    // The BSD matcher can let a run-on repetition in a later arm of an
    // alternation pull the match forward over a dots-only arm of the same
    // alternation; see `late_jump`.
    let (s, e) = if m.late_present && (tag & 1) != 0 {
        late_jump(m, t, s0, e0, fold)
    } else {
        (s0, e0)
    };
    if !caps {
        return Some((s, e, Groups::new(0)));
    }
    match caps_pass(m, t, s, e, fold) {
        Some(g) => Some((s, e, g)),
        // The pass found the match, so it is there; if the span walk did not
        // agree on the groups, report the whole match unmatched rather than
        // say no to a line that answered yes.
        None => Some((s, e, Groups::new(m.ngroups.max(1)))),
    }
}

/// Whether `q` is the terminal with a start the POSIX order prefers over the
/// one held: a smaller start wins, and at the same start the further end.
/// `tag` says whether the byte that landed the walk here was a dot of a
/// dots-only arm, remembered for the best match held.
#[inline]
fn pass_note(
    m: &Machine,
    pos: usize,
    q: u32,
    s: usize,
    best: &mut Option<(usize, usize)>,
    tag: u8,
    best_tag: &mut u8,
) {
    if q as usize != m.terminal {
        return;
    }
    match *best {
        None => {
            *best = Some((s, pos));
            *best_tag = tag;
        }
        Some((bs, be)) => {
            if s < bs || (s == bs && pos > be) {
                *best = Some((s, pos));
                *best_tag = tag;
            } else if s == bs && pos == be {
                *best_tag |= tag;
            }
        }
    }
}

/// Add the thread (`start`, `ip0`) at position `pos` to `cur`, walking the
/// zero-width instructions. One entry per instruction: an arrival with a
/// start no smaller than the one kept is one thread too many, and one with a
/// smaller start takes the entry over and walks on, since it can go wherever
/// the larger one could and began earlier. Returns false when the line had
/// to give way.
#[allow(clippy::too_many_arguments)]
fn pass_add(
    m: &Machine,
    t: &[u8],
    pos: usize,
    ip0: u32,
    start: u32,
    tag0: u8,
    cur: &mut Vec<(u32, u32)>,
    cur_t: &mut Vec<u8>,
    at: &mut Vec<i32>,
    placed: &mut Vec<u32>,
    stack: &mut Vec<(u32, u32, u8)>,
    best: &mut Option<(usize, usize)>,
    best_tag: &mut u8,
    steps: &mut u32,
) -> bool {
    let v = &m.v;
    let n = v.len();
    stack.push((start, ip0, tag0));
    while let Some((s, q, tag)) = stack.pop() {
        if m.gave_way(steps) {
            return false;
        }
        let qi = q as usize;
        if qi >= n {
            continue;
        }
        // SAFETY: `qi` is in bounds by the line above, and `at`, `cur` hold
        // one slot per instruction and per placed thread.
        let idx = unsafe { *at.get_unchecked(qi) };
        if idx >= 0 {
            let iu = idx as usize;
            let kept = unsafe { cur.get_unchecked(iu).0 };
            if s > kept {
                continue;
            }
            if s == kept {
                // Same start at the same instruction again: the walk that
                // got here first stands, but the way it arrived joins the
                // one already noted.
                pass_note(m, pos, q, s as usize, best, tag, best_tag);
                continue;
            }
            unsafe {
                cur.get_unchecked_mut(iu).0 = s;
                *cur_t.get_unchecked_mut(iu) = tag;
            }
        } else {
            at[qi] = cur.len() as i32;
            placed.push(q);
            cur.push((s, q));
            cur_t.push(tag);
        }
        pass_note(m, pos, q, s as usize, best, tag, best_tag);
        match unsafe { *v.get_unchecked(qi) } {
            I::AStart => {
                if pos == 0 {
                    stack.push((s, q + 1, tag));
                }
            }
            I::AEnd => {
                if pos == t.len() {
                    stack.push((s, q + 1, tag));
                }
            }
            I::Bnd(not) => {
                if at_bnd(t, pos) != not {
                    stack.push((s, q + 1, tag));
                }
            }
            I::WbStart => {
                if at_wb_start(t, pos) {
                    stack.push((s, q + 1, tag));
                }
            }
            I::WbEnd => {
                if at_wb_end(t, pos) {
                    stack.push((s, q + 1, tag));
                }
            }
            I::GOpen { .. } | I::GClose { .. } | I::Eps => {
                stack.push((s, q + 1, tag));
            }
            I::Split { a, b } => {
                stack.push((s, b as u32, tag));
                stack.push((s, a as u32, tag));
            }
            _ => {}
        }
    }
    true
}

/// Where taking the byte at `pos` goes from instruction `q`, or 0 for
/// nowhere (no instruction 0 is ever the fall-through of a byte step).
#[inline]
fn pass_step(m: &Machine, q: u32, t: &[u8], pos: usize, fold: bool) -> u32 {
    let ok = match m.v[q as usize] {
        I::Lit(c) => {
            let b = t[pos];
            b == c
                || (fold && c.is_ascii_alphabetic()
                    && b.to_ascii_lowercase() == c.to_ascii_lowercase())
        }
        I::Class { idx } => {
            let (set, neg) = &m.classes[idx];
            class_hit(set, *neg, t[pos])
        }
        I::Any { dot_all } => dot_all || t[pos] != b'\n',
        I::WbByte(not) => at_word_byte(t, pos) != not,
        _ => false,
    };
    if ok {
        q + 1
    } else {
        0
    }
}

/// One anchored walk from `s0` only: returns the furthest end a match from
/// that start reaches, and whether any walk ending there took its last byte
/// through a qualified repetition (`opof` nonzero at the consuming
/// instruction). `late_jump` asks this for each interior start.
fn anchored_late_end(m: &Machine, t: &[u8], s0: usize, fold: bool, steps: &mut u64) -> Option<(usize, bool)> {
    let n = t.len();
    let ni = m.v.len();
    // Threads are (instruction, repetition of the last byte taken), one
    // entry per pair: a small chain hangs off each instruction.
    let mut head: Vec<u32> = vec![u32::MAX; ni];
    let mut slots: Vec<(u16, u32)> = Vec::new();
    let mut cur: Vec<(u32, u16)> = Vec::new();
    let mut nxt: Vec<(u32, u16)> = Vec::new();
    let mut stack: Vec<(u32, u16)> = Vec::new();
    let mut best: Option<(usize, bool)> = None;
    let mut pos = s0;
    // The start itself arrives as a thread at the first position.
    nxt.push((0, 0u16));
    loop {
        cur.clear();
        slots.clear();
        for i in 0..nxt.len() {
            let (q0, op0) = nxt[i];
            stack.push((q0, op0));
            while let Some((q, op)) = stack.pop() {
                *steps += 1;
                if *steps > 4_000_000 {
                    return None;
                }
                let qi = q as usize;
                if qi >= ni {
                    continue;
                }
                // Already here with the same repetition on the tail byte?
                let mut e = head[qi];
                let mut dup = false;
                while e != u32::MAX {
                    if slots[e as usize].0 == op {
                        dup = true;
                        break;
                    }
                    e = slots[e as usize].1;
                }
                if dup {
                    continue;
                }
                slots.push((op, head[qi]));
                head[qi] = (slots.len() - 1) as u32;
                cur.push((q, op));
                if qi == m.terminal as usize {
                    let elig = op != 0;
                    match best {
                        None => best = Some((pos, elig)),
                        Some((be, _)) => {
                            if pos > be {
                                best = Some((pos, elig));
                            } else if pos == be && elig {
                                best = Some((be, true));
                            }
                        }
                    }
                    continue;
                }
                match m.v[qi] {
                    I::AStart => {
                        if pos == 0 {
                            stack.push((q + 1, op));
                        }
                    }
                    I::AEnd => {
                        if pos == n {
                            stack.push((q + 1, op));
                        }
                    }
                    I::Bnd(not) => {
                        if at_bnd(t, pos) != not {
                            stack.push((q + 1, op));
                        }
                    }
                    I::WbStart => {
                        if at_wb_start(t, pos) {
                            stack.push((q + 1, op));
                        }
                    }
                    I::WbEnd => {
                        if at_wb_end(t, pos) {
                            stack.push((q + 1, op));
                        }
                    }
                    I::GOpen { .. } | I::GClose { .. } | I::Eps => {
                        stack.push((q + 1, op));
                    }
                    I::Split { a, b } => {
                        stack.push((b as u32, op));
                        stack.push((a as u32, op));
                    }
                    _ => {}
                }
            }
        }
        nxt.clear();
        for h in head.iter_mut() {
            *h = u32::MAX;
        }
        if pos == n {
            return best;
        }
        for i in 0..cur.len() {
            let (q, _op) = cur[i];
            let nq = pass_step(m, q, t, pos, fold);
            if nq != 0 {
                nxt.push((nq, m.opof[q as usize]));
            }
        }
        pos += 1;
    }
}

/// A run-on repetition in a later arm of an alternation — the `c+` of
/// `(..|c+)` — makes the BSD matcher answer with a match that starts inside
/// the leftmost one and runs past it: on `bccc` the pattern `(..|c+)` is
/// `(1,4)`, not the leftmost-longest `(0,2)`. The rule the probes show: the
/// winner holds unless a start strictly inside it reaches a longer match
/// whose last byte was taken by such a repetition; the first interior
/// start to do so wins, and the pull happens once, not to a fixed point.
/// `(c+|..)` does not pull, nor does a `(..|c*)` whose arm can go empty,
/// and `(..|c+d)` does not pull over the trailing `d` — which is what the
/// instruction marks built while lowering say, byte for byte.
fn late_jump(m: &Machine, t: &[u8], s: usize, e: usize, fold: bool) -> (usize, usize) {
    if e.saturating_sub(s) < 2 {
        return (s, e);
    }
    let mut steps = 0u64;
    for sp in s + 1..e {
        match anchored_late_end(m, t, sp, fold, &mut steps) {
            Some((e2, true)) if e2 > e => return (sp, e2),
            _ => {}
        }
    }
    (s, e)
}

/// Compile each instruction's byte-free futures for the pass. A walk at an
/// instruction either stands before something that consumes a byte, or gets
/// past zero-width instructions: literals, classes, dots, the terminal, and
/// the guards (`^`, `$`, the boundaries), whose verdict only the position
/// knows. The chain of unconditional hops in between is the same at every
/// position, so it is crossed once here, at the cost of a walk per
/// instruction that may visit at most a fistful of nodes. The guards are
/// left in the list, unevaluated: the pass asks them where it stands.
/// If any list outgrows the fist, or the walks get long, there is no list
/// at all and the pass walks the instructions themselves like it used to.
fn build_seg(v: &[I]) -> (Vec<u32>, Vec<u32>, Vec<u8>) {
    let n = v.len();
    let mut out: Vec<u32> = Vec::with_capacity(n * 2);
    let mut off: Vec<u32> = Vec::with_capacity(n + 1);
    let mut cnt: Vec<u8> = Vec::with_capacity(n);
    let mut buf: Vec<u32> = Vec::with_capacity(16);
    let mut stack: Vec<usize> = Vec::with_capacity(16);
    let mut seen: Vec<u32> = vec![0u32; n];
    let mut stamp = 0u32;
    for q in 0..n {
        stamp += 1;
        buf.clear();
        stack.push(q);
        let mut ok = true;
        while let Some(p) = stack.pop() {
            if seen[p] == stamp {
                continue;
            }
            seen[p] = stamp;
            match v[p] {
                I::Lit(_)
                | I::Class { .. }
                | I::Any { .. }
                | I::WbByte(_)
                | I::Match
                | I::AStart
                | I::AEnd
                | I::Bnd(_)
                | I::WbStart
                | I::WbEnd => {
                    if buf.len() >= 15 {
                        ok = false;
                        break;
                    }
                    buf.push(p as u32);
                }
                I::Eps | I::GOpen { .. } | I::GClose { .. } => {
                    if p + 1 < n {
                        stack.push(p + 1);
                    }
                }
                I::Split { a, b } => {
                    if stack.len() + 2 > 64 {
                        ok = false;
                        break;
                    }
                    stack.push(a as usize);
                    stack.push(b as usize);
                }
                I::BkRef { .. } => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok {
            return (Vec::new(), Vec::new(), Vec::new());
        }
        off.push(out.len() as u32);
        cnt.push(buf.len() as u8);
        out.extend_from_slice(&buf);
    }
    off.push(out.len() as u32);
    (out, off, cnt)
}

/// The same work as `pass_add` for a machine that has its closures
/// compiled: an arrival at `ip0` with start `s` and tag `tag0`, closed
/// over the byte-free futures. Only the guards are walked through one by
/// one, and only when they let the walk by.
fn seg_add(
    m: &Machine,
    t: &[u8],
    pos: usize,
    ip0: u32,
    start: u32,
    tag0: u8,
    cur: &mut Vec<(u32, u32)>,
    cur_t: &mut Vec<u8>,
    at: &mut Vec<i32>,
    placed: &mut Vec<u32>,
    stack: &mut Vec<(u32, u32, u8)>,
    best: &mut Option<(usize, usize)>,
    best_tag: &mut u8,
    steps: &mut u32,
) -> bool {
    let v = &m.v;
    let mut guard_rounds = 0u32;
    // The arrival's futures, one at a time: the first is taken here and
    // only a crowd of them goes on the stack.
    let o = m.seg_off[ip0 as usize] as usize;
    let c = m.seg_cnt[ip0 as usize] as usize;
    let mut q = match c {
        0 => return true,
        1 => m.seg[o],
        _ => {
            for k in o..o + c {
                stack.push((start, m.seg[k], tag0));
            }
            *steps = steps.wrapping_add(c as u32);
            match stack.pop() {
                Some(x) => x,
                None => return true,
            }
            .1
        }
    };
    let mut s = start;
    let mut tag = tag0;
    loop {
        let qi = q as usize;
        match v[qi] {
            I::Eps | I::GOpen { .. } | I::GClose { .. } | I::Split { .. } => {
                if m.gave_way(steps) {
                    return false;
                }
                let o = m.seg_off[qi] as usize;
                let c = m.seg_cnt[qi] as usize;
                if c == 1 {
                    q = m.seg[o];
                    continue;
                }
                for k in o..o + c {
                    stack.push((s, m.seg[k], tag));
                }
            }
            I::AStart | I::AEnd | I::Bnd(_) | I::WbStart | I::WbEnd => {
                guard_rounds += 1;
                if guard_rounds > 32 {
                    return false;
                }
                let pass = match v[qi] {
                    I::AStart => pos == 0,
                    I::AEnd => pos == t.len(),
                    I::Bnd(not) => at_bnd(t, pos) != not,
                    I::WbStart => at_wb_start(t, pos),
                    _ => at_wb_end(t, pos),
                };
                if pass {
                    let nx = qi + 1;
                    if nx < m.seg_off.len() {
                        let o = m.seg_off[nx] as usize;
                        let c = m.seg_cnt[nx] as usize;
                        for k in o..o + c {
                            stack.push((s, m.seg[k], tag));
                        }
                    }
                }
            }
            _ => {
                // A consuming instruction or the terminal: one entry per
                // instruction, the smaller start taking the place.
                let idx = at[qi];
                if idx < 0 {
                    at[qi] = cur.len() as i32;
                    placed.push(q);
                    cur.push((s, q));
                    cur_t.push(tag);
                    pass_note(m, pos, q, s as usize, best, tag, best_tag);
                } else {
                    let kept = cur[idx as usize].0;
                    if s < kept {
                        cur[idx as usize].0 = s;
                        cur_t[idx as usize] = tag;
                        pass_note(m, pos, q, s as usize, best, tag, best_tag);
                    } else if s == kept {
                        pass_note(m, pos, q, s as usize, best, tag, best_tag);
                    }
                }
            }
        }
        match stack.pop() {
            Some((ns, nq, nt)) => {
                s = ns;
                q = nq;
                tag = nt;
            }
            None => return true,
        }
    }
}

#[inline]
fn push_seg(m: &Machine, q: usize, stack: &mut Vec<(u32, u32, u8)>, s: u32, tag: u8) {
    if q + 1 >= m.seg_off.len() {
        return;
    }
    let o = m.seg_off[q] as usize;
    let c = m.seg_cnt[q] as usize;
    for k in (o..o + c).rev() {
        stack.push((s, m.seg[k], tag));
    }
}

/// One pass over the line, every live start walking with it: returns the
/// leftmost start, the furthest end that start reaches, and whether the byte
/// before that end was a dot of a dots-only alternation arm, or None.
fn nfa_pass(m: &Machine, t: &[u8], from: usize, fold: bool) -> Option<(usize, usize, u8)> {
    let n = t.len();
    let ni = m.v.len();
    // The threads at this position and at the next one, swapped as the line
    // goes on, with an index of where an instruction already has an entry in
    // each list. Nothing here grows with the text. Each thread carries the
    // one byte tag of `pass_note`: what kind of instruction took its last
    // byte.
    let mut cur: Vec<(u32, u32)> = Vec::new();
    let mut cur_t: Vec<u8> = Vec::new();
    let mut nxt: Vec<(u32, u32)> = Vec::new();
    let mut nxt_t: Vec<u8> = Vec::new();
    let mut at: Vec<i32> = vec![-1; ni];
    let mut at2: Vec<i32> = vec![-1; ni];
    let mut placed: Vec<u32> = Vec::new();
    let mut placed2: Vec<u32> = Vec::new();
    let mut stack: Vec<(u32, u32, u8)> = Vec::new();
    let has_seg = !m.seg_cnt.is_empty();
    let mut best: Option<(usize, usize)> = None;
    let mut best_tag = 0u8;
    let mut steps = 0u32;
    // A tool under way pays for the interrupt check; without one the pass
    // needs no step budget, since one entry per instruction bounds the work.
    let yielding = m.poll.get().is_some();
    let mut pos = from.min(n);
    loop {
        cur.clear();
        cur_t.clear();
        // The threads that took the last byte, closed over the zero-width
        // instructions here.
        for i in 0..nxt.len() {
            let (s, q) = nxt[i];
            let went = if has_seg {
                seg_add(
                    m, t, pos, q, s, nxt_t[i],
                    &mut cur, &mut cur_t, &mut at, &mut placed, &mut stack, &mut best, &mut best_tag, &mut steps,
                )
            } else {
                pass_add(
                    m, t, pos, q, s, nxt_t[i],
                    &mut cur, &mut cur_t, &mut at, &mut placed, &mut stack, &mut best, &mut best_tag, &mut steps,
                )
            };
            if !went {
                // The seg walk met more guards than it agreed to count.
                // This start position deserves the plain walk instead.
                if !has_seg || !pass_add(
                    m, t, pos, q, s, nxt_t[i],
                    &mut cur, &mut cur_t, &mut at, &mut placed, &mut stack, &mut best, &mut best_tag, &mut steps,
                ) {
                    return None;
                }
            }
        }
        nxt.clear();
        nxt_t.clear();
        for q in placed2.drain(..) {
            at2[q as usize] = -1;
        }
        // A new start here, unless a match has made later starts pointless
        // or the first letter says this one cannot work.
        let may = m.first.is_any() || (pos < n && m.first.ok(t[pos], fold));
        if best.is_none() && may {
            let went = if has_seg {
                seg_add(
                    m, t, pos, 0, pos as u32, 0,
                    &mut cur, &mut cur_t, &mut at, &mut placed, &mut stack, &mut best, &mut best_tag, &mut steps,
                )
            } else {
                pass_add(
                    m, t, pos, 0, pos as u32, 0,
                    &mut cur, &mut cur_t, &mut at, &mut placed, &mut stack, &mut best, &mut best_tag, &mut steps,
                )
            };
            if !went {
                if !has_seg || !pass_add(
                    m, t, pos, 0, pos as u32, 0,
                    &mut cur, &mut cur_t, &mut at, &mut placed, &mut stack, &mut best, &mut best_tag, &mut steps,
                ) {
                    return None;
                }
            }
        }
        // With a match held, no thread that began later can change it.
        if let Some((bs, _)) = best {
            let mut w = 0usize;
            for i in 0..cur.len() {
                let (s, q) = cur[i];
                if (s as usize) <= bs {
                    at[q as usize] = w as i32;
                    cur[w] = (s, q);
                    cur_t[w] = cur_t[i];
                    w += 1;
                }
            }
            cur.truncate(w);
            cur_t.truncate(w);
        }
        if pos == n || (cur.is_empty() && best.is_some()) {
            break;
        }
        // Take the byte into the list for the position after, one entry per
        // instruction, the smaller start winning.
        for i in 0..cur.len() {
            let (s, q) = cur[i];
            if yielding && m.gave_way(&mut steps) {
                return None;
            }
            let q2 = pass_step(m, q, t, pos, fold);
            if q2 == 0 {
                continue;
            }
            let nt = if matches!(m.v[q as usize], I::Any { .. }) && m.puredot[q as usize] {
                1u8
            } else {
                0u8
            };
            let j = at2[q2 as usize];
            if j >= 0 {
                if s < nxt[j as usize].0 {
                    nxt[j as usize].0 = s;
                    nxt_t[j as usize] = nt;
                } else if s == nxt[j as usize].0 {
                    nxt_t[j as usize] |= nt;
                }
            } else {
                at2[q2 as usize] = nxt.len() as i32;
                placed2.push(q2);
                nxt.push((s, q2));
                nxt_t.push(nt);
            }
        }
        for q in placed.drain(..) {
            at[q as usize] = -1;
        }
        pos += 1;
    }
    best.map(|(s, e)| (s, e, best_tag))
}

/// The group spans of the match the pass found: the old per-start thread
/// walk, once, at the winning start and no further than the end it reached.
fn caps_pass(m: &Machine, t: &[u8], sp: usize, upto: usize, fold: bool) -> Option<Groups> {
    let n = t.len();
    let v = &m.v;
    let terminal = m.terminal;
    let g0: Groups = Groups::new(m.ngroups.max(1));
    let mut seen: Vec<u32> = vec![0; v.len()];
    let mut stamp = 0u32;
    let mut stack: Vec<(usize, Groups)> = Vec::new();
    let mut active: Vec<(usize, Groups)> = Vec::new();
    let mut next: Vec<(usize, Groups)> = Vec::new();
    closure_add(&mut active, &mut seen, &mut stamp, &mut stack, 0, sp, v, t, g0.clone());
    let mut best_end: Option<usize> = None;
    let mut best_g: Groups = g0.clone();
    let mut pos = sp;
    let mut steps = 0u32;
    loop {
        if let Some(th) = active.iter().filter(|x| x.0 == terminal).max_by(|a, b| {
            if vec_better(&a.1, &b.1) {
                core::cmp::Ordering::Greater
            } else if vec_better(&b.1, &a.1) {
                core::cmp::Ordering::Less
            } else {
                core::cmp::Ordering::Equal
            }
        }) {
            if best_end.is_none() || pos > best_end.unwrap_or(0) {
                best_end = Some(pos);
                best_g = th.1.clone();
            }
        }
        if pos == n || pos == upto || active.is_empty() || m.gave_way(&mut steps) {
            break;
        }
        next.clear();
        for th in &active {
            if let Some(x) = step_one(th, v, m, t, pos, fold) {
                next.push(x);
            }
        }
        pos += 1;
        active.clear();
        for th in next.drain(..) {
            closure_add(&mut active, &mut seen, &mut stamp, &mut stack, th.0, pos, v, t, th.1);
        }
    }
    best_end.map(|_| best_g)
}

/// Whether `b` is the byte a machine with this first byte can begin on.
fn byte_ok(fb: u8, b: u8, fold: bool) -> bool {
    if fold && fb.is_ascii_alphabetic() {
        b.to_ascii_lowercase() == fb.to_ascii_lowercase()
    } else {
        b == fb
    }
}

fn sort_posix(gvecs: &mut [Groups]) {
    gvecs.sort_by(|x, y| {
        let kx: Vec<usize> = x.iter().map(|&(s, e)| if s == usize::MAX { 0 } else { e - s }).collect();
        let ky: Vec<usize> = y.iter().map(|&(s, e)| if s == usize::MAX { 0 } else { e - s }).collect();
        ky.cmp(&kx)
    });
}

// ---------------------------------------------------------------------------
// Backtracking executor (back-references): enumerates every derivation from
// the leftmost start; the longest end wins (POSIX). Bounded to keep
// pathological patterns from exploding.
// ---------------------------------------------------------------------------

const BT_LIMIT: usize = 65536;

/// Everything one back-tracking search keeps between frames: the step
/// budget, the memo, and the scratch lists the walk reuses so that a step
/// costs no allocation.
struct BtRun<'a> {
    v: &'a [I],
    t: &'a [u8],
    stack: Vec<BtFrame>,
    clo_stack: Vec<(usize, Groups)>,
    clo_seen: Vec<u32>,
    clo_stamp: u32,
    memo: BtMemo,
    budget: usize,
    steps: u32,
}

impl<'a> BtRun<'a> {
    fn new(m: &'a Machine, t: &'a [u8]) -> BtRun<'a> {
        let v = &m.v;

        BtRun {
            v,
            t,
            stack: Vec::new(),
            clo_stack: Vec::new(),
            clo_seen: vec![0u32; v.len()],
            clo_stamp: 0,
            memo: BtMemo::new(m, t.len()),
            // One budget for the whole search, not one per start, so the
            // work a pattern with back references does is bounded whatever
            // the line. A long line is cut off earlier than the machine can
            // hold its own memo: on those the search that must not answer
            // "no" answers "too complex", and quickly.
            budget: (BT_LIMIT * 40).min(300_000 + 8 * t.len()),
            steps: 0,
        }
    }
}

fn bt_search(
    m: &Machine,
    t: &[u8],
    from: usize,
    fold: bool,
) -> Option<(usize, usize, Groups)> {
    let n = t.len();
    let terminal = m.terminal;
    let g0 = Groups::new(m.ngroups.max(1));

    // With back references the line is first walked once with every \N read
    // as "anything" — that is what `may_match` does — and a line that cannot
    // match even then is over without a second look. What is left is walked
    // from every start in turn, leftmost first, as before.
    if !m.simple && !may_match(m, t, from, fold) {
        return None;
    }
    // One budget for the whole search, and bytes compared by a back
    // reference count in it too: the comparing, not the frames alone, is
    // where such a pattern spends its time.
    let mut run = BtRun::new(m, t);

    for sp in from.min(n)..=n {
        if !m.can_empty {
            if !m.first.is_any() && sp < n && !m.first.ok(t[sp], fold) {
                continue;
            }
        }

        run.stack.clear();
        closure_bt(&mut run, m, 0, sp, g0.clone());
        let mut best_end: Option<usize> = None;
        let mut best_g: Vec<Groups> = Vec::new();
        while let Some(f) = run.stack.pop() {
            if run.budget == 0 {
                // Refuse rather than answer from a part of the pattern space.
                m.over.set(true);
                return None;
            }
            run.budget -= 1;
            if m.gave_way(&mut run.steps) {
                return None;
            }
            if f.ip == terminal {
                match best_end {
                    None => {
                        best_end = Some(f.pos);
                        best_g = vec![f.g];
                    }
                    Some(be) if f.pos > be => {
                        best_end = Some(f.pos);
                        best_g = vec![f.g];
                    }
                    _ => best_g.push(f.g),
                }
                continue;
            }
            step_bt(&mut run, m, f, fold);
        }
        if let Some(end) = best_end {
            sort_posix(&mut best_g);
            return Some((sp, end, best_g.into_iter().next().unwrap_or_else(|| g0.clone())));
        }
    }
    None
}

/// The memo of the back-tracking walk: which arrivals it has already
/// expanded, so no choice is taken twice.
///
/// A repeated group reaches its branch point again at the same position
/// after one more turn, and each turn re-expands everything that follows
/// it. An arrival is one state of the walk, and its state is the
/// instruction, the position, and what the groups it can still look at
/// hold: two arrivals at one place with different spans in a group a back
/// reference will read are two different futures, and a memo that forgets
/// the spans answers "already done" to the second and loses the match —
/// which is how `^(.+),.*,\\1$` came to say "no" where the text says yes.
/// The key is that triple and nothing else.
///
/// The whole memo lives in `BT_MEMO_BYTES`. When it fills the walk goes on
/// without it, and the step budget then has the last word, which is a
/// refusal and never a wrong "no".
const BT_MEMO_BYTES: usize = 1 << 20;

struct BtMemo {
    /// Instruction to its memo slot; -1 where an instruction keeps no memo.
    slot: Vec<i16>,
    /// The buckets: the first entry of each chain, 1-based into the arena.
    table: Vec<u32>,
    mask: usize,
    /// The entries: a check, the next in the chain, then the key.
    arena: Vec<u32>,
    /// Words the arena may hold.
    cap: usize,
    /// True when the room is spent, or the spans do not fit a u32.
    dead: bool,
    /// True when every position fits thirteen bits, so a span packs into
    /// one word of the key instead of two.
    pack: bool,
}

/// A key is the instruction, the position, and two words per live group.
const MEMO_KEY_MAX: usize = 2 + 2 * 10;

impl BtMemo {
    fn new(m: &Machine, n: usize) -> BtMemo {
        let v = &m.v;
        let mut slot = vec![-1i16; v.len()];
        // Every instruction where a duplicate arrival could re-expand a
        // tail, while the line is short enough to afford keeping them all;
        // otherwise only the branch points and the back references, the
        // places a walk comes back to.
        let all = v.len().saturating_mul(n + 1) <= 60_000;
        let mut k = 0usize;
        for (i, ins) in v.iter().enumerate() {
            if all || matches!(ins, I::Split { .. } | I::BkRef { .. }) {
                slot[i] = k as i16;
                k += 1;
            }
        }
        // Positions share the arena's u32s with the unmatched marker, and a
        // machine too wide to hold a single bucket row is better off
        // without the memo than without an answer.
        if k == 0 || n + 2 >= u32::MAX as usize - 2 {
            return BtMemo {
                slot,
                table: Vec::new(),
                mask: 0,
                arena: Vec::new(),
                cap: 0,
                dead: true,
                pack: n < 8192,
            };
        }
        // Wide enough that the chains stay short even when the memo holds
        // an entry for every position of a long line.
        let mut bits = 8usize;
        while bits < 10 && v.len() > 1usize << (bits - 2) {
            bits += 1;
        }
        let want = 8 + (n >> 13).min(6);
        if want > bits {
            bits = want;
        }
        let table = vec![0u32; 1usize << bits];
        let mask = table.len() - 1;
        let cap = (BT_MEMO_BYTES - table.len() * 4) / 4;
        BtMemo {
            slot,
            table,
            mask,
            arena: Vec::new(),
            cap,
            dead: false,
            pack: n < 8192,
        }
    }

    /// The key of one arrival: instruction, position, and the span of every
    /// group whose back reference can still be reached from here, open
    /// starts of groups being filled included.
    fn make_key<'k>(
        m: &Machine,
        g: &[(usize, usize)],
        ip: usize,
        pos: usize,
        pack: bool,
        buf: &'k mut [u32; MEMO_KEY_MAX],
    ) -> &'k [u32] {
        buf[0] = ip as u32;
        buf[1] = pos as u32;
        let mut l = *m.live_groups.get(ip).unwrap_or(&0);
        let mut w = 2usize;
        while l != 0 {
            let b = l.trailing_zeros() as usize;
            l &= l - 1;
            let (s, e) = if b < g.len() { g[b] } else { (usize::MAX, usize::MAX) };
            if pack {
                // Start and end below 2**13 here: one word, not two. An
                // open start takes the reserved value and still carries
                // its end, which is where the group is being filled.
                let open = s == usize::MAX;
                let st = if open { 8191u32 } else { s as u32 };
                let ln = if e == usize::MAX {
                    8191u32
                } else if open {
                    e as u32
                } else {
                    (e - s) as u32
                };
                buf[w] = (open as u32) << 27 | st << 14 | ln;
                w += 1;
            } else {
                buf[w] = if s == usize::MAX { u32::MAX } else { s as u32 };
                buf[w + 1] = if e == usize::MAX { u32::MAX } else { e as u32 };
                w += 2;
            }
        }
        &buf[..w]
    }

    #[inline]
    fn check(key: &[u32]) -> u32 {
        let mut h = 0x811c_9dc5u32;
        for &w in key {
            h = (h ^ w).wrapping_mul(0x0100_0193);
        }
        h ^ (h >> 15)
    }

    /// Whether this arrival was expanded already; records nothing.
    fn probe(&self, m: &Machine, ip: usize, pos: usize, g: &[(usize, usize)]) -> bool {
        if self.dead || self.slot[ip] < 0 {
            return false;
        }
        let mut buf = [0u32; MEMO_KEY_MAX];
        let key = BtMemo::make_key(m, g, ip, pos, self.pack, &mut buf);
        let h = BtMemo::check(key);
        let mut e = self.table[(h as usize) & self.mask];
        while e != 0 {
            let o = (e - 1) as usize;
            if self.arena[o] == h && self.arena[o + 2..o + 2 + key.len()] == *key {
                return true;
            }
            e = self.arena[o + 1];
        }
        false
    }

    /// Whether this arrival was expanded already; if it was not, it is now.
    fn expanded(&mut self, m: &Machine, ip: usize, pos: usize, g: &[(usize, usize)]) -> bool {
        if self.dead || self.slot[ip] < 0 {
            return false;
        }
        let mut buf = [0u32; MEMO_KEY_MAX];
        let key = BtMemo::make_key(m, g, ip, pos, self.pack, &mut buf);
        let h = BtMemo::check(key);
        let bucket = (h as usize) & self.mask;
        let mut e = self.table[bucket];
        while e != 0 {
            let o = (e - 1) as usize;
            if self.arena[o] == h && self.arena[o + 2..o + 2 + key.len()] == *key {
                return true;
            }
            e = self.arena[o + 1];
        }
        if self.arena.len() + key.len() + 2 > self.cap {
            // Full: go on without the memo. The walk is exact, only slower,
            // and the budget is what ends it.
            self.dead = true;
            return false;
        }
        let o = self.arena.len();
        self.arena.push(h);
        self.arena.push(self.table[bucket]);
        self.arena.extend_from_slice(key);
        self.table[bucket] = (o + 1) as u32;
        false
    }
}

fn step_bt(run: &mut BtRun, m: &Machine, f: BtFrame, fold: bool) {
    let pos = f.pos;
    let g = f.g;
    let v = run.v;
    let t = run.t;
    let nlen = t.len();
    if run.memo.expanded(m, f.ip, pos, &g) {
        return;
    }
    macro_rules! push {
        ($ip:expr, $pos:expr, $g:expr) => {
            closure_bt(run, m, $ip, $pos, $g)
        };
    }
    match v[f.ip] {
        I::Lit(c) => {
            if pos < nlen {
                let ok = if fold && c.is_ascii_alphabetic() {
                    t[pos].to_ascii_lowercase() == c.to_ascii_lowercase()
                } else {
                    t[pos] == c
                };
                if ok {
                    push!(f.ip + 1, pos + 1, g);
                }
            }
        }
        I::Class { idx } => {
            if pos < nlen {
                let (set, nneg) = &m.classes[idx];
                if class_hit(set, *nneg, t[pos]) {
                    push!(f.ip + 1, pos + 1, g);
                }
            }
        }
        I::Any { dot_all } => {
            if pos < nlen && (dot_all || t[pos] != b'\n') {
                push!(f.ip + 1, pos + 1, g);
            }
        }
        I::WbByte(not) => {
            if pos < nlen && at_word_byte(t, pos) != not {
                push!(f.ip + 1, pos + 1, g);
            }
        }
        I::AStart => {
            if pos == 0 {
                push!(f.ip + 1, pos, g);
            }
        }
        I::AEnd => {
            if pos == nlen {
                push!(f.ip + 1, pos, g);
            }
        }
        I::Bnd(not) => {
            if at_bnd(t, pos) != not {
                push!(f.ip + 1, pos, g);
            }
        }
        I::WbStart => {
            if at_wb_start(t, pos) {
                push!(f.ip + 1, pos, g);
            }
        }
        I::WbEnd => {
            if at_wb_end(t, pos) {
                push!(f.ip + 1, pos, g);
            }
        }
        I::Split { a, b } => {
            push!(a, pos, g.clone());
            push!(b, pos, g);
        }
        I::GOpen { grp } => {
            let mut g2 = g;
            if grp < g2.len() {
                g2[grp] = (pos, pos);
            }
            push!(f.ip + 1, pos, g2);
        }
        I::GClose { grp } => {
            let mut g2 = g;
            if grp < g2.len() {
                g2[grp] = (g2[grp].0, pos);
            }
            push!(f.ip + 1, pos, g2);
        }
        I::Eps => {
            push!(f.ip + 1, pos, g);
        }
        I::BkRef { grp } => {
            if grp < g.len() {
                let (gs, ge) = g[grp];
                if gs != usize::MAX {
                    let len = ge - gs;
                    if pos + len <= nlen {
                        // Comparing the text against the group is what a
                        // back reference costs, so the bytes go off the
                        // budget along with the frame: a pattern leaning
                        // on one over a long line runs out and is refused,
                        // instead of spending the afternoon on it.
                        run.budget = run.budget.saturating_sub(len);
                        let mut ok = true;
                        for k in 0..len {
                            if t[pos + k] != t[gs + k] {
                                ok = false;
                                break;
                            }
                        }
                        if ok {
                            push!(f.ip + 1, pos + len, g);
                        }
                    }
                }
            }
        }
        I::Match => {}
    }
}

// ---------------------------------------------------------------------------
// Option parsing: one parser for the shell's builtins and the host harness
// ---------------------------------------------------------------------------

/// The options a command was given, in the order they came, and the operands
/// after them.
#[derive(Default)]
pub struct Opts {
    pub flags: Vec<(char, String)>,
    pub ops: Vec<String>,
}

impl Opts {
    /// Whether this flag was given at all.
    pub fn has(&self, c: char) -> bool {
        self.flags.iter().any(|f| f.0 == c)
    }

    /// The value of the last giving of this flag.
    pub fn get(&self, c: char) -> Option<&str> {
        self.flags.iter().rev().find(|f| f.0 == c).map(|f| f.1.as_str())
    }

    /// The last of the flags in `set` that was given.
    pub fn last_of(&self, set: &str) -> Option<char> {
        self.flags.iter().rev().map(|f| f.0).find(|c| set.contains(*c))
    }
}

/// Read the number after `-m`, the way the Mac's grep does: leading blanks and a
/// sign are allowed, the digits must run to the end of the word, and a number
/// that does not fit or is not positive comes out as zero, which means no limit.
/// What it says for the two ways to fail is the error text.
pub fn parse_max(text: &str) -> Result<usize, &'static str> {
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
        i += 1;
    }
    let neg = match b.get(i) {
        Some(b'-') => {
            i += 1;
            true
        }
        Some(b'+') => {
            i += 1;
            false
        }
        _ => false,
    };
    let digits = i;
    let mut n: u64 = 0;
    let mut big = false;
    while i < b.len() && b[i].is_ascii_digit() {
        // Past the biggest number there is, the digits are only still counted.
        if !big {
            n = match n.checked_mul(10).and_then(|v| v.checked_add((b[i] - b'0') as u64)) {
                Some(v) => v,
                None => {
                    big = true;
                    0
                }
            };
        }
        i += 1;
    }
    if i == digits || i != b.len() {
        return Err("Invalid argument");
    }
    if big {
        return Err("Result too large");
    }
    // A count that is not positive ends up as zero, and zero means no limit, so
    // `-m -3` is `-m 0` and prints the file as it stands.
    if neg || n == 0 || n > u64::from(u32::MAX) {
        return Ok(0);
    }
    Ok(n as usize)
}

/// The long options the shell's builtins know, shared by the commands and by the
/// host harness so that the check runs over the same parser the kernel has.
pub const LONG_OPTS: &[(&str, &str)] = &[
    ("all", "a"),
    ("almost-all", "A"),
    ("append", "a"),
    ("bytes", "c"),
    ("characters", "c"),
    ("chars", "m"),
    ("count", "c"),
    ("decode", "d"),
    ("delete", "d"),
    ("delimiter", "d"),
    ("directory", "d"),
    ("extended-regexp", "E"),
    ("fields", "f"),
    ("files-with-matches", "l"),
    ("files-without-match", "L"),
    ("fixed-strings", "F"),
    ("force", "f"),
    ("human-readable", "h"),
    ("ignore-case", "if"),
    ("invert-match", "v"),
    ("line-number", "n"),
    ("lines", "ln"),
    ("no-create", "c"),
    ("no-filename", "h"),
    ("number", "n"),
    ("numeric-sort", "n"),
    ("parents", "p"),
    ("quiet", "q"),
    ("recursive", "rR"),
    ("regexp", "e"),
    ("reverse", "r"),
    ("separator", "s"),
    ("silent", "q"),
    ("squeeze-repeats", "s"),
    ("summarize", "s"),
    ("unique", "u"),
    ("utc", "u"),
    ("with-filename", "H"),
    ("words", "w"),
];

/// What grep takes, and which of those want a word after them.
pub const GREP_FLAGS: &str = "iyEFGvnclLhHrRqswxo";
pub const GREP_VALUED: &str = "em";
/// What sed takes.
pub const SED_FLAGS: &str = "En";
pub const SED_VALUED: &str = "ef";

/// Why an option line was refused.
pub enum OptErr {
    Invalid(char),
    RequiresArg(char),
    UnknownLong(String),
    LongRequiresArg(String),
}

impl OptErr {
    /// The words the shell says, without the command name in front.
    pub fn text(&self) -> String {
        match self {
            OptErr::Invalid(c) => format!("invalid option -- '{c}'"),
            OptErr::RequiresArg(c) => format!("option requires an argument -- '{c}'"),
            OptErr::UnknownLong(n) => format!("unrecognized option '--{n}'"),
            OptErr::LongRequiresArg(n) => format!("option '--{n}' requires an argument"),
        }
    }
}

/// Read an argument line as the shell's builtins do: short options clustered
/// after one dash, long names looked up in `long` (which maps a name to the
/// short flags it may stand for), a valued short flag taking the text behind it
/// or the next argument even when that starts with a dash, and `--` ending the
/// options. A `#` in `flags` lets a bare number stand for `-n`.
pub fn getopt(
    args: &[String],
    flags: &str,
    valued: &str,
    long: &[(&str, &str)],
) -> Result<Opts, OptErr> {
    let mut o = Opts { flags: Vec::new(), ops: Vec::new() };
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        i += 1;
        if a == "--" {
            o.ops.extend_from_slice(&args[i..]);
            break;
        }
        if let Some(name) = a.strip_prefix("--") {
            let (name, inline) = match name.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (name, None),
            };
            let found = long
                .iter()
                .find(|(n, _)| *n == name)
                .and_then(|(_, cs)| cs.chars().find(|c| flags.contains(*c) || valued.contains(*c)));
            let Some(c) = found else {
                return Err(OptErr::UnknownLong(name.into()));
            };
            let value = if !valued.contains(c) {
                String::new()
            } else if let Some(v) = inline {
                String::from(v)
            } else if i < args.len() {
                i += 1;
                args[i - 1].clone()
            } else {
                return Err(OptErr::LongRequiresArg(name.into()));
            };
            o.flags.push((c, value));
            continue;
        }
        if a.len() < 2 || !a.starts_with('-') {
            o.ops.push(a.clone());
            continue;
        }
        let body = &a[1..];
        if flags.contains('#') && body.bytes().all(|b| b.is_ascii_digit()) {
            o.flags.push(('n', String::from(body)));
            continue;
        }
        for (j, c) in body.char_indices() {
            if valued.contains(c) {
                let rest = &body[j + c.len_utf8()..];
                let value = if !rest.is_empty() {
                    String::from(rest)
                } else if i < args.len() {
                    i += 1;
                    args[i - 1].clone()
                } else {
                    return Err(OptErr::RequiresArg(c));
                };
                o.flags.push((c, value));
                break;
            }
            if c == '#' || !flags.contains(c) {
                return Err(OptErr::Invalid(c));
            }
            o.flags.push((c, String::new()));
        }
    }
    Ok(o)
}

/// What a count option (`grep -m`) makes of its argument, as BSD grep does:
/// base ten, nothing left over, and its own two messages. Zero or a negative
/// number asks for no limit at all, which is also how the exit status reads it.
pub enum Count {
    Limit(usize),
    /// No limit, and the run says nothing was found.
    Nothing,
    Bad,
    TooBig,
}

/// Read the argument of `-m`: blanks, an optional sign, decimal digits.
pub fn parse_count(v: &str) -> Count {
    let t = v.trim_start();
    let (neg, digits) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t),
    };
    let digits = match t.strip_prefix('+') {
        Some(r) => r,
        None => digits,
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Count::Bad;
    }
    let mut n: u128 = 0;
    for b in digits.bytes() {
        n = n * 10 + (b - b'0') as u128;
        if n > (usize::MAX as u128) {
            return Count::TooBig;
        }
    }
    if neg || n == 0 {
        return Count::Nothing;
    }
    Count::Limit(n as usize)
}

// ---------------------------------------------------------------------------
// Public helpers for the command layer
// ---------------------------------------------------------------------------

/// Wrap a pattern for `grep -x` (whole-line match).
pub fn whole_line(p: &str) -> String {
    format!("^{}$", p)
}

/// Whether the pattern (as written) uses any back-reference.
pub fn uses_backrefs(pattern: &str, mode: Mode, tool: Tool) -> bool {
    let s = pattern.as_bytes();
    let mut i = 0;
    while i < s.len() {
        if s[i] == b'[' {
            i += 1;
            while i < s.len() && s[i] != b']' {
                i += 1;
            }
        } else if s[i] == b'\\' && i + 1 < s.len() && s[i + 1] >= b'1' && s[i + 1] <= b'9' {
            if tool == Tool::Sed && mode == Mode::Ere {
                i += 2;
                continue;
            }
            return true;
        }
        i += 1;
    }
    false
}

// ---------------------------------------------------------------------------
// sed support: script parsing and pure execution over an in-memory buffer.
// The shell glue (I/O) lives in commands.rs; the host harness reuses exactly
// these functions, so the two can never diverge.
// ---------------------------------------------------------------------------

/// A parsed sed command.
pub enum SedCmd {
    /// `w FILE` on its own: the line goes to the file as well as out.
    Wf(Vec<u8>),
    S {
        re: Regex,
        repl: Vec<u8>,
        global: bool,
        nth: Option<usize>,
        print: bool,
        /// `w FILE`: the line after the substitution goes to that file too.
        wfile: Option<Vec<u8>>,
        line_no: usize,
        line_text: String,
        /// Where the command came from, when the script was read from a file.
        file: Option<String>,
    },
    /// `{`: the block runs to the command at `to`, which is its `End`.
    Begin { to: usize },
    End,
    P,
    /// `d`: end this cycle and print nothing.
    D,
    /// `D`: drop the first line of the pattern space and start the cycle again,
    /// or, with no newline in it, the same as `d`.
    Dc,
    /// `n`: print the line, read the next one and start the script again.
    Nc,
    /// `N`: add the next line to this one and go on with the script.
    N,
    Pc,
    Q,
    Hold,
    H,
    Get,
    G,
    X,
    /// `a`: the text to hand out at the end of the cycle, newline terminated
    /// and empty when the script gave no text line at all.
    A(Vec<u8>),
    I(Vec<u8>),
    /// `c`: the text that takes the place of the line.
    C(Vec<u8>),
    Eq,
    L,
    Y(Vec<u8>, Vec<u8>),
}

/// One address, as sed writes it.
pub enum Addr {
    /// A line number, counted across all the files. Zero matches nothing.
    Num(usize),
    /// `$`: the last line of the last file.
    Last,
    /// A context address: a regular expression between delimiters.
    Re(Regex),
}

impl Addr {
    fn hit(&self, line: usize, text: &[u8], last: bool) -> bool {
        match self {
            Addr::Num(n) => line == *n,
            Addr::Last => last,
            Addr::Re(r) => r.matches_from(text, 0).is_some(),
        }
    }
}

/// The address part of one command line: nothing, one address, or a range,
/// and `!` to take the lines between them instead.
#[derive(Default)]
pub struct AddrSpec {
    pub a: Option<Addr>,
    pub b: Option<Addr>,
    /// `addr,+N`: the range runs N lines past the first.
    pub after: Option<usize>,
    pub not: bool,
}

impl AddrSpec {
    /// Nothing there at all, which is every line.
    fn every(&self) -> bool {
        self.a.is_none() && self.b.is_none() && self.after.is_none()
    }

    /// Whether this command applies to line `line` (counting across files), whose
    /// text is `text`, which `last` says is the last line of the last file. A range
    /// is remembered in `st` between lines, and between files.
    fn selects(&self, st: &mut Range, line: usize, text: &[u8], last: bool) -> bool {
        if self.every() {
            return !self.not;
        }
        let Some(a) = self.a.as_ref() else {
            return !self.not;
        };
        if st.open {
            // A range given as two counts is over once the second one is
            // behind: the line after it is not part of the range even when the
            // script never reached this command on the closing line (which is
            // what `n` in the range does).
            if line > st.end {
                st.open = false;
                return self.not;
            }
            // The line that opened the range is never tried against the second
            // address, so `/a/,/a/p` on "aa" takes both lines.
            if line != st.start && self.b.as_ref().is_some_and(|b| b.hit(line, text, last)) {
                st.open = false;
            }
            return !self.not;
        }
        if !a.hit(line, text, last) {
            return self.not;
        }
        st.open = true;
        st.start = line;
        st.end = match (self.b.as_ref(), self.after) {
            (_, Some(n)) => line + n,
            (Some(Addr::Num(n)), _) => (*n).max(line),
            (Some(_), _) => usize::MAX,
            (None, _) => line,
        };
        // A range whose second address is at or before the first is one line.
        if st.end <= line {
            st.open = false;
        }
        !self.not
    }
}

/// Where a two-address range has got to. One per command in the script.
#[derive(Default, Clone)]
pub struct Range {
    open: bool,
    start: usize,
    end: usize,
}

/// A command with the lines of input it applies to.
pub struct Cmd {
    pub addr: AddrSpec,
    pub cmd: SedCmd,
}

/// A script-level error with the line it came from.
pub struct SedErr {
    pub line_no: usize,
    pub line_text: String,
    /// Set when the script came from `-f`, which the message names instead of
    /// quoting the text it was read from.
    pub file: Option<String>,
    pub msg: String,
}

impl SedErr {
    /// The BSD sed message format. A `line_no` of 0 is a message about the
    /// input itself, which belongs to no command of the script.
    pub fn display(&self) -> String {
        if self.line_no == 0 {
            return format!("sed: {}", self.msg);
        }
        match &self.file {
            Some(f) => format!("sed: {}: {}: {}", self.line_no, f, self.msg),
            None => {
                // The script is quoted whole up to 25 characters; longer than
                // that, the message gives its first 23 and says what it left out.
                let shown = if self.line_text.len() > 25 {
                    let mut e = 23;
                    while e > 0 && !self.line_text.is_char_boundary(e) {
                        e -= 1;
                    }
                    format!("{} ...", &self.line_text[..e])
                } else {
                    format!("{}\n", self.line_text)
                };
                format!("sed: {}: \"{}\": {}", self.line_no, shown, self.msg)
            }
        }
    }
}

/// Expand a sed replacement string. `\1`-`\9` are group references (an
/// error when the group is not in the RE), `&` is the whole match,
/// `\\` a backslash, `\n`/`\t`/`\r` control characters, and any other
/// `\x` is the literal `x` (so `\/`, `\&`, `\b` ... are literal).
pub fn sed_expand(
    repl: &[u8],
    line: &[u8],
    s: usize,
    e: usize,
    groups: &[(usize, usize)],
    ngroups: usize,
) -> Result<Vec<u8>, String> {
    let matched = &line[s..e];
    let mut out = Vec::new();
    let mut i = 0;
    while i < repl.len() {
        let c = repl[i];
        if c == b'\\' && i + 1 < repl.len() {
            let n = repl[i + 1];
            match n {
                b'&' => out.push(b'&'),
                b'\\' => out.push(b'\\'),
                b'n' => out.push(b'\n'),
                b't' => out.push(b'\t'),
                b'r' => out.push(b'\r'),
                b'1'..=b'9' => {
                    let g = (n - b'0') as usize;
                    if g > ngroups {
                        return Err(format!("\\{} not defined in the RE", n as char));
                    }
                    let (gs, ge) = groups[g - 1];
                    if gs != usize::MAX {
                        out.extend_from_slice(&line[gs..ge]);
                    }
                }
                _ => out.push(n),
            }
            i += 2;
        } else if c == b'&' {
            out.extend_from_slice(matched);
            i += 1;
        } else {
            out.push(c);
            i += 1;
        }
    }
    Ok(out)
}

/// What sed says about a bracket expression it never reaches the end of, and
/// what it says when the RE behind an `s` command does not compile.
const UNBALANCED: &str = "unbalanced brackets ([])";

/// Where a sed string ends: the first delimiter that is not hidden by a backslash.
/// Returns its position, or None when the line runs out first.
fn sed_scan_plain(s: &[u8], delim: u8, esc_nl: bool) -> Option<usize> {
    let mut i = 0;
    while i < s.len() {
        if s[i] == b'\n' {
            return None;
        }
        if s[i] == b'\\' {
            // `\` and a newline make one newline in the text of an `s`, and
            // end the string everywhere else.
            if s.get(i + 1) == Some(&b'\n') && !esc_nl {
                return None;
            }
            i += 2;
            continue;
        }
        if s[i] == delim {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// The same for a regular expression, where a delimiter inside `[ ]` is an ordinary
/// character: `s/[/]b/X/` is a whole command. The second result names a bracket
/// expression the line never closed.
fn sed_scan_re(s: &[u8], delim: u8) -> (Option<usize>, Option<usize>) {
    let mut i = 0;
    let mut br: Option<usize> = None;
    while i < s.len() {
        // A line ends the expression, whether the newline is written bare or
        // hidden behind a backslash: sed stops reading the command there.
        if s[i] == b'\n' || (s[i] == b'\\' && s.get(i + 1) == Some(&b'\n')) {
            break;
        }
        if s[i] == b'\\' && br.is_none() {
            i += 2;
            continue;
        }
        match br {
            Some(open) => {
                // A `]` written first inside the brackets stands for itself.
                let first = i == open + 1 || (i == open + 2 && s.get(open + 1) == Some(&b'^'));
                if s[i] == b']' && !first {
                    br = None;
                }
            }
            None => {
                if s[i] == b'[' {
                    br = Some(i);
                } else if s[i] == delim {
                    return (Some(i), None);
                }
            }
        }
        i += 1;
    }
    (None, br)
}

/// What sed says when the regular expression of an `s` command does not compile. A bracket
/// left open is spotted by sed itself, on its way past the delimiter, and is named on its own;
/// everything else reaches the user under "RE error".
fn sed_re_msg(e: &str) -> String {
    if e == "brackets ([ ]) not balanced" {
        UNBALANCED.into()
    } else {
        format!("RE error: {e}")
    }
}

/// Where a substitution left off, for the rule below: an empty match that lands directly
/// behind the match before it is not replaced. Found by trying `a*`, `\(ab\)*`, `x*`, `b*$`,
/// `^`, `$` and ` *` with `g`, with a number, and with `p` on the Mac's own sed: every one of
/// them leaves such a match alone, with or without `g`, and takes the next one after it.
fn behind(behind: Option<usize>, s: usize, e: usize) -> bool {
    e == s && behind == Some(s)
}

/// One `s///g`, building the new line as it goes so that text put in by the replacement is
/// never looked at again, as the Mac's sed does.
fn sub_all(
    re: &Regex,
    line: &[u8],
    repl: &[u8],
    ngroups: usize,
) -> Result<(Vec<u8>, bool), String> {
    let mut out: Vec<u8> = Vec::with_capacity(line.len());
    let mut pos = 0usize;
    let mut behind: Option<usize> = None;
    let mut did = false;
    while pos <= line.len() {
        if out.len() > SED_MAX_LINE {
            return Err(alloc::string::String::from("line too long"));
        }
        let Some((s, e, g)) = re.match_with_caps(line, pos) else {
            if re.over() {
                return Err(alloc::string::String::from("regular expression too complex"));
            }
            break;
        };
        let groups = g.unwrap_or_default();
        if self::behind(behind, s, e) {
            if s >= line.len() {
                break;
            }
            out.extend_from_slice(&line[pos..s + 1]);
            pos = s + 1;
            continue;
        }
        let rep = sed_expand(repl, line, s, e, &groups, ngroups)?;
        out.extend_from_slice(&line[pos..s]);
        out.extend_from_slice(&rep);
        did = true;
        behind = Some(e);
        pos = e;
        if e == s {
            // Nothing was taken by the match, so one character is taken to get past it.
            if pos < line.len() {
                out.push(line[pos]);
                pos += 1;
            } else {
                break;
            }
        }
    }
    out.extend_from_slice(&line[pos..]);
    Ok((out, did))
}

/// `l` command: the pattern space with escapes and a trailing `$`.
pub fn sed_list(ps: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for &b in ps {
        match b {
            b'\t' => out.extend_from_slice(b"\\t"),
            b'\n' => out.extend_from_slice(b"\\n"),
            c if c < 0x20 || c == 0x7f => {
                let s = format!("\\{:03o}", c);
                out.extend_from_slice(s.as_bytes());
            }
            c => out.push(c),
        }
    }
    out.push(b'$');
    out
}

/// One piece of a sed script: the text of one `-e`, the contents of one `-f`
/// file, or the script given without an option. The pieces are read in order as
/// one script - a `{` may be closed in a later piece - but the text of `a`, `i`
/// and `c` stops at the end of the piece it started in, and an error names the
/// line count inside the piece it came from. Both are how the Mac's sed reads
/// several `-e` options.
pub struct SedPiece<'a> {
    pub text: &'a str,
    /// The name an error message should carry, which is set only for `-f`.
    pub file: Option<&'a str>,
}

impl<'a> SedPiece<'a> {
    /// A script written on the command line (`-e` or the bare script).
    pub fn arg(text: &'a str) -> SedPiece<'a> {
        SedPiece { text, file: None }
    }
    /// A script read from a file.
    pub fn named(name: &'a str, text: &'a str) -> SedPiece<'a> {
        SedPiece { text, file: Some(name) }
    }
}

/// The parser state: the commands read so far, the blocks still waiting for
/// their `}`, and where the scan of the current piece has got to.
struct Sp<'a> {
    mode: Mode,
    cmds: Vec<Cmd>,
    /// The last RE of the script, which an empty one stands for.
    last_re: Option<(String, bool)>,
    /// Index in `cmds` of every `{` whose `}` has not come yet.
    open: Vec<usize>,
    t: &'a [u8],
    i: usize,
    line: usize,
    text: &'a str,
    file: Option<&'a str>,
}

impl<'a> Sp<'a> {
    fn err(&self, msg: impl Into<String>) -> SedErr {
        let msg = msg.into();
        // There is one message sed says without the command it came from.
        let line_no = if msg == "first RE may not be empty" { 0 } else { self.line };
        SedErr {
            line_no,
            line_text: self.text.into(),
            file: self.file.map(Into::into),
            msg,
        }
    }

    fn at(&self, k: usize) -> Option<u8> {
        self.t.get(k).copied()
    }

    fn here(&self) -> Option<u8> {
        self.at(self.i)
    }

    fn done(&self) -> bool {
        self.i >= self.t.len()
    }

    /// Blanks, which may stand before a command, between an address and its
    /// command, and between the flags of an `s`. They never end a command.
    fn blanks(&mut self) {
        while matches!(self.here(), Some(b' ') | Some(b'\t')) {
            self.i += 1;
        }
    }

    /// What separates two commands: blanks, semicolons and newlines. Nothing
    /// between two of them is no command at all.
    fn separators(&mut self) {
        while let Some(c) = self.here() {
            match c {
                b' ' | b'\t' | b';' => self.i += 1,
                b'\n' => {
                    self.i += 1;
                    self.line += 1;
                }
                _ => break,
            }
        }
    }

    /// A command ends its line: only blanks and then a separator, or the end of
    /// the piece, may follow it. `sed -n '{p }'` is the one that says so.
    fn end_of_command(&mut self, c: u8) -> Result<(), SedErr> {
        self.blanks();
        match self.here() {
            None | Some(b';') | Some(b'\n') => Ok(()),
            Some(_) => Err(self.err(format!(
                "extra characters at the end of {} command",
                c as char
            ))),
        }
    }

    /// The rest of the line, without the blanks around it: the file of a `w` flag.
    fn rest_of_line(&mut self) -> Vec<u8> {
        let s = self.i;
        while !self.done() && self.here() != Some(b'\n') {
            self.i += 1;
        }
        let mut b = s;
        let mut e = self.i;
        while b < e && matches!(self.t[b], b' ' | b'\t') {
            b += 1;
        }
        while e > b && matches!(self.t[e - 1], b' ' | b'\t') {
            e -= 1;
        }
        self.t[b..e].to_vec()
    }

    /// One piece of the script.
    fn piece(&mut self, pc: &SedPiece<'a>) -> Result<(), SedErr> {
        self.t = pc.text.as_bytes();
        self.text = pc.text;
        self.file = pc.file;
        self.i = 0;
        self.line = 1;
        loop {
            self.separators();
            if self.done() {
                return Ok(());
            }
            if self.here() == Some(b'#') {
                // A comment is the rest of the line, wherever it starts.
                while !self.done() && self.here() != Some(b'\n') {
                    self.i += 1;
                }
                continue;
            }
            let ap = match parse_addr(&self.t[self.i..], self.mode, &self.last_re) {
                Ok(r) => r,
                Err(m) => return Err(self.err(m)),
            };
            if ap.put.is_some() {
                self.last_re = ap.put.clone();
            }
            self.i += ap.used;
            let spec = ap.spec;
            self.blanks();
            // `addr,+N` and `addr1,addr2` both count as two addresses here.
            let naddr = spec.a.is_some() as usize
                + usize::from(spec.b.is_some() || spec.after.is_some());
            let c = match self.here() {
                None => return Err(self.err("command expected")),
                Some(c) => c,
            };
            // Five commands are said of one line only, and say so before they
            // look at anything else about themselves.
            if naddr > 1 && matches!(c, b'a' | b'i' | b'c' | b'q' | b'=') {
                return Err(self.err(format!(
                    "command {} expects up to 1 address(es), found {naddr}",
                    c as char
                )));
            }
            if c == b'{' {
                self.i += 1;
                self.open.push(self.cmds.len());
                self.cmds.push(Cmd {
                    addr: spec,
                    cmd: SedCmd::Begin { to: 0 },
                });
                continue;
            }
            if c == b'}' {
                if naddr > 0 || spec.not {
                    return Err(self.err(format!(
                        "command }} expects up to 0 address(es), found {naddr}"
                    )));
                }
                let bi = match self.open.pop() {
                    Some(bi) => bi,
                    None => return Err(self.err("unexpected }")),
                };
                self.i += 1;
                let end = self.cmds.len();
                self.cmds[bi].cmd = SedCmd::Begin { to: end };
                self.cmds.push(Cmd {
                    addr: AddrSpec::default(),
                    cmd: SedCmd::End,
                });
                self.end_of_command(c)?;
                continue;
            }
            let cmd = self.command(c)?;
            self.cmds.push(Cmd { addr: spec, cmd });
        }
    }

    /// One command, its address already read; `c` is its first character.
    fn command(&mut self, c: u8) -> Result<SedCmd, SedErr> {
        match c {
            b's' | b'y' => self.sub_or_trans(c),
            b'a' | b'i' | b'c' => self.text_cmd(c),
            b'p' => self.one(SedCmd::P, c),
            b'd' => self.one(SedCmd::D, c),
            b'D' => self.one(SedCmd::Dc, c),
            b'n' => self.one(SedCmd::Nc, c),
            b'N' => self.one(SedCmd::N, c),
            b'P' => self.one(SedCmd::Pc, c),
            b'q' => self.one(SedCmd::Q, c),
            b'h' => self.one(SedCmd::Hold, c),
            b'H' => self.one(SedCmd::H, c),
            b'g' => self.one(SedCmd::Get, c),
            b'G' => self.one(SedCmd::G, c),
            b'x' => self.one(SedCmd::X, c),
            b'=' => self.one(SedCmd::Eq, c),
            b'w' => {
                // The name is the rest of the line, blanks inside it and all,
                // and the command wants a non-empty one.
                let mut j = self.i + 1;
                while matches!(self.at(j), Some(b' ') | Some(b'\t')) {
                    j += 1;
                }
                let start = j;
                while j < self.t.len() && self.t[j] != b'\n' {
                    j += 1;
                }
                self.i = j;
                let name = &self.t[start..j];
                if name.is_empty() {
                    return Err(self.err("filename expected"));
                }
                Ok(SedCmd::Wf(name.to_vec()))
            }
            b'l' => self.one(SedCmd::L, c),
            _ => Err(self.err(format!("invalid command code {}", c as char))),
        }
    }

    /// A command that is one letter and nothing else.
    fn one(&mut self, cmd: SedCmd, c: u8) -> Result<SedCmd, SedErr> {
        self.i += 1;
        self.end_of_command(c)?;
        Ok(cmd)
    }

    /// `a`, `i` and `c`: a backslash, and the text on the lines that follow, of
    /// which every one but the last ends in a backslash of its own.
    fn text_cmd(&mut self, c: u8) -> Result<SedCmd, SedErr> {
        if self.at(self.i + 1) != Some(b'\\') {
            return Err(self.err(format!(
                "command {} expects \\ followed by text",
                c as char
            )));
        }
        self.i += 2;
        self.blanks();
        if !self.done() && self.here() != Some(b'\n') {
            return Err(self.err(format!(
                "extra characters after \\ at the end of {} command",
                c as char
            )));
        }
        let mut text: Vec<u8> = Vec::new();
        let mut got = false;
        while !self.done() {
            self.i += 1; // the newline that ended the command, or the last text line
            self.line += 1;
            let s = self.i;
            while !self.done() && self.here() != Some(b'\n') {
                self.i += 1;
            }
            let mut l = &self.t[s..self.i];
            let cont = l.last() == Some(&b'\\');
            if cont {
                l = &l[..l.len() - 1];
            }
            if got {
                text.push(b'\n');
            }
            text.extend_from_slice(l);
            got = true;
            if !cont {
                break;
            }
        }
        if got {
            text.push(b'\n');
        }
        Ok(match c {
            b'a' => SedCmd::A(text),
            b'i' => SedCmd::I(text),
            _ => SedCmd::C(text),
        })
    }

    /// `s` and `y`: three fields between delimiters and the flags after them.
    fn sub_or_trans(&mut self, c: u8) -> Result<SedCmd, SedErr> {
        let what = if c == b's' { "substitute" } else { "transform" };
        let d0 = match self.at(self.i + 1) {
            None => return Err(self.err("newline can not be used as a string delimiter")),
            Some(b'\\') | Some(b'\n') => {
                return Err(self.err(format!(
                    "{what} pattern can not be delimited by newline or backslash"
                )))
            }
            Some(d) => d,
        };
        let start = self.i + 2;
        self.i = start;
        let body = &self.t[start..];
        // The RE is scanned with the bracket expression in mind, the replacement
        // is not: brackets there stand for themselves.
        let (e1, open) = if c == b's' {
            sed_scan_re(body, d0)
        } else {
            (sed_scan_plain(body, d0, false), None)
        };
        let e1 = match e1 {
            Some(p) => p,
            None if open.is_some() => return Err(self.err(UNBALANCED)),
            None => {
                return Err(self.err(if c == b's' {
                    "unterminated substitute pattern"
                } else {
                    "unterminated transform source string"
                }))
            }
        };
        let re_raw = &body[..e1];
        let after1 = &body[e1 + 1..];
        // The replacement of an `s` may hold a newline written as `\` and a
        // newline; nothing else may.
        let e2 = match sed_scan_plain(after1, d0, true) {
            Some(p) => p,
            None => {
                return Err(self.err(if c == b's' {
                    "unescaped newline inside substitute pattern"
                } else {
                    "unterminated transform target string"
                }))
            }
        };
        let repl_raw = &after1[..e2];
        self.i = start + e1 + 1 + e2 + 1;
        if c == b'y' {
            self.blanks();
            // Only a separator may follow a transform command.
            if !matches!(self.here(), None | Some(b';') | Some(b'\n')) {
                return Err(self.err("extra text at the end of a transform command"));
            }
            let from = sed_unescape(re_raw, d0);
            let to = sed_unescape(repl_raw, d0);
            if from.len() != to.len() {
                return Err(self.err("transform strings are not the same length"));
            }
            return Ok(SedCmd::Y(from, to));
        }
        // The flags of a substitute command, in any order, with blanks between
        // them; `w` takes the rest of the line as its file.
        let mut global = false;
        let mut nth: Option<usize> = None;
        let mut print = false;
        let mut fold = false;
        let mut wfile: Option<Vec<u8>> = None;
        loop {
            self.blanks();
            // A newline ends the flags, so the next line of the script is a new
            // command; anything else that is not a flag is named.
            let Some(f) = self.here() else { break };
            if f == b'\n' || f == b';' {
                break;
            }
            match f {
                b'g' | b'G' | b'1'..=b'9' => {
                    if global || nth.is_some() {
                        return Err(self.err("more than one number or 'g' in substitute flags"));
                    }
                    if f == b'g' || f == b'G' {
                        global = true;
                        self.i += 1;
                    } else {
                        let (n, used) = digits(self.t, self.i);
                        nth = Some(n);
                        self.i += used;
                    }
                }
                b'p' => {
                    print = true;
                    self.i += 1;
                }
                b'I' | b'i' => {
                    fold = true;
                    self.i += 1;
                }
                b'w' => {
                    self.i += 1;
                    self.blanks();
                    let name = self.rest_of_line();
                    if name.is_empty() {
                        return Err(self.err("no wfile specified"));
                    }
                    wfile = Some(name);
                }
                other => {
                    return Err(self.err(format!(
                        "bad flag in substitute command: '{}'",
                        other as char
                    )))
                }
            }
        }
        // An empty RE is the last one in the script, with the case flag of this
        // command added to it.
        let re_text = String::from_utf8_lossy(re_raw).into_owned();
        let taken = if re_text.is_empty() {
            match &self.last_re {
                Some((p, f)) => (p.clone(), *f || fold),
                None => return Err(self.err("first RE may not be empty")),
            }
        } else {
            (re_text, fold)
        };
        self.last_re = Some(taken.clone());
        let re = match Regex::for_tool(&taken.0, taken.1, false, self.mode, Tool::Sed, true) {
            Ok(r) => r,
            Err(e) => return Err(self.err(sed_re_msg(&e))),
        };
        Ok(SedCmd::S {
            re,
            repl: repl_raw.to_vec(),
            global,
            nth,
            print,
            wfile,
            line_no: self.line,
            line_text: self.text.into(),
            file: self.file.map(Into::into),
        })
    }
}

/// Unquote one of the two strings of a `y` command: `\n` is a newline, `\\` a
/// backslash and `\X` the delimiter X when X is the delimiter, and every other
/// character stands for itself.
fn sed_unescape(s: &[u8], delim: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i] != b'\\' || i + 1 >= s.len() {
            out.push(s[i]);
            i += 1;
            continue;
        }
        let n = s[i + 1];
        out.push(match n {
            b'\n' => b'\n',
            b'n' => b'\n',
            b't' => b'\t',
            b'r' => b'\r',
            b'\\' => b'\\',
            b if b == delim => b,
            c => c,
        });
        i += 2;
    }
    out
}

/// Parse a sed script written as one piece.
pub fn parse_sed_script(script: &str, mode: Mode) -> Result<Vec<Cmd>, SedErr> {
    parse_sed_scripts(&[SedPiece::arg(script)], mode)
}

/// Parse a sed script given as several pieces, in the order the options gave
/// them. `{` blocks may reach over a piece boundary; the text of `a`, `i` and
/// `c` may not.
pub fn parse_sed_scripts(pieces: &[SedPiece<'_>], mode: Mode) -> Result<Vec<Cmd>, SedErr> {
    let mut p = Sp {
        mode,
        cmds: Vec::new(),
        last_re: None,
        open: Vec::new(),
        t: &[],
        i: 0,
        line: 1,
        text: "",
        file: None,
    };
    let mut open_line = 0usize;
    let mut open_text = String::new();
    let mut open_file: Option<String> = None;
    for pc in pieces {
        p.piece(pc)?;
        if !p.open.is_empty() {
            // The line number of the complaint: `-e` counts the newline that is
            // not there, `-f` does not, as the Mac's sed was found to do.
            open_line = p.line + usize::from(p.file.is_none());
            open_text = p.text.into();
            open_file = p.file.map(Into::into);
        }
    }
    if !p.open.is_empty() {
        return Err(SedErr {
            line_no: open_line,
            line_text: open_text,
            file: open_file,
            msg: "unexpected EOF (pending }'s)".into(),
        });
    }
    Ok(p.cmds)
}
/// The files the `w` commands in a script name, in the order they stand in it,
/// with the repeats left in: the first of a name is the one that empties it.
pub fn sed_wfiles(cmds: &[Cmd]) -> Vec<Vec<u8>> {
    cmds.iter()
        .filter_map(|c| match &c.cmd {
            SedCmd::S {
                wfile: Some(n), ..
            } => Some(n.clone()),
            SedCmd::Wf(n) => Some(n.clone()),
            _ => None,
        })
        .collect()
}

/// What the address part of a command line left behind: how much of the line it
/// took, the addresses, and the RE it put last (for a later empty one).
pub struct AddrParse {
    pub used: usize,
    pub spec: AddrSpec,
    pub put: Option<(String, bool)>,
}

/// Read the addresses at the start of a sed command line. A line that starts with
/// a command letter is not an address at all and is left alone.
fn parse_addr(t: &[u8], mode: Mode, last_re: &Option<(String, bool)>) -> Result<AddrParse, String> {
    let mut r = AddrParse { used: 0, spec: AddrSpec::default(), put: None };
    let Some(&c0) = t.first() else {
        return Ok(r);
    };
    if c0 == b'!' {
        // A `!` with nothing before it takes every line except these, which is
        // no line at all; what follows is the command.
        r.spec.not = true;
        r.used = 1;
        return Ok(r);
    }
    if !(c0.is_ascii_digit() || c0 == b'$' || c0 == b'/' || (c0 == b'\\' && t.len() > 1)) {
        return Ok(r);
    }
    let (n, a, put) = one_addr(t, 0, mode, last_re)?;
    r.spec.a = Some(a);
    r.put = put;
    r.used = n;
    let mut i = skip_space(t, r.used);
    if t.get(i) == Some(&b',') {
        i += 1;
        i = skip_space(t, i);
        if t.get(i) == Some(&b'+') {
            i += 1;
            let (n2, used) = digits(t, i);
            if used == 0 {
                return Err("expected context address".into());
            }
            r.spec.after = Some(n2);
            i += used;
        } else {
            // A second address that is not an address at all is one message; an
            // address whose expression is broken says what is broken.
            let (n2, b, put) = one_addr(t, i, mode, last_re)?;
            r.spec.b = Some(b);
            if put.is_some() {
                r.put = put;
            }
            i += n2;
        }
    }
    i = skip_space(t, i);
    if t.get(i) == Some(&b'!') {
        r.spec.not = true;
        i += 1;
        i = skip_space(t, i);
    }
    r.used = i;
    Ok(r)
}

/// One address at `t[i..]`: its size and what it is.
fn one_addr(
    t: &[u8],
    i: usize,
    mode: Mode,
    last_re: &Option<(String, bool)>,
) -> Result<(usize, Addr, Option<(String, bool)>), String> {
    match t.get(i) {
        Some(b'0'..=b'9') => {
            let (n, used) = digits(t, i);
            Ok((used, Addr::Num(n), None))
        }
        Some(b'$') => Ok((1, Addr::Last, None)),
        Some(b'/') => addr_re(t, i, b'/', mode, last_re),
        Some(b'\\') if !matches!(t.get(i + 1), None | Some(b'\\')) => {
            addr_re(t, i, t[i + 1], mode, last_re)
        }
        _ => Err("expected context address".into()),
    }
}

/// A context address: a delimiter, the RE, the same delimiter, and an `I` that
/// says to ignore case. An empty RE stands for the last one in the script.
fn addr_re(
    t: &[u8],
    i: usize,
    delim: u8,
    mode: Mode,
    last_re: &Option<(String, bool)>,
) -> Result<(usize, Addr, Option<(String, bool)>), String> {
    let start = i + if delim == b'/' { 1 } else { 2 };
    let Some(rest) = t.get(start..) else {
        return Err("expected context address".into());
    };
    let (end, open) = sed_scan_re(rest, delim);
    let e = match end {
        Some(p) => p,
        None if open.is_some() => return Err(UNBALANCED.into()),
        None => return Err("expected context address".into()),
    };
    let mut j = start + e + 1;
    let fold = t.get(j) == Some(&b'I') || t.get(j) == Some(&b'i');
    if fold {
        j += 1;
    }
    let text = String::from_utf8_lossy(&t[start..start + e]).into_owned();
    let text = if text.is_empty() {
        // An empty address RE is the last one in the script, with the case flag
        // of this one added to it.
        match last_re {
            Some((p, f)) => (p.clone(), *f || fold),
            None => return Err("first RE may not be empty".into()),
        }
    } else {
        (text, fold)
    };
    let re = Regex::for_tool(&text.0, text.1, false, mode, Tool::Sed, true)
        .map_err(|e| sed_re_msg(&e))?;
    Ok((j - i, Addr::Re(re), Some(text)))
}

fn skip_space(t: &[u8], mut i: usize) -> usize {
    while matches!(t.get(i), Some(b' ') | Some(b'\t')) {
        i += 1;
    }
    i
}

fn digits(t: &[u8], i: usize) -> (usize, usize) {
    let mut j = i;
    let mut n = 0usize;
    while j < t.len() && t[j].is_ascii_digit() {
        n = n.saturating_mul(10) + (t[j] - b'0') as usize;
        j += 1;
    }
    (n, j - i)
}

// ---------------------------------------------------------------------------
// Output: everything the tools print is handed out in pieces of 64 KiB or less,
// so a long run never keeps the whole result in memory.
// ---------------------------------------------------------------------------

/// How much output is collected before it is handed over.
pub const FLUSH_BYTES: usize = 64 * 1024;

/// A byte sink that fills up to `FLUSH_BYTES` and then passes the piece on. The
/// writer says whether it wants more; once it says no, nothing more is kept.
pub struct Sink<'a> {
    put: &'a mut dyn FnMut(&[u8]) -> bool,
    buf: Vec<u8>,
    closed: bool,
}

impl<'a> Sink<'a> {
    /// A sink over a writer that returns false when the reader has had enough.
    pub fn new(put: &'a mut impl FnMut(&[u8]) -> bool) -> Sink<'a> {
        Sink { put, buf: Vec::new(), closed: false }
    }

    /// Keep these bytes, handing the buffer over when it is full.
    pub fn add(&mut self, mut d: &[u8]) {
        while !d.is_empty() && !self.closed {
            let want = FLUSH_BYTES.saturating_sub(self.buf.len());
            let n = want.min(d.len());
            self.buf.extend_from_slice(&d[..n]);
            d = &d[n..];
            if self.buf.len() >= FLUSH_BYTES {
                self.flush();
            }
        }
    }

    /// Hand over what is kept. A writer that says no is not asked again.
    pub fn flush(&mut self) {
        if self.buf.is_empty() || self.closed {
            return;
        }
        let b = core::mem::take(&mut self.buf);
        if !(self.put)(&b) {
            self.closed = true;
        }
    }

    /// Whether the writer refused the output (a pipe that was closed).
    pub fn closed(&self) -> bool {
        self.closed
    }
}

// ---------------------------------------------------------------------------
// sed execution
// ---------------------------------------------------------------------------

/// The largest pattern space and the largest hold space sed will make. Past it
/// it stops with its own message, because the kernel has no swap and a
/// substitution that doubles the line forever must fail before it is asked for
/// memory that is not there.
pub const SED_MAX_LINE: usize = 16 * 1024 * 1024;

/// Where the cycle stands after a command ended it.
enum Act {
    /// The script ran out: hand the line out.
    Next,
    /// `d`, `D` with no newline, `c`: end the cycle and print nothing.
    NoPrint,
    /// `D` with a newline: the script starts again over the rest of the line.
    Restart,
    /// `q`: hand the line out and leave the run.
    Quit,
    /// `n` or `N` with no line after this one: leave the run, print nothing.
    Exit,
}

/// What one sed run keeps between lines, and between the files of one run: the
/// hold space, how many lines have been read (which is what a line number and
/// `$` count against), and where each command's range has got to.
#[derive(Default)]
pub struct SedRun {
    pub hold: Vec<u8>,
    pub seen: usize,
    ranges: Vec<Range>,
    /// The text an `a` command queued, which comes out when the next line is
    /// read, or when the run ends.
    pend: Vec<u8>,
}

impl SedRun {
    /// A run over a script that has `cmds.len()` commands.
    pub fn new(cmds: &[Cmd]) -> Self {
        SedRun {
            hold: Vec::new(),
            seen: 0,
            ranges: vec![Range::default(); cmds.len()],
            pend: Vec::new(),
        }
    }
}

/// What one file brought forth.
pub struct SedOut {
    pub err: Option<SedErr>,
    /// `q`, or an `n`/`N` that found no line after it: nothing more is read,
    /// from this or any other file.
    pub quit: bool,
    /// The run gave way and was asked to stop (Ctrl-C).
    pub stopped: bool,
    /// Lines of the input the run wrote to a `w` file, by name.
    pub wrote: Vec<(Vec<u8>, Vec<u8>)>,
}

/// Run a script over one file of a run. `last_file` says it is the last, which is
/// the only place `$` can match; `run.seen` is where the line count stood before
/// it. Output goes to `sink`. Every 4096 lines the run gives way to `poll`, which
/// says when to stop.
pub fn sed_run(
    cmds: &[Cmd],
    data: &[u8],
    quiet: bool,
    run: &mut SedRun,
    last_file: bool,
    sink: &mut Sink<'_>,
    mut poll: impl FnMut() -> bool,
) -> SedOut {
    let body = data.strip_suffix(b"\n").unwrap_or(data);
    let have_nl = !data.is_empty() && data.ends_with(b"\n");
    let lines: Vec<&[u8]> = if data.is_empty() {
        Vec::new()
    } else {
        body.split(|&b| b == b'\n').collect()
    };
    let mut li = 0usize;
    let mut quit = false;
    let mut hold = core::mem::take(&mut run.hold);
    let mut err: Option<SedErr> = None;
    let mut wrote: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    'cycles: while li < lines.len() {
        if li % 4096 == 4095 && poll() {
            run.hold = hold;
            return SedOut { err: None, quit: false, stopped: true, wrote };
        }
        if lines[li].len() > SED_MAX_LINE {
            err = Some(too_long());
            break 'cycles;
        }
        let mut ps: Vec<u8> = lines[li].to_vec();
        li += 1;
        // Whether the line that was read ended in a newline: `p` and the print at
        // the end of the cycle give one back, but only when the input had one.
        let mut nl = li < lines.len() || have_nl;
        // The script, and `D` may send it back to the start over the rest of the
        // same line, which is the same cycle and reads no new line.
        let act;
        'cycle: loop {
            let mut outbuf: Vec<u8> = Vec::new();
            let mut a = Act::Next;
            let mut j = 0usize;
            while j < cmds.len() {
                // The line's number counts across the files and `$` is the last
                // line of the last one; `N` reads on, so both move under a script
                // that is still running.
                let ln = run.seen + li;
                let last = last_file && li == lines.len();
                let cmd = &cmds[j];
                if !cmd.addr.selects(&mut run.ranges[j], ln, &ps, last) {
                    if let SedCmd::Begin { to } = &cmd.cmd {
                        j = *to;
                        continue;
                    }
                    j += 1;
                    continue;
                }
                match cmd.cmd {
                    // A `{` whose address applied and its `End`: nothing to do
                    // but walk on with the commands between them.
                    SedCmd::Begin { .. } | SedCmd::End => {}
                    SedCmd::S {
                        ref re,
                        ref repl,
                        global,
                        nth,
                        print,
                        ref wfile,
                        line_no,
                        ref line_text,
                        ref file,
                    } => {
                        let mk = |m: String| SedErr {
                            line_no,
                            line_text: line_text.clone(),
                            file: file.clone(),
                            msg: m,
                        };
                        match sub_one(re, repl, global, nth, &mut ps) {
                            Ok(changed) => {
                                if changed {
                                    if print {
                                        outbuf.extend_from_slice(&ps);
                                        if nl {
                                            outbuf.push(b'\n');
                                        }
                                    }
                                    if let Some(name) = wfile {
                                        let mut t = ps.clone();
                                        t.push(b'\n');
                                        wrote.push((name.clone(), t));
                                    }
                                }
                            }
                            Err(m) => {
                                // A line that grew past the limit is sed's own
                                // message; anything else is the script's.
                                err = Some(if m == "line too long" { too_long() } else { mk(m) });
                                break 'cycles;
                            }
                        }
                    }
                    SedCmd::P => {
                        outbuf.extend_from_slice(&ps);
                        if nl {
                            outbuf.push(b'\n');
                        }
                    }
                    SedCmd::D => {
                        // The cycle ends here, with nothing printed, and no later
                        // command of the script runs for this line.
                        a = Act::NoPrint;
                        break;
                    }
                    SedCmd::Dc => {
                        // With a newline in the line the text up to it goes and the
                        // script starts again over the rest; with none it is `d`.
                        a = match ps.iter().position(|&b| b == b'\n') {
                            Some(p) => {
                                ps = ps[p + 1..].to_vec();
                                Act::Restart
                            }
                            None => Act::NoPrint,
                        };
                        break;
                    }
                    SedCmd::Nc => {
                        // `n`: this line is handed out and the next one is read
                        // into the pattern space. The script does not start
                        // again: the commands after the `n` run against the new
                        // line, which is how the Mac's sed was seen to do it.
                        if !quiet {
                            outbuf.extend_from_slice(&ps);
                            if nl {
                                outbuf.push(b'\n');
                            }
                        }
                        sink.add(&outbuf);
                        outbuf = Vec::new();
                        flush_pend(run, sink);
                        if !take_next(&lines, &mut li, &mut ps, false) {
                            quit = true;
                            break 'cycles;
                        }
                        nl = li < lines.len() || have_nl;
                    }
                    SedCmd::N => {
                        // Out of input, `N` ends the run: what the script had
                        // already printed for this line still goes, and the
                        // print at the end of the cycle does not.
                        sink.add(&outbuf);
                        outbuf = Vec::new();
                        flush_pend(run, sink);
                        if !take_next(&lines, &mut li, &mut ps, true) {
                            quit = true;
                            break 'cycles;
                        }
                        nl = li < lines.len() || have_nl;
                    }
                    SedCmd::Pc => {
                        // `P` gives the line up to the first newline, the newline
                        // with it, and leaves the pattern space alone. With no
                        // newline in the line it is `p` by another name.
                        match ps.iter().position(|&b| b == b'\n') {
                            Some(p) => {
                                outbuf.extend_from_slice(&ps[..p]);
                                outbuf.push(b'\n');
                            }
                            None => {
                                outbuf.extend_from_slice(&ps);
                                if nl {
                                    outbuf.push(b'\n');
                                }
                            }
                        }
                    }
                    SedCmd::Q => {
                        a = Act::Quit;
                        quit = true;
                        break;
                    }
                    SedCmd::Hold => hold = ps.clone(),
                    // `H` and `G` put the newline in front even when the other
                    // space is empty; `h` and `g` are a plain copy.
                    SedCmd::H => {
                        if hold.len() + ps.len() + 1 > SED_MAX_LINE {
                            err = Some(too_long());
                            break 'cycles;
                        }
                        hold.push(b'\n');
                        hold.extend_from_slice(&ps);
                    }
                    SedCmd::Get => ps = hold.clone(),
                    SedCmd::G => {
                        if ps.len() + hold.len() + 1 > SED_MAX_LINE {
                            err = Some(too_long());
                            break 'cycles;
                        }
                        ps.push(b'\n');
                        ps.extend_from_slice(&hold);
                    }
                    SedCmd::X => {
                        if hold.len() > SED_MAX_LINE {
                            err = Some(too_long());
                            break 'cycles;
                        }
                        core::mem::swap(&mut hold, &mut ps);
                    }
                    SedCmd::A(ref t) => {
                        // The text waits for the end of the cycle, so it comes
                        // out with `-n` too and after a `d`.
                        if !t.is_empty() {
                            if run.pend.len() + t.len() > SED_MAX_LINE {
                                err = Some(too_long());
                                break 'cycles;
                            }
                            run.pend.extend_from_slice(t);
                        }
                    }
                    SedCmd::I(ref t) => {
                        if !t.is_empty() {
                            outbuf.extend_from_slice(t);
                        }
                    }
                    SedCmd::C(ref t) => {
                        if !t.is_empty() {
                            outbuf.extend_from_slice(t);
                        }
                        a = Act::NoPrint;
                        break;
                    }
                    SedCmd::Eq => {
                        let mut s = Vec::new();
                        push_usize(&mut s, ln);
                        s.push(b'\n');
                        outbuf.extend_from_slice(&s);
                    }
                    SedCmd::Wf(ref name) => {
                        // The line goes to the file as it stands now, with a
                        // newline added even when the input left it off.
                        let mut t = ps.clone();
                        t.push(b'\n');
                        wrote.push((name.clone(), t));
                    }
                    SedCmd::L => {
                        outbuf.extend_from_slice(&sed_list(&ps));
                        outbuf.push(b'\n');
                    }
                    SedCmd::Y(ref from, ref to) => {
                        let mut map = [0u8; 256];
                        let mut set = [false; 256];
                        for (f, t) in from.iter().zip(to.iter()) {
                            map[*f as usize] = *t;
                            set[*f as usize] = true;
                        }
                        for b in ps.iter_mut() {
                            if set[*b as usize] {
                                *b = map[*b as usize];
                            }
                        }
                    }
                }
                j += 1;
            }
            match a {
                // `D` kept the rest of the line and sent the script back to the
                // top over it. Anything printed so far in this cycle was
                // printed, so it goes out first.
                Act::Restart => {
                    sink.add(&outbuf);
                    continue 'cycle;
                }
                _ => {
                    // The line goes out unless the cycle was ended by `d`, `D` or
                    // `c`, or the script said not to print anything.
                    if matches!(a, Act::Next | Act::Quit) && !quiet {
                        outbuf.extend_from_slice(&ps);
                        if nl {
                            outbuf.push(b'\n');
                        }
                    }
                    sink.add(&outbuf);
                    act = a;
                    break 'cycle;
                }
            }
        }
        // What an `a` of this cycle queued comes out at its end, before the next
        // line is read and whatever ended the cycle.
        flush_pend(run, sink);
        if matches!(act, Act::Exit | Act::Quit) {
            break 'cycles;
        }
    }
    // A run that ended at the end of the input or on a `q`: the text the last
    // `a` queued is the last thing the tool writes.
    flush_pend(run, sink);
    run.seen += li;
    run.hold = hold;
    SedOut { err, quit, stopped: false, wrote }
}

/// Hand over the text an `a` command queued, which comes out at the end of the
/// cycle it was written in, before the next line of input is read.
fn flush_pend(run: &mut SedRun, sink: &mut Sink<'_>) {
    if !run.pend.is_empty() {
        let p = core::mem::take(&mut run.pend);
        sink.add(&p);
    }
}

/// Take the next line of the input into the pattern space, as `n` and `N` do:
/// `n` puts it there on its own, `N` adds it under a newline. False when the
/// input has nothing left, which ends the run.
fn take_next(lines: &[&[u8]], li: &mut usize, ps: &mut Vec<u8>, join: bool) -> bool {
    if *li >= lines.len() {
        return false;
    }
    let grew = lines[*li].len() + usize::from(join);
    if join && ps.len() + grew > SED_MAX_LINE {
        *li = lines.len();
        return false;
    }
    if !join && grew > SED_MAX_LINE {
        *li = lines.len();
        return false;
    }
    if join {
        ps.push(b'\n');
    } else {
        ps.clear();
    }
    ps.extend_from_slice(lines[*li]);
    *li += 1;
    true
}

/// The message for a pattern space or a hold space that grew past the limit.
fn too_long() -> SedErr {
    SedErr {
        line_no: 0,
        line_text: String::new(),
        file: None,
        msg: "line too long".into(),
    }
}

/// One `s` command over the pattern space: `g` for every match, a number for
/// that one, and nothing else. Whether anything changed.
fn sub_one(
    re: &Regex,
    repl: &[u8],
    global: bool,
    nth: Option<usize>,
    ps: &mut Vec<u8>,
) -> Result<bool, String> {
    let ngroups = re.ngroups();
    let line = core::mem::take(ps);
    let r = if global {
        sub_all(re, &line, repl, ngroups)
    } else {
        sub_nth(re, &line, repl, ngroups, nth.unwrap_or(1))
    };
    let (new, did) = r?;
    *ps = new;
    Ok(did)
}

/// One `s///N`, where an empty match directly behind the one before is not
/// counted, as the Mac's sed was found to do.
fn sub_nth(
    re: &Regex,
    line: &[u8],
    repl: &[u8],
    ngroups: usize,
    want: usize,
) -> Result<(Vec<u8>, bool), String> {
    let mut from = 0usize;
    let mut k = 0usize;
    let mut was_behind: Option<usize> = None;
    loop {
        let Some((s, e, g)) = re.match_with_caps(line, from) else {
            if re.over() {
                return Err(alloc::string::String::from("regular expression too complex"));
            }
            return Ok((line.to_vec(), false));
        };
        if behind(was_behind, s, e) {
            was_behind = Some(e);
            from = s + 1;
            continue;
        }
        k += 1;
        if k == want {
            let groups = g.unwrap_or_default();
            let rep = sed_expand(repl, line, s, e, &groups, ngroups)?;
            let np = bump(line, s, e, rep)?;
            return Ok((np, true));
        }
        was_behind = Some(e);
        from = if e > s { e } else { s + 1 };
    }
}

/// Put one replacement into a line, with the size check that keeps the kernel
/// from being asked for more memory than it has.
fn bump(line: &[u8], s: usize, e: usize, rep: Vec<u8>) -> Result<Vec<u8>, String> {
    let len = line.len() - (e - s) + rep.len();
    if len > SED_MAX_LINE {
        return Err(alloc::string::String::from("line too long"));
    }
    let mut np = Vec::with_capacity(len);
    np.extend_from_slice(&line[..s]);
    np.extend_from_slice(&rep);
    np.extend_from_slice(&line[e..]);
    Ok(np)
}

/// One file on its own, with no run behind it: the line count starts here and
/// ends with this file. Returns the output and a script error (if any).
pub fn sed_exec(cmds: &[Cmd], data: &[u8], quiet: bool) -> (Vec<u8>, Option<SedErr>) {
    let mut out: Vec<u8> = Vec::new();
    let mut run = SedRun::new(cmds);
    let mut keep = |b: &[u8]| {
        out.extend_from_slice(b);
        true
    };
    let mut sink = Sink::new(&mut keep);
    let r = sed_run(cmds, data, quiet, &mut run, true, &mut sink, || false);
    sink.flush();
    (out, r.err)
}

impl Machine {
    /// Human-readable dump (host debugging only).
    #[allow(dead_code)]
    pub fn debug_dump(&self) -> String {
        let mut s = String::new();
        for (i, ins) in self.v.iter().enumerate() {
            s.push_str(&format!("{:3}  {:?}\n", i, ins));
        }
        s.push_str(&format!("terminal={} first={:?} can_empty={} ngroups={}\n",
            self.terminal, self.first, self.can_empty, self.ngroups));
        s
    }
}
