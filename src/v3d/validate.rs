// Copyright © 2014-2015 Broadcom
//
// Permission is hereby granted, free of charge, to any person obtaining a
// copy of this software and associated documentation files (the "Software"),
// to deal in the Software without restriction, including without limitation
// the rights to use, copy, modify, merge, publish, distribute, sublicense,
// and/or sell copies of the Software, and to permit persons to whom the
// Software is furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice (including the next
// paragraph) shall be included in all copies or substantial portions of the
// Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.  IN NO EVENT SHALL
// THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
// FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS
// IN THE SOFTWARE.
//
// A Rust port of Mesa's src/gallium/drivers/vc4/kernel (vc4_validate.c,
// vc4_validate_shaders.c, vc4_render_cl.c, vc4_gem.c, vc4_packet.h) and
// vc4_qpu_defines.h, for Bramble.

use alloc::vec;
use alloc::vec::Vec;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fault(pub &'static str);

type Res<T> = Result<T, Fault>;

fn fail<T>(why: &'static str) -> Res<T> {
    Err(Fault(why))
}

pub const HALT: u8 = 0;
pub const NOP: u8 = 1;
pub const FLUSH: u8 = 4;
pub const FLUSH_ALL: u8 = 5;
pub const START_TILE_BINNING: u8 = 6;
pub const INCREMENT_SEMAPHORE: u8 = 7;
pub const WAIT_ON_SEMAPHORE: u8 = 8;
pub const BRANCH_TO_SUB_LIST: u8 = 17;
pub const STORE_MS_TILE_BUFFER: u8 = 24;
pub const STORE_MS_TILE_BUFFER_AND_EOF: u8 = 25;
pub const STORE_FULL_RES_TILE_BUFFER: u8 = 26;
pub const LOAD_FULL_RES_TILE_BUFFER: u8 = 27;
pub const STORE_TILE_BUFFER_GENERAL: u8 = 28;
pub const LOAD_TILE_BUFFER_GENERAL: u8 = 29;
pub const GL_INDEXED_PRIMITIVE: u8 = 32;
pub const GL_ARRAY_PRIMITIVE: u8 = 33;
pub const PRIMITIVE_LIST_FORMAT: u8 = 56;
pub const GL_SHADER_STATE: u8 = 64;
pub const CONFIGURATION_BITS: u8 = 96;
pub const FLAT_SHADE_FLAGS: u8 = 97;
pub const POINT_SIZE: u8 = 98;
pub const LINE_WIDTH: u8 = 99;
pub const RHT_X_BOUNDARY: u8 = 100;
pub const DEPTH_OFFSET: u8 = 101;
pub const CLIP_WINDOW: u8 = 102;
pub const VIEWPORT_OFFSET: u8 = 103;
pub const CLIPPER_XY_SCALING: u8 = 105;
pub const CLIPPER_Z_SCALING: u8 = 106;
pub const TILE_BINNING_MODE_CONFIG: u8 = 112;
pub const TILE_RENDERING_MODE_CONFIG: u8 = 113;
pub const CLEAR_COLORS: u8 = 114;
pub const TILE_COORDINATES: u8 = 115;
pub const GEM_HANDLES: u8 = 254;

const TILE_BUFFER_SIZE: u32 = 64 * 64 * 4;

pub const TILING_LINEAR: u32 = 0;
pub const TILING_T: u32 = 1;
pub const TILING_LT: u32 = 2;

const FULL_RES_EOF: u32 = 1 << 3;
const FULL_RES_DISABLE_CLEAR_ALL: u32 = 1 << 2;
const FULL_RES_DISABLE_ZS: u32 = 1 << 1;
const FULL_RES_DISABLE_COLOR: u32 = 1 << 0;
const TILE_BUFFER_EOF: u32 = 1 << 3;
const STORE_DISABLE_VG_MASK_CLEAR: u16 = 1 << 15;
const STORE_DISABLE_ZS_CLEAR: u16 = 1 << 14;
const STORE_DISABLE_COLOR_CLEAR: u16 = 1 << 13;

pub const LS_FORMAT_SHIFT: u32 = 8;
pub const LS_FORMAT_MASK: u32 = 3 << 8;
pub const LS_RGBA8888: u32 = 0;
pub const LS_BGR565_DITHER: u32 = 1;
pub const LS_BGR565: u32 = 2;
pub const LS_TILING_SHIFT: u32 = 4;
pub const LS_TILING_MASK: u32 = 3 << 4;
pub const LS_BUFFER_MASK: u32 = 7;
pub const LS_BUFFER_NONE: u32 = 0;
pub const LS_BUFFER_COLOR: u32 = 1;
pub const LS_BUFFER_ZS: u32 = 2;

pub const SHADER_FLAG_FS_SINGLE_THREAD: u16 = 1 << 0;

pub const BIN_DB_NON_MS: u8 = 1 << 7;
const BIN_ALLOC_BLOCK_SIZE_MASK: u8 = 3 << 5;
const BIN_ALLOC_BLOCK_SIZE_128: u8 = 2 << 5;
const BIN_ALLOC_INIT_BLOCK_SIZE_MASK: u8 = 3 << 3;
const BIN_ALLOC_INIT_BLOCK_SIZE_32: u8 = 0;
const BIN_AUTO_INIT_TSDA: u8 = 1 << 2;
pub const BIN_TILE_BUFFER_64BIT: u8 = 1 << 1;

pub const RENDER_MEMORY_FORMAT_SHIFT: u32 = 6;
pub const RENDER_MEMORY_FORMAT_MASK: u32 = 3 << 6;
pub const RENDER_DECIMATE_MODE_4X: u32 = 1 << 4;
pub const RENDER_FORMAT_SHIFT: u32 = 2;
pub const RENDER_FORMAT_MASK: u32 = 3 << 2;
pub const RENDER_FORMAT_BGR565_DITHERED: u32 = 0;
pub const RENDER_FORMAT_RGBA8888: u32 = 1;
pub const RENDER_FORMAT_BGR565: u32 = 2;
pub const RENDER_MS_MODE_4X: u32 = 1 << 0;

pub const SUBMIT_USE_CLEAR_COLOR: u32 = 1 << 0;
pub const SUBMIT_FIXED_RCL_ORDER: u32 = 1 << 1;
pub const SUBMIT_RCL_ORDER_INCREASING_X: u32 = 1 << 2;
pub const SUBMIT_RCL_ORDER_INCREASING_Y: u32 = 1 << 3;
const SUBMIT_FLAGS: u32 = SUBMIT_USE_CLEAR_COLOR | SUBMIT_FIXED_RCL_ORDER | SUBMIT_RCL_ORDER_INCREASING_X | SUBMIT_RCL_ORDER_INCREASING_Y;
pub const SURFACE_READ_IS_FULL_RES: u16 = 1 << 0;
pub const NO_SURFACE: u32 = !0;

const TEX_P0_OFFSET_MASK: u32 = 0xFFFF_F000;
const TEX_P0_CMMODE: u32 = 1 << 9;
const TEX_P2_PTYPE_SHIFT: u32 = 30;
const TEX_P2_PTYPE_IGNORED: u32 = 0;
const TEX_P2_PTYPE_CUBE_MAP_STRIDE: u32 = 1;
const TEX_P2_CMST_MASK: u32 = 0x3FFF_F000;

const TEX_RGBA8888: u32 = 0;
const TEX_RGBX8888: u32 = 1;
const TEX_RGBA4444: u32 = 2;
const TEX_RGBA5551: u32 = 3;
const TEX_RGB565: u32 = 4;
const TEX_LUMINANCE: u32 = 5;
const TEX_ALPHA: u32 = 6;
const TEX_LUMALPHA: u32 = 7;
const TEX_ETC1: u32 = 8;
const TEX_S16F: u32 = 9;
const TEX_S8: u32 = 10;
const TEX_S16: u32 = 11;
const TEX_RGBA32R: u32 = 16;

pub const MAX_BIN_CL: u32 = 16 << 20;
pub const MAX_SHADER_REC: u32 = 16 << 20;
pub const MAX_UNIFORMS: u32 = 16 << 20;
pub const MAX_SHADER_RECS: u32 = 1 << 20;
pub const MAX_BOS: u32 = 1 << 16;
pub const MAX_SHADER_SIZE: u32 = 1 << 20;

pub const fn packet_size(cmd: u8) -> u32 {
    match cmd {
        HALT | NOP | FLUSH | FLUSH_ALL | START_TILE_BINNING | INCREMENT_SEMAPHORE | WAIT_ON_SEMAPHORE => 1,
        STORE_MS_TILE_BUFFER | STORE_MS_TILE_BUFFER_AND_EOF => 1,
        BRANCH_TO_SUB_LIST | STORE_FULL_RES_TILE_BUFFER | LOAD_FULL_RES_TILE_BUFFER => 5,
        STORE_TILE_BUFFER_GENERAL | LOAD_TILE_BUFFER_GENERAL => 7,
        GL_INDEXED_PRIMITIVE => 14,
        GL_ARRAY_PRIMITIVE => 10,
        PRIMITIVE_LIST_FORMAT => 2,
        GL_SHADER_STATE => 5,
        CONFIGURATION_BITS => 4,
        FLAT_SHADE_FLAGS | POINT_SIZE | LINE_WIDTH | DEPTH_OFFSET | VIEWPORT_OFFSET => 5,
        RHT_X_BOUNDARY => 3,
        CLIP_WINDOW | CLIPPER_XY_SCALING | CLIPPER_Z_SCALING => 9,
        TILE_BINNING_MODE_CONFIG => 16,
        TILE_RENDERING_MODE_CONFIG => 11,
        CLEAR_COLORS => 14,
        TILE_COORDINATES => 3,
        GEM_HANDLES => 9,
        _ => 0,
    }
}

fn bin_allowed(cmd: u8) -> bool {
    matches!(
        cmd,
        HALT | NOP
            | FLUSH
            | FLUSH_ALL
            | START_TILE_BINNING
            | INCREMENT_SEMAPHORE
            | GL_INDEXED_PRIMITIVE
            | GL_ARRAY_PRIMITIVE
            | PRIMITIVE_LIST_FORMAT
            | GL_SHADER_STATE
            | CONFIGURATION_BITS
            | FLAT_SHADE_FLAGS
            | POINT_SIZE
            | LINE_WIDTH
            | RHT_X_BOUNDARY
            | DEPTH_OFFSET
            | CLIP_WINDOW
            | VIEWPORT_OFFSET
            | CLIPPER_XY_SCALING
            | CLIPPER_Z_SCALING
            | TILE_BINNING_MODE_CONFIG
            | GEM_HANDLES
    )
}

fn rd8(b: &[u8], at: usize) -> Res<u8> {
    b.get(at).copied().ok_or(Fault("read past the end of a buffer"))
}

fn rd16(b: &[u8], at: usize) -> Res<u16> {
    let s = b.get(at..at.checked_add(2).ok_or(Fault("offset overflow"))?).ok_or(Fault("read past the end of a buffer"))?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn rd32(b: &[u8], at: usize) -> Res<u32> {
    let s = b.get(at..at.checked_add(4).ok_or(Fault("offset overflow"))?).ok_or(Fault("read past the end of a buffer"))?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn wr8(b: &mut [u8], at: usize, v: u8) -> Res<()> {
    *b.get_mut(at).ok_or(Fault("write past the end of a buffer"))? = v;
    Ok(())
}

fn wr32(b: &mut [u8], at: usize, v: u32) -> Res<()> {
    let end = at.checked_add(4).ok_or(Fault("offset overflow"))?;
    b.get_mut(at..end).ok_or(Fault("write past the end of a buffer"))?.copy_from_slice(&v.to_le_bytes());
    Ok(())
}

fn round_up(x: u32, to: u32) -> Option<u32> {
    x.checked_next_multiple_of(to)
}

pub mod qpu {
    pub const SIG_NONE: u32 = 1;
    pub const SIG_THREAD_SWITCH: u32 = 2;
    pub const SIG_PROG_END: u32 = 3;
    pub const SIG_WAIT_FOR_SCOREBOARD: u32 = 4;
    pub const SIG_SCOREBOARD_UNLOCK: u32 = 5;
    pub const SIG_LAST_THREAD_SWITCH: u32 = 6;
    pub const SIG_COLOR_LOAD: u32 = 8;
    pub const SIG_LOAD_TMU0: u32 = 10;
    pub const SIG_LOAD_TMU1: u32 = 11;
    pub const SIG_SMALL_IMM: u32 = 13;
    pub const SIG_LOAD_IMM: u32 = 14;
    pub const SIG_BRANCH: u32 = 15;

    pub const R_UNIF: u32 = 32;
    pub const W_ACC0: u32 = 32;
    pub const W_ACC3: u32 = 35;
    pub const W_TMU_NOSWAP: u32 = 36;
    pub const W_HOST_INT: u32 = 38;
    pub const W_NOP: u32 = 39;
    pub const W_UNIFORMS_ADDRESS: u32 = 40;
    pub const W_TLB_Z: u32 = 44;
    pub const W_TLB_COLOR_MS: u32 = 45;
    pub const W_TLB_COLOR_ALL: u32 = 46;
    pub const W_TLB_ALPHA_MASK: u32 = 47;
    pub const W_VPM_ADDR: u32 = 50;
    pub const W_MUTEX_RELEASE: u32 = 51;
    pub const W_TMU0_S: u32 = 56;
    pub const W_TMU0_B: u32 = 59;
    pub const W_TMU1_S: u32 = 60;
    pub const W_TMU1_B: u32 = 63;

    pub const A_ADD: u32 = 12;
    pub const A_MIN: u32 = 18;
    pub const A_MAX: u32 = 19;

    pub const MUX_R3: u32 = 3;
    pub const MUX_A: u32 = 6;
    pub const MUX_B: u32 = 7;

    pub const COND_ALWAYS: u32 = 1;
    pub const PACK_A_NOP: u32 = 0;

    pub const PM: u64 = 1 << 56;
    pub const WS: u64 = 1 << 44;
    pub const BRANCH_REL: u64 = 1 << 51;
    pub const BRANCH_REG: u64 = 1 << 50;

    const fn field(inst: u64, high: u32, low: u32) -> u32 {
        ((inst >> low) & ((1u64 << (high - low + 1)) - 1)) as u32
    }

    pub const fn sig(i: u64) -> u32 {
        field(i, 63, 60)
    }
    pub const fn pack(i: u64) -> u32 {
        field(i, 55, 52)
    }
    pub const fn cond_add(i: u64) -> u32 {
        field(i, 51, 49)
    }
    pub const fn cond_mul(i: u64) -> u32 {
        field(i, 48, 46)
    }
    pub const fn waddr_add(i: u64) -> u32 {
        field(i, 43, 38)
    }
    pub const fn waddr_mul(i: u64) -> u32 {
        field(i, 37, 32)
    }
    pub const fn op_add(i: u64) -> u32 {
        field(i, 28, 24)
    }
    pub const fn raddr_a(i: u64) -> u32 {
        field(i, 23, 18)
    }
    pub const fn raddr_b(i: u64) -> u32 {
        field(i, 17, 12)
    }
    pub const fn add_a(i: u64) -> u32 {
        field(i, 11, 9)
    }
    pub const fn add_b(i: u64) -> u32 {
        field(i, 8, 6)
    }
    pub const fn load_imm(i: u64) -> u32 {
        field(i, 31, 0)
    }
    pub const fn branch_target(i: u64) -> i32 {
        field(i, 31, 0) as i32
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TexSample {
    pub direct: bool,
    pub p_offset: [u32; 4],
}

const UNUSED: u32 = !0;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shader {
    pub uniforms_size: u32,
    pub uniforms_src_size: u32,
    pub texture_samples: Vec<TexSample>,
    pub uniform_addr_offsets: Vec<u32>,
    pub threaded: bool,
}

const LIVE_REGS: usize = 32 + 32 + 4;

struct ShaderState<'a> {
    ip: u32,
    max_ip: u32,
    code: &'a [u64],
    tmu_setup: [TexSample; 2],
    tmu_writes: [u32; 2],
    min_clamp: [u32; LIVE_REGS],
    max_clamp: [bool; LIVE_REGS],
    immediates: [u32; LIVE_REGS],
    targets: Vec<bool>,
    needs_uniform_update: bool,
    needs_uniform_for_loop: bool,
    upper_half: bool,
}

fn waddr_to_live(waddr: u32, is_b: bool) -> Option<usize> {
    if waddr < 32 {
        Some(if is_b { 32 + waddr as usize } else { waddr as usize })
    } else if waddr <= qpu::W_ACC3 {
        Some(64 + (waddr - qpu::W_ACC0) as usize)
    } else {
        None
    }
}

fn add_a_to_live(inst: u64) -> Option<usize> {
    let add_a = qpu::add_a(inst);
    if add_a == qpu::MUX_A {
        Some(qpu::raddr_a(inst) as usize)
    } else if add_a == qpu::MUX_B && qpu::sig(inst) != qpu::SIG_SMALL_IMM {
        Some(32 + qpu::raddr_b(inst) as usize)
    } else if add_a <= qpu::MUX_R3 {
        Some(64 + add_a as usize)
    } else {
        None
    }
    .filter(|&r| r < LIVE_REGS)
}

fn upper_half(lri: usize) -> bool {
    (16..32).contains(&lri) || (48..64).contains(&lri)
}

fn tmu_write(waddr: u32) -> bool {
    (qpu::W_TMU0_S..=qpu::W_TMU1_B).contains(&waddr)
}

fn reads_uniform_as_b_arg(inst: u64) -> bool {
    let (add_b, ra, rb) = (qpu::add_b(inst), qpu::raddr_a(inst), qpu::raddr_b(inst));
    (add_b == qpu::MUX_A && ra == qpu::R_UNIF) || (add_b == qpu::MUX_B && rb == qpu::R_UNIF && qpu::sig(inst) != qpu::SIG_SMALL_IMM)
}

impl ShaderState<'_> {
    fn inst(&self) -> u64 {
        self.code[self.ip as usize]
    }

    fn reset(&mut self) {
        for s in self.tmu_setup.iter_mut() {
            s.p_offset = [UNUSED; 4];
        }
        self.min_clamp = [UNUSED; LIVE_REGS];
        self.max_clamp = [false; LIVE_REGS];
        self.immediates = [UNUSED; LIVE_REGS];
    }

    fn check_tmu_write(&mut self, out: &mut Shader, is_mul: bool) -> Res<()> {
        let inst = self.inst();
        let waddr = if is_mul { qpu::waddr_mul(inst) } else { qpu::waddr_add(inst) };
        let tmu = (waddr > qpu::W_TMU0_B) as usize;
        let submit = waddr == qpu::W_TMU0_S || waddr == qpu::W_TMU1_S;
        let direct = submit && self.tmu_writes[tmu] == 0;
        let sig = qpu::sig(inst);
        if sig == qpu::SIG_LOAD_IMM {
            return fail("texture setup from a load immediate");
        }
        if direct {
            if sig == qpu::SIG_SMALL_IMM {
                return fail("direct TMU read used a small immediate");
            }
            if is_mul || qpu::op_add(inst) != qpu::A_ADD {
                return fail("direct TMU load was not an add");
            }
            let Some(clamp_reg) = add_a_to_live(inst) else { return fail("direct TMU load was not clamped") };
            let clamp_offset = self.min_clamp[clamp_reg];
            if clamp_offset == UNUSED {
                return fail("direct TMU load was not clamped");
            }
            self.tmu_setup[tmu].p_offset[1] = clamp_offset;
            if !reads_uniform_as_b_arg(inst) {
                return fail("direct TMU load did not add to a uniform");
            }
            self.tmu_setup[tmu].direct = true;
        } else if qpu::raddr_a(inst) == qpu::R_UNIF || (sig != qpu::SIG_SMALL_IMM && qpu::raddr_b(inst) == qpu::R_UNIF) {
            return fail("uniform read in the same instruction as texture setup");
        }
        let n = self.tmu_writes[tmu] as usize;
        if n >= 4 {
            return fail("too many TMU parameters before dispatch");
        }
        self.tmu_setup[tmu].p_offset[n] = out.uniforms_size;
        self.tmu_writes[tmu] += 1;
        if !direct {
            if self.needs_uniform_update {
                return fail("texturing with an undefined uniform address");
            }
            out.uniforms_size = out.uniforms_size.checked_add(4).ok_or(Fault("uniform size overflow"))?;
        }
        if submit {
            out.texture_samples.push(self.tmu_setup[tmu]);
            self.tmu_setup[tmu] = TexSample { direct: false, p_offset: [UNUSED; 4] };
            self.tmu_writes[tmu] = 0;
        }
        Ok(())
    }

    fn uniform_address_write(&mut self, out: &mut Shader, is_mul: bool) -> Res<()> {
        let inst = self.inst();
        let expected = out.uniforms_size.checked_add(4).ok_or(Fault("uniform size overflow"))?;
        if qpu::sig(inst) != qpu::SIG_NONE {
            return fail("uniforms address change must be normal math");
        }
        if is_mul || qpu::op_add(inst) != qpu::A_ADD {
            return fail("uniform address reset must be an add");
        }
        if qpu::cond_add(inst) != qpu::COND_ALWAYS {
            return fail("uniform address reset must be unconditional");
        }
        if qpu::pack(inst) != qpu::PACK_A_NOP && inst & qpu::PM == 0 {
            return fail("no packing allowed on a uniforms reset");
        }
        let Some(lri) = add_a_to_live(inst) else { return fail("uniform address write needs an immediate first argument") };
        if self.immediates[lri] != expected {
            return fail("uniforms reset with the wrong offset");
        }
        if !reads_uniform_as_b_arg(inst) {
            return fail("second argument of a uniform address write must be a uniform");
        }
        self.needs_uniform_update = false;
        self.needs_uniform_for_loop = false;
        out.uniform_addr_offsets.push(out.uniforms_size / 4);
        Ok(())
    }

    fn check_reg_write(&mut self, out: &mut Shader, is_mul: bool) -> Res<()> {
        let inst = self.inst();
        let waddr = if is_mul { qpu::waddr_mul(inst) } else { qpu::waddr_add(inst) };
        let sig = qpu::sig(inst);
        let is_b = is_mul ^ (inst & qpu::WS != 0);
        if let Some(lri) = waddr_to_live(waddr, is_b) {
            let cond = if is_mul { qpu::cond_mul(inst) } else { qpu::cond_add(inst) };
            self.immediates[lri] = if sig == qpu::SIG_LOAD_IMM && qpu::pack(inst) == qpu::PACK_A_NOP && cond == qpu::COND_ALWAYS {
                qpu::load_imm(inst)
            } else {
                UNUSED
            };
            if upper_half(lri) {
                self.upper_half = true;
            }
        }
        match waddr {
            qpu::W_UNIFORMS_ADDRESS => {
                if is_b {
                    return fail("relative uniforms address change");
                }
                self.uniform_address_write(out, is_mul)
            }
            qpu::W_TLB_COLOR_MS | qpu::W_TLB_COLOR_ALL | qpu::W_TLB_Z => Ok(()),
            w if tmu_write(w) => self.check_tmu_write(out, is_mul),
            qpu::W_HOST_INT | qpu::W_TMU_NOSWAP | qpu::W_TLB_ALPHA_MASK | qpu::W_MUTEX_RELEASE => fail("unsupported write address"),
            qpu::W_VPM_ADDR => fail("general VPM DMA is not allowed"),
            _ => Ok(()),
        }
    }

    fn track_live_clamps(&mut self, out: &Shader) {
        let inst = self.inst();
        let ws = inst & qpu::WS != 0;
        let a_is_max0 = add_a_to_live(inst).is_some_and(|r| self.max_clamp[r]);
        if let Some(m) = waddr_to_live(qpu::waddr_mul(inst), !ws) {
            self.max_clamp[m] = false;
            self.min_clamp[m] = UNUSED;
        }
        let Some(a) = waddr_to_live(qpu::waddr_add(inst), ws) else { return };
        self.max_clamp[a] = false;
        self.min_clamp[a] = UNUSED;
        if qpu::cond_add(inst) != qpu::COND_ALWAYS || qpu::sig(inst) == qpu::SIG_LOAD_IMM {
            return;
        }
        let (op, add_a, add_b, ra, rb, sig) = (qpu::op_add(inst), qpu::add_a(inst), qpu::add_b(inst), qpu::raddr_a(inst), qpu::raddr_b(inst), qpu::sig(inst));
        if op == qpu::A_MAX {
            if sig != qpu::SIG_SMALL_IMM || rb != 0 || (add_a != qpu::MUX_B && add_b != qpu::MUX_B) {
                return;
            }
            self.max_clamp[a] = true;
        } else if op == qpu::A_MIN {
            if !a_is_max0 {
                return;
            }
            if !(add_b == qpu::MUX_A && ra == qpu::R_UNIF) && !(add_b == qpu::MUX_B && rb == qpu::R_UNIF && sig != qpu::SIG_SMALL_IMM) {
                return;
            }
            self.min_clamp[a] = out.uniforms_size;
        }
    }

    fn check_writes(&mut self, out: &mut Shader) -> Res<()> {
        let inst = self.inst();
        if tmu_write(qpu::waddr_add(inst)) && tmu_write(qpu::waddr_mul(inst)) {
            return fail("add and mul both set up textures");
        }
        let a = self.check_reg_write(out, false);
        let m = a.and_then(|_| self.check_reg_write(out, true));
        self.track_live_clamps(out);
        m
    }

    fn check_reads(&mut self, out: &mut Shader) -> Res<()> {
        let inst = self.inst();
        let (ra, rb, sig) = (qpu::raddr_a(inst), qpu::raddr_b(inst), qpu::sig(inst));
        if ra == qpu::R_UNIF || (rb == qpu::R_UNIF && sig != qpu::SIG_SMALL_IMM) {
            out.uniforms_size = out.uniforms_size.checked_add(4).ok_or(Fault("uniform size overflow"))?;
            if self.needs_uniform_update {
                return fail("uniform read with an undefined uniform address");
            }
        }
        if (16..32).contains(&ra) || ((16..32).contains(&rb) && sig != qpu::SIG_SMALL_IMM) {
            self.upper_half = true;
        }
        Ok(())
    }

    fn branch_target(&mut self) -> Res<()> {
        if !self.targets[self.ip as usize] {
            return Ok(());
        }
        if self.tmu_writes[0] != 0 || self.tmu_writes[1] != 0 {
            return fail("branch target landed during TMU setup");
        }
        self.reset();
        self.needs_uniform_update = true;
        Ok(())
    }
}

fn validate_branches(state: &mut ShaderState) -> Res<u32> {
    let Some(end) = state.code.iter().position(|&i| qpu::sig(i) == qpu::SIG_PROG_END) else {
        return fail("shader has no program end");
    };
    let end = end as u32;
    if end.checked_add(3).is_none_or(|e| e > state.max_ip) {
        return fail("program end delay slots run past the shader");
    }
    state.max_ip = end + 3;
    let mut last_branch: i64 = -4;
    for ip in 0..state.max_ip {
        let inst = state.code[ip as usize];
        if qpu::sig(inst) != qpu::SIG_BRANCH {
            continue;
        }
        if (ip as i64) - last_branch < 4 {
            return fail("branch inside branch delay slots");
        }
        last_branch = ip as i64;
        if ip + 4 > end {
            return fail("branch too close to program end");
        }
        if inst & qpu::BRANCH_REG != 0 {
            return fail("register branches are not allowed");
        }
        if inst & qpu::BRANCH_REL == 0 {
            return fail("branches must be relative");
        }
        let imm = qpu::branch_target(inst);
        if imm % 8 != 0 {
            return fail("branch target not aligned");
        }
        let target = (ip as i64) + 4 + (imm as i64 >> 3);
        if target < 0 || target > end as i64 {
            return fail("branch target outside the shader");
        }
        state.targets[target as usize] = true;
        state.targets[ip as usize + 4] = true;
    }
    Ok(end)
}

pub fn validate_shader(bytes: &[u8]) -> Res<Shader> {
    if bytes.is_empty() || !bytes.len().is_multiple_of(8) || bytes.len() > MAX_SHADER_SIZE as usize {
        return fail("shader size must be a non-zero multiple of 8");
    }
    let code: Vec<u64> = bytes.as_chunks::<8>().0.iter().map(|c| u64::from_le_bytes(*c)).collect();
    let mut state = ShaderState {
        ip: 0,
        max_ip: code.len() as u32,
        code: &code,
        tmu_setup: [TexSample { direct: false, p_offset: [UNUSED; 4] }; 2],
        tmu_writes: [0; 2],
        min_clamp: [UNUSED; LIVE_REGS],
        max_clamp: [false; LIVE_REGS],
        immediates: [UNUSED; LIVE_REGS],
        targets: vec![false; code.len() + 4],
        needs_uniform_update: false,
        needs_uniform_for_loop: false,
        upper_half: false,
    };
    let mut out = Shader::default();
    let end = validate_branches(&mut state)?;
    let mut last_switch: i64 = -3;
    for ip in 0..=end + 2 {
        state.ip = ip;
        let inst = code[ip as usize];
        let sig = qpu::sig(inst);
        state.branch_target()?;
        if ip as i64 == last_switch + 3 {
            for r in 64..LIVE_REGS {
                state.min_clamp[r] = UNUSED;
                state.max_clamp[r] = false;
                state.immediates[r] = UNUSED;
            }
        }
        match sig {
            qpu::SIG_NONE
            | qpu::SIG_WAIT_FOR_SCOREBOARD
            | qpu::SIG_SCOREBOARD_UNLOCK
            | qpu::SIG_COLOR_LOAD
            | qpu::SIG_LOAD_TMU0
            | qpu::SIG_LOAD_TMU1
            | qpu::SIG_PROG_END
            | qpu::SIG_SMALL_IMM
            | qpu::SIG_THREAD_SWITCH
            | qpu::SIG_LAST_THREAD_SWITCH => {
                state.check_writes(&mut out)?;
                state.check_reads(&mut out)?;
                if sig == qpu::SIG_PROG_END && ip != end {
                    return fail("second program end in the delay slots");
                }
                if sig == qpu::SIG_THREAD_SWITCH || sig == qpu::SIG_LAST_THREAD_SWITCH {
                    out.threaded = true;
                    if (ip as i64) < last_switch + 3 {
                        return fail("thread switch too soon after the last one");
                    }
                    last_switch = ip as i64;
                }
            }
            qpu::SIG_LOAD_IMM => state.check_writes(&mut out)?,
            qpu::SIG_BRANCH => {
                if qpu::waddr_add(inst) != qpu::W_NOP || qpu::waddr_mul(inst) != qpu::W_NOP {
                    return fail("branch instruction wrote a register");
                }
                if qpu::branch_target(inst) < 0 {
                    state.needs_uniform_for_loop = true;
                }
                if (ip as i64) < last_switch + 3 {
                    return fail("branch in thread switch delay slots");
                }
            }
            _ => return fail("unsupported QPU signal"),
        }
    }
    if state.tmu_writes[0] != 0 || state.tmu_writes[1] != 0 {
        return fail("texture setup without a submit at program end");
    }
    if out.threaded && state.upper_half {
        return fail("threaded shader uses the upper half of the registers");
    }
    if state.needs_uniform_for_loop {
        out.uniform_addr_offsets.push(out.uniforms_size / 4);
        out.uniforms_size = out.uniforms_size.checked_add(4).ok_or(Fault("uniform size overflow"))?;
    }
    let handles = (out.texture_samples.len() as u32).checked_mul(4).ok_or(Fault("too many texture samples"))?;
    out.uniforms_src_size = out.uniforms_size.checked_add(handles).ok_or(Fault("uniform size overflow"))?;
    for s in &out.texture_samples {
        for (i, &o) in s.p_offset.iter().enumerate() {
            let needed = i < 2;
            if (needed || o != UNUSED) && (o == UNUSED || o.checked_add(4).is_none_or(|e| e > out.uniforms_size)) {
                return fail("texture parameter outside the uniforms");
            }
        }
    }
    for &o in &out.uniform_addr_offsets {
        if o.checked_mul(4).and_then(|b| b.checked_add(4)).is_none_or(|e| e > out.uniforms_size) {
            return fail("uniform address slot outside the uniforms");
        }
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Surface {
    pub hindex: u32,
    pub offset: u32,
    pub bits: u16,
    pub flags: u16,
}

impl Surface {
    fn parse(b: &[u8], at: usize) -> Res<Self> {
        Ok(Surface { hindex: rd32(b, at)?, offset: rd32(b, at + 4)?, bits: rd16(b, at + 8)?, flags: rd16(b, at + 10)? })
    }

    fn write(&self, b: &mut [u8], at: usize) {
        b[at..at + 4].copy_from_slice(&self.hindex.to_le_bytes());
        b[at + 4..at + 8].copy_from_slice(&self.offset.to_le_bytes());
        b[at + 8..at + 10].copy_from_slice(&self.bits.to_le_bytes());
        b[at + 10..at + 12].copy_from_slice(&self.flags.to_le_bytes());
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Submit {
    pub bin_cl: u64,
    pub shader_rec: u64,
    pub uniforms: u64,
    pub bo_handles: u64,
    pub bin_cl_size: u32,
    pub shader_rec_size: u32,
    pub shader_rec_count: u32,
    pub uniforms_size: u32,
    pub bo_handle_count: u32,
    pub width: u16,
    pub height: u16,
    pub min_x_tile: u8,
    pub min_y_tile: u8,
    pub max_x_tile: u8,
    pub max_y_tile: u8,
    pub color_read: Surface,
    pub color_write: Surface,
    pub zs_read: Surface,
    pub zs_write: Surface,
    pub msaa_color_write: Surface,
    pub msaa_zs_write: Surface,
    pub clear_color: [u32; 2],
    pub clear_z: u32,
    pub clear_s: u8,
    pub flags: u32,
    pub seqno: u64,
    pub perfmonid: u32,
    pub in_sync: u32,
    pub out_sync: u32,
}

pub const SUBMIT_SIZE: usize = 176;
const SURFACES_AT: usize = 60;
pub const SEQNO_AT: usize = 152;

impl Submit {
    pub fn parse(b: &[u8]) -> Res<Self> {
        if b.len() < SUBMIT_SIZE {
            return fail("submit arguments too short");
        }
        let rd64 = |at: usize| -> Res<u64> { Ok(rd32(b, at)? as u64 | (rd32(b, at + 4)? as u64) << 32) };
        let s = |i: usize| Surface::parse(b, SURFACES_AT + 12 * i);
        Ok(Submit {
            bin_cl: rd64(0)?,
            shader_rec: rd64(8)?,
            uniforms: rd64(16)?,
            bo_handles: rd64(24)?,
            bin_cl_size: rd32(b, 32)?,
            shader_rec_size: rd32(b, 36)?,
            shader_rec_count: rd32(b, 40)?,
            uniforms_size: rd32(b, 44)?,
            bo_handle_count: rd32(b, 48)?,
            width: rd16(b, 52)?,
            height: rd16(b, 54)?,
            min_x_tile: rd8(b, 56)?,
            min_y_tile: rd8(b, 57)?,
            max_x_tile: rd8(b, 58)?,
            max_y_tile: rd8(b, 59)?,
            color_read: s(0)?,
            color_write: s(1)?,
            zs_read: s(2)?,
            zs_write: s(3)?,
            msaa_color_write: s(4)?,
            msaa_zs_write: s(5)?,
            clear_color: [rd32(b, 132)?, rd32(b, 136)?],
            clear_z: rd32(b, 140)?,
            clear_s: rd8(b, 144)?,
            flags: rd32(b, 148)?,
            seqno: rd64(SEQNO_AT)?,
            perfmonid: rd32(b, 160)?,
            in_sync: rd32(b, 164)?,
            out_sync: rd32(b, 168)?,
        })
    }

    pub fn bytes(&self) -> [u8; SUBMIT_SIZE] {
        let mut b = [0u8; SUBMIT_SIZE];
        let mut put = |at: usize, v: &[u8]| b[at..at + v.len()].copy_from_slice(v);
        put(0, &self.bin_cl.to_le_bytes());
        put(8, &self.shader_rec.to_le_bytes());
        put(16, &self.uniforms.to_le_bytes());
        put(24, &self.bo_handles.to_le_bytes());
        put(32, &self.bin_cl_size.to_le_bytes());
        put(36, &self.shader_rec_size.to_le_bytes());
        put(40, &self.shader_rec_count.to_le_bytes());
        put(44, &self.uniforms_size.to_le_bytes());
        put(48, &self.bo_handle_count.to_le_bytes());
        put(52, &self.width.to_le_bytes());
        put(54, &self.height.to_le_bytes());
        put(56, &[self.min_x_tile, self.min_y_tile, self.max_x_tile, self.max_y_tile]);
        put(132, &self.clear_color[0].to_le_bytes());
        put(136, &self.clear_color[1].to_le_bytes());
        put(140, &self.clear_z.to_le_bytes());
        put(144, &[self.clear_s]);
        put(148, &self.flags.to_le_bytes());
        put(SEQNO_AT, &self.seqno.to_le_bytes());
        put(160, &self.perfmonid.to_le_bytes());
        put(164, &self.in_sync.to_le_bytes());
        put(168, &self.out_sync.to_le_bytes());
        for (i, s) in [self.color_read, self.color_write, self.zs_read, self.zs_write, self.msaa_color_write, self.msaa_zs_write].iter().enumerate() {
            s.write(&mut b, SURFACES_AT + 12 * i);
        }
        b
    }
}

#[derive(Clone, Copy)]
pub struct Bo<'a> {
    pub paddr: u32,
    pub size: u32,
    pub shader: Option<&'a Shader>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Exec,
    Tile,
    Render,
}

#[derive(Debug)]
pub struct Exec {
    pub exec: Vec<u8>,
    pub exec_paddr: u32,
    pub rcl: Vec<u8>,
    pub rcl_paddr: u32,
    pub ct0: (u32, u32),
    pub ct1: (u32, u32),
}

struct ShaderRef {
    addr: u32,
    max_index: u32,
}

struct Job<'a, 'b> {
    args: &'a Submit,
    bos: &'a [Bo<'b>],
    exec: Vec<u8>,
    exec_paddr: u32,
    states: Vec<ShaderRef>,
    bo_index: [u32; 2],
    found_config: bool,
    found_start: bool,
    found_semaphore: bool,
    found_flush: bool,
    bin_tiles_x: u8,
    bin_tiles_y: u8,
    tile: Option<(u32, u32)>,
    tile_alloc_offset: u32,
    tile_width: u32,
    tile_height: u32,
    shader_rec_p: u32,
    shader_rec_v: usize,
    uniforms_v: usize,
    uniforms_p: u32,
}

fn utile_width(cpp: u32) -> u32 {
    match cpp {
        1 | 2 => 8,
        4 => 4,
        _ => 2,
    }
}

fn utile_height(cpp: u32) -> u32 {
    match cpp {
        1 => 8,
        _ => 4,
    }
}

fn size_is_lt(width: u32, height: u32, cpp: u32) -> bool {
    width <= 4 * utile_width(cpp) || height <= 4 * utile_height(cpp)
}

pub fn check_tex_size(bo: &Bo, offset: u32, tiling: u32, width: u32, height: u32, cpp: u32) -> bool {
    if width == 0 || height == 0 || width > 4096 || height > 4096 || !matches!(cpp, 1 | 2 | 4 | 8) {
        return false;
    }
    let (uw, uh) = (utile_width(cpp), utile_height(cpp));
    let (aw, ah) = match tiling {
        TILING_LINEAR => (width.next_multiple_of(uw), height),
        TILING_T => (width.next_multiple_of(uw * 8), height.next_multiple_of(uh * 8)),
        TILING_LT => (width.next_multiple_of(uw), height.next_multiple_of(uh)),
        _ => return false,
    };
    let size = aw as u64 * cpp as u64 * ah as u64;
    size + offset as u64 <= bo.size as u64
}

impl<'a, 'b> Job<'a, 'b> {
    fn use_bo(&self, index: u32) -> Res<Bo<'b>> {
        let bo = *self.bos.get(index as usize).ok_or(Fault("BO index out of range"))?;
        if bo.shader.is_some() {
            return fail("shader BO used as something other than a shader");
        }
        Ok(bo)
    }

    fn shader_bo(&self, index: u32) -> Res<(Bo<'b>, &'b Shader)> {
        let bo = *self.bos.get(index as usize).ok_or(Fault("shader handle out of range"))?;
        let shader = bo.shader.ok_or(Fault("shader record points at a BO that is not a shader"))?;
        Ok((bo, shader))
    }

    fn bin_packet(&mut self, cmd: u8, src: &[u8], at: usize, dst: usize, mem: &mut dyn FnMut(Kind, u32) -> Option<u32>) -> Res<()> {
        let size = self.args.bin_cl_size as usize;
        match cmd {
            FLUSH => {
                if at != size - 1 {
                    return fail("the bin CL must end with a flush");
                }
                self.found_flush = true;
            }
            START_TILE_BINNING => {
                if self.found_start {
                    return fail("duplicate start tile binning");
                }
                if !self.found_config {
                    return fail("start tile binning before the binning config");
                }
                self.found_start = true;
            }
            INCREMENT_SEMAPHORE => {
                if at + 2 != size {
                    return fail("increment semaphore must be second to last");
                }
                self.found_semaphore = true;
            }
            GL_INDEXED_PRIMITIVE => {
                let mode = rd8(src, at + 1)?;
                let length = rd32(src, at + 2)?;
                let offset = rd32(src, at + 6)?;
                let max_index = rd32(src, at + 10)?;
                let index_size = match mode >> 4 {
                    0 => 1u64,
                    1 => 2u64,
                    _ => return fail("index type must be 8 or 16 bits"),
                };
                let state = self.states.last_mut().ok_or(Fault("shader state must precede primitives"))?;
                state.max_index = state.max_index.max(max_index);
                let ib = self.use_bo(self.bo_index[0])?;
                if offset > ib.size || ((ib.size - offset) as u64) / index_size < length as u64 {
                    return fail("index buffer access overflow");
                }
                wr32(&mut self.exec, dst + 6, ib.paddr + offset)?;
            }
            GL_ARRAY_PRIMITIVE => {
                let length = rd32(src, at + 2)?;
                let base = rd32(src, at + 6)?;
                let state = self.states.last_mut().ok_or(Fault("shader state must precede primitives"))?;
                let Some(end) = length.checked_add(base) else { return fail("primitive vertex count overflow") };
                if length == 0 {
                    return Ok(());
                }
                state.max_index = state.max_index.max(end - 1);
            }
            GL_SHADER_STATE => {
                if self.states.len() >= self.args.shader_rec_count as usize {
                    return fail("more shader states than declared");
                }
                let addr = rd32(src, at + 1)?;
                if addr & !0xF != 0 {
                    return fail("high bits set in a shader record reference");
                }
                wr32(&mut self.exec, dst + 1, self.shader_rec_p.checked_add(addr).ok_or(Fault("address overflow"))?)?;
                let step = round_up(gl_shader_rec_size(addr), 16).ok_or(Fault("size overflow"))?;
                self.shader_rec_p = self.shader_rec_p.checked_add(step).ok_or(Fault("address overflow"))?;
                self.states.push(ShaderRef { addr, max_index: 0 });
            }
            TILE_BINNING_MODE_CONFIG => {
                if self.found_config {
                    return fail("duplicate binning config");
                }
                self.found_config = true;
                self.bin_tiles_x = rd8(src, at + 13)?;
                self.bin_tiles_y = rd8(src, at + 14)?;
                let flags = rd8(src, at + 15)?;
                if self.bin_tiles_x == 0 || self.bin_tiles_y == 0 {
                    return fail("binning config is too small");
                }
                if flags & (BIN_DB_NON_MS | BIN_TILE_BUFFER_64BIT) != 0 {
                    return fail("unsupported binning config flags");
                }
                let count = self.bin_tiles_x as u32 * self.bin_tiles_y as u32;
                let state_size = 48 * count;
                self.tile_alloc_offset = state_size.next_multiple_of(4096);
                wr8(&mut self.exec, dst + 15, (flags & !(BIN_ALLOC_INIT_BLOCK_SIZE_MASK | BIN_ALLOC_BLOCK_SIZE_MASK)) | BIN_AUTO_INIT_TSDA | BIN_ALLOC_INIT_BLOCK_SIZE_32 | BIN_ALLOC_BLOCK_SIZE_128)?;
                let alloc_size = (32 * count).next_multiple_of(256) + (1 << 20);
                let total = self.tile_alloc_offset + alloc_size;
                let paddr = mem(Kind::Tile, total).ok_or(Fault("out of GPU memory for the tile lists"))?;
                self.tile = Some((paddr, total));
                wr32(&mut self.exec, dst + 1, paddr + self.tile_alloc_offset)?;
                wr32(&mut self.exec, dst + 5, alloc_size)?;
                wr32(&mut self.exec, dst + 9, paddr)?;
            }
            GEM_HANDLES => {
                self.bo_index = [rd32(src, at + 1)?, rd32(src, at + 5)?];
            }
            _ => {}
        }
        Ok(())
    }

    fn bin_cl(&mut self, src: &[u8], mem: &mut dyn FnMut(Kind, u32) -> Option<u32>) -> Res<u32> {
        let len = src.len();
        let mut at = 0usize;
        let mut dst = 0usize;
        while at < len {
            let cmd = src[at];
            if !bin_allowed(cmd) {
                return fail("packet not allowed in the bin CL");
            }
            let size = packet_size(cmd) as usize;
            if at + size > len {
                return fail("packet runs past the end of the bin CL");
            }
            if cmd != GEM_HANDLES {
                self.exec.get_mut(dst..dst + size).ok_or(Fault("bin CL overflow"))?.copy_from_slice(&src[at..at + size]);
            }
            self.bin_packet(cmd, src, at, dst, mem)?;
            at += size;
            if cmd != GEM_HANDLES {
                dst += size;
            }
            if cmd == HALT {
                break;
            }
        }
        if !self.found_start {
            return fail("bin CL has no start tile binning");
        }
        if !self.found_semaphore || !self.found_flush {
            return fail("bin CL must end with increment semaphore and flush");
        }
        Ok(dst as u32)
    }

    fn reloc_tex(&mut self, uniforms: &[u8], data_at: usize, sample: &TexSample, handle: u32, out_at: usize) -> Res<()> {
        let rd = |o: u32| -> Res<u32> {
            if o == UNUSED {
                return Ok(0);
            }
            rd32(uniforms, data_at + o as usize)
        };
        let tex = self.use_bo(handle)?;
        let p0 = rd(sample.p_offset[0])?;
        let p1 = rd(sample.p_offset[1])?;
        let p2 = rd(sample.p_offset[2])?;
        let p3 = rd(sample.p_offset[3])?;
        let target = out_at + sample.p_offset[0] as usize;
        if sample.direct {
            if tex.size < 4 || p0 > tex.size - 4 {
                return fail("UBO offset greater than the UBO");
            }
            if p1 > tex.size - p0 - 4 {
                return fail("UBO clamp allows reads outside the UBO");
            }
            return wr32(&mut self.exec, target, tex.paddr + p0);
        }
        let mut width = (p1 >> 8) & 0x7FF;
        let mut height = (p1 >> 20) & 0x7FF;
        if width == 0 {
            width = 2048;
        }
        if height == 0 {
            height = 2048;
        }
        let miplevels = p0 & 0xF;
        let offset = p0 & TEX_P0_OFFSET_MASK;
        for p in [p2, p3] {
            let kind = p >> TEX_P2_PTYPE_SHIFT;
            if kind != TEX_P2_PTYPE_IGNORED && kind != TEX_P2_PTYPE_CUBE_MAP_STRIDE {
                return fail("child image texture parameters are not allowed");
            }
        }
        let mut cube_stride = 0u32;
        if p0 & TEX_P0_CMMODE != 0 {
            for p in [p2, p3] {
                if p >> TEX_P2_PTYPE_SHIFT == TEX_P2_PTYPE_CUBE_MAP_STRIDE {
                    if cube_stride != 0 {
                        return fail("cube map stride set twice");
                    }
                    cube_stride = p & TEX_P2_CMST_MASK;
                }
            }
            if cube_stride == 0 {
                return fail("cube map stride not set");
            }
        }
        let kind = ((p0 >> 4) & 0xF) | ((p1 >> 31) << 4);
        let cpp = match kind {
            TEX_RGBA8888 | TEX_RGBX8888 | TEX_RGBA32R => 4,
            TEX_RGBA4444 | TEX_RGBA5551 | TEX_RGB565 | TEX_LUMALPHA | TEX_S16F | TEX_S16 => 2,
            TEX_LUMINANCE | TEX_ALPHA | TEX_S8 => 1,
            TEX_ETC1 => {
                width = width.div_ceil(4);
                height = height.div_ceil(4);
                8
            }
            _ => return fail("texture format not supported"),
        };
        let (uw, uh) = (utile_width(cpp), utile_height(cpp));
        let mut tiling = if kind == TEX_RGBA32R {
            TILING_LINEAR
        } else if size_is_lt(width, height, cpp) {
            TILING_LT
        } else {
            TILING_T
        };
        let faces = cube_stride as u64 * 5;
        if offset as u64 + faces > u32::MAX as u64 || !check_tex_size(&tex, offset + faces as u32, tiling, width, height, cpp) {
            return fail("texture outside its BO");
        }
        let mut offset = offset;
        for i in 1..=miplevels {
            let lw = (width >> i).max(1);
            let lh = (height >> i).max(1);
            if tiling == TILING_T && size_is_lt(lw, lh, cpp) {
                tiling = TILING_LT;
            }
            let (aw, ah) = match tiling {
                TILING_T => (lw.next_multiple_of(uw * 8), lh.next_multiple_of(uh * 8)),
                TILING_LT => (lw.next_multiple_of(uw), lh.next_multiple_of(uh)),
                _ => (lw.next_multiple_of(uw), lh),
            };
            let level = aw * cpp * ah;
            if offset < level {
                return fail("mipmap level outside the BO");
            }
            offset -= level;
        }
        wr32(&mut self.exec, target, tex.paddr + p0)
    }

    fn shader_rec(&mut self, index: usize, recs: &[u8], rec_at: &mut usize, uniforms: &[u8], uni_at: &mut usize) -> Res<()> {
        const RELOCS: [usize; 3] = [4, 16, 28];
        let addr = self.states[index].addr;
        let max_index = self.states[index].max_index;
        let attributes = match addr & 7 {
            0 => 8,
            n => n,
        } as usize;
        let size = gl_shader_rec_size(addr) as usize;
        let relocs = RELOCS.len() + attributes;
        let handles_at = *rec_at;
        if recs.len().saturating_sub(handles_at) < relocs * 4 {
            return fail("shader records overflowed reading handles");
        }
        let pkt = handles_at + relocs * 4;
        if recs.len().saturating_sub(pkt) < size {
            return fail("shader records overflowed copying a record");
        }
        *rec_at = pkt + size;
        let v = self.shader_rec_v;
        self.exec.get_mut(v..v + size).ok_or(Fault("shader record overflow"))?.copy_from_slice(&recs[pkt..pkt + size]);
        self.shader_rec_v += size.next_multiple_of(16);
        let handle = |i: usize| rd32(recs, handles_at + 4 * i);
        let mut shaders = [(Bo { paddr: 0, size: 0, shader: None }, None::<&Shader>); 3];
        for (i, s) in shaders.iter_mut().enumerate() {
            let (bo, info) = self.shader_bo(handle(i)?)?;
            *s = (bo, Some(info));
        }
        let mut vbos = [Bo { paddr: 0, size: 0, shader: None }; 8];
        for (i, vbo) in vbos.iter_mut().enumerate().take(attributes) {
            *vbo = self.use_bo(handle(RELOCS.len() + i)?)?;
        }
        let flags = rd16(recs, pkt)?;
        let fs_threaded = shaders[0].1.is_some_and(|s| s.threaded);
        if (flags & SHADER_FLAG_FS_SINGLE_THREAD == 0) != fs_threaded {
            return fail("thread mode of the CL and the fragment shader differ");
        }
        if shaders[1].1.is_some_and(|s| s.threaded) || shaders[2].1.is_some_and(|s| s.threaded) {
            return fail("vertex and coordinate shaders cannot be threaded");
        }
        for (i, &o) in RELOCS.iter().enumerate() {
            let (bo, info) = shaders[i];
            let info = info.ok_or(Fault("missing shader"))?;
            if rd32(recs, pkt + o)? != 0 {
                return fail("shaders must be at offset 0 of their BO");
            }
            wr32(&mut self.exec, v + o, bo.paddr)?;
            if info.uniforms_src_size as usize > uniforms.len().saturating_sub(*uni_at) {
                return fail("uniforms source overflow");
            }
            let tex_handles = *uni_at;
            let data_at = tex_handles + 4 * info.texture_samples.len();
            let size = info.uniforms_size as usize;
            let out_at = self.uniforms_v;
            self.exec.get_mut(out_at..out_at + size).ok_or(Fault("uniforms overflow"))?.copy_from_slice(&uniforms[data_at..data_at + size]);
            for (t, sample) in info.texture_samples.iter().enumerate() {
                let h = rd32(uniforms, tex_handles + 4 * t)?;
                self.reloc_tex(uniforms, data_at, sample, h, out_at)?;
            }
            for &u in &info.uniform_addr_offsets {
                wr32(&mut self.exec, out_at + 4 * u as usize, self.uniforms_p)?;
            }
            wr32(&mut self.exec, v + o + 4, self.uniforms_p)?;
            *uni_at += info.uniforms_src_size as usize;
            self.uniforms_v += size;
            self.uniforms_p = self.uniforms_p.checked_add(info.uniforms_size).ok_or(Fault("address overflow"))?;
        }
        for (i, vbo) in vbos.iter().enumerate().take(attributes) {
            let o = 36 + i * 8;
            let offset = rd32(recs, pkt + o)?;
            let attr_size = rd8(recs, pkt + o + 4)? as u32 + 1;
            let mut stride = rd8(recs, pkt + o + 5)? as u32;
            if addr & 8 != 0 {
                stride |= rd32(recs, pkt + 100 + i * 4)? & !0xFF;
            }
            if vbo.size < offset || vbo.size - offset < attr_size {
                return fail("vertex attribute outside its BO");
            }
            if stride != 0 && max_index > (vbo.size - offset - attr_size) / stride {
                return fail("primitives use an index past the vertex buffer");
            }
            wr32(&mut self.exec, v + o, vbo.paddr + offset)?;
        }
        Ok(())
    }
}

fn gl_shader_rec_size(bits: u32) -> u32 {
    let count = match bits & 7 {
        0 => 8,
        n => n,
    };
    if bits & 8 != 0 { 100 + count * 4 } else { 36 + count * 8 }
}

struct Rcl {
    out: Vec<u8>,
}

impl Rcl {
    fn u8(&mut self, v: u8) {
        self.out.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }
    fn coords(&mut self, x: u8, y: u8) {
        self.u8(TILE_COORDINATES);
        self.u8(x);
        self.u8(y);
    }
    fn store_before_load(&mut self) {
        self.u8(STORE_TILE_BUFFER_GENERAL);
        self.u16(LS_BUFFER_NONE as u16 | STORE_DISABLE_COLOR_CLEAR | STORE_DISABLE_ZS_CLEAR | STORE_DISABLE_VG_MASK_CLEAR);
        self.u32(0);
    }
}

#[derive(Clone, Copy, Default)]
struct Setup<'b> {
    color_read: Option<Bo<'b>>,
    color_write: Option<Bo<'b>>,
    zs_read: Option<Bo<'b>>,
    zs_write: Option<Bo<'b>>,
    msaa_color_write: Option<Bo<'b>>,
    msaa_zs_write: Option<Bo<'b>>,
}

impl<'a, 'b> Job<'a, 'b> {
    fn full_res_offset(&self, bo: &Bo, surf: &Surface, x: u8, y: u8) -> u32 {
        let stride = (self.args.width as u32).div_ceil(self.tile_width);
        bo.paddr + surf.offset + TILE_BUFFER_SIZE * (stride * y as u32 + x as u32)
    }

    fn full_res_bounds(&self, bo: &Bo, surf: &Surface) -> Res<()> {
        let stride = (self.args.width as u32).div_ceil(self.tile_width);
        if surf.offset > bo.size {
            return fail("surface offset past its BO");
        }
        let last = stride * self.args.max_y_tile as u32 + self.args.max_x_tile as u32;
        if (bo.size - surf.offset) / TILE_BUFFER_SIZE <= last {
            return fail("full resolution tile outside its BO");
        }
        Ok(())
    }

    fn msaa_surface(&self, surf: &Surface) -> Res<Option<Bo<'b>>> {
        if surf.flags != 0 || surf.bits != 0 {
            return fail("MSAA surface had flags or bits set");
        }
        if surf.hindex == NO_SURFACE {
            return Ok(None);
        }
        let bo = self.use_bo(surf.hindex)?;
        if surf.offset & 0xF != 0 {
            return fail("MSAA write must be 16-byte aligned");
        }
        self.full_res_bounds(&bo, surf)?;
        Ok(Some(bo))
    }

    fn surface(&self, surf: &Surface, is_zs_write: bool) -> Res<Option<Bo<'b>>> {
        if surf.flags & !SURFACE_READ_IS_FULL_RES != 0 {
            return fail("unknown surface flags");
        }
        if surf.hindex == NO_SURFACE {
            return Ok(None);
        }
        let bo = self.use_bo(surf.hindex)?;
        if surf.flags & SURFACE_READ_IS_FULL_RES != 0 {
            if is_zs_write {
                return fail("a general Z/S write may not be full resolution");
            }
            if surf.bits != 0 {
                return fail("load/store bits set with a full resolution load");
            }
            if surf.offset & 0xF != 0 {
                return fail("full resolution load must be 16-byte aligned");
            }
            self.full_res_bounds(&bo, surf)?;
            return Ok(Some(bo));
        }
        let bits = surf.bits as u32;
        if bits & !(LS_TILING_MASK | LS_BUFFER_MASK | LS_FORMAT_MASK) != 0 {
            return fail("unknown load/store bits");
        }
        let tiling = (bits & LS_TILING_MASK) >> LS_TILING_SHIFT;
        let buffer = bits & LS_BUFFER_MASK;
        let format = (bits & LS_FORMAT_MASK) >> LS_FORMAT_SHIFT;
        if tiling > TILING_LT {
            return fail("bad tiling format");
        }
        let cpp = match buffer {
            LS_BUFFER_ZS if format == 0 => 4,
            LS_BUFFER_ZS => return fail("Z/S buffer with a colour format"),
            LS_BUFFER_COLOR => match format {
                LS_BGR565 | LS_BGR565_DITHER => 2,
                LS_RGBA8888 => 4,
                _ => return fail("bad tile buffer format"),
            },
            _ => return fail("bad load/store buffer"),
        };
        if surf.offset & 0xF != 0 {
            return fail("load/store buffer must be 16-byte aligned");
        }
        if !check_tex_size(&bo, surf.offset, tiling, self.args.width as u32, self.args.height as u32, cpp) {
            return fail("surface outside its BO");
        }
        Ok(Some(bo))
    }

    fn render_config_surface(&self, surf: &Surface) -> Res<Option<Bo<'b>>> {
        let bits = surf.bits as u32;
        if surf.flags != 0 {
            return fail("no flags allowed on the render config");
        }
        if bits & !(RENDER_MEMORY_FORMAT_MASK | RENDER_FORMAT_MASK | RENDER_MS_MODE_4X | RENDER_DECIMATE_MODE_4X) != 0 {
            return fail("unknown render config bits");
        }
        if surf.hindex == NO_SURFACE {
            return Ok(None);
        }
        let bo = self.use_bo(surf.hindex)?;
        let tiling = (bits & RENDER_MEMORY_FORMAT_MASK) >> RENDER_MEMORY_FORMAT_SHIFT;
        let format = (bits & RENDER_FORMAT_MASK) >> RENDER_FORMAT_SHIFT;
        if tiling > TILING_LT {
            return fail("bad tiling format");
        }
        let cpp = match format {
            RENDER_FORMAT_BGR565_DITHERED | RENDER_FORMAT_BGR565 => 2,
            RENDER_FORMAT_RGBA8888 => 4,
            _ => return fail("bad render format"),
        };
        if !check_tex_size(&bo, surf.offset, tiling, self.args.width as u32, self.args.height as u32, cpp) {
            return fail("render target outside its BO");
        }
        Ok(Some(bo))
    }

    fn emit_tile(&self, r: &mut Rcl, s: &Setup, x: u8, y: u8, first: bool, last: bool) {
        let args = self.args;
        let has_bin = args.bin_cl_size != 0;
        if let Some(bo) = &s.color_read {
            if args.color_read.flags & SURFACE_READ_IS_FULL_RES != 0 {
                r.u8(LOAD_FULL_RES_TILE_BUFFER);
                r.u32(self.full_res_offset(bo, &args.color_read, x, y) | FULL_RES_DISABLE_ZS);
            } else {
                r.u8(LOAD_TILE_BUFFER_GENERAL);
                r.u16(args.color_read.bits);
                r.u32(bo.paddr + args.color_read.offset);
            }
        }
        if let Some(bo) = &s.zs_read {
            if s.color_read.is_some() {
                r.coords(x, y);
                r.store_before_load();
            }
            if args.zs_read.flags & SURFACE_READ_IS_FULL_RES != 0 {
                r.u8(LOAD_FULL_RES_TILE_BUFFER);
                r.u32(self.full_res_offset(bo, &args.zs_read, x, y) | FULL_RES_DISABLE_COLOR);
            } else {
                r.u8(LOAD_TILE_BUFFER_GENERAL);
                r.u16(args.zs_read.bits);
                r.u32(bo.paddr + args.zs_read.offset);
            }
        }
        r.coords(x, y);
        if first && has_bin {
            r.u8(WAIT_ON_SEMAPHORE);
        }
        if has_bin && let Some((tile, _)) = self.tile {
            r.u8(BRANCH_TO_SUB_LIST);
            r.u32(tile + self.tile_alloc_offset + (y as u32 * self.bin_tiles_x as u32 + x as u32) * 32);
        }
        if let Some(bo) = &s.msaa_color_write {
            let last_write = s.msaa_zs_write.is_none() && s.zs_write.is_none() && s.color_write.is_none();
            let mut bits = FULL_RES_DISABLE_ZS;
            if !last_write {
                bits |= FULL_RES_DISABLE_CLEAR_ALL;
            } else if last {
                bits |= FULL_RES_EOF;
            }
            r.u8(STORE_FULL_RES_TILE_BUFFER);
            r.u32(self.full_res_offset(bo, &args.msaa_color_write, x, y) | bits);
        }
        if let Some(bo) = &s.msaa_zs_write {
            let last_write = s.zs_write.is_none() && s.color_write.is_none();
            let mut bits = FULL_RES_DISABLE_COLOR;
            if s.msaa_color_write.is_some() {
                r.coords(x, y);
            }
            if !last_write {
                bits |= FULL_RES_DISABLE_CLEAR_ALL;
            } else if last {
                bits |= FULL_RES_EOF;
            }
            r.u8(STORE_FULL_RES_TILE_BUFFER);
            r.u32(self.full_res_offset(bo, &args.msaa_zs_write, x, y) | bits);
        }
        if let Some(bo) = &s.zs_write {
            let last_write = s.color_write.is_none();
            if s.msaa_color_write.is_some() || s.msaa_zs_write.is_some() {
                r.coords(x, y);
            }
            r.u8(STORE_TILE_BUFFER_GENERAL);
            r.u16(args.zs_write.bits | if last_write { 0 } else { STORE_DISABLE_COLOR_CLEAR });
            r.u32((bo.paddr + args.zs_write.offset) | if last && last_write { TILE_BUFFER_EOF } else { 0 });
        }
        if s.color_write.is_some() {
            if s.msaa_color_write.is_some() || s.msaa_zs_write.is_some() || s.zs_write.is_some() {
                r.coords(x, y);
            }
            r.u8(if last { STORE_MS_TILE_BUFFER_AND_EOF } else { STORE_MS_TILE_BUFFER });
        }
    }

    fn rcl(&self) -> Res<Vec<u8>> {
        let args = self.args;
        let has_bin = args.bin_cl_size != 0;
        if args.min_x_tile > args.max_x_tile || args.min_y_tile > args.max_y_tile {
            return fail("bad render tile set");
        }
        if args.width == 0 || args.height == 0 {
            return fail("empty render size");
        }
        if args.max_x_tile as u32 * self.tile_width >= args.width as u32 || args.max_y_tile as u32 * self.tile_height >= args.height as u32 {
            return fail("render tiles outside the render size");
        }
        if has_bin && (args.max_x_tile >= self.bin_tiles_x || args.max_y_tile >= self.bin_tiles_y) {
            return fail("render tiles outside the bin config");
        }
        let s = Setup {
            color_write: self.render_config_surface(&args.color_write)?,
            color_read: self.surface(&args.color_read, false)?,
            zs_read: self.surface(&args.zs_read, false)?,
            zs_write: self.surface(&args.zs_write, true)?,
            msaa_color_write: self.msaa_surface(&args.msaa_color_write)?,
            msaa_zs_write: self.msaa_surface(&args.msaa_zs_write)?,
        };
        if s.color_write.is_none() && s.zs_write.is_none() && s.msaa_color_write.is_none() && s.msaa_zs_write.is_none() {
            return fail("the render CL needs a colour or Z/S write");
        }
        let (mut positive_x, mut positive_y) = (true, true);
        if args.flags & SUBMIT_FIXED_RCL_ORDER != 0 {
            positive_x = args.flags & SUBMIT_RCL_ORDER_INCREASING_X != 0;
            positive_y = args.flags & SUBMIT_RCL_ORDER_INCREASING_Y != 0;
        }
        let mut r = Rcl { out: Vec::new() };
        r.u8(TILE_RENDERING_MODE_CONFIG);
        r.u32(s.color_write.map_or(0, |bo| bo.paddr + args.color_write.offset));
        r.u16(args.width);
        r.u16(args.height);
        r.u16(args.color_write.bits);
        if args.flags & SUBMIT_USE_CLEAR_COLOR != 0 {
            r.u8(CLEAR_COLORS);
            r.u32(args.clear_color[0]);
            r.u32(args.clear_color[1]);
            r.u32(args.clear_z);
            r.u8(args.clear_s);
            r.coords(0, 0);
            r.u8(STORE_TILE_BUFFER_GENERAL);
            r.u16(LS_BUFFER_NONE as u16);
            r.u32(0);
        }
        let xtiles = args.max_x_tile - args.min_x_tile + 1;
        let ytiles = args.max_y_tile - args.min_y_tile + 1;
        for yi in 0..ytiles {
            let y = if positive_y { args.min_y_tile + yi } else { args.max_y_tile - yi };
            for xi in 0..xtiles {
                let x = if positive_x { args.min_x_tile + xi } else { args.max_x_tile - xi };
                self.emit_tile(&mut r, &s, x, y, xi == 0 && yi == 0, xi == xtiles - 1 && yi == ytiles - 1);
            }
        }
        Ok(r.out)
    }
}

