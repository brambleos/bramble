//! Cache maintenance: x86_64 main memory is cache-coherent for bus masters
//! (docs/arch.md), so these keep their signatures and do nothing. Anything
//! touching a UC-mapped device window is already ordered by the caller's
//! fences; `sync_code` needs no op because x86 cores snoop their own stores
//! into their own code streams.

pub fn dcache_line() -> usize {
    64
}

pub fn clean_invalidate(_addr: usize, _len: usize) {}

pub fn clean(_addr: usize, _len: usize) {}

pub fn invalidate(_addr: usize, _len: usize) {}

pub fn invalidate_icache() {}

pub fn sync_code(_addr: usize, _len: usize) {}
