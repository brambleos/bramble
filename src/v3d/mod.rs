pub mod heap;
#[cfg(feature = "v3d-sim")]
mod sim;
#[cfg(not(feature = "virt"))]
mod switch;
#[cfg_attr(not(any(feature = "pi4", feature = "pi5")), path = "v45/none.rs")]
mod v45;
pub mod validate;

use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

#[cfg(not(feature = "v3d-sim"))]
use crate::mmio::Mmio as Regs;
use crate::sync::SpinLock;
#[cfg(feature = "v3d-sim")]
use sim::Regs;
use crate::task::Task;
use crate::{cpu, println, timer};
use heap::Heap;
use validate::{Bo, Kind, Shader, Submit};

const PAGE: u64 = 4096;
#[cfg(feature = "pi3")]
const CARVE_SIZE: u64 = 64 << 20;
#[cfg(feature = "pi3")]
const CARVE_MIN_RAM: u64 = 512 << 20;
const OVERFLOW_SIZE: u64 = 2 << 20;
const OVERFLOW_MAX: u32 = 8;
const BUS_ALIAS: u64 = 0xC000_0000;
#[cfg(feature = "pi3")]
const BUS_LIMIT: u64 = 1 << 30;
const JOB_TIMEOUT_US: u64 = 3_000_000;
const MAX_JOBS: usize = 16;
const MAX_BO_SIZE: u64 = 32 << 20;
const MAP_SHIFT: u32 = 32;
const FAULTS_SHOWN: u32 = 8;

const ENODEV: i64 = -19;
const BLOCK: i64 = i64::MIN;
const ETIME: i64 = -62;

#[cfg(all(feature = "pi3", not(feature = "v3d-sim")))]
const IDENT0: usize = 0x000;
#[cfg(all(feature = "pi3", not(feature = "v3d-sim")))]
const IDENT1: usize = 0x004;
#[cfg(all(feature = "pi3", not(feature = "v3d-sim")))]
const IDENT2: usize = 0x008;
const L2CACTL: usize = 0x020;
const SLCACTL: usize = 0x024;
const INTCTL: usize = 0x030;
const INTENA: usize = 0x034;
const INTDIS: usize = 0x038;
const CT0CS: usize = 0x100;
const CT1CS: usize = 0x104;
const CT0EA: usize = 0x108;
const CT1EA: usize = 0x10c;
const CT0CA: usize = 0x110;
const CT1CA: usize = 0x114;
const PCS: usize = 0x130;
const BFC: usize = 0x134;
const RFC: usize = 0x138;
const BPOA: usize = 0x308;
const BPOS: usize = 0x30c;
const ERRSTAT: usize = 0xf20;

const L2CCLR: u32 = 1 << 2;
const L2CENA: u32 = 1 << 0;
const SLICE_CLEAR: u32 = 0x0F0F_0F0F;
const INT_OUTOMEM: u32 = 1 << 2;
const INT_FLDONE: u32 = 1 << 1;
const INT_FRDONE: u32 = 1 << 0;
const CT_RESET: u32 = 1 << 15;
const CT_ERROR: u32 = 1 << 3;
const PCS_BMOOM: u32 = 1 << 8;
#[cfg(all(feature = "pi3", not(feature = "v3d-sim")))]
const IDENT_V3D: u32 = 0x0044_3356;

const PARAM_IDENT0: u32 = 0;
const PARAM_IDENT1: u32 = 1;
const PARAM_IDENT2: u32 = 2;
const PARAM_BRANCHES: u32 = 3;
const PARAM_ETC1: u32 = 4;
const PARAM_THREADED_FS: u32 = 5;
const PARAM_FIXED_RCL_ORDER: u32 = 6;
const PARAM_MADVISE: u32 = 7;
const PARAM_PERFMON: u32 = 8;

