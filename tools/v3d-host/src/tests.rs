use crate::validate::*;

const BIN_MS_MODE_4X: u8 = 1;

trait NoSurface {
    const NONE: Surface;
}

impl NoSurface for Surface {
    const NONE: Surface = Surface { hindex: NO_SURFACE, offset: 0, bits: 0, flags: 0 };
}

const W_NOP: u64 = 39;
const R_NOP: u64 = 39;
const R_UNIF: u64 = 32;
const OP_OR: u64 = 21;
const OP_ADD: u64 = 12;
const OP_MIN: u64 = 18;
const OP_MAX: u64 = 19;
const MUX_A: u64 = 6;
const MUX_B: u64 = 7;
const ALWAYS: u64 = 1;

#[derive(Clone, Copy)]
struct Alu {
    sig: u64,
    cond_add: u64,
    waddr_add: u64,
    waddr_mul: u64,
    op_add: u64,
    ra: u64,
    rb: u64,
    add_a: u64,
    add_b: u64,
    ws: bool,
}

impl Alu {
    fn nop() -> Self {
        Alu { sig: 1, cond_add: 0, waddr_add: W_NOP, waddr_mul: W_NOP, op_add: 0, ra: R_NOP, rb: R_NOP, add_a: 0, add_b: 0, ws: false }
    }
    fn write(waddr: u64) -> Self {
        Alu { cond_add: ALWAYS, waddr_add: waddr, op_add: OP_OR, ..Alu::nop() }
    }
    fn sig(self, sig: u64) -> Self {
        Alu { sig, ..self }
    }
    fn enc(self) -> u64 {
        self.sig << 60
            | self.cond_add << 49
            | (self.ws as u64) << 44
            | self.waddr_add << 38
            | self.waddr_mul << 32
            | self.op_add << 24
            | self.ra << 18
            | self.rb << 12
            | self.add_a << 9
            | self.add_b << 6
    }
}

fn nop() -> u64 {
    Alu::nop().enc()
}

fn load_imm(waddr: u64, value: u32) -> u64 {
    14 << 60 | ALWAYS << 49 | waddr << 38 | W_NOP << 32 | value as u64
}

fn branch(rel_insts: i64, flags: u64) -> u64 {
    15 << 60 | 15 << 52 | flags | W_NOP << 38 | W_NOP << 32 | ((rel_insts * 8) as i32 as u32) as u64
}

const BRANCH_REL: u64 = 1 << 51;
const BRANCH_REG: u64 = 1 << 50;

fn end(mut code: Vec<u64>) -> Vec<u64> {
    code.push(Alu::nop().sig(3).enc());
    code.push(nop());
    code.push(nop());
    code
}

fn bytes(code: &[u64]) -> Vec<u8> {
    code.iter().flat_map(|i| i.to_le_bytes()).collect()
}

fn fs_plain() -> Vec<u64> {
    end(vec![nop(), Alu::write(46).enc()])
}

fn vs_plain() -> Vec<u64> {
    end(vec![nop(), Alu::write(48).enc()])
}

fn fs_threaded() -> Vec<u64> {
    end(vec![nop(), Alu::nop().sig(2).enc(), nop(), nop(), Alu::write(46).enc(), Alu::nop().sig(6).enc(), nop(), nop(), nop()])
}

fn fs_texture() -> Vec<u64> {
    end(vec![Alu::write(57).enc(), Alu::write(56).enc(), Alu::nop().sig(10).enc(), Alu::write(46).enc()])
}

fn fs_texture3() -> Vec<u64> {
    end(vec![Alu::write(57).enc(), Alu::write(58).enc(), Alu::write(56).enc(), Alu::nop().sig(10).enc(), Alu::write(46).enc()])
}

fn fs_direct() -> Vec<u64> {
    let max = Alu { sig: 13, cond_add: ALWAYS, waddr_add: 33, op_add: OP_MAX, ra: R_NOP, rb: 0, add_a: 0, add_b: MUX_B, ..Alu::nop() };
    let min = Alu { cond_add: ALWAYS, waddr_add: 34, op_add: OP_MIN, ra: R_UNIF, add_a: 1, add_b: MUX_A, ..Alu::nop() };
    let add = Alu { cond_add: ALWAYS, waddr_add: 56, op_add: OP_ADD, ra: R_UNIF, add_a: 2, add_b: MUX_A, ..Alu::nop() };
    end(vec![max.enc(), min.enc(), add.enc(), Alu::nop().sig(10).enc(), Alu::write(46).enc()])
}

fn fs_loop() -> Vec<u64> {
    end(vec![nop(), branch(-5, BRANCH_REL), nop(), nop(), nop()])
}

fn uniform_reset(imm: u32) -> Vec<u64> {
    let reset = Alu { cond_add: ALWAYS, waddr_add: 40, op_add: OP_ADD, ra: 1, rb: R_UNIF, add_a: MUX_A, add_b: MUX_B, ..Alu::nop() };
    vec![load_imm(1, imm), reset.enc()]
}

fn check_shader(code: &[u64]) -> Result<Shader, Fault> {
    validate_shader(&bytes(code))
}

#[test]
fn shader_accepts_plain_and_threaded() {
    let s = check_shader(&fs_plain()).unwrap();
    assert!(!s.threaded);
    assert_eq!(s.uniforms_size, 0);
    let t = check_shader(&fs_threaded()).unwrap();
    assert!(t.threaded);
}

#[test]
fn shader_records_texture_samples() {
    let s = check_shader(&fs_texture()).unwrap();
    assert_eq!(s.uniforms_size, 8);
    assert_eq!(s.uniforms_src_size, 12);
    assert_eq!(s.texture_samples, vec![TexSample { direct: false, p_offset: [0, 4, !0, !0] }]);
    let d = check_shader(&fs_direct()).unwrap();
    assert_eq!(d.uniforms_size, 8);
    assert_eq!(d.texture_samples, vec![TexSample { direct: true, p_offset: [4, 0, !0, !0] }]);
}

#[test]
fn shader_loop_reserves_uniform_address() {
    let s = check_shader(&fs_loop()).unwrap();
    assert_eq!(s.uniform_addr_offsets, vec![0]);
    assert_eq!(s.uniforms_size, 4);
}

#[test]
fn shader_uniform_reset_after_branch() {
    let mut code = vec![nop(), branch(3, BRANCH_REL), nop(), nop(), nop(), nop(), nop(), nop()];
    code.extend(uniform_reset(4));
    code.push(Alu { ra: R_UNIF, ..Alu::nop() }.enc());
    let s = check_shader(&end(code)).unwrap();
    assert_eq!(s.uniform_addr_offsets, vec![0]);
    assert_eq!(s.uniforms_size, 8);

    let mut bad = vec![nop(), branch(3, BRANCH_REL), nop(), nop(), nop(), nop(), nop(), nop()];
    bad.push(Alu { ra: R_UNIF, ..Alu::nop() }.enc());
    assert_eq!(check_shader(&end(bad)).unwrap_err().0, "uniform read with an undefined uniform address");

    let mut wrong = vec![nop(), branch(3, BRANCH_REL), nop(), nop(), nop(), nop(), nop(), nop()];
    wrong.extend(uniform_reset(8));
    assert_eq!(check_shader(&end(wrong)).unwrap_err().0, "uniforms reset with the wrong offset");
}

