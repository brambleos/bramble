use alloc::vec::Vec;

pub const TI_WAIT_RESP: u32 = 1 << 3;
pub const TI_DEST_DREQ: u32 = 1 << 6;
pub const TI_SRC_INC: u32 = 1 << 8;
pub const TI_NO_WIDE_BURSTS: u32 = 1 << 26;
pub const DREQ_PWM: u32 = 5;
pub const BLOCK_BYTES: u32 = 32;
pub const MAX_LEN: u32 = (1 << 30) - 1;

pub const fn permap(dreq: u32) -> u32 {
    (dreq & 0x1F) << 16
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block {
    pub ti: u32,
    pub source: u32,
    pub dest: u32,
    pub len: u32,
    pub stride: u32,
    pub next: u32,
}

impl Block {
    pub fn words(&self) -> [u32; 8] {
        [self.ti, self.source, self.dest, self.len, self.stride, self.next, 0, 0]
    }
}

pub fn ring(blocks: u32, buffers: u32, count: usize, bytes: u32, fifo: u32, dreq: u32) -> Vec<Block> {
    (0..count)
        .map(|i| Block {
            ti: TI_WAIT_RESP | TI_DEST_DREQ | TI_SRC_INC | TI_NO_WIDE_BURSTS | permap(dreq),
            source: buffers + bytes * i as u32,
            dest: fifo,
            len: bytes.min(MAX_LEN),
            stride: 0,
            next: blocks + BLOCK_BYTES * ((i + 1) % count) as u32,
        })
        .collect()
}

pub fn index_of(conblk: u32, blocks: u32, count: usize) -> Option<usize> {
    let off = conblk.checked_sub(blocks)?;
    (off % BLOCK_BYTES == 0 && ((off / BLOCK_BYTES) as usize) < count).then_some((off / BLOCK_BYTES) as usize)
}
