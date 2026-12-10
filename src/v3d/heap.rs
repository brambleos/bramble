use alloc::vec::Vec;

pub const PAGE: u64 = 4096;

pub struct Heap {
    pub free: Vec<(u64, u64)>,
}

impl Heap {
    pub fn new(start: u64, len: u64) -> Heap {
        Heap { free: if len > 0 { alloc::vec![(start, len)] } else { Vec::new() } }
    }

    pub fn alloc(&mut self, size: u64) -> Option<u64> {
        let size = size.checked_next_multiple_of(PAGE).filter(|&s| s > 0)?;
        let i = self.free.iter().position(|&(_, len)| len >= size)?;
        let (at, len) = self.free[i];
        if len == size {
            self.free.remove(i);
        } else {
            self.free[i] = (at + size, len - size);
        }
        Some(at)
    }

    pub fn release(&mut self, at: u64, size: u64) {
        let size = size.next_multiple_of(PAGE);
        let i = self.free.partition_point(|&(s, _)| s < at);
        self.free.insert(i, (at, size));
        if i + 1 < self.free.len() && at + size == self.free[i + 1].0 {
            self.free[i].1 += self.free[i + 1].1;
            self.free.remove(i + 1);
        }
        if i > 0 && self.free[i - 1].0 + self.free[i - 1].1 == at {
            self.free[i - 1].1 += self.free[i].1;
            self.free.remove(i);
        }
    }

    pub fn available(&self) -> u64 {
        self.free.iter().map(|f| f.1).sum()
    }
}