#[test]
fn shader_rejects_bad_writes() {
    for (waddr, why) in [
        (38, "unsupported write address"),
        (36, "unsupported write address"),
        (47, "unsupported write address"),
        (51, "unsupported write address"),
        (50, "general VPM DMA is not allowed"),
    ] {
        assert_eq!(check_shader(&end(vec![Alu::write(waddr).enc()])).unwrap_err().0, why, "waddr {waddr}");
        let mul = Alu { waddr_mul: waddr, ..Alu::nop() };
        assert_eq!(check_shader(&end(vec![mul.enc()])).unwrap_err().0, why, "mul waddr {waddr}");
    }
    let rel = Alu { ws: true, ..Alu::write(40) };
    assert_eq!(check_shader(&end(vec![rel.enc()])).unwrap_err().0, "relative uniforms address change");
}

#[test]
fn shader_rejects_bad_signals() {
    for sig in [0, 7, 9, 12] {
        assert_eq!(check_shader(&end(vec![Alu::nop().sig(sig).enc()])).unwrap_err().0, "unsupported QPU signal", "sig {sig}");
    }
}

#[test]
fn shader_rejects_bad_shapes() {
    assert!(validate_shader(&[]).is_err());
    assert!(validate_shader(&[0; 12]).is_err());
    assert_eq!(check_shader(&[nop(), nop(), nop()]).unwrap_err().0, "shader has no program end");
    assert_eq!(check_shader(&[nop(), Alu::nop().sig(3).enc(), nop()]).unwrap_err().0, "program end delay slots run past the shader");
    let mut two = end(vec![nop()]);
    two[2] = Alu::nop().sig(3).enc();
    assert_eq!(check_shader(&two).unwrap_err().0, "second program end in the delay slots");
}

#[test]
fn shader_rejects_code_after_end_reached_by_branch() {
    let mut code = end(vec![nop(), branch(4, BRANCH_REL), nop(), nop(), nop(), nop()]);
    code.extend([nop(), nop(), nop(), Alu::write(38).enc()]);
    assert_eq!(check_shader(&code).unwrap_err().0, "branch target outside the shader");
}

#[test]
fn shader_rejects_bad_branches() {
    let base = |b: u64| end(vec![nop(), b, nop(), nop(), nop(), nop()]);
    assert!(check_shader(&base(branch(1, BRANCH_REL))).is_ok());
    assert_eq!(check_shader(&base(branch(1, BRANCH_REL | BRANCH_REG))).unwrap_err().0, "register branches are not allowed");
    assert_eq!(check_shader(&base(branch(1, 0))).unwrap_err().0, "branches must be relative");
    assert_eq!(check_shader(&base(branch(-6, BRANCH_REL))).unwrap_err().0, "branch target outside the shader");
    let unaligned = base(branch(1, BRANCH_REL) + 4);
    assert_eq!(check_shader(&unaligned).unwrap_err().0, "branch target not aligned");
    let nested = end(vec![nop(), branch(1, BRANCH_REL), branch(1, BRANCH_REL), nop(), nop(), nop(), nop()]);
    assert_eq!(check_shader(&nested).unwrap_err().0, "branch inside branch delay slots");
    let late = end(vec![nop(), branch(0, BRANCH_REL), nop(), nop()]);
    assert_eq!(check_shader(&late).unwrap_err().0, "branch too close to program end");
    let writes = end(vec![nop(), branch(1, BRANCH_REL) & !(0x3F << 38) | 33 << 38, nop(), nop(), nop(), nop()]);
    assert_eq!(check_shader(&writes).unwrap_err().0, "branch instruction wrote a register");
    let mid_tex = end(vec![Alu::write(57).enc(), branch(0, BRANCH_REL), nop(), nop(), nop(), Alu::write(56).enc()]);
    assert_eq!(check_shader(&mid_tex).unwrap_err().0, "branch target landed during TMU setup");
}

#[test]
fn shader_rejects_bad_texturing() {
    let mixed = Alu { ra: R_UNIF, ..Alu::write(57) };
    assert_eq!(check_shader(&end(vec![mixed.enc(), Alu::write(56).enc()])).unwrap_err().0, "uniform read in the same instruction as texture setup");
    let five = end(vec![Alu::write(57).enc(), Alu::write(58).enc(), Alu::write(59).enc(), Alu::write(57).enc(), Alu::write(56).enc()]);
    assert_eq!(check_shader(&five).unwrap_err().0, "too many TMU parameters before dispatch");
    let both = Alu { waddr_mul: 57, ..Alu::write(57) };
    assert_eq!(check_shader(&end(vec![both.enc(), Alu::write(56).enc()])).unwrap_err().0, "add and mul both set up textures");
    let unclamped = Alu { cond_add: ALWAYS, waddr_add: 56, op_add: OP_ADD, ra: R_UNIF, add_a: 0, add_b: MUX_A, ..Alu::nop() };
    assert_eq!(check_shader(&end(vec![unclamped.enc()])).unwrap_err().0, "direct TMU load was not clamped");
    assert_eq!(check_shader(&end(vec![Alu::write(56).enc()])).unwrap_err().0, "direct TMU load was not an add");
    assert_eq!(check_shader(&end(vec![Alu::write(57).enc()])).unwrap_err().0, "texture setup without a submit at program end");
    assert_eq!(check_shader(&end(vec![load_imm(56, 0x1000)])).unwrap_err().0, "texture setup from a load immediate");
}

#[test]
fn shader_rejects_clamp_faked_by_load_immediate() {
    let max = Alu { sig: 13, cond_add: ALWAYS, waddr_add: 33, op_add: OP_MAX, ra: R_NOP, rb: 0, add_a: 0, add_b: MUX_B, ..Alu::nop() };
    let fake_min = load_imm(34, (OP_MIN << 24 | R_UNIF << 18 | 1 << 9 | MUX_A << 6) as u32);
    let add = Alu { cond_add: ALWAYS, waddr_add: 56, op_add: OP_ADD, ra: R_UNIF, add_a: 2, add_b: MUX_A, ..Alu::nop() };
    let code = end(vec![max.enc(), fake_min, add.enc(), Alu::nop().sig(10).enc()]);
    assert_eq!(check_shader(&code).unwrap_err().0, "direct TMU load was not clamped");
}

