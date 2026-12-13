use alloc::vec::Vec;

const MAGIC: u32 = 0xd00d_feed;
const BEGIN_NODE: u32 = 1;
const END_NODE: u32 = 2;
const PROP: u32 = 3;
const NOP: u32 = 4;
const END: u32 = 9;
const MAX_DEPTH: usize = 32;

pub struct Node<'a> {
    pub name: &'a [u8],
    pub parent: Option<usize>,
    props: Vec<(&'a [u8], &'a [u8])>,
}

pub struct Tree<'a> {
    nodes: Vec<Node<'a>>,
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

fn cells(v: &[u8], at: usize, n: u32) -> Option<u64> {
    (0..n as usize).try_fold(0u64, |acc, i| Some(acc << 32 | be32(v, at + 4 * i)? as u64))
}

impl<'a> Tree<'a> {
    pub fn parse(b: &'a [u8]) -> Option<Self> {
        if be32(b, 0)? != MAGIC {
            return None;
        }
        let field = |i: usize| be32(b, 4 * i).map(|v| v as usize);
        let (structs, strings) = (field(2)?, field(3)?);
        let end = structs.checked_add(field(9)?)?.min(b.len());
        let mut nodes: Vec<Node<'a>> = Vec::new();
        let mut stack = [0usize; MAX_DEPTH];
        let mut depth = 0usize;
        let mut p = structs;
        while p + 4 <= end {
            let token = be32(b, p)?;
            p += 4;
            match token {
                BEGIN_NODE => {
                    let len = b.get(p..end)?.iter().position(|&c| c == 0)?;
                    let name = &b[p..p + len];
                    p = (p + len + 1).next_multiple_of(4);
                    if depth >= MAX_DEPTH {
                        return None;
                    }
                    let parent = depth.checked_sub(1).map(|d| stack[d]);
                    stack[depth] = nodes.len();
                    depth += 1;
                    nodes.push(Node { name, parent, props: Vec::new() });
                }
                END_NODE => depth = depth.checked_sub(1)?,
                PROP => {
                    let len = be32(b, p)? as usize;
                    let name_at = strings.checked_add(be32(b, p + 4)? as usize)?;
                    let value = p + 8;
                    p = value.checked_add(len)?.next_multiple_of(4);
                    if p > end {
                        return None;
                    }
                    let tail = b.get(name_at..)?;
                    let name = &tail[..tail.iter().position(|&c| c == 0)?];
                    let d = depth.checked_sub(1)?;
                    nodes[stack[d]].props.push((name, &b[value..value + len]));
                }
                NOP => {}
                END => break,
                _ => return None,
            }
        }
        Some(Self { nodes })
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn node(&self, n: usize) -> &Node<'a> {
        &self.nodes[n]
    }