const DRM_TYPE: u64 = 0x64;
const NR_GEM_CLOSE: u64 = 0x09;
const NR_GET_CAP: u64 = 0x0c;
const NR_SUBMIT_CL: u64 = 0x40;
const NR_WAIT_SEQNO: u64 = 0x41;
const NR_WAIT_BO: u64 = 0x42;
const NR_CREATE_BO: u64 = 0x43;
const NR_MMAP_BO: u64 = 0x44;
const NR_CREATE_SHADER_BO: u64 = 0x45;
const NR_GET_PARAM: u64 = 0x47;
const NR_SET_TILING: u64 = 0x48;
const NR_GET_TILING: u64 = 0x49;
const NR_LABEL_BO: u64 = 0x4a;

#[derive(Clone, Copy)]
struct Probe {
    start: u64,
    end: u64,
    ident: [u32; 3],
    reason: &'static str,
}

static PROBE: SpinLock<Probe> = SpinLock::new(Probe { start: 0, end: 0, ident: [0; 3], reason: "this board has no driver for its GPU" });
static GPU: SpinLock<Option<Gpu>> = SpinLock::new(None);

#[cfg(all(feature = "pi3", not(feature = "v3d-sim")))]
const BASE: usize = crate::board::PERIPHERAL_BASE + 0xC0_0000;

#[cfg(all(feature = "pi3", not(feature = "v3d-sim")))]
fn regs() -> Regs {
    unsafe { Regs::new(BASE) }
}

#[cfg(feature = "v3d-sim")]
fn regs() -> Regs {
    Regs
}

#[cfg(all(feature = "pi3", not(feature = "v3d-sim")))]
fn power_up() -> Result<[u32; 3], &'static str> {
    if !crate::mailbox::enable_qpu(true) {
        return Err("the firmware did not power up the 3D block");
    }
    let r = regs();
    let ident = [r.read(IDENT0), r.read(IDENT1), r.read(IDENT2)];
    if ident[0] & 0x00FF_FFFF != IDENT_V3D || ident[0] >> 24 != 2 || !matches!(ident[1] & 0xF, 1 | 6) {
        power_down();
        return Err("no VideoCore IV 3D block answered");
    }
    Ok(ident)
}

#[cfg(all(feature = "pi3", not(feature = "v3d-sim")))]
fn power_down() {
    crate::mailbox::enable_qpu(false);
}

#[cfg(feature = "v3d-sim")]
fn power_up() -> Result<[u32; 3], &'static str> {
    Ok(sim::IDENT)
}

#[cfg(feature = "v3d-sim")]
fn power_down() {}

#[cfg(not(feature = "virt"))]
pub fn switched_off() -> bool {
    let mut line = [0u8; 2048];
    crate::mailbox::command_line(&mut line).is_some_and(|n| switch::off(&line[..n]))
}

#[cfg(feature = "pi3")]
pub fn probe(ram_end: u64) {
    let mut p = PROBE.lock();
    if switched_off() {
        p.reason = switch::REASON;
        return;
    }
    let ident = match power_up() {
        Ok(ident) => ident,
        Err(why) => {
            p.reason = why;
            return;
        }
    };
    if !(CARVE_MIN_RAM..=BUS_LIMIT).contains(&ram_end) {
        power_down();
        p.reason = "not enough memory below 1 GiB for GPU buffers";
        return;
    }
    let end = ram_end & !((2 << 20) - 1);
    *p = Probe { start: end - CARVE_SIZE, end, ident, reason: "" };
}

#[cfg(not(feature = "pi3"))]
pub fn probe(ram_end: u64) {
    v45::probe(ram_end);
}

pub fn memory() -> Option<(u64, u64)> {
    if let Some(m) = v45::memory() {
        return Some(m);
    }
    let p = *PROBE.lock();
    (p.end > p.start).then_some((p.start, p.end))
}

fn bus(phys: u64) -> u32 {
    (BUS_ALIAS | phys) as u32
}

fn zero(phys: u64, size: u64) {
    unsafe { core::ptr::write_bytes(phys as *mut u8, 0, size as usize) };
}

fn copy_in(phys: u64, data: &[u8]) {
    unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), phys as *mut u8, data.len()) };
}