#[test]
fn shader_rejects_threaded_upper_half() {
    let mut code = fs_threaded();
    code.insert(0, Alu { ra: 20, ..Alu::nop() }.enc());
    assert_eq!(check_shader(&code).unwrap_err().0, "threaded shader uses the upper half of the registers");
    let fast = end(vec![Alu::nop().sig(2).enc(), Alu::nop().sig(2).enc(), nop(), nop()]);
    assert_eq!(check_shader(&fast).unwrap_err().0, "thread switch too soon after the last one");
}

const BO_BASE: u32 = 0xC100_0000;

struct Gpu {
    next: u32,
    allocs: Vec<(Kind, u32, u32)>,
}

impl Gpu {
    fn new() -> Self {
        Gpu { next: 0xC800_0000, allocs: Vec::new() }
    }
    fn alloc(&mut self, kind: Kind, size: u32) -> Option<u32> {
        if size == 0 || size > 64 << 20 {
            return None;
        }
        let at = self.next;
        self.next = (self.next + size).next_multiple_of(4096) + 4096;
        self.allocs.push((kind, at, size));
        Some(at)
    }
}

#[derive(Clone)]
struct Job {
    args: Submit,
    bin: Vec<u8>,
    rec: Vec<u8>,
    uni: Vec<u8>,
    bos: Vec<(u32, Option<Vec<u64>>)>,
}

const FS: u32 = 0;
const VS: u32 = 1;
const CS: u32 = 2;
const VBO: u32 = 3;
const TARGET: u32 = 4;
const TEX: u32 = 5;
const IB: u32 = 6;
const ZS: u32 = 7;

fn bin_config(tx: u8, ty: u8, flags: u8) -> Vec<u8> {
    let mut p = vec![TILE_BINNING_MODE_CONFIG];
    p.extend([0u8; 12]);
    p.extend([tx, ty, flags]);
    p
}

fn shader_state(addr: u32) -> Vec<u8> {
    let mut p = vec![GL_SHADER_STATE];
    p.extend(addr.to_le_bytes());
    p
}

fn array_prim(count: u32, first: u32) -> Vec<u8> {
    let mut p = vec![GL_ARRAY_PRIMITIVE, 4];
    p.extend(count.to_le_bytes());
    p.extend(first.to_le_bytes());
    p
}

fn indexed_prim(kind: u8, count: u32, offset: u32, max: u32) -> Vec<u8> {
    let mut p = vec![GL_INDEXED_PRIMITIVE, kind << 4 | 4];
    p.extend(count.to_le_bytes());
    p.extend(offset.to_le_bytes());
    p.extend(max.to_le_bytes());
    p
}

fn handles(a: u32, b: u32) -> Vec<u8> {
    let mut p = vec![GEM_HANDLES];
    p.extend(a.to_le_bytes());
    p.extend(b.to_le_bytes());
    p
}

fn tail() -> Vec<u8> {
    vec![INCREMENT_SEMAPHORE, FLUSH]
}

fn record(fs_single: bool, stride: u8, attr_offset: u32, handles: [u32; 4]) -> Vec<u8> {
    let mut r: Vec<u8> = handles.iter().flat_map(|h| h.to_le_bytes()).collect();
    let mut rec = vec![0u8; 44];
    rec[0] = fs_single as u8;
    rec[36..40].copy_from_slice(&attr_offset.to_le_bytes());
    rec[40] = 15;
    rec[41] = stride;
    r.extend(rec);
    r
}

fn surface(hindex: u32, bits: u16) -> Surface {
    Surface { hindex, offset: 0, bits, flags: 0 }
}

const W: u16 = 128;
const H: u16 = 96;
const TARGET_SIZE: u32 = 128 * 96 * 4;

fn base_args() -> Submit {
    Submit {
        width: W,
        height: H,
        min_x_tile: 0,
        min_y_tile: 0,
        max_x_tile: 1,
        max_y_tile: 1,
        color_read: Surface::NONE,
        color_write: surface(TARGET, (RENDER_FORMAT_RGBA8888 << RENDER_FORMAT_SHIFT) as u16),
        zs_read: Surface::NONE,
        zs_write: Surface::NONE,
        msaa_color_write: Surface::NONE,
        msaa_zs_write: Surface::NONE,
        ..Default::default()
    }
}

fn bos(fs: Vec<u64>) -> Vec<(u32, Option<Vec<u64>>)> {
    vec![
        (fs.len() as u32 * 8, Some(fs)),
        (vs_plain().len() as u32 * 8, Some(vs_plain())),
        (vs_plain().len() as u32 * 8, Some(vs_plain())),
        (4096, None),
        (TARGET_SIZE, None),
        (16384, None),
        (4096, None),
        (TARGET_SIZE, None),
    ]
}

fn draw_job() -> Job {
    let mut bin = handles(IB, 0);
    bin.extend(bin_config(2, 2, 0));
    bin.push(START_TILE_BINNING);
    bin.extend([PRIMITIVE_LIST_FORMAT, 0x32]);
    bin.extend(shader_state(1));
    bin.extend(array_prim(3, 0));
    bin.extend(indexed_prim(1, 6, 0, 10));
    bin.extend(tail());
    let mut job = Job {
        args: base_args(),
        rec: record(true, 16, 0, [FS, VS, CS, VBO]),
        uni: Vec::new(),
        bin,
        bos: bos(fs_plain()),
    };
    job.args.flags = SUBMIT_USE_CLEAR_COLOR;
    job.args.clear_color = [0xFF00_00FF, 0xFF00_00FF];
    job
}

fn tex_p0(offset: u32, kind: u32, mips: u32) -> u32 {
    offset | kind << 4 | mips
}

fn tex_p1(w: u32, h: u32) -> u32 {
    (h & 0x7FF) << 20 | (w & 0x7FF) << 8
}

fn texture_job(p0: u32, p1: u32) -> Job {
    let mut job = draw_job();
    job.bos = bos(fs_texture());
    job.uni = [TEX, p0, p1].iter().flat_map(|v| v.to_le_bytes()).collect();
    job
}

fn direct_job(base: u32, clamp: u32) -> Job {
    let mut job = draw_job();
    job.bos = bos(fs_direct());
    job.uni = [TEX, clamp, base].iter().flat_map(|v| v.to_le_bytes()).collect();
    job
}

struct Checked {
    exec: Exec,
    gpu: Gpu,
    bos: Vec<(u32, u32, bool)>,
}