    pub fn prop(&self, n: usize, name: &str) -> Option<&'a [u8]> {
        self.nodes.get(n)?.props.iter().find(|(k, _)| *k == name.as_bytes()).map(|(_, v)| *v)
    }

    pub fn u32s(&self, n: usize, name: &str) -> Vec<u32> {
        self.prop(n, name).map_or(Vec::new(), |v| v.as_chunks::<4>().0.iter().map(|c| u32::from_be_bytes(*c)).collect())
    }

    pub fn u32_of(&self, n: usize, name: &str) -> Option<u32> {
        self.u32s(n, name).first().copied()
    }

    pub fn strings(&self, n: usize, name: &str) -> Vec<&'a [u8]> {
        self.prop(n, name).map_or(Vec::new(), |v| v.split(|&c| c == 0).filter(|s| !s.is_empty()).collect())
    }

    pub fn is_compatible(&self, n: usize, want: &str) -> bool {
        self.strings(n, "compatible").contains(&want.as_bytes())
    }

    pub fn compatible(&self, want: &str) -> Vec<usize> {
        (0..self.nodes.len()).filter(|&n| self.is_compatible(n, want)).collect()
    }

    pub fn enabled(&self, n: usize) -> bool {
        self.prop(n, "status").is_none_or(|v| v.starts_with(b"okay") || v.starts_with(b"ok\0"))
    }

    pub fn by_phandle(&self, phandle: u32) -> Option<usize> {
        if phandle == 0 {
            return None;
        }
        (0..self.nodes.len()).find(|&n| self.u32_of(n, "phandle").or_else(|| self.u32_of(n, "linux,phandle")) == Some(phandle))
    }

    fn address_cells(&self, n: Option<usize>) -> u32 {
        n.and_then(|n| self.u32_of(n, "#address-cells")).unwrap_or(2).min(4)
    }

    fn size_cells(&self, n: Option<usize>) -> u32 {
        n.and_then(|n| self.u32_of(n, "#size-cells")).unwrap_or(1).min(4)
    }

    fn translate(&self, n: usize, mut addr: u64) -> Option<u64> {
        let mut bus = self.nodes[n].parent;
        while let Some(b) = bus {
            let up = self.nodes[b].parent;
            if up.is_none() {
                break;
            }
            if let Some(ranges) = self.prop(b, "ranges")
                && !ranges.is_empty()
            {
                let (ca, pa, cs) = (self.address_cells(Some(b)), self.address_cells(up), self.size_cells(Some(b)));
                let step = 4 * (ca + pa + cs) as usize;
                let mut hit = None;
                let mut q = 0;
                while step > 0 && q + step <= ranges.len() {
                    let from = cells(ranges, q, ca)?;
                    let to = cells(ranges, q + 4 * ca as usize, pa)?;
                    let size = cells(ranges, q + 4 * (ca + pa) as usize, cs)?;
                    if from <= addr && addr - from < size {
                        hit = Some(to + (addr - from));
                        break;
                    }
                    q += step;
                }
                addr = hit?;
            }
            bus = up;
        }
        Some(addr)
    }

    pub fn regs(&self, n: usize) -> Vec<(u64, u64)> {
        let parent = self.nodes[n].parent;
        let (ac, sc) = (self.address_cells(parent), self.size_cells(parent));
        let Some(reg) = self.prop(n, "reg") else { return Vec::new() };
        let step = 4 * (ac + sc) as usize;
        let mut out = Vec::new();
        let mut q = 0;
        while step > 0 && q + step <= reg.len() {
            let (Some(a), Some(s)) = (cells(reg, q, ac), cells(reg, q + 4 * ac as usize, sc)) else { break };
            match self.translate(n, a) {
                Some(phys) => out.push((phys, s)),
                None => out.push((u64::MAX, s)),
            }
            q += step;
        }
        out
    }

    pub fn reg_named(&self, n: usize, name: &str) -> Option<(u64, u64)> {
        let at = self.strings(n, "reg-names").iter().position(|s| *s == name.as_bytes())?;
        self.regs(n).get(at).copied().filter(|r| r.0 != u64::MAX)
    }

    fn interrupt_parent(&self, n: usize) -> Option<usize> {
        let mut at = Some(n);
        while let Some(k) = at {
            if let Some(p) = self.u32_of(k, "interrupt-parent") {
                return self.by_phandle(p);
            }
            at = self.nodes[k].parent;
        }
        None
    }

    pub fn irq_named(&self, n: usize, name: &str) -> Option<u32> {
        let at = self.strings(n, "interrupt-names").iter().position(|s| *s == name.as_bytes())?;
        self.irq(n, at)
    }

    pub fn irq(&self, n: usize, index: usize) -> Option<u32> {
        let ctl = self.interrupt_parent(n)?;
        let gic = self.strings(ctl, "compatible").iter().any(|c| c.starts_with(b"arm,") && c.windows(3).any(|w| w == b"gic"));
        let width = self.u32_of(ctl, "#interrupt-cells")? as usize;
        if !gic || width != 3 {
            return None;
        }
        let v = self.u32s(n, "interrupts");
        let (kind, line) = (*v.get(index * width)?, *v.get(index * width + 1)?);
        match kind {
            0 if line < 988 => Some(32 + line),
            1 if line < 16 => Some(16 + line),
            _ => None,
        }
    }
}