struct BoEntry {
    phys: u64,
    size: u64,
    refs: u32,
    shader: Option<Shader>,
    modifier: u64,
    last: u64,
}

struct Client {
    handles: BTreeMap<u32, u32>,
    next: u32,
}

struct Job {
    seqno: u64,
    bos: Vec<u32>,
    allocs: Vec<(u64, u64)>,
    fed: u32,
    ct0: (u32, u32),
    ct1: (u32, u32),
}

struct Gpu {
    regs: Regs,
    ident: [u32; 3],
    heap: Heap,
    bos: BTreeMap<u32, BoEntry>,
    next_bo: u32,
    clients: BTreeMap<u32, Client>,
    next_client: u32,
    queue: VecDeque<Job>,
    running: Option<(Job, u64)>,
    emitted: u64,
    finished: u64,
    overflow: u64,
    faults: u32,
    resets: u32,
}

pub struct BoRef(u32);

impl Drop for BoRef {
    fn drop(&mut self) {
        if v45::active() {
            v45::unref(self.0);
        } else if let Some(gpu) = GPU.lock().as_mut() {
            gpu.unref(self.0);
        }
    }
}

#[cfg(not(feature = "pi3"))]
pub fn init(dtb: u64) {
    v45::init(dtb);
}

#[cfg(feature = "pi3")]
pub fn init(dtb: u64) {
    let p = *PROBE.lock();
    if p.end <= p.start {
        println!("v3d: no GPU ({}), OpenGL draws with softpipe", p.reason);
        return;
    }
    let clash = |s: u64, e: u64| s < p.end && p.start < e;
    let map = crate::initrd::memory(dtb, crate::board::RAM_START, p.end);
    let reserved = map.as_ref().is_some_and(|m| m.reserved[..m.reserved_len].iter().any(|&(s, e)| clash(s, e)));
    if reserved || crate::initrd::range().is_some_and(|(s, e)| clash(s, e)) {
        println!("v3d: no GPU (the initrd or device tree sits where GPU buffers would go), OpenGL draws with softpipe");
        return;
    }
    let mut heap = Heap::new(p.start, p.end - p.start);
    let Some(overflow) = heap.alloc(OVERFLOW_SIZE) else { return };
    let mut gpu = Gpu {
        regs: regs(),
        ident: p.ident,
        heap,
        bos: BTreeMap::new(),
        next_bo: 1,
        clients: BTreeMap::new(),
        next_client: 1,
        queue: VecDeque::new(),
        running: None,
        emitted: 0,
        finished: 0,
        overflow,
        faults: 0,
        resets: 0,
    };
    let clock = crate::mailbox::clock_rate(5).unwrap_or(0) / 1_000_000;
    gpu.setup();
    if crate::mailbox::board_revision().is_none() {
        println!("v3d: the firmware stopped answering after the 3D set-up");
    }
    let id1 = p.ident[1];
    let slices = (id1 >> 4) & 0xF;
    let qpus = slices * ((id1 >> 8) & 0xF);
    *GPU.lock() = Some(gpu);
    crate::irq::enable(crate::irq::Source::V3d);
    println!(
        "v3d: {}VideoCore IV V3D {}.{}, {} slices, {} QPUs at {} MHz, {} MiB for GPU buffers at {:#x}, /dev/dri/card0",
        if cfg!(feature = "v3d-sim") { "simulated " } else { "" },
        p.ident[0] >> 24,
        id1 & 0xF,
        slices,
        qpus,
        clock,
        (p.end - p.start) >> 20,
        p.start
    );
}

pub fn proc_text() -> String {
    if let Some(text) = v45::proc_text() {
        return text;
    }
    let p = *PROBE.lock();
    match GPU.lock().as_ref() {
        Some(g) => format!(
            "driver: vc4\ngpu: {}VideoCore IV V3D {}.{}\nbuffers: {} KiB free of {} KiB\njobs submitted: {}\njobs finished: {}\nrejected: {}\nresets: {}\n",
            if cfg!(feature = "v3d-sim") { "simulated " } else { "" },
            p.ident[0] >> 24,
            p.ident[1] & 0xF,
            g.heap.available() / 1024,
            (p.end - p.start) / 1024,
            g.emitted,
            g.finished,
            g.faults,
            g.resets
        ),
        None => format!("driver: softpipe\ngpu: none ({})\n", p.reason),
    }
}

