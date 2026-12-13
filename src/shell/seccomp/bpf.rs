use alloc::vec::Vec;

pub(super) const MAX_INSNS: usize = 4096;
pub(super) const INSN: usize = 8;
pub(super) const WORDS: usize = 16;
const MEM: u32 = 16;
const DATA_BYTES: u32 = (WORDS * 4) as u32;
const ARGS_AT: u32 = 8;

const LD_IMM: u16 = 0x00;
const LDX_IMM: u16 = 0x01;
const ST: u16 = 0x02;
const STX: u16 = 0x03;
const LD_ABS: u16 = 0x20;
const LD_MEM: u16 = 0x60;
const LDX_MEM: u16 = 0x61;
const LD_LEN: u16 = 0x80;
const LDX_LEN: u16 = 0x81;
const ADD_K: u16 = 0x04;
const SUB_K: u16 = 0x14;
const MUL_K: u16 = 0x24;
const DIV_K: u16 = 0x34;
const OR_K: u16 = 0x44;
const AND_K: u16 = 0x54;
const LSH_K: u16 = 0x64;
const RSH_K: u16 = 0x74;
const NEG: u16 = 0x84;
const MOD_K: u16 = 0x94;
const XOR_K: u16 = 0xa4;
const ADD_X: u16 = 0x0c;
const SUB_X: u16 = 0x1c;
const MUL_X: u16 = 0x2c;
const DIV_X: u16 = 0x3c;
const OR_X: u16 = 0x4c;
const AND_X: u16 = 0x5c;
const LSH_X: u16 = 0x6c;
const RSH_X: u16 = 0x7c;
const MOD_X: u16 = 0x9c;
const XOR_X: u16 = 0xac;
const JA: u16 = 0x05;
const JEQ_K: u16 = 0x15;
const JEQ_X: u16 = 0x1d;
const JGT_K: u16 = 0x25;
const JGT_X: u16 = 0x2d;
const JGE_K: u16 = 0x35;
const JGE_X: u16 = 0x3d;
const JSET_K: u16 = 0x45;
const JSET_X: u16 = 0x4d;
const RET_K: u16 = 0x06;
const RET_A: u16 = 0x16;
const TAX: u16 = 0x07;
const TXA: u16 = 0x87;

#[derive(Clone, Copy)]
pub(super) struct Insn {
    code: u16,
    jt: u8,
    jf: u8,
    k: u32,
}

pub(super) fn decode(raw: &[u8]) -> Vec<Insn> {
    raw.as_chunks::<INSN>()
        .0
        .iter()
        .map(|c| Insn { code: u16::from_le_bytes([c[0], c[1]]), jt: c[2], jf: c[3], k: u32::from_le_bytes([c[4], c[5], c[6], c[7]]) })
        .collect()
}

fn conditional(code: u16) -> bool {
    matches!(code, JEQ_K | JEQ_X | JGT_K | JGT_X | JGE_K | JGE_X | JSET_K | JSET_X)
}

fn known(code: u16) -> bool {
    conditional(code)
        || matches!(
            code,
            LD_IMM | LDX_IMM | ST | STX | LD_ABS | LD_MEM | LDX_MEM | LD_LEN | LDX_LEN | ADD_K | SUB_K | MUL_K | DIV_K | OR_K | AND_K | LSH_K | RSH_K | NEG | MOD_K | XOR_K | ADD_X | SUB_X | MUL_X | DIV_X | OR_X | AND_X | LSH_X | RSH_X | MOD_X | XOR_X | JA | RET_K | RET_A | TAX | TXA
        )
}

pub(super) fn check(code: &[Insn]) -> bool {
    let len = code.len();
    if len == 0 || len > MAX_INSNS || !matches!(code[len - 1].code, RET_K | RET_A) {
        return false;
    }
    for (pc, i) in code.iter().enumerate() {
        let room = (len - pc - 1) as u64;
        let ok = known(i.code)
            && match i.code {
                DIV_K | MOD_K => i.k != 0,
                LSH_K | RSH_K => i.k < 32,
                LD_MEM | LDX_MEM | ST | STX => i.k < MEM,
                LD_ABS => i.k < DATA_BYTES && i.k % 4 == 0,
                JA => (i.k as u64) < room,
                c if conditional(c) => (i.jt as u64) < room && (i.jf as u64) < room,
                _ => true,
            };
        if !ok {
            return false;
        }
    }
    stores_before_loads(code)
}