fn run(job: &Job) -> Result<Checked, Fault> {
    let shaders: Vec<Option<Shader>> = job
        .bos
        .iter()
        .map(|(_, code)| code.as_ref().map(|c| validate_shader(&bytes(c)).expect("fixture shader")))
        .collect();
    let mut paddr = BO_BASE;
    let mut list = Vec::new();
    let mut table = Vec::new();
    for ((size, _), shader) in job.bos.iter().zip(&shaders) {
        list.push(Bo { paddr, size: *size, shader: shader.as_ref() });
        table.push((paddr, *size, shader.is_some()));
        paddr += size.next_multiple_of(4096) + 4096;
    }
    let mut args = job.args;
    args.bin_cl_size = job.bin.len() as u32;
    args.shader_rec_size = job.rec.len() as u32;
    args.uniforms_size = job.uni.len() as u32;
    if args.shader_rec_count == 0 {
        args.shader_rec_count = job.bin.iter().filter(|&&b| b == GL_SHADER_STATE).count() as u32;
    }
    let mut gpu = Gpu::new();
    let exec = validate(&args, &job.bin, &job.rec, &job.uni, &list, &mut |k, s| gpu.alloc(k, s))?;
    let checked = Checked { exec, gpu, bos: table };
    check_addresses(&checked, &args);
    Ok(checked)
}

fn pos(b: &[u8], cmd: u8) -> usize {
    let mut at = 0;
    while b[at] != cmd {
        at += packet_size(b[at]) as usize;
    }
    at
}

fn rcl_coords(r: &[u8]) -> Vec<(u8, u8)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < r.len() {
        if r[at] == TILE_COORDINATES {
            out.push((r[at + 1], r[at + 2]));
        }
        at += packet_size(r[at]) as usize;
    }
    out
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

impl Checked {
    fn alloc(&self, kind: Kind) -> Option<(u32, u32)> {
        self.gpu.allocs.iter().find(|a| a.0 == kind).map(|a| (a.1, a.2))
    }

    fn in_bo(&self, addr: u32, len: u32, shader: bool) -> bool {
        self.bos.iter().any(|&(p, s, sh)| sh == shader && addr >= p && addr as u64 + len as u64 <= p as u64 + s as u64)
    }

    fn in_alloc(&self, kind: Kind, addr: u32, len: u32) -> bool {
        self.alloc(kind).is_some_and(|(p, s)| addr >= p && addr as u64 + len as u64 <= p as u64 + s as u64)
    }
}

fn check_addresses(c: &Checked, args: &Submit) {
    let exec = &c.exec;
    if args.bin_cl_size != 0 {
        let (p, size) = c.alloc(Kind::Exec).unwrap();
        assert_eq!(exec.exec_paddr, p);
        assert_eq!(exec.exec.len() as u32, size);
        assert_eq!(exec.ct0.0, p);
        let end = (exec.ct0.1 - p) as usize;
        let rec_start = p + args.bin_cl_size.next_multiple_of(16);
        let uni_start = rec_start + args.shader_rec_size;
        let b = &exec.exec;
        let mut at = 0;
        let mut records = Vec::new();
        while at < end {
            let cmd = b[at];
            let size = packet_size(cmd) as usize;
            assert!(size > 0 && cmd != GEM_HANDLES, "packet {cmd} in validated bin CL");
            match cmd {
                GL_INDEXED_PRIMITIVE => {
                    let index = if b[at + 1] >> 4 == 1 { 2 } else { 1 };
                    let count = u32_at(b, at + 2);
                    assert!(c.in_bo(u32_at(b, at + 6), count * index, false), "index buffer out of bounds");
                }
                GL_SHADER_STATE => {
                    let addr = u32_at(b, at + 1);
                    assert!((addr & !0xF) >= rec_start && (addr & !0xF) < uni_start, "shader record address");
                    records.push(addr);
                }
                TILE_BINNING_MODE_CONFIG => {
                    let alloc = u32_at(b, at + 1);
                    let alloc_size = u32_at(b, at + 5);
                    let state = u32_at(b, at + 9);
                    let tiles = b[at + 13] as u32 * b[at + 14] as u32;
                    assert!(c.in_alloc(Kind::Tile, alloc, alloc_size));
                    assert!(c.in_alloc(Kind::Tile, state, 48 * tiles));
                    assert!(state + 48 * tiles <= alloc);
                    assert_eq!(b[at + 15] & (BIN_DB_NON_MS | BIN_TILE_BUFFER_64BIT), 0);
                }
                _ => {}
            }
            at += size;
        }
        for addr in records {
            let off = ((addr & !0xF) - p) as usize;
            let attrs = match addr & 7 {
                0 => 8,
                n => n,
            } as usize;
            for code in [4, 16, 28] {
                let a = u32_at(b, off + code);
                assert!(c.bos.iter().any(|&(bp, _, sh)| sh && bp == a), "shader address not a shader BO");
                let u = u32_at(b, off + code + 4);
                assert!(u >= uni_start && u <= p + exec.exec.len() as u32, "uniform address");
            }
            for i in 0..attrs {
                let o = off + 36 + i * 8;
                let addr = u32_at(b, o);
                let size = b[o + 4] as u32 + 1;
                assert!(c.in_bo(addr, size, false), "attribute out of bounds");
            }
        }
    } else {
        assert_eq!(exec.ct0, (0, 0));
    }
    let r = &exec.rcl;
    assert!(c.in_alloc(Kind::Render, exec.rcl_paddr, r.len() as u32));
    assert_eq!(exec.ct1, (exec.rcl_paddr, exec.rcl_paddr + r.len() as u32));
    let ms = args.color_write.bits as u32 & RENDER_MS_MODE_4X != 0;
    let mut at = 0;
    let mut eof = 0;
    while at < r.len() {
        let cmd = r[at];
        let size = packet_size(cmd) as usize;
        assert!(size > 0, "packet {cmd} in RCL");
        match cmd {
            TILE_RENDERING_MODE_CONFIG => {
                let addr = u32_at(r, at + 1);
                if addr != 0 {
                    let bpp = if (args.color_write.bits as u32 & RENDER_FORMAT_MASK) >> RENDER_FORMAT_SHIFT == RENDER_FORMAT_RGBA8888 { 4 } else { 2 };
                    assert!(c.in_bo(addr, args.width as u32 * args.height as u32 * bpp, false), "render target out of bounds");
                }
            }
            LOAD_TILE_BUFFER_GENERAL | STORE_TILE_BUFFER_GENERAL => {
                let addr = u32_at(r, at + 3) & !0xF;
                let buffer = r[at + 1] as u32 & LS_BUFFER_MASK;
                if buffer != LS_BUFFER_NONE {
                    let bpp = if buffer == LS_BUFFER_ZS || (r[at + 2] as u32 & 3) == 0 { 4 } else { 2 };
                    assert!(c.in_bo(addr, args.width as u32 * args.height as u32 * bpp, false), "load/store out of bounds");
                }
                if u32_at(r, at + 3) & 8 != 0 {
                    eof += 1;
                }
            }
            LOAD_FULL_RES_TILE_BUFFER | STORE_FULL_RES_TILE_BUFFER => {
                let addr = u32_at(r, at + 1) & !0xF;
                assert!(c.in_bo(addr, 64 * 64 * 4, false), "full resolution tile out of bounds");
                if cmd == STORE_FULL_RES_TILE_BUFFER && u32_at(r, at + 1) & 8 != 0 {
                    eof += 1;
                }
            }
            BRANCH_TO_SUB_LIST => {
                assert!(c.in_alloc(Kind::Tile, u32_at(r, at + 1), 32), "tile list out of bounds");
            }
            TILE_COORDINATES => {
                let tile = if ms { 32 } else { 64 };
                assert!((r[at + 1] as u32) * tile < args.width as u32 && (r[at + 2] as u32) * tile < args.height as u32);
            }
            STORE_MS_TILE_BUFFER_AND_EOF => eof += 1,
            CLEAR_COLORS | WAIT_ON_SEMAPHORE | STORE_MS_TILE_BUFFER => {}
            _ => panic!("unexpected RCL packet {cmd}"),
        }
        at += size;
    }
    assert_eq!(at, r.len());
    assert_eq!(eof, 1, "exactly one end of frame");
}