#[cfg(any(feature = "pi4", feature = "pi5"))]
pub fn on_irq() {
    v45::on_irq();
}

#[cfg(feature = "pi3")]
pub fn on_irq() {
    if let Some(gpu) = GPU.lock().as_mut() {
        gpu.regs.write(INTCTL, INT_FRDONE | INT_FLDONE);
        gpu.service();
    }
}

pub fn open() -> Option<u32> {
    if v45::active() {
        return v45::open();
    }
    let mut guard = GPU.lock();
    let gpu = guard.as_mut()?;
    let id = gpu.next_client;
    gpu.next_client = gpu.next_client.wrapping_add(1).max(1);
    gpu.clients.insert(id, Client { handles: BTreeMap::new(), next: 1 });
    Some(id)
}

pub fn close(client: u32) {
    if v45::active() {
        return v45::close(client);
    }
    if let Some(gpu) = GPU.lock().as_mut()
        && let Some(c) = gpu.clients.remove(&client)
    {
        for bo in c.handles.into_values() {
            gpu.unref(bo);
        }
    }
}

pub fn map(client: u32, offset: u64, len: u64) -> Result<(Vec<u64>, u64, BoRef), i64> {
    if v45::active() {
        return v45::map(client, offset, len).map(|(pages, size, id)| (pages, size, BoRef(id)));
    }
    let mut guard = GPU.lock();
    let gpu = guard.as_mut().ok_or(ENODEV)?;
    let id = u32::try_from(offset >> MAP_SHIFT).map_err(|_| crate::syscall::EINVAL)?;
    if offset & ((1 << MAP_SHIFT) - 1) != 0 || !gpu.clients.get(&client).is_some_and(|c| c.handles.values().any(|&b| b == id)) {
        return Err(crate::syscall::EINVAL);
    }
    let bo = gpu.bos.get_mut(&id).ok_or(crate::syscall::EINVAL)?;
    if bo.shader.is_some() {
        return Err(crate::syscall::EACCES);
    }
    if len == 0 || len > bo.size {
        return Err(crate::syscall::EINVAL);
    }
    bo.refs += 1;
    Ok(((0..bo.size.div_ceil(PAGE)).map(|i| bo.phys + i * PAGE).collect(), bo.size, BoRef(id)))
}

fn get_u32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn get_u64(b: &[u8], at: usize) -> u64 {
    get_u32(b, at) as u64 | (get_u32(b, at + 4) as u64) << 32
}

fn put_u32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn put_u64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

pub fn ioctl(client: u32, task: &mut Task, retry: &mut Option<u64>, request: u64, arg: u64) -> Option<i64> {
    if v45::active() {
        return v45::ioctl(client, task, retry, request, arg);
    }
    let r = call(client, task, retry, request, arg);
    (r != BLOCK).then_some(r)
}