fn stores_before_loads(code: &[Insn]) -> bool {
    let mut reach = alloc::vec![u16::MAX; code.len()];
    let mut valid = 0u16;
    for (pc, i) in code.iter().enumerate() {
        valid &= reach[pc];
        match i.code {
            ST | STX => valid |= 1 << i.k,
            LD_MEM | LDX_MEM if valid & (1 << i.k) == 0 => return false,
            JA => {
                reach[pc + 1 + i.k as usize] &= valid;
                valid = u16::MAX;
            }
            c if conditional(c) => {
                reach[pc + 1 + i.jt as usize] &= valid;
                reach[pc + 1 + i.jf as usize] &= valid;
                valid = u16::MAX;
            }
            RET_K | RET_A => valid = u16::MAX,
            _ => {}
        }
    }
    true
}

pub(super) fn run(code: &[Insn], data: &[u32; WORDS]) -> u32 {
    exec::<false>(code, data).unwrap_or(0)
}

pub(super) fn probe(code: &[Insn], data: &[u32; WORDS]) -> Option<u32> {
    exec::<true>(code, data)
}

#[inline(always)]
fn exec<const PROBE: bool>(code: &[Insn], data: &[u32; WORDS]) -> Option<u32> {
    let (mut a, mut x) = (0u32, 0u32);
    let mut mem = [0u32; MEM as usize];
    let mut pc = 0usize;
    loop {
        let Some(&i) = code.get(pc) else { return Some(0) };
        pc += 1;
        match i.code {
            LD_ABS => {
                if PROBE && i.k >= ARGS_AT {
                    return None;
                }
                a = data[(i.k >> 2) as usize & (WORDS - 1)];
            }
            JEQ_K => pc += (if a == i.k { i.jt } else { i.jf }) as usize,
            JGE_K => pc += (if a >= i.k { i.jt } else { i.jf }) as usize,
            JGT_K => pc += (if a > i.k { i.jt } else { i.jf }) as usize,
            JSET_K => pc += (if a & i.k != 0 { i.jt } else { i.jf }) as usize,
            RET_K => return Some(i.k),
            AND_K => a &= i.k,
            JA => pc += i.k as usize,
            JEQ_X => pc += (if a == x { i.jt } else { i.jf }) as usize,
            JGE_X => pc += (if a >= x { i.jt } else { i.jf }) as usize,
            JGT_X => pc += (if a > x { i.jt } else { i.jf }) as usize,
            JSET_X => pc += (if a & x != 0 { i.jt } else { i.jf }) as usize,
            RET_A => return Some(a),
            LD_IMM => a = i.k,
            LDX_IMM => x = i.k,
            LD_LEN => a = DATA_BYTES,
            LDX_LEN => x = DATA_BYTES,
            LD_MEM => a = mem[i.k as usize & (MEM as usize - 1)],
            LDX_MEM => x = mem[i.k as usize & (MEM as usize - 1)],
            ST => mem[i.k as usize & (MEM as usize - 1)] = a,
            STX => mem[i.k as usize & (MEM as usize - 1)] = x,
            TAX => x = a,
            TXA => a = x,
            ADD_K => a = a.wrapping_add(i.k),
            SUB_K => a = a.wrapping_sub(i.k),
            MUL_K => a = a.wrapping_mul(i.k),
            DIV_K => a /= i.k.max(1),
            MOD_K => a %= i.k.max(1),
            OR_K => a |= i.k,
            XOR_K => a ^= i.k,
            LSH_K => a = a.wrapping_shl(i.k),
            RSH_K => a = a.wrapping_shr(i.k),
            NEG => a = a.wrapping_neg(),
            ADD_X => a = a.wrapping_add(x),
            SUB_X => a = a.wrapping_sub(x),
            MUL_X => a = a.wrapping_mul(x),
            DIV_X if x == 0 => return Some(0),
            DIV_X => a /= x,
            MOD_X if x == 0 => return Some(0),
            MOD_X => a %= x,
            AND_X => a &= x,
            OR_X => a |= x,
            XOR_X => a ^= x,
            LSH_X => a = a.wrapping_shl(x),
            RSH_X => a = a.wrapping_shr(x),
            _ => return Some(0),
        }
    }
}