#[test]
fn draw_accepted_and_relocated() {
    let c = run(&draw_job()).unwrap();
    let rec_start = c.exec.exec_paddr + 64u32.next_multiple_of(16);
    assert!(c.exec.exec.len() > 64);
    assert!(c.gpu.allocs.iter().any(|a| a.0 == Kind::Tile));
    assert_eq!(c.exec.rcl[0], TILE_RENDERING_MODE_CONFIG);
    assert_eq!(u32_at(&c.exec.rcl, 1), c.bos[TARGET as usize].0);
    let _ = rec_start;
}

#[test]
fn clear_only_job() {
    let mut job = Job { args: base_args(), bin: Vec::new(), rec: Vec::new(), uni: Vec::new(), bos: bos(fs_plain()) };
    job.args.flags = SUBMIT_USE_CLEAR_COLOR;
    let c = run(&job).unwrap();
    assert!(c.exec.exec.is_empty());
    assert!(!c.gpu.allocs.iter().any(|a| a.0 == Kind::Tile));
    job.rec = vec![0; 4];
    assert_eq!(run(&job).err().unwrap().0, "shader records without a bin CL");
}

#[test]
fn rcl_tile_order_and_msaa() {
    let mut job = draw_job();
    job.args.flags |= SUBMIT_FIXED_RCL_ORDER;
    let c = run(&job).unwrap();
    assert_eq!(rcl_coords(&c.exec.rcl), vec![(0, 0), (1, 1), (0, 1), (1, 0), (0, 0)]);
    job.args.flags |= SUBMIT_RCL_ORDER_INCREASING_X;
    assert_eq!(rcl_coords(&run(&job).unwrap().exec.rcl), vec![(0, 0), (0, 1), (1, 1), (0, 0), (1, 0)]);
    let plain = run(&draw_job()).unwrap();
    assert_eq!(rcl_coords(&plain.exec.rcl), vec![(0, 0), (0, 0), (1, 0), (0, 1), (1, 1)]);
    let mut ms = draw_job();
    ms.args.color_write.bits |= RENDER_MS_MODE_4X as u16;
    ms.args.max_x_tile = 3;
    ms.args.max_y_tile = 2;
    let at = pos(&ms.bin, TILE_BINNING_MODE_CONFIG);
    ms.bin[at + 13] = 4;
    ms.bin[at + 14] = 3;
    ms.bin[at + 15] = BIN_MS_MODE_4X;
    run(&ms).unwrap();
    ms.args.max_y_tile = 3;
    assert!(run(&ms).is_err());
}

#[test]
fn zs_and_full_res_surfaces() {
    let mut job = draw_job();
    job.args.zs_write = surface(ZS, LS_BUFFER_ZS as u16 | (TILING_T << LS_TILING_SHIFT) as u16);
    job.args.zs_read = surface(ZS, LS_BUFFER_ZS as u16 | (TILING_T << LS_TILING_SHIFT) as u16);
    job.args.color_read = Surface { hindex: TARGET, offset: 0, bits: 0, flags: SURFACE_READ_IS_FULL_RES };
    job.bos[TARGET as usize].0 = 4 * 64 * 64 * 4;
    run(&job).unwrap();
    job.bos[TARGET as usize].0 = 3 * 64 * 64 * 4;
    job.args.color_write.hindex = ZS;
    job.args.zs_write = Surface::NONE;
    assert_eq!(run(&job).err().unwrap().0, "full resolution tile outside its BO");
    let mut zs = draw_job();
    zs.args.zs_write = Surface { hindex: ZS, offset: 0, bits: 0, flags: SURFACE_READ_IS_FULL_RES };
    assert_eq!(run(&zs).err().unwrap().0, "a general Z/S write may not be full resolution");
    let mut msaa = draw_job();
    msaa.args.msaa_color_write = Surface { hindex: TARGET, offset: 0, bits: 1, flags: 0 };
    assert_eq!(run(&msaa).err().unwrap().0, "MSAA surface had flags or bits set");
    msaa.args.msaa_color_write = Surface { hindex: TARGET, offset: 16, bits: 0, flags: 0 };
    assert_eq!(run(&msaa).err().unwrap().0, "full resolution tile outside its BO");
    msaa.bos[TARGET as usize].0 = 5 * 64 * 64 * 4;
    run(&msaa).unwrap();
    msaa.args.msaa_color_write.offset = 8;
    assert_eq!(run(&msaa).err().unwrap().0, "MSAA write must be 16-byte aligned");
}