fn call(client: u32, task: &mut Task, retry: &mut Option<u64>, request: u64, arg: u64) -> i64 {
    use crate::syscall::{EFAULT, EINVAL, ENOTTY};
    let (dir, size, kind, nr) = (request >> 30, ((request >> 16) & 0x3FFF) as usize, (request >> 8) & 0xFF, request & 0xFF);
    if kind != DRM_TYPE {
        return ENOTTY;
    }
    let want = match nr {
        NR_GEM_CLOSE => 8,
        NR_GET_CAP | NR_WAIT_SEQNO | NR_WAIT_BO | NR_CREATE_BO | NR_MMAP_BO | NR_GET_PARAM | NR_SET_TILING | NR_GET_TILING | NR_LABEL_BO => 16,
        NR_CREATE_SHADER_BO => 24,
        NR_SUBMIT_CL => validate::SUBMIT_SIZE,
        _ => return EINVAL,
    };
    if size != want || dir != if nr == NR_GEM_CLOSE { 1 } else { 3 } {
        return EINVAL;
    }
    let mut buf = if dir & 1 != 0 {
        match task.read(arg, size as u64) {
            Some(b) => b,
            None => return EFAULT,
        }
    } else {
        alloc::vec![0; size]
    };
    let r = {
        let mut guard = GPU.lock();
        let Some(gpu) = guard.as_mut() else { return ENODEV };
        gpu.service();
        if !gpu.clients.contains_key(&client) {
            return ENODEV;
        }
        match nr {
            NR_GEM_CLOSE => gpu.gem_close(client, get_u32(&buf, 0)),
            NR_GET_CAP => EINVAL,
            NR_GET_PARAM => gpu.get_param(&mut buf),
            NR_MMAP_BO => gpu.mmap_bo(client, &mut buf),
            NR_SET_TILING => gpu.tiling(client, &mut buf, true),
            NR_GET_TILING => gpu.tiling(client, &mut buf, false),
            NR_LABEL_BO => {
                if gpu.lookup(client, get_u32(&buf, 0)).is_some() {
                    0
                } else {
                    EINVAL
                }
            }
            NR_WAIT_SEQNO => {
                let seqno = get_u64(&buf, 0);
                gpu.wait(seqno, get_u64(&buf, 8), retry)
            }
            NR_WAIT_BO => match gpu.lookup(client, get_u32(&buf, 0)) {
                Some(id) => {
                    let seqno = gpu.bos[&id].last;
                    gpu.wait(seqno, get_u64(&buf, 8), retry)
                }
                None => EINVAL,
            },
            NR_CREATE_BO | NR_CREATE_SHADER_BO | NR_SUBMIT_CL => {
                drop(guard);
                match nr {
                    NR_CREATE_BO => create_bo(client, &mut buf),
                    NR_SUBMIT_CL => submit(client, task, &mut buf),
                    _ => create_shader(client, task, &mut buf),
                }
            }
            _ => EINVAL,
        }
    };
    if r == 0 && dir & 2 != 0 && !task.write(arg, &buf) {
        return EFAULT;
    }
    r
}

fn reserve(size: u64) -> Option<u64> {
    let phys = GPU.lock().as_mut()?.heap.alloc(size)?;
    zero(phys, size.next_multiple_of(PAGE));
    Some(phys)
}

fn adopt(client: u32, phys: u64, size: u64, shader: Option<Shader>) -> Result<u32, i64> {
    let mut guard = GPU.lock();
    let gpu = guard.as_mut().ok_or(ENODEV)?;
    gpu.add_bo(client, phys, size.next_multiple_of(PAGE), shader).ok_or_else(|| {
        gpu.heap.release(phys, size);
        crate::syscall::ENOMEM
    })
}

fn create_bo(client: u32, buf: &mut [u8]) -> i64 {
    let (size, flags) = (get_u32(buf, 0) as u64, get_u32(buf, 4));
    if flags != 0 || size == 0 || size > MAX_BO_SIZE {
        return crate::syscall::EINVAL;
    }
    let Some(phys) = reserve(size) else { return crate::syscall::ENOMEM };
    match adopt(client, phys, size, None) {
        Ok(handle) => {
            put_u32(buf, 8, handle);
            0
        }
        Err(e) => e,
    }
}

fn create_shader(client: u32, task: &mut Task, buf: &mut [u8]) -> i64 {
    use crate::syscall::{EFAULT, EINVAL, ENOMEM};
    let (size, flags, data) = (get_u32(buf, 0) as u64, get_u32(buf, 4), get_u64(buf, 8));
    if flags != 0 || size == 0 || size > validate::MAX_SHADER_SIZE as u64 || !size.is_multiple_of(8) {
        return EINVAL;
    }
    let Some(code) = task.read(data, size) else { return EFAULT };
    let shader = match validate::validate_shader(&code) {
        Ok(s) => s,
        Err(f) => {
            fault("shader", f);
            return EINVAL;
        }
    };
    let Some(phys) = reserve(size) else { return ENOMEM };
    copy_in(phys, &code);
    match adopt(client, phys, size, Some(shader)) {
        Ok(handle) => {
            put_u32(buf, 16, handle);
            0
        }
        Err(e) => e,
    }
}