pub fn validate(args: &Submit, bin: &[u8], shader_rec: &[u8], uniforms: &[u8], bos: &[Bo], mem: &mut dyn FnMut(Kind, u32) -> Option<u32>) -> Res<Exec> {
    if args.flags & !SUBMIT_FLAGS != 0 {
        return fail("unknown submit flags");
    }
    if args.perfmonid != 0 || args.in_sync != 0 || args.out_sync != 0 {
        return fail("perfmons and sync objects are not supported");
    }
    if bin.len() != args.bin_cl_size as usize || shader_rec.len() != args.shader_rec_size as usize || uniforms.len() != args.uniforms_size as usize {
        return fail("buffer sizes do not match the arguments");
    }
    if args.bin_cl_size > MAX_BIN_CL || args.shader_rec_size > MAX_SHADER_REC || args.uniforms_size > MAX_UNIFORMS || args.shader_rec_count > MAX_SHADER_RECS {
        return fail("submit is too large");
    }
    let multisample = args.color_write.bits as u32 & RENDER_MS_MODE_4X != 0;
    let mut job = Job {
        args,
        bos,
        exec: Vec::new(),
        exec_paddr: 0,
        states: Vec::new(),
        bo_index: [0; 2],
        found_config: false,
        found_start: false,
        found_semaphore: false,
        found_flush: false,
        bin_tiles_x: 0,
        bin_tiles_y: 0,
        tile: None,
        tile_alloc_offset: 0,
        tile_width: if multisample { 32 } else { 64 },
        tile_height: if multisample { 32 } else { 64 },
        shader_rec_p: 0,
        shader_rec_v: 0,
        uniforms_v: 0,
        uniforms_p: 0,
    };
    let mut ct0 = (0, 0);
    if args.bin_cl_size != 0 {
        let rec_offset = round_up(args.bin_cl_size, 16).ok_or(Fault("size overflow"))?;
        let uni_offset = rec_offset.checked_add(args.shader_rec_size).ok_or(Fault("size overflow"))?;
        let exec_size = uni_offset.checked_add(args.uniforms_size).ok_or(Fault("size overflow"))?;
        job.exec = vec![0u8; exec_size as usize];
        job.exec_paddr = mem(Kind::Exec, exec_size).ok_or(Fault("out of GPU memory for the command list"))?;
        if job.exec_paddr.checked_add(exec_size).is_none() {
            return fail("exec BO beyond 4 GiB");
        }
        job.states.try_reserve(args.shader_rec_count.min(4096) as usize).map_err(|_| Fault("out of memory"))?;
        job.shader_rec_v = rec_offset as usize;
        job.shader_rec_p = job.exec_paddr + rec_offset;
        job.uniforms_v = uni_offset as usize;
        job.uniforms_p = job.exec_paddr + uni_offset;
        let end = job.bin_cl(bin, mem)?;
        ct0 = (job.exec_paddr, job.exec_paddr + end);
        let (mut rec_at, mut uni_at) = (0usize, 0usize);
        for i in 0..job.states.len() {
            job.shader_rec(i, shader_rec, &mut rec_at, uniforms, &mut uni_at)?;
        }
    } else if args.shader_rec_size != 0 || args.uniforms_size != 0 || args.shader_rec_count != 0 {
        return fail("shader records without a bin CL");
    }
    let rcl = job.rcl()?;
    let rcl_paddr = mem(Kind::Render, rcl.len() as u32).ok_or(Fault("out of GPU memory for the render list"))?;
    Ok(Exec {
        ct1: (rcl_paddr, rcl_paddr + rcl.len() as u32),
        rcl,
        rcl_paddr,
        exec: job.exec,
        exec_paddr: job.exec_paddr,
        ct0,
    })
}