#[test]
fn rcl_rejects_bad_tiles_and_surfaces() {
    let cases: Vec<(&str, Box<dyn Fn(&mut Job)>)> = vec![
        ("bad render tile set", Box::new(|j| j.args.min_x_tile = 2)),
        ("render tiles outside the render size", Box::new(|j| j.args.max_x_tile = 2)),
        ("render tiles outside the bin config", Box::new(|j| {
            j.args.width = 256;
            j.args.max_x_tile = 2;
        })),
        ("empty render size", Box::new(|j| j.args.height = 0)),
        ("render target outside its BO", Box::new(|j| j.bos[TARGET as usize].0 = TARGET_SIZE - 4)),
        ("unknown render config bits", Box::new(|j| j.args.color_write.bits |= 1 << 12)),
        ("no flags allowed on the render config", Box::new(|j| j.args.color_write.flags = 1)),
        ("bad render format", Box::new(|j| j.args.color_write.bits |= 3 << RENDER_FORMAT_SHIFT)),
        ("BO index out of range", Box::new(|j| j.args.color_write.hindex = 99)),
        ("shader BO used as something other than a shader", Box::new(|j| j.args.color_write.hindex = FS)),
        ("unknown surface flags", Box::new(|j| j.args.zs_read = Surface { hindex: ZS, offset: 0, bits: 2, flags: 4 })),
        ("load/store buffer must be 16-byte aligned", Box::new(|j| j.args.zs_read = Surface { hindex: ZS, offset: 4, bits: 2, flags: 0 })),
        ("bad load/store buffer", Box::new(|j| j.args.zs_read = Surface { hindex: ZS, offset: 0, bits: 3, flags: 0 })),
        ("Z/S buffer with a colour format", Box::new(|j| j.args.zs_read = Surface { hindex: ZS, offset: 0, bits: 2 | 1 << 8, flags: 0 })),
        ("bad tiling format", Box::new(|j| j.args.zs_read = Surface { hindex: ZS, offset: 0, bits: 2 | 3 << 4, flags: 0 })),
        ("unknown load/store bits", Box::new(|j| j.args.zs_read = Surface { hindex: ZS, offset: 0, bits: 2 | 1 << 12, flags: 0 })),
        ("surface outside its BO", Box::new(|j| j.args.zs_read = Surface { hindex: ZS, offset: 16, bits: 2, flags: 0 })),
        ("the render CL needs a colour or Z/S write", Box::new(|j| j.args.color_write = Surface::NONE)),
        ("unknown submit flags", Box::new(|j| j.args.flags |= 1 << 4)),
        ("perfmons and sync objects are not supported", Box::new(|j| j.args.out_sync = 1)),
    ];
    for (why, change) in cases {
        let mut job = draw_job();
        change(&mut job);
        assert_eq!(run(&job).err().map(|f| f.0), Some(why));
    }
}

#[test]
fn bin_rejects_malformed_lists() {
    let good = draw_job();
    let edit = |f: &dyn Fn(&mut Vec<u8>)| {
        let mut j = good.clone();
        f(&mut j.bin);
        run(&j).err().map(|e| e.0)
    };
    let cfg = pos(&good.bin, TILE_BINNING_MODE_CONFIG);
    let start = pos(&good.bin, START_TILE_BINNING);
    assert_eq!(edit(&|b| b.insert(start, BRANCH_TO_SUB_LIST)), Some("packet not allowed in the bin CL"));
    assert_eq!(edit(&|b| b.insert(start, TILE_RENDERING_MODE_CONFIG)), Some("packet not allowed in the bin CL"));
    assert_eq!(edit(&|b| b.insert(start, 255)), Some("packet not allowed in the bin CL"));
    assert_eq!(edit(&|b| b.truncate(b.len() - 1)), Some("increment semaphore must be second to last"));
    assert_eq!(edit(&|b| b.insert(start, FLUSH)), Some("the bin CL must end with a flush"));
    assert_eq!(edit(&|b| b.insert(start, INCREMENT_SEMAPHORE)), Some("increment semaphore must be second to last"));
    assert_eq!(edit(&|b| {
        let n = b.len();
        b.truncate(n - 1);
        b.push(NOP);
        b.push(FLUSH);
    }), Some("increment semaphore must be second to last"));
    assert_eq!(edit(&|b| {
        let n = b.len();
        b.truncate(n - 2);
        b.push(FLUSH);
    }), Some("bin CL must end with increment semaphore and flush"));
    assert_eq!(edit(&|b| b.insert(start, START_TILE_BINNING)), Some("duplicate start tile binning"));
    assert_eq!(edit(&|b| {
        b.remove(start);
    }), Some("bin CL has no start tile binning"));
    assert_eq!(edit(&|b| {
        let p = b.remove(start);
        b.insert(cfg, p);
    }), Some("start tile binning before the binning config"));
    assert_eq!(edit(&|b| {
        let c: Vec<u8> = b[cfg..cfg + 16].to_vec();
        b.splice(start..start, c);
    }), Some("duplicate binning config"));
    assert_eq!(edit(&|b| b[cfg + 13] = 0), Some("binning config is too small"));
    assert_eq!(edit(&|b| b[cfg + 15] = BIN_DB_NON_MS), Some("unsupported binning config flags"));
    assert_eq!(edit(&|b| b[cfg + 15] = BIN_TILE_BUFFER_64BIT), Some("unsupported binning config flags"));
    assert_eq!(edit(&|b| {
        let n = b.len();
        b.truncate(n - 2);
        b.extend([GL_ARRAY_PRIMITIVE, 4, 0, 0]);
    }), Some("packet runs past the end of the bin CL"));
    let state = pos(&good.bin, GL_SHADER_STATE);
    assert_eq!(edit(&|b| b[state + 1] = 0x11), Some("high bits set in a shader record reference"));
    assert_eq!(edit(&|b| {
        b.drain(state..state + 5);
    }), Some("shader state must precede primitives"));
    let mut two = good.clone();
    two.bin.splice(state..state, shader_state(1));
    two.args.shader_rec_count = 1;
    assert_eq!(run(&two).err().unwrap().0, "more shader states than declared");
    let mut halt = good.clone();
    halt.bin.insert(start + 1, HALT);
    assert_eq!(run(&halt).err().unwrap().0, "bin CL must end with increment semaphore and flush");
}

#[test]
fn bin_checks_primitives() {
    let with_prim = |p: Vec<u8>| {
        let mut j = draw_job();
        let at = j.bin.len() - 2;
        j.bin.splice(at..at, p);
        run(&j).err().map(|e| e.0)
    };
    assert_eq!(with_prim(indexed_prim(1, 2048, 0, 0)), None);
    assert_eq!(with_prim(indexed_prim(1, 2049, 0, 0)), Some("index buffer access overflow"));
    assert_eq!(with_prim(indexed_prim(0, 4096, 0, 0)), None);
    assert_eq!(with_prim(indexed_prim(0, 4, 4093, 0)), Some("index buffer access overflow"));
    assert_eq!(with_prim(indexed_prim(0, 0, 4097, 0)), Some("index buffer access overflow"));
    assert_eq!(with_prim(indexed_prim(2, 1, 0, 0)), Some("index type must be 8 or 16 bits"));
    assert_eq!(with_prim(indexed_prim(1, 3, 0, 255)), None);
    assert_eq!(with_prim(indexed_prim(1, 3, 0, 256)), Some("primitives use an index past the vertex buffer"));
    assert_eq!(with_prim(array_prim(256, 0)), None);
    assert_eq!(with_prim(array_prim(257, 0)), Some("primitives use an index past the vertex buffer"));
    assert_eq!(with_prim(array_prim(1, 255)), None);
    assert_eq!(with_prim(array_prim(1, 256)), Some("primitives use an index past the vertex buffer"));
    assert_eq!(with_prim(array_prim(2, u32::MAX)), Some("primitive vertex count overflow"));
    assert_eq!(with_prim(array_prim(0, u32::MAX)), None);
    let mut j = draw_job();
    let at = pos(&j.bin, GEM_HANDLES);
    j.bin[at + 1] = FS as u8;
    assert_eq!(run(&j).err().unwrap().0, "shader BO used as something other than a shader");
}