fn fault(what: &str, f: validate::Fault) {
    let shown = GPU.lock().as_mut().map(|g| {
        g.faults += 1;
        g.faults
    });
    if shown.is_some_and(|n| n <= FAULTS_SHOWN) {
        println!("v3d: rejected a {what}: {}", f.0);
    }
}

fn submit(client: u32, task: &mut Task, buf: &mut [u8]) -> i64 {
    use crate::syscall::{EFAULT, EINVAL};
    let Ok(mut args) = Submit::parse(buf) else { return EINVAL };
    if args.bo_handle_count > validate::MAX_BOS
        || args.bin_cl_size > validate::MAX_BIN_CL
        || args.shader_rec_size > validate::MAX_SHADER_REC
        || args.uniforms_size > validate::MAX_UNIFORMS
    {
        return EINVAL;
    }
    let read = |task: &Task, at: u64, len: u32| if len == 0 { Some(Vec::new()) } else { task.read(at, len as u64) };
    let (Some(handles), Some(bin), Some(rec), Some(uni)) = (
        read(task, args.bo_handles, args.bo_handle_count * 4),
        read(task, args.bin_cl, args.bin_cl_size),
        read(task, args.shader_rec, args.shader_rec_size),
        read(task, args.uniforms, args.uniforms_size),
    ) else {
        return EFAULT;
    };
    let mut held: Vec<(u32, u32, u32, Option<Shader>)> = Vec::new();
    {
        let mut guard = GPU.lock();
        let Some(gpu) = guard.as_mut() else { return ENODEV };
        if gpu.queue.len() >= MAX_JOBS {
            return BLOCK;
        }
        for h in handles.as_chunks::<4>().0 {
            let Some(bo) = gpu.lookup(client, u32::from_le_bytes(*h)).and_then(|id| Some((id, gpu.bos.get_mut(&id)?))) else {
                for &(id, ..) in &held {
                    gpu.unref(id);
                }
                return EINVAL;
            };
            bo.1.refs += 1;
            held.push((bo.0, bus(bo.1.phys), bo.1.size as u32, bo.1.shader.clone()));
        }
    }
    let list: Vec<Bo> = held.iter().map(|(_, paddr, size, shader)| Bo { paddr: *paddr, size: *size, shader: shader.as_ref() }).collect();
    let mut allocs = Vec::new();
    let mut mem = |_: Kind, size: u32| {
        let phys = GPU.lock().as_mut()?.heap.alloc(size as u64)?;
        allocs.push((phys, size as u64));
        Some(bus(phys))
    };
    let result = validate::validate(&args, &bin, &rec, &uni, &list, &mut mem);
    drop(list);
    let ids: Vec<u32> = held.into_iter().map(|h| h.0).collect();
    let exec = match result {
        Ok(e) => e,
        Err(f) => {
            if let Some(gpu) = GPU.lock().as_mut() {
                for (at, size) in allocs {
                    gpu.heap.release(at, size);
                }
                for id in ids {
                    gpu.unref(id);
                }
            }
            fault("command list", f);
            return EINVAL;
        }
    };
    for &(at, size) in &allocs {
        zero(at, size.next_multiple_of(PAGE));
    }
    if !exec.exec.is_empty() {
        copy_in(exec.exec_paddr as u64 & !BUS_ALIAS, &exec.exec);
    }
    copy_in(exec.rcl_paddr as u64 & !BUS_ALIAS, &exec.rcl);
    cpu::dsb_sy();
    let mut guard = GPU.lock();
    let Some(gpu) = guard.as_mut() else { return ENODEV };
    gpu.emitted += 1;
    let seqno = gpu.emitted;
    for id in &ids {
        if let Some(b) = gpu.bos.get_mut(id) {
            b.last = seqno;
        }
    }
    gpu.queue.push_back(Job { seqno, bos: ids, allocs, fed: 0, ct0: exec.ct0, ct1: exec.ct1 });
    gpu.service();
    args.seqno = seqno;
    buf.copy_from_slice(&args.bytes());
    0
}

impl Gpu {
    fn setup(&mut self) {
        let r = self.regs;
        r.write(CT0CS, CT_RESET);
        r.write(CT1CS, CT_RESET);
        r.write(INTDIS, 0xF);
        r.write(INTCTL, 0xF);
        r.write(L2CACTL, L2CCLR | L2CENA);
        r.write(SLCACTL, SLICE_CLEAR);
        r.write(BFC, 1);
        r.write(RFC, 1);
        r.write(BPOA, bus(self.overflow));
        r.write(BPOS, OVERFLOW_SIZE as u32);
        r.write(INTCTL, 0xF);
        r.write(INTENA, INT_FRDONE | INT_OUTOMEM);
    }

    fn lookup(&self, client: u32, handle: u32) -> Option<u32> {
        self.clients.get(&client)?.handles.get(&handle).copied()
    }

    fn add_bo(&mut self, client: u32, phys: u64, size: u64, shader: Option<Shader>) -> Option<u32> {
        let c = self.clients.get_mut(&client)?;
        let handle = c.next;
        c.next = c.next.checked_add(1)?;
        let id = self.next_bo;
        self.next_bo = self.next_bo.checked_add(1)?;
        c.handles.insert(handle, id);
        self.bos.insert(id, BoEntry { phys, size, refs: 1, shader, modifier: 0, last: 0 });
        Some(handle)
    }

    fn unref(&mut self, id: u32) {
        let Some(bo) = self.bos.get_mut(&id) else { return };
        bo.refs -= 1;
        if bo.refs == 0 {
            let (phys, size) = (bo.phys, bo.size);
            self.bos.remove(&id);
            self.heap.release(phys, size);
        }
    }

    fn gem_close(&mut self, client: u32, handle: u32) -> i64 {
        match self.clients.get_mut(&client).and_then(|c| c.handles.remove(&handle)) {
            Some(id) => {
                self.unref(id);
                0
            }
            None => crate::syscall::EINVAL,
        }
    }

    fn get_param(&self, buf: &mut [u8]) -> i64 {
        let value = match get_u32(buf, 0) {
            PARAM_IDENT0 => self.ident[0],
            PARAM_IDENT1 => self.ident[1],
            PARAM_IDENT2 => self.ident[2],
            PARAM_BRANCHES | PARAM_ETC1 | PARAM_THREADED_FS | PARAM_FIXED_RCL_ORDER => 1,
            PARAM_MADVISE | PARAM_PERFMON => 0,
            _ => return crate::syscall::EINVAL,
        };
        put_u64(buf, 8, value as u64);
        0
    }

    fn mmap_bo(&self, client: u32, buf: &mut [u8]) -> i64 {
        if get_u32(buf, 4) != 0 {
            return crate::syscall::EINVAL;
        }
        match self.lookup(client, get_u32(buf, 0)) {
            Some(id) if self.bos[&id].shader.is_none() => {
                put_u64(buf, 8, (id as u64) << MAP_SHIFT);
                0
            }
            _ => crate::syscall::EINVAL,
        }
    }

    fn tiling(&mut self, client: u32, buf: &mut [u8], set: bool) -> i64 {
        if get_u32(buf, 4) != 0 {
            return crate::syscall::EINVAL;
        }
        let Some(id) = self.lookup(client, get_u32(buf, 0)) else { return crate::syscall::ENOENT };
        let Some(bo) = self.bos.get_mut(&id) else { return crate::syscall::ENOENT };
        if set {
            bo.modifier = get_u64(buf, 8);
        } else {
            put_u64(buf, 8, bo.modifier);
        }
        0
    }