#[test]
fn shader_records_checked() {
    let rec = |f: &dyn Fn(&mut Job)| {
        let mut j = draw_job();
        f(&mut j);
        run(&j).err().map(|e| e.0)
    };
    assert_eq!(rec(&|j| j.rec = record(true, 16, 0, [VBO, VS, CS, VBO])), Some("shader record points at a BO that is not a shader"));
    assert_eq!(rec(&|j| j.rec = record(true, 16, 0, [FS, VS, CS, 50])), Some("BO index out of range"));
    assert_eq!(rec(&|j| j.rec = record(true, 16, 0, [FS, VS, CS, FS])), Some("shader BO used as something other than a shader"));
    assert_eq!(rec(&|j| j.rec = record(true, 16, 0, [99, VS, CS, VBO])), Some("shader handle out of range"));
    assert_eq!(rec(&|j| j.rec = record(false, 16, 0, [FS, VS, CS, VBO])), Some("thread mode of the CL and the fragment shader differ"));
    assert_eq!(rec(&|j| j.rec = record(true, 16, 4096 - 15, [FS, VS, CS, VBO])), Some("vertex attribute outside its BO"));
    assert_eq!(rec(&|j| j.rec.truncate(j.rec.len() - 1)), Some("shader records overflowed copying a record"));
    assert_eq!(rec(&|j| j.rec.truncate(8)), Some("shader records overflowed reading handles"));
    assert_eq!(rec(&|j| j.rec[16 + 4] = 1), Some("shaders must be at offset 0 of their BO"));
    assert_eq!(rec(&|j| j.bos[VS as usize] = (fs_threaded().len() as u32 * 8, Some(fs_threaded()))), Some("vertex and coordinate shaders cannot be threaded"));
    let mut threaded = draw_job();
    threaded.bos[FS as usize] = (fs_threaded().len() as u32 * 8, Some(fs_threaded()));
    threaded.rec = record(false, 16, 0, [FS, VS, CS, VBO]);
    run(&threaded).unwrap();
    let mut zero_stride = draw_job();
    zero_stride.rec = record(true, 0, 4096 - 16, [FS, VS, CS, VBO]);
    run(&zero_stride).unwrap();
}

#[test]
fn textures_relocated_and_bounded() {
    let c = run(&texture_job(tex_p0(0, 0, 0), tex_p1(64, 64))).unwrap();
    let uni = c.exec.exec.len() - 12;
    assert_eq!(u32_at(&c.exec.exec, uni), c.bos[TEX as usize].0);
    assert_eq!(u32_at(&c.exec.exec, uni + 4), tex_p1(64, 64));
    let err = |p0, p1| run(&texture_job(p0, p1)).err().map(|e| e.0);
    assert_eq!(err(tex_p0(0, 0, 0), tex_p1(65, 64)), Some("texture outside its BO"));
    assert_eq!(err(tex_p0(4096, 0, 0), tex_p1(64, 32)), None);
    assert_eq!(err(tex_p0(4096, 0, 0), tex_p1(64, 33)), Some("texture outside its BO"));
    assert_eq!(err(tex_p0(0, 0, 1), tex_p1(64, 32)), Some("mipmap level outside the BO"));
    assert_eq!(err(tex_p0(4096, 0, 1), tex_p1(64, 32)), None);
    assert_eq!(err(tex_p0(0, 0, 0), tex_p1(0, 0)), Some("texture outside its BO"));
    assert_eq!(err(tex_p0(0, 0, 0), tex_p1(16, 16) | 1 << 31), None);
    assert_eq!(err(tex_p0(0, 1, 0), tex_p1(16, 16) | 1 << 31), Some("texture format not supported"));
    assert_eq!(err(tex_p0(0, 12, 0), tex_p1(16, 16)), Some("texture format not supported"));
    assert_eq!(err(tex_p0(0, 8, 0), tex_p1(64, 64)), None);
    assert_eq!(err(tex_p0(0, 0, 0) | 1 << 9, tex_p1(16, 16)), Some("cube map stride not set"));
    let mut tex3 = texture_job(tex_p0(0, 0, 0), tex_p1(16, 16));
    tex3.bos[FS as usize] = (fs_texture3().len() as u32 * 8, Some(fs_texture3()));
    for (p2, why) in [(0u32, None), (1 << 30 | 4096, None), (2 << 30, Some("child image texture parameters are not allowed")), (3 << 30, Some("child image texture parameters are not allowed"))] {
        let mut j = tex3.clone();
        j.uni.extend(p2.to_le_bytes());
        assert_eq!(run(&j).err().map(|e| e.0), why, "p2 {p2:#x}");
    }
    let mut cube = tex3.clone();
    cube.bos[TEX as usize].0 = 32768;
    cube.uni[4..8].copy_from_slice(&(tex_p0(0, 0, 0) | 1 << 9).to_le_bytes());
    cube.uni.extend((1u32 << 30 | 8192).to_le_bytes());
    assert_eq!(run(&cube).err().map(|e| e.0), Some("texture outside its BO"));
    cube.uni[12..16].copy_from_slice(&(1u32 << 30 | 4096).to_le_bytes());
    run(&cube).unwrap();
    let mut short = texture_job(tex_p0(0, 0, 0), tex_p1(16, 16));
    short.uni.truncate(8);
    assert_eq!(run(&short).err().map(|e| e.0), Some("uniforms source overflow"));
    let mut handle = texture_job(tex_p0(0, 0, 0), tex_p1(16, 16));
    handle.uni[0] = FS as u8;
    assert_eq!(run(&handle).err().map(|e| e.0), Some("shader BO used as something other than a shader"));
}

#[test]
fn direct_ubo_clamped() {
    let c = run(&direct_job(16, 16384 - 20)).unwrap();
    let uni = c.exec.exec.len() - 12;
    assert_eq!(u32_at(&c.exec.exec, uni + 4), c.bos[TEX as usize].0 + 16);
    assert_eq!(run(&direct_job(16, 16384 - 19)).err().map(|e| e.0), Some("UBO clamp allows reads outside the UBO"));
    assert_eq!(run(&direct_job(16381, 0)).err().map(|e| e.0), Some("UBO offset greater than the UBO"));
    assert_eq!(run(&direct_job(u32::MAX, 0)).err().map(|e| e.0), Some("UBO offset greater than the UBO"));
}

#[test]
fn loop_shader_gets_uniform_base() {
    let mut j = draw_job();
    j.bos[FS as usize] = (fs_loop().len() as u32 * 8, Some(fs_loop()));
    j.uni = vec![0xAA; 4];
    let c = run(&j).unwrap();
    let uni = c.exec.exec.len() - 4;
    assert_eq!(u32_at(&c.exec.exec, uni), c.exec.exec_paddr + uni as u32);
}