    fn wait(&mut self, seqno: u64, timeout_ns: u64, retry: &mut Option<u64>) -> i64 {
        if seqno <= self.finished {
            *retry = None;
            return 0;
        }
        if seqno > self.emitted || timeout_ns == 0 {
            return if seqno > self.emitted { crate::syscall::EINVAL } else { ETIME };
        }
        let deadline = *retry.get_or_insert_with(|| {
            if timeout_ns > 1 << 50 { u64::MAX } else { timer::deadline_us(timeout_ns / 1000) }
        });
        if timer::now() >= deadline {
            *retry = None;
            return ETIME;
        }
        BLOCK
    }

    fn feed(&mut self) {
        let r = self.regs;
        if r.read(INTCTL) & INT_OUTOMEM == 0 {
            return;
        }
        let more = match self.running.as_mut() {
            Some((job, _)) if job.fed < OVERFLOW_MAX => self.heap.alloc(OVERFLOW_SIZE).inspect(|&at| {
                job.allocs.push((at, OVERFLOW_SIZE));
                job.fed += 1;
            }),
            _ => None,
        };
        match more {
            Some(at) => {
                r.write(BPOA, bus(at));
                r.write(BPOS, OVERFLOW_SIZE as u32);
                r.write(INTCTL, INT_OUTOMEM);
            }
            None => r.write(INTDIS, INT_OUTOMEM),
        }
    }

    fn service(&mut self) {
        self.feed();
        if let Some((job, deadline)) = &self.running {
            let r = self.regs;
            let failed = r.read(CT0CS) & CT_ERROR != 0 || r.read(CT1CS) & CT_ERROR != 0;
            let done = r.read(RFC) & 0xFF != 0;
            let late = timer::now() >= *deadline;
            if done || failed || late {
                if !done {
                    let why = if late { "timed out" } else { "stopped with an error" };
                    println!(
                        "v3d: job {} {why} (ct0cs {:#x}, ct1cs {:#x}, pcs {:#x}{}, errstat {:#x}), reset {} of the GPU",
                        job.seqno,
                        r.read(CT0CS),
                        r.read(CT1CS),
                        r.read(PCS),
                        if r.read(PCS) & PCS_BMOOM != 0 { " binner out of memory" } else { "" },
                        r.read(ERRSTAT),
                        self.resets + 1
                    );
                    self.reset();
                }
                if let Some((job, _)) = self.running.take() {
                    self.retire(job);
                }
            }
        }
        if self.running.is_none()
            && let Some(job) = self.queue.pop_front()
        {
            self.start(&job);
            self.running = Some((job, timer::deadline_us(JOB_TIMEOUT_US)));
        }
    }

    fn retire(&mut self, job: Job) {
        self.finished = self.finished.max(job.seqno);
        for (at, size) in job.allocs {
            self.heap.release(at, size);
        }
        for id in job.bos {
            self.unref(id);
        }
    }

    fn start(&mut self, job: &Job) {
        let r = self.regs;
        cpu::dsb_sy();
        r.write(INTCTL, INT_FRDONE | INT_FLDONE | INT_OUTOMEM);
        r.write(BFC, 1);
        r.write(RFC, 1);
        r.write(L2CACTL, L2CCLR | L2CENA);
        r.write(SLCACTL, SLICE_CLEAR);
        r.write(INTENA, INT_FRDONE | INT_OUTOMEM);
        if job.ct0.1 > job.ct0.0 {
            r.write(BPOA, bus(self.overflow));
            r.write(BPOS, OVERFLOW_SIZE as u32);
            r.write(CT0CA, job.ct0.0);
            r.write(CT0EA, job.ct0.1);
        }
        r.write(CT1CA, job.ct1.0);
        r.write(CT1EA, job.ct1.1);
    }

    fn reset(&mut self) {
        let r = self.regs;
        r.write(CT0CS, CT_RESET);
        r.write(CT1CS, CT_RESET);
        #[cfg(feature = "pi3")]
        {
            power_down();
            let _ = power_up();
        }
        self.setup();
        self.resets += 1;
    }
}