#[test]
fn submit_round_trips() {
    let mut s = base_args();
    s.bin_cl = 0x1122_3344_5566_7788;
    s.seqno = 99;
    s.clear_s = 7;
    s.zs_write = Surface { hindex: 3, offset: 0x40, bits: 0x22, flags: 1 };
    assert_eq!(Submit::parse(&s.bytes()).unwrap(), s);
    assert!(Submit::parse(&[0; SUBMIT_SIZE - 1]).is_err());
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

fn mutate(rng: &mut Rng, b: &mut Vec<u8>) {
    match rng.below(6) {
        0 if !b.is_empty() => {
            let i = rng.below(b.len());
            b[i] ^= 1 << rng.below(8);
        }
        1 if !b.is_empty() => {
            let i = rng.below(b.len());
            b[i] = rng.next() as u8;
        }
        2 if !b.is_empty() => {
            let i = rng.below(b.len()) & !3;
            if i + 4 <= b.len() {
                let v = [0, 1, 0xFF, 0xFFFF_FFFF, 0x8000_0000, rng.next() as u32, 4096, 4095][rng.below(8)];
                b[i..i + 4].copy_from_slice(&u32::to_le_bytes(v));
            }
        }
        3 if !b.is_empty() => {
            let n = rng.below(b.len());
            b.truncate(n);
        }
        4 => {
            let i = rng.below(b.len() + 1);
            b.insert(i, rng.next() as u8);
        }
        _ => {
            let i = rng.below(b.len() + 1);
            let pkt = [NOP, START_TILE_BINNING, GL_SHADER_STATE, GL_ARRAY_PRIMITIVE, GL_INDEXED_PRIMITIVE, TILE_BINNING_MODE_CONFIG, GEM_HANDLES, HALT, FLUSH, INCREMENT_SEMAPHORE][rng.below(10)];
            let mut p = vec![pkt];
            p.extend((1..packet_size(pkt)).map(|_| rng.next() as u8));
            b.splice(i..i, p);
        }
    }
}

fn mutate_args(rng: &mut Rng, a: &mut Submit) {
    let mut b = a.bytes().to_vec();
    let n = b.len();
    for _ in 0..1 + rng.below(3) {
        let i = 52 + rng.below(n - 52 - 16);
        match rng.below(3) {
            0 => b[i] ^= 1 << rng.below(8),
            1 => b[i] = rng.next() as u8,
            _ => b[i] = [0, 1, 0xFF, 0x10][rng.below(4)],
        }
    }
    *a = Submit::parse(&b).unwrap();
}

fn fixtures() -> Vec<Job> {
    let mut zs = draw_job();
    zs.args.zs_write = surface(ZS, LS_BUFFER_ZS as u16 | (TILING_T << LS_TILING_SHIFT) as u16);
    zs.args.zs_read = surface(ZS, LS_BUFFER_ZS as u16 | (TILING_T << LS_TILING_SHIFT) as u16);
    let mut loop_job = draw_job();
    loop_job.bos[FS as usize] = (fs_loop().len() as u32 * 8, Some(fs_loop()));
    loop_job.uni = vec![0; 4];
    vec![draw_job(), texture_job(tex_p0(4096, 0, 1), tex_p1(64, 32)), direct_job(16, 64), zs, loop_job]
}

#[test]
fn fuzz_submissions() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let base = fixtures();
    let mut accepted = 0;
    for round in 0..60_000 {
        let mut job = base[round % base.len()].clone();
        for _ in 0..1 + rng.below(4) {
            match rng.below(5) {
                0 | 1 => mutate(&mut rng, &mut job.bin),
                2 => mutate(&mut rng, &mut job.rec),
                3 => mutate(&mut rng, &mut job.uni),
                _ => mutate_args(&mut rng, &mut job.args),
            }
        }
        if rng.below(4) == 0 {
            job.args.shader_rec_count = rng.below(4) as u32;
        }
        if run(&job).is_ok() {
            accepted += 1;
        }
    }
    assert!(accepted > 1000, "fuzzer only produced {accepted} accepted jobs");
}

#[test]
fn fuzz_shaders() {
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    let base: Vec<Vec<u8>> = [fs_plain(), fs_threaded(), fs_texture(), fs_texture3(), fs_direct(), fs_loop()].iter().map(|c| bytes(c)).collect();
    let mut accepted = 0;
    for round in 0..60_000 {
        let mut code = base[round % base.len()].clone();
        for _ in 0..1 + rng.below(3) {
            let i = rng.below(code.len() * 8);
            match rng.below(3) {
                0 => code[i / 8] ^= 1 << rng.below(8),
                1 => code[i / 8] = rng.next() as u8,
                _ => {
                    let at = (i / 64) * 8;
                    if at + 8 <= code.len() {
                        code[at..at + 8].copy_from_slice(&rng.next().to_le_bytes());
                    }
                }
            }
        }
        if rng.below(10) == 0 {
            code.truncate(code.len() - 8);
        }
        if let Ok(s) = validate_shader(&code) {
            accepted += 1;
            assert!(s.uniforms_src_size >= s.uniforms_size);
            for t in &s.texture_samples {
                assert!(t.p_offset[0] + 4 <= s.uniforms_size && t.p_offset[1] + 4 <= s.uniforms_size);
            }
            let words: Vec<u64> = code.chunks(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect();
            let end = words.iter().position(|&w| w >> 60 == 3).unwrap();
            for (ip, &w) in words.iter().enumerate().take(end + 3) {
                let sig = w >> 60;
                assert!(sig != 0 && sig != 7 && sig != 9 && sig != 12);
                if sig != 15 {
                    let wa = (w >> 38) & 0x3F;
                    let wm = (w >> 32) & 0x3F;
                    for bad in [36, 38, 47, 50, 51] {
                        assert!(wa != bad && wm != bad, "forbidden write at {ip}");
                    }
                } else {
                    let target = ip as i64 + 4 + ((w as u32 as i32) >> 3) as i64;
                    assert!(target >= 0 && target <= end as i64);
                }
            }
        }
    }
    assert!(accepted > 500, "fuzzer only produced {accepted} accepted shaders");
}

#[test]
fn fuzz_random_bin_lists() {
    let mut rng = Rng(0xD1B5_4A32_D192_ED03);
    let base = draw_job();
    for _ in 0..30_000 {
        let mut job = base.clone();
        job.bin.clear();
        for _ in 0..rng.below(12) {
            mutate(&mut rng, &mut job.bin);
        }
        if rng.below(2) == 0 {
            job.bin.extend(tail());
        }
        let _ = run(&job);
    }
}
