use crate::drm::{self, *};
use crate::fake::*;
use crate::heap::PAGE;

const ARG: u64 = USER_BASE;
const LIST: u64 = USER_BASE + 0x1000;
const TEXT: u64 = USER_BASE + 0x2000;
const SECOND: u64 = 1_000_000_000;

fn req(dir: u64, nr: u64, size: usize) -> u64 {
    dir << 30 | (size as u64) << 16 | DRM_TYPE << 8 | nr
}

fn words(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|v| v.to_le_bytes()).collect()
}

struct Rig {
    dev: Dev,
    user: FakeUser,
    now: u64,
    retry: Option<u64>,
}

struct Cl {
    bcl: (u32, u32),
    rcl: (u32, u32),
    in_bcl: u32,
    in_rcl: u32,
    out_sync: u32,
    qma: u32,
    qms: u32,
    qts: u32,
    handles: Vec<u32>,
    flags: u32,
    perfmon: u32,
    ext: u64,
}

impl Cl {
    fn new(bo: (u32, u32), handles: &[u32]) -> Cl {
        Cl {
            bcl: (bo.1, bo.1 + 64),
            rcl: (bo.1 + 128, bo.1 + 256),
            in_bcl: 0,
            in_rcl: 0,
            out_sync: 0,
            qma: 0,
            qms: 0,
            qts: 0,
            handles: handles.to_vec(),
            flags: 0,
            perfmon: 0,
            ext: 0,
        }
    }

    fn bytes(&self) -> Vec<u8> {
        let mut b = words(&[self.bcl.0, self.bcl.1, self.rcl.0, self.rcl.1, self.in_bcl, self.in_rcl, self.out_sync, self.qma, self.qms, self.qts]);
        b.extend(LIST.to_le_bytes());
        b.extend(words(&[self.handles.len() as u32, self.flags, self.perfmon, 0]));
        b.extend(self.ext.to_le_bytes());
        assert_eq!(b.len(), 72);
        b
    }
}

impl Rig {
    fn new() -> Rig {
        Rig { dev: device(), user: FakeUser::new(), now: SECOND, retry: None }
    }

    fn raw(&mut self, client: u32, request: u64, at: u64) -> i64 {
        let r = match drm::parse(request, at, &mut self.user) {
            Err(e) => e,
            Ok(mut call) => {
                let r = self.dev.call(client, &mut call, self.now, &mut self.retry);
                drm::finish(&call, at, r, &mut self.user)
            }
        };
        if r != BLOCK {
            self.retry = None;
        }
        r
    }

    fn io(&mut self, client: u32, dir: u64, nr: u64, arg: &[u8]) -> (i64, Vec<u8>) {
        self.retry = None;
        self.again(client, dir, nr, arg)
    }

    fn again(&mut self, client: u32, dir: u64, nr: u64, arg: &[u8]) -> (i64, Vec<u8>) {
        self.user.put(ARG, arg);
        let r = self.raw(client, req(dir, nr, arg.len()), ARG);
        (r, self.user.get(ARG, arg.len()))
    }

    fn param(&mut self, client: u32, p: u32) -> Result<u64, i64> {
        let (r, b) = self.io(client, 3, NR_GET_PARAM, &words(&[p, 0, 0, 0]));
        if r == 0 { Ok(get_u64(&b, 8)) } else { Err(r) }
    }

    fn create(&mut self, client: u32, size: u32) -> Result<(u32, u32), i64> {
        let (r, b) = self.io(client, 3, NR_CREATE_BO, &words(&[size, 0, 0, 0]));
        if r == 0 { Ok((get_u32(&b, 8), get_u32(&b, 12))) } else { Err(r) }
    }

    fn close_bo(&mut self, client: u32, handle: u32) -> i64 {
        self.io(client, 1, NR_GEM_CLOSE, &words(&[handle, 0])).0
    }

    fn submit(&mut self, client: u32, cl: &Cl) -> i64 {
        self.user.put(LIST, &words(&cl.handles));
        self.io(client, 3, NR_SUBMIT_CL, &cl.bytes()).0
    }

    fn wait_bo(&mut self, client: u32, handle: u32, timeout: u64) -> i64 {
        let mut b = words(&[handle, 0]);
        b.extend(timeout.to_le_bytes());
        self.io(client, 3, NR_WAIT_BO, &b).0
    }

    fn sync_create(&mut self, client: u32, signaled: bool) -> u32 {
        let (r, b) = self.io(client, 3, NR_SYNCOBJ_CREATE, &words(&[0, signaled as u32]));
        assert_eq!(r, 0);
        get_u32(&b, 0)
    }

    fn sync_wait(&mut self, client: u32, handles: &[u32], timeout: i64, flags: u32) -> (i64, u32) {
        self.user.put(LIST, &words(handles));
        let mut b = LIST.to_le_bytes().to_vec();
        b.extend(timeout.to_le_bytes());
        b.extend(words(&[handles.len() as u32, flags, 0, 0]));
        b.extend(0u64.to_le_bytes());
        let (r, out) = self.io(client, 3, NR_SYNCOBJ_WAIT, &b);
        (r, get_u32(&out, 24))
    }

    fn fence(&mut self, client: u32, handle: u32, set: Option<u64>) -> (i64, u64) {
        let mut b = words(&[handle, set.is_some() as u32]);
        b.extend(set.unwrap_or(0).to_le_bytes());
        let (r, out) = self.io(client, 3, NR_SYNC_FENCE, &b);
        (r, get_u64(&out, 8))
    }

    fn finish(&mut self, unit: Unit) {
        assert_eq!(self.dev.hw.last(), Some(unit));
        self.dev.hw.pending.done.push(unit);
        self.dev.service(self.now);
    }

    fn pte(&self, va: u64) -> u32 {
        *self.dev.env.words.get(&(POOL + va / PAGE * PTE_BYTES)).unwrap()
    }
}

#[test]
fn layout_needs_room_for_the_table() {
    assert!(Layout::new(POOL, POOL + (8 << 20), 1 << 32).is_none());
    assert!(Layout::new(POOL + 1, POOL + POOL_SIZE, VA_END).is_none());
    let l = Layout::new(POOL, POOL + POOL_SIZE, VA_END).unwrap();
    assert_eq!(l.entries(), VA_END / PAGE);
    assert_eq!(l.scratch, POOL + VA_END / PAGE * 4);
    assert_eq!(l.pool.0, l.scratch + PAGE);
    assert_eq!(l.va.0, 64 << 10, "virtual page 0 is never mapped");
}

#[test]
fn setup_points_the_mmu_at_an_empty_table() {
    let rig = Rig::new();
    assert_eq!(rig.dev.hw.table, Some(POOL + BUS_OFFSET));
    assert_eq!(rig.dev.hw.scratch, Some(POOL + VA_END / PAGE * 4 + BUS_OFFSET));
    assert!(rig.dev.env.zeroed.contains(&(POOL + VA_END / PAGE * 4, PAGE)), "the scratch page starts zeroed");
    assert_eq!(rig.dev.hw.setups, 1);
    assert!(rig.dev.hw.flushes >= 1);
    for i in 0..VA_END / PAGE {
        assert_eq!(rig.dev.env.words.get(&(POOL + i * 4)), Some(&0));
    }
}

#[test]
fn params_report_the_hardware() {
    let mut rig = Rig::new();
    let c = rig.dev.open().unwrap();
    assert_eq!(rig.param(c, PARAM_CORE0_IDENT0), Ok(FAKE_IDENT.core[0] as u64));
    assert_eq!(rig.param(c, PARAM_CORE0_IDENT1), Ok(FAKE_IDENT.core[1] as u64));
    assert_eq!(rig.param(c, PARAM_CORE0_IDENT2), Ok(FAKE_IDENT.core[2] as u64));
    assert_eq!(rig.param(c, PARAM_HUB_IDENT1), Ok(FAKE_IDENT.hub[1] as u64));
    assert_eq!(rig.param(c, PARAM_HUB_IDENT3), Ok(FAKE_IDENT.hub[3] as u64));
    assert_eq!(rig.param(c, PARAM_UIFCFG), Ok(FAKE_IDENT.uifcfg as u64));
    assert_eq!(rig.param(c, PARAM_SUPPORTS_TFU), Ok(1));
    assert_eq!(rig.param(c, PARAM_SUPPORTS_CSD), Ok(1));
    assert_eq!(rig.param(c, PARAM_SUPPORTS_CACHE_FLUSH), Ok(1));
    assert_eq!(rig.param(c, PARAM_SUPPORTS_PERFMON), Ok(0));
    assert_eq!(rig.param(c, PARAM_SUPPORTS_MULTISYNC_EXT), Ok(0));
    assert_eq!(rig.param(c, PARAM_MAX_PERF_COUNTERS), Ok(0));
    assert_eq!(rig.param(c, PARAM_GLOBAL_RESET_COUNTER), Ok(0));
    assert_eq!(rig.param(c, 99), Err(EINVAL));
    let (r, _) = rig.io(c, 3, NR_GET_PARAM, &words(&[PARAM_UIFCFG, 1, 0, 0]));
    assert_eq!(r, EINVAL);
    assert_eq!(FAKE_IDENT.version(), (4, 2));
}

#[test]
fn version_names_the_driver() {
    let mut rig = Rig::new();
    let c = rig.dev.open().unwrap();
    let mut b = vec![0u8; 16];
    for (len, ptr) in [(2u64, TEXT), (64, TEXT + 0x100), (0, 0)] {
        b.extend(len.to_le_bytes());
        b.extend(ptr.to_le_bytes());
    }
    let (r, out) = rig.io(c, 3, NR_VERSION, &b);
    assert_eq!(r, 0);
    assert_eq!(get_u64(&out, 16), 3);
    assert_eq!(rig.user.get(TEXT, 3), b"v3\0");
    assert_eq!(get_u64(&out, 32), 8);
    assert_eq!(rig.user.get(TEXT + 0x100, 8), b"20261209");
    assert_eq!(get_u64(&out, 48), DESC.len() as u64);
}

#[test]
fn buffers_are_mapped_zeroed_and_unmapped() {
    let mut rig = Rig::new();
    let c = rig.dev.open().unwrap();
    let free = rig.dev.memory().0;
    let (h, va) = rig.create(c, 3 * PAGE as u32 - 100).unwrap();
    assert!(h > 0 && va >= 64 << 10);
    assert_eq!(rig.dev.memory().0, free - 3 * PAGE);
    let (r, b) = rig.io(c, 3, NR_GET_BO_OFFSET, &words(&[h, 0]));
    assert_eq!((r, get_u32(&b, 4)), (0, va));
    let (r, b) = rig.io(c, 3, NR_MMAP_BO, &words(&[h, 0, 0, 0]));
    assert_eq!(r, 0);
    let offset = get_u64(&b, 8);
    let (pages, size, id) = rig.dev.map(c, offset, size_of::<u32>() as u64).unwrap();
    assert_eq!(size, 3 * PAGE);
    assert_eq!(pages.len(), 3);
    for (i, p) in pages.iter().enumerate() {
        assert_eq!(rig.pte(va as u64 + i as u64 * PAGE), PTE_VALID | ((p + BUS_OFFSET) >> 12) as u32);
        assert!(rig.dev.env.zeroed.iter().any(|&(at, n)| at <= *p && p + PAGE <= at + n));
    }
    assert_eq!(rig.pte(va as u64 + 3 * PAGE), 0);
    let flushes = rig.dev.hw.flushes;
    assert_eq!(rig.close_bo(c, h), 0);
    assert_eq!(rig.dev.memory().0, free - 3 * PAGE, "a mapping keeps the buffer");
    assert_eq!(rig.pte(va as u64), PTE_VALID | ((pages[0] + BUS_OFFSET) >> 12) as u32);
    rig.dev.unref(id);
    assert_eq!(rig.dev.memory().0, free);
    for i in 0..3 {
        assert_eq!(rig.pte(va as u64 + i * PAGE), 0);
    }
    assert!(rig.dev.hw.flushes > flushes, "unmapping flushes the TLB");
    assert_eq!(rig.close_bo(c, h), EINVAL);
}

#[test]
fn buffers_come_from_pieces_when_the_pool_is_fragmented() {
    let mut rig = Rig::new();
    let c = rig.dev.open().unwrap();
    let mut handles = Vec::new();
    while let Ok((h, _)) = rig.create(c, 1 << 20) {
        handles.push(h);
    }
    while rig.create(c, PAGE as u32).is_ok() {}
    assert_eq!(rig.create(c, PAGE as u32), Err(ENOMEM));
    for h in handles.iter().step_by(2) {
        assert_eq!(rig.close_bo(c, *h), 0);
    }
    let (h, va) = rig.create(c, 3 << 20).unwrap();
    let (r, b) = rig.io(c, 3, NR_MMAP_BO, &words(&[h, 0, 0, 0]));
    assert_eq!(r, 0);
    let (pages, _, id) = rig.dev.map(c, get_u64(&b, 8), 1).unwrap();
    assert_eq!(pages.len(), 3 << 8);
    assert!(pages.windows(2).any(|w| w[1] != w[0] + PAGE), "the buffer is not contiguous");
    for (i, p) in pages.iter().enumerate() {
        assert_eq!(rig.pte(va as u64 + i as u64 * PAGE), PTE_VALID | ((p + BUS_OFFSET) >> 12) as u32);
    }
    rig.dev.unref(id);
}

#[test]
fn other_clients_cannot_touch_a_buffer() {
    let mut rig = Rig::new();
    let a = rig.dev.open().unwrap();
    let b = rig.dev.open().unwrap();
    let (h, _) = rig.create(a, 4096).unwrap();
    let (_, out) = rig.io(a, 3, NR_MMAP_BO, &words(&[h, 0, 0, 0]));
    let offset = get_u64(&out, 8);
    assert_eq!(rig.dev.map(b, offset, 1).err(), Some(EINVAL));
    assert_eq!(rig.io(b, 3, NR_MMAP_BO, &words(&[h + 7, 0, 0, 0])).0, EINVAL);
    assert_eq!(rig.close_bo(b, h + 7), EINVAL);
    assert_eq!(rig.wait_bo(b, h + 7, 0), EINVAL);
    assert_eq!(rig.dev.map(a, offset + 1, 1).err(), Some(EINVAL));
    assert_eq!(rig.dev.map(a, offset, 2 * PAGE).err(), Some(EINVAL));
    assert_eq!(rig.dev.map(a, offset, 0).err(), Some(EINVAL));
    rig.dev.close(a);
    assert_eq!(rig.dev.counts().2, 0);
}

#[test]
fn a_job_bins_renders_and_signals() {
    let mut rig = Rig::new();
    let c = rig.dev.open().unwrap();
    let cl = rig.create(c, 4096).unwrap();
    let tile = rig.create(c, 8192).unwrap();
    let out = rig.sync_create(c, false);
    let mut job = Cl::new(cl, &[cl.0, tile.0]);
    job.out_sync = out;
    job.qma = tile.1;
    job.qms = 8192;
    assert_eq!(rig.sync_wait(c, &[out], 0, 0).0, EINVAL);
    assert_eq!(rig.submit(c, &job), 0);
    assert_eq!(rig.dev.hw.started, vec![Step::Bin { start: cl.1, end: cl.1 + 64, qma: tile.1, qms: 8192, qts: 0 }]);
    assert_eq!(rig.wait_bo(c, cl.0, 0), ETIME);
    let mut wait = words(&[cl.0, 0]);
    wait.extend((WATCHDOG_NS / 2).to_le_bytes());
    assert_eq!(rig.io(c, 3, NR_WAIT_BO, &wait).0, BLOCK);
    rig.now += WATCHDOG_NS / 4;
    assert_eq!(rig.again(c, 3, NR_WAIT_BO, &wait).0, BLOCK);
    rig.now += WATCHDOG_NS / 4;
    assert_eq!(rig.again(c, 3, NR_WAIT_BO, &wait).0, ETIME, "a retried wait keeps its first deadline");
    assert_eq!(rig.sync_wait(c, &[out], (rig.now + SECOND) as i64, 0).0, BLOCK);
    rig.finish(Unit::Bin);
    assert_eq!(rig.dev.hw.started[1], Step::Render { start: cl.1 + 128, end: cl.1 + 256 });
    assert_eq!(rig.wait_bo(c, tile.0, 0), ETIME);
    assert_eq!(rig.close_bo(c, cl.0), 0, "a queued job keeps its buffers");
    rig.finish(Unit::Render);
    assert_eq!(rig.wait_bo(c, tile.0, 0), 0);
    assert_eq!(rig.sync_wait(c, &[out], 0, 0).0, 0);
    assert_eq!(rig.dev.counts(), (1, 1, 1));
    assert_eq!(rig.dev.stats.finished, 1);
    assert_eq!(rig.dev.stats.failed, 0);
}

#[test]
fn render_only_and_flushing_jobs() {
    let mut rig = Rig::new();
    let c = rig.dev.open().unwrap();
    let cl = rig.create(c, 4096).unwrap();
    let mut job = Cl::new(cl, &[cl.0]);
    job.bcl = (cl.1, cl.1);
    job.flags = SUBMIT_CL_FLUSH_CACHE;
    assert_eq!(rig.submit(c, &job), 0);
    assert_eq!(rig.dev.hw.last(), Some(Unit::Render));
    assert_eq!(rig.wait_bo(c, cl.0, 0), ETIME);
    rig.finish(Unit::Render);
    assert_eq!(rig.dev.hw.last(), Some(Unit::Clean), "the cache clean is part of the job");
    assert_eq!(rig.wait_bo(c, cl.0, 0), 0);
    job.flags = 0;
    assert_eq!(rig.submit(c, &job), 0);
    rig.finish(Unit::Render);
    assert_eq!(rig.dev.hw.started.iter().filter(|s| **s == Step::Clean).count(), 1, "only jobs that ask for it are cleaned");
}

#[test]
fn a_full_queue_blocks_the_submitter() {
    let mut rig = Rig::new();
    let c = rig.dev.open().unwrap();
    let cl = rig.create(c, 4096).unwrap();
    let mut job = Cl::new(cl, &[cl.0]);
    job.bcl = (cl.1, cl.1);
    for _ in 0..MAX_JOBS + 1 {
        assert_eq!(rig.submit(c, &job), 0);
    }
    assert_eq!(rig.submit(c, &job), BLOCK);
    rig.finish(Unit::Render);
    assert_eq!(rig.submit(c, &job), 0);
    assert_eq!(rig.dev.counts().0, MAX_JOBS as u64 + 2);
    for _ in 0..MAX_JOBS + 1 {
        rig.finish(Unit::Render);
    }
    assert_eq!(rig.wait_bo(c, cl.0, 0), 0);
    assert_eq!(rig.dev.counts().1, MAX_JOBS as u64 + 2);
}

#[test]
fn the_binner_gets_more_memory_when_it_runs_out() {
    let mut rig = Rig::new();
    let c = rig.dev.open().unwrap();
    let cl = rig.create(c, 4096).unwrap();
    let free = rig.dev.memory().0;
    assert_eq!(rig.submit(c, &Cl::new(cl, &[cl.0])), 0);
    for i in 0..OVERFLOW_MAX {
        let flushes = rig.dev.hw.flushes;
        rig.dev.hw.pending.out_of_memory = true;
        rig.dev.service(rig.now);
        assert_eq!(rig.dev.hw.given.len(), i as usize + 1);
        let (va, size) = *rig.dev.hw.given.last().unwrap();
        assert_eq!(size as u64, OVERFLOW_SIZE);
        assert_ne!(rig.pte(va as u64), 0);
        assert_ne!(rig.pte(va as u64 + OVERFLOW_SIZE - PAGE), 0);
        assert!(rig.dev.hw.flushes > flushes, "new memory is visible before the binner gets it");
    }
    assert_eq!(rig.dev.memory().0, free - OVERFLOW_MAX as u64 * OVERFLOW_SIZE);
    rig.dev.hw.pending.out_of_memory = true;
    rig.dev.service(rig.now);
    assert_eq!(rig.dev.hw.refused, 1);
    assert_eq!(rig.dev.stats.overflow, OVERFLOW_MAX);
    let given = rig.dev.hw.given.clone();
    rig.finish(Unit::Bin);
    rig.dev.hw.pending.out_of_memory = true;
    rig.dev.service(rig.now);
    assert_eq!(rig.dev.hw.refused, 2, "the renderer never gets binner memory");
    rig.finish(Unit::Render);
    assert_eq!(rig.dev.memory().0, free, "the extra memory goes back when the job ends");
    for (va, _) in given {
        assert_eq!(rig.pte(va as u64), 0);
    }
}

#[test]
fn out_of_memory_while_idle_is_refused() {
    let mut rig = Rig::new();
    rig.dev.hw.pending.out_of_memory = true;
    rig.dev.service(rig.now);
    assert_eq!(rig.dev.hw.refused, 1);
    assert!(rig.dev.hw.given.is_empty());
}

#[test]
fn freed_memory_waits_for_the_gpu_to_go_idle() {
    let mut rig = Rig::new();
    let c = rig.dev.open().unwrap();
    let cl = rig.create(c, 4096).unwrap();
    let mut fill = Vec::new();
    while let Ok((h, _)) = rig.create(c, 1 << 20) {
        fill.push(h);
    }
    while let Ok((h, _)) = rig.create(c, PAGE as u32) {
        fill.push(h);
    }
    assert_eq!(rig.submit(c, &Cl::new(cl, &[cl.0])), 0);
    let before = rig.dev.memory().0;
    assert_eq!(rig.close_bo(c, fill[0]), 0);
    assert_eq!(rig.dev.memory().0, before, "nothing is reused while a job runs");
    assert_eq!(rig.create(c, PAGE as u32), Err(BLOCK));
    rig.finish(Unit::Bin);
    rig.finish(Unit::Render);
    assert_eq!(rig.dev.memory().0, before + (1 << 20));
    assert!(rig.create(c, PAGE as u32).is_ok());
}

#[test]
fn a_hung_job_is_reset_and_the_next_one_runs() {
    let mut rig = Rig::new();
    let a = rig.dev.open().unwrap();
    let b = rig.dev.open().unwrap();
    let cla = rig.create(a, 4096).unwrap();
    let clb = rig.create(b, 4096).unwrap();
    let out = rig.sync_create(a, false);
    let mut ja = Cl::new(cla, &[cla.0]);
    ja.out_sync = out;
    assert_eq!(rig.submit(a, &ja), 0);
    assert_eq!(rig.submit(b, &Cl::new(clb, &[clb.0])), 0);
    rig.now += WATCHDOG_NS - 1;
    rig.dev.service(rig.now);
    assert_eq!(rig.dev.hw.resets, 0);
    rig.now += 1;
    rig.dev.service(rig.now);
    assert_eq!(rig.dev.hw.resets, 1);
    assert_eq!(rig.dev.hw.setups, 2, "the MMU is set up again after a reset");
    assert_eq!(rig.dev.hw.table, Some(POOL + BUS_OFFSET));
    assert!(rig.dev.env.logs.iter().any(|l| l.contains("job 1 timed out in its Bin step") && l.contains("reset 1 of the GPU")));
    assert_eq!(rig.sync_wait(a, &[out], 0, 0).0, 0, "waiters are released");
    assert_eq!(rig.dev.hw.started.len(), 2);
    assert_eq!(rig.dev.hw.last(), Some(Unit::Bin));
    assert_eq!(rig.param(a, PARAM_GLOBAL_RESET_COUNTER), Ok(1));
    assert_eq!(rig.param(a, PARAM_CONTEXT_RESET_COUNTER), Ok(1));
    assert_eq!(rig.param(b, PARAM_CONTEXT_RESET_COUNTER), Ok(0));
    rig.finish(Unit::Bin);
    rig.finish(Unit::Render);
    assert_eq!(rig.dev.stats.failed, 1);
    assert_eq!(rig.dev.stats.finished, 2);
}

#[test]
fn every_step_has_its_own_deadline() {
    let mut rig = Rig::new();
    let c = rig.dev.open().unwrap();
    let cl = rig.create(c, 4096).unwrap();
    assert_eq!(rig.submit(c, &Cl::new(cl, &[cl.0])), 0);
    rig.now += WATCHDOG_NS - 10;
    rig.finish(Unit::Bin);
    rig.now += WATCHDOG_NS - 10;
    rig.dev.service(rig.now);
    assert_eq!(rig.dev.hw.resets, 0);
    rig.now += 10;
    rig.dev.service(rig.now);
    assert_eq!(rig.dev.hw.resets, 1);
    assert!(rig.dev.env.logs.iter().any(|l| l.contains("timed out in its Render step")));
}

#[test]
fn a_job_that_keeps_moving_is_given_more_time() {
    let mut rig = Rig::new();
    let c = rig.dev.open().unwrap();
    let cl = rig.create(c, 4096).unwrap();
    rig.dev.hw.progress = Some(1);
    assert_eq!(rig.submit(c, &Cl::new(cl, &[cl.0])), 0);
    for i in 2..6 {
        rig.now += WATCHDOG_NS;
        rig.dev.hw.progress = Some(i);
        rig.dev.service(rig.now);
        assert_eq!(rig.dev.hw.resets, 0, "the control list moved, so the watchdog waits again");
    }
    rig.now += WATCHDOG_NS;
    rig.dev.service(rig.now);
    assert_eq!(rig.dev.hw.resets, 1, "no movement in one watchdog period means a hang");
    assert!(rig.dev.env.logs.iter().any(|l| l.contains("job 1 timed out in its Bin step")));
    assert_eq!(rig.submit(c, &Cl::new(cl, &[cl.0])), 0);
    let mut n = 10;
    while rig.dev.hw.resets == 1 {
        rig.now += WATCHDOG_NS;
        n += 1;
        rig.dev.hw.progress = Some(n);
        rig.dev.service(rig.now);
    }
    assert!(n * WATCHDOG_NS >= STEP_LIMIT_NS, "a moving job still ends at the step limit");
    assert!(rig.dev.env.logs.iter().any(|l| l.contains("job 2 ran past its time limit")));
}

#[test]
fn a_hang_seen_in_an_interrupt_is_reset_outside_it() {
    let mut rig = Rig::new();
    let c = rig.dev.open().unwrap();
    let cl = rig.create(c, 4096).unwrap();
    assert_eq!(rig.submit(c, &Cl::new(cl, &[cl.0])), 0);
    assert_eq!(rig.submit(c, &Cl::new(cl, &[cl.0])), 0);
    rig.now += WATCHDOG_NS;
    rig.dev.interrupt(rig.now);
    assert_eq!(rig.dev.hw.resets, 0, "the reset talks to the firmware, so it never runs in an interrupt");
    assert_eq!(rig.dev.hw.quiesced, 1, "the GPU's interrupts are masked until then");
    rig.dev.hw.pending.done.push(Unit::Bin);
    rig.dev.interrupt(rig.now);
    assert_eq!(rig.dev.hw.started.len(), 1, "nothing else starts before the reset");
    assert_eq!(rig.wait_bo(c, cl.0, 0), ETIME);
    assert_eq!(rig.dev.hw.resets, 1);
    assert_eq!(rig.dev.hw.started.len(), 2);
    assert_eq!(rig.dev.stats.failed, 1);
}

#[test]
fn mmu_faults_are_logged_and_errors_fail_the_job() {
    let mut rig = Rig::new();
    let c = rig.dev.open().unwrap();
    let cl = rig.create(c, 4096).unwrap();
    assert_eq!(rig.submit(c, &Cl::new(cl, &[cl.0])), 0);
    for _ in 0..FAULTS_SHOWN + 2 {
        rig.dev.hw.pending.fault = Some("an access to an unmapped page at 0x123000 by the CLE".into());
        rig.dev.service(rig.now);
    }
    assert_eq!(rig.dev.hw.resets, 0, "a prefetch past a buffer reads the scratch page and the job goes on");
    assert_eq!(rig.dev.stats.faults, FAULTS_SHOWN + 2);
    assert_eq!(rig.dev.env.logs.iter().filter(|l| l.contains("MMU fault")).count(), FAULTS_SHOWN as usize);
    rig.finish(Unit::Bin);
    rig.dev.hw.pending.error = Some("CLE error".into());
    rig.dev.service(rig.now);
    assert_eq!(rig.dev.hw.resets, 1);
    assert_eq!(rig.wait_bo(c, cl.0, 0), 0);
    assert_eq!(rig.dev.stats.failed, 1);
}

#[test]
fn a_gpu_that_does_not_come_back_is_switched_off() {
    let mut rig = Rig::new();
    let c = rig.dev.open().unwrap();
    let cl = rig.create(c, 4096).unwrap();
    assert_eq!(rig.submit(c, &Cl::new(cl, &[cl.0])), 0);
    assert_eq!(rig.submit(c, &Cl::new(cl, &[cl.0])), 0);
    rig.dev.hw.fail_reset = true;
    rig.now += WATCHDOG_NS;
    rig.dev.service(rig.now);
    assert!(rig.dev.dead().is_some());
    assert_eq!(rig.dev.hw.quiesced, 1, "a dead GPU raises no more interrupts");
    assert!(rig.dev.env.logs.iter().any(|l| l.contains("the GPU is off") && l.contains("softpipe")));
    assert_eq!(rig.wait_bo(c, cl.0, 0), 0, "every job is released");
    assert_eq!(rig.dev.counts().1, 2);
    assert_eq!(rig.submit(c, &Cl::new(cl, &[cl.0])), EIO);
    assert_eq!(rig.create(c, 4096), Err(ENODEV));
    assert!(rig.dev.open().is_none(), "new apps fall back to softpipe");
    let started = rig.dev.hw.started.len();
    rig.dev.service(rig.now + 10 * SECOND);
    assert_eq!(rig.dev.hw.started.len(), started);
}

#[test]
fn a_tlb_that_will_not_flush_stops_the_gpu() {
    let mut rig = Rig::new();
    let c = rig.dev.open().unwrap();
    let (h, _) = rig.create(c, 4096).unwrap();
    rig.dev.hw.fail_flush = true;
    let free = rig.dev.memory().0;
    assert_eq!(rig.close_bo(c, h), 0);
    assert!(rig.dev.dead().is_some());
    assert_eq!(rig.dev.memory().0, free, "memory the GPU may still see is never reused");
}

#[test]
fn a_step_that_cannot_start_resets_the_gpu() {
    let mut rig = Rig::new();
    let c = rig.dev.open().unwrap();
    let cl = rig.create(c, 4096).unwrap();
    rig.dev.hw.fail_start = true;
    assert_eq!(rig.submit(c, &Cl::new(cl, &[cl.0])), 0);
    assert_eq!(rig.dev.hw.resets, 1);
    assert_eq!(rig.wait_bo(c, cl.0, 0), 0);
    rig.dev.hw.fail_start = false;
    assert_eq!(rig.submit(c, &Cl::new(cl, &[cl.0])), 0);
    assert_eq!(rig.dev.hw.last(), Some(Unit::Bin));
}

#[test]
fn tfu_and_compute_jobs() {
    let mut rig = Rig::new();
    let c = rig.dev.open().unwrap();
    let src = rig.create(c, 4096).unwrap();
    let dst = rig.create(c, 4096).unwrap();
    let out = rig.sync_create(c, false);
    let mut t = words(&[0x11, src.1, 0x22, 0, 0, dst.1, 0x33, 1, 2, 3, 4, dst.0, src.0, 0, 0, 0, out, 0]);
    t.extend(0u64.to_le_bytes());
    t.extend(words(&[0x44, 0]));
    assert_eq!(rig.io(c, 1, NR_SUBMIT_TFU, &t).0, 0);
    let regs = TfuRegs { icfg: 0x11, iia: src.1, iis: 0x22, ica: 0, iua: 0, ioa: dst.1, ios: 0x33, ioc: 0x44, coef: [1, 2, 3, 4] };
    assert_eq!(rig.dev.hw.started, vec![Step::Tfu(regs)]);
    assert_eq!(rig.wait_bo(c, src.0, 0), ETIME);
    rig.finish(Unit::Tfu);
    assert_eq!(rig.sync_wait(c, &[out], 0, 0).0, 0);
    let cfg = [2 << 16, 1 << 16, 1 << 16, 4, 5, src.1 | 1, dst.1];
    let d = csd(&cfg, &[src.0, dst.0], out, &mut rig.user);
    assert_eq!(rig.io(c, 1, NR_SUBMIT_CSD, &d).0, 0);
    assert_eq!(rig.dev.hw.last(), Some(Unit::Csd));
    assert_eq!(rig.dev.hw.started[1], Step::Csd(cfg));
    assert_eq!(rig.sync_wait(c, &[out], 0, 0).0, ETIME);
    rig.finish(Unit::Csd);
    assert_eq!(rig.dev.hw.last(), Some(Unit::Clean), "compute results are cleaned out of the caches first");
    assert_eq!(rig.sync_wait(c, &[out], 0, 0).0, 0);
}

fn csd(cfg: &[u32; 7], handles: &[u32], out: u32, user: &mut FakeUser) -> Vec<u8> {
    let mut d = words(cfg);
    d.extend(words(&[0, 0, 0, 0, 0]));
    d.extend(LIST.to_le_bytes());
    d.extend(words(&[handles.len() as u32, 0, out, 0]));
    d.extend(0u64.to_le_bytes());
    d.extend(words(&[0, 0]));
    user.put(LIST, &words(handles));
    d
}

#[test]
fn a_dispatch_with_no_workgroups_never_starts() {
    let mut rig = Rig::new();
    let c = rig.dev.open().unwrap();
    let code = rig.create(c, 4096).unwrap();
    let out = rig.sync_create(c, false);
    for zero in 0..3 {
        let mut cfg = [1 << 16, 1 << 16, 1 << 16, 0, 0, code.1, 0];
        cfg[zero] = 7;
        let d = csd(&cfg, &[code.0], out, &mut rig.user);
        assert_eq!(rig.io(c, 1, NR_SUBMIT_CSD, &d).0, 0);
        assert!(rig.dev.hw.started.is_empty(), "the hardware would read a count of 0 as 65536");
        assert_eq!(rig.sync_wait(c, &[out], 0, 0).0, 0, "it completes at once");
    }
}

#[test]
fn addresses_outside_the_job_are_refused_before_it_starts() {
    let mut rig = Rig::new();
    let c = rig.dev.open().unwrap();
    let cl = rig.create(c, 4096).unwrap();
    let tile = rig.create(c, 8192).unwrap();
    let other = rig.create(c, 4096).unwrap();
    let mut job = Cl::new(cl, &[cl.0, tile.0]);
    job.qma = tile.1;
    job.qms = 8192 + 4096;
    assert_eq!(rig.submit(c, &job), EINVAL, "tile memory runs past its buffer");
    job.qms = 8192;
    job.qts = other.1;
    assert_eq!(rig.submit(c, &job), EINVAL, "tile state in a buffer the job does not list");
    job.qts = tile.1 + 4096;
    assert_eq!(rig.submit(c, &job), 0);
    let cfg = [1 << 16, 1 << 16, 1 << 16, 0, 0, other.1 | 1, 0];
    let d = csd(&cfg, &[cl.0], 0, &mut rig.user);
    assert_eq!(rig.io(c, 1, NR_SUBMIT_CSD, &d).0, EINVAL, "shader code outside the job");
    let cfg = [1 << 16, 1 << 16, 1 << 16, 0, 0, cl.1 | 1, other.1];
    let d = csd(&cfg, &[cl.0], 0, &mut rig.user);
    assert_eq!(rig.io(c, 1, NR_SUBMIT_CSD, &d).0, EINVAL, "uniforms outside the job");
    assert_eq!(rig.dev.stats.rejected, 4);
    assert_eq!(rig.dev.hw.started.len(), 1);
}

#[test]
fn a_damaged_page_table_stops_the_gpu_before_a_job_starts() {
    let mut rig = Rig::new();
    let c = rig.dev.open().unwrap();
    let a = rig.create(c, 4096).unwrap();
    let b = rig.create(c, 3 * 4096).unwrap();
    let last = POOL + (b.1 as u64 + 2 * PAGE) / PAGE * PTE_BYTES;
    rig.dev.env.words.insert(last, 0);
    let mut job = Cl::new(a, &[a.0, b.0]);
    job.bcl = (a.1, a.1);
    assert_eq!(rig.submit(c, &job), 0);
    assert!(rig.dev.hw.started.is_empty());
    assert!(rig.dev.dead().is_some());
    assert!(rig.dev.env.logs.iter().any(|l| l.contains("page table") && l.contains(&format!("{:#x}", b.1 as u64 + 2 * PAGE))));
    assert_eq!(rig.wait_bo(c, a.0, 0), 0);
}

#[test]
fn memory_the_gpu_cannot_reach_is_refused() {
    let layout = Layout::new(POOL, POOL + POOL_SIZE, VA_END).unwrap();
    let mut hw = FakeHw::new();
    hw.reach = POOL + POOL_SIZE - PAGE + BUS_OFFSET;
    assert!(Device::new(hw, FakeEnv::default(), layout).is_err());
    let layout = Layout::new(POOL, POOL + POOL_SIZE, VA_END).unwrap();
    let mut hw = FakeHw::new();
    hw.reach = POOL + POOL_SIZE + BUS_OFFSET;
    assert!(Device::new(hw, FakeEnv::default(), layout).is_ok());
}

#[test]
fn units_the_hardware_lacks_are_refused() {
    let mut rig = Rig::new();
    rig.dev.hw.caps = Caps::default();
    let layout = Layout::new(POOL, POOL + POOL_SIZE, VA_END).unwrap();
    let mut hw = FakeHw::new();
    hw.caps = Caps { tfu: false, csd: true, clean: false };
    rig.dev = Device::new(hw, FakeEnv::default(), layout).unwrap();
    let c = rig.dev.open().unwrap();
    assert_eq!(rig.param(c, PARAM_SUPPORTS_TFU), Ok(0));
    assert_eq!(rig.param(c, PARAM_SUPPORTS_CSD), Ok(0), "compute needs cache cleaning");
    assert_eq!(rig.param(c, PARAM_SUPPORTS_CACHE_FLUSH), Ok(0));
    let cl = rig.create(c, 4096).unwrap();
    assert_eq!(rig.io(c, 1, NR_SUBMIT_TFU, &vec![0u8; 88]).0, EINVAL);
    assert_eq!(rig.io(c, 1, NR_SUBMIT_CSD, &vec![0u8; 88]).0, EINVAL);
    let mut job = Cl::new(cl, &[cl.0]);
    job.flags = SUBMIT_CL_FLUSH_CACHE;
    assert_eq!(rig.submit(c, &job), EINVAL);
}

#[test]
fn sync_objects_signal_wait_and_move_between_files() {
    let mut rig = Rig::new();
    let c = rig.dev.open().unwrap();
    let on = rig.sync_create(c, true);
    let off = rig.sync_create(c, false);
    assert_eq!(rig.sync_wait(c, &[on], 0, 0).0, 0);
    assert_eq!(rig.sync_wait(c, &[on, off], 0, SYNC_WAIT_ALL).0, EINVAL);
    assert_eq!(rig.sync_wait(c, &[off, on], 0, SYNC_WAIT_FOR_SUBMIT), (0, 1));
    assert_eq!(rig.sync_wait(c, &[on, off], 0, SYNC_WAIT_ALL | SYNC_WAIT_FOR_SUBMIT).0, ETIME);
    let deadline = (rig.now + SECOND) as i64;
    assert_eq!(rig.sync_wait(c, &[off], deadline, SYNC_WAIT_FOR_SUBMIT).0, BLOCK);
    rig.now += SECOND;
    assert_eq!(rig.sync_wait(c, &[off], deadline, SYNC_WAIT_FOR_SUBMIT).0, ETIME);
    rig.user.put(LIST, &words(&[off]));
    let mut signal = LIST.to_le_bytes().to_vec();
    signal.extend(words(&[1, 0]));
    assert_eq!(rig.io(c, 3, NR_SYNCOBJ_SIGNAL, &signal).0, 0);
    assert_eq!(rig.sync_wait(c, &[on, off], 0, SYNC_WAIT_ALL).0, 0);
    let mut reset = LIST.to_le_bytes().to_vec();
    reset.extend(words(&[1, 0]));
    rig.user.put(LIST, &words(&[on]));
    assert_eq!(rig.io(c, 3, NR_SYNCOBJ_RESET, &reset).0, 0);
    assert_eq!(rig.sync_wait(c, &[on], 0, 0).0, EINVAL);

    let cl = rig.create(c, 4096).unwrap();
    let out = rig.sync_create(c, false);
    let mut job = Cl::new(cl, &[cl.0]);
    job.out_sync = out;
    assert_eq!(rig.submit(c, &job), 0);
    let (r, fence) = rig.fence(c, out, None);
    assert_eq!((r, fence), (0, 1));
    let other = rig.dev.open().unwrap();
    let imported = rig.sync_create(other, false);
    assert_eq!(rig.fence(other, imported, Some(fence)).0, 0);
    assert_eq!(rig.sync_wait(other, &[imported], 0, 0).0, ETIME);
    assert_eq!(rig.fence(other, imported, Some(fence + 1)).0, EINVAL, "only fences that exist can be imported");
    let mut t = words(&[out, on]);
    t.extend([0u8; 24]);
    assert_eq!(rig.io(c, 3, NR_SYNCOBJ_TRANSFER, &t).0, 0);
    rig.finish(Unit::Bin);
    rig.finish(Unit::Render);
    assert_eq!(rig.sync_wait(other, &[imported], 0, 0).0, 0);
    assert_eq!(rig.sync_wait(c, &[on], 0, 0).0, 0);
    assert_eq!(rig.fence(c, out, None), (0, 0));
    assert_eq!(rig.io(c, 3, NR_SYNCOBJ_DESTROY, &words(&[out, 0])).0, 0);
    assert_eq!(rig.io(c, 3, NR_SYNCOBJ_DESTROY, &words(&[out, 0])).0, EINVAL);
    assert_eq!(rig.fence(c, out, None).0, EINVAL);
    assert_eq!(rig.fence(other, off, None).0, EINVAL, "sync objects belong to one file");
}

#[test]
fn bad_ioctls_are_refused() {
    let mut rig = Rig::new();
    let c = rig.dev.open().unwrap();
    assert_eq!(rig.raw(c, 3 << 30 | 16 << 16 | 0x65 << 8 | NR_GET_PARAM, ARG), ENOTTY);
    assert_eq!(rig.raw(c, req(3, NR_GET_PARAM, 24), ARG), EINVAL);
    assert_eq!(rig.raw(c, req(1, NR_GET_PARAM, 16), ARG), EINVAL);
    assert_eq!(rig.raw(c, req(3, 0x30, 16), ARG), EINVAL);
    assert_eq!(rig.raw(c, req(3, NR_GET_PARAM, 16), 0x10), EFAULT);
    assert_eq!(rig.raw(c, req(3, NR_GET_PARAM, 16), USER_BASE + USER_SIZE as u64 - 8), EFAULT);
    assert_eq!(rig.io(c, 3, NR_GET_CAP, &[0u8; 16]).0, EINVAL);
    assert_eq!(rig.create(c, 0), Err(EINVAL));
    assert_eq!(rig.create(c, MAX_BO_SIZE as u32 + 1), Err(EINVAL));
    assert_eq!(rig.io(c, 3, NR_CREATE_BO, &words(&[4096, 1, 0, 0])).0, EINVAL);
    let cl = rig.create(c, 4096).unwrap();
    assert_eq!(rig.io(c, 3, NR_MMAP_BO, &words(&[cl.0, 1, 0, 0])).0, EINVAL);
    assert_eq!(rig.wait_bo(c, cl.0, 0), 0);
    let ok = Cl::new(cl, &[cl.0]);
    let mut bad: Vec<Cl> = Vec::new();
    for f in 0..9 {
        let mut j = Cl::new(cl, &[cl.0]);
        match f {
            0 => j.handles = vec![cl.0, 99],
            1 => j.rcl = (cl.1 + 256, cl.1 + 128),
            2 => j.rcl = (cl.1 + 4000, cl.1 + 4100),
            3 => j.bcl = (cl.1 - PAGE as u32, cl.1),
            4 => j.flags = 2,
            5 => j.perfmon = 1,
            6 => j.ext = LIST,
            7 => j.out_sync = 42,
            _ => j.handles.clear(),
        }
        bad.push(j);
    }
    for (i, j) in bad.iter().enumerate() {
        assert_eq!(rig.submit(c, j), EINVAL, "bad job {i}");
    }
    assert_eq!(rig.dev.stats.rejected, 4);
    assert!(rig.dev.env.logs.iter().any(|l| l.contains("outside the job's buffers")));
    let mut many = Cl::new(cl, &[cl.0]);
    many.handles = vec![cl.0; MAX_BOS as usize + 1];
    let mut b = many.bytes();
    put_u32(&mut b, 48, MAX_BOS + 1);
    assert_eq!(rig.io(c, 3, NR_SUBMIT_CL, &b).0, EINVAL);
    put_u32(&mut b, 48, 3);
    put_u64(&mut b, 40, 0x20);
    assert_eq!(rig.io(c, 3, NR_SUBMIT_CL, &b).0, EFAULT);
    assert_eq!(rig.dev.counts().0, 0, "nothing was queued");
    assert!(rig.dev.hw.started.is_empty());
    assert_eq!(rig.close_bo(c, cl.0), 0);
    assert_eq!(rig.dev.counts().2, 0, "refused jobs hold no buffers");
    let cl = rig.create(c, 4096).unwrap();
    assert_eq!(rig.submit(c, &Cl::new(cl, &[cl.0])), 0);
    drop(ok);
    let mut tfu = vec![0u8; 88];
    assert_eq!(rig.io(c, 1, NR_SUBMIT_TFU, &tfu).0, EINVAL);
    put_u32(&mut tfu, 44, cl.0);
    put_u32(&mut tfu, 68, 1);
    assert_eq!(rig.io(c, 1, NR_SUBMIT_TFU, &tfu).0, EINVAL);
    put_u32(&mut tfu, 68, 0);
    put_u32(&mut tfu, 48, 77);
    assert_eq!(rig.io(c, 1, NR_SUBMIT_TFU, &tfu).0, EINVAL);
    let mut csd = vec![0u8; 88];
    put_u32(&mut csd, 80, 1);
    assert_eq!(rig.io(c, 1, NR_SUBMIT_CSD, &csd).0, EINVAL);
    assert_eq!(rig.io(c, 3, NR_SYNCOBJ_CREATE, &words(&[0, 2])).0, EINVAL);
    let mut w = LIST.to_le_bytes().to_vec();
    w.extend(0i64.to_le_bytes());
    w.extend(words(&[0, 0, 0, 0]));
    w.extend(0u64.to_le_bytes());
    assert_eq!(rig.io(c, 3, NR_SYNCOBJ_WAIT, &w).0, EINVAL);
    put_u32(&mut w, 16, MAX_SYNCS + 1);
    assert_eq!(rig.io(c, 3, NR_SYNCOBJ_WAIT, &w).0, EINVAL);
    put_u32(&mut w, 16, 1);
    put_u32(&mut w, 20, 1 << 7);
    assert_eq!(rig.io(c, 3, NR_SYNCOBJ_WAIT, &w).0, EINVAL);
    assert_eq!(rig.dev.counts().0, 1);
}

#[test]
fn closing_a_file_releases_everything() {
    let mut rig = Rig::new();
    let free = rig.dev.memory().0;
    let c = rig.dev.open().unwrap();
    let cl = rig.create(c, 4096).unwrap();
    for _ in 0..4 {
        rig.create(c, 64 << 10).unwrap();
    }
    assert_eq!(rig.submit(c, &Cl::new(cl, &[cl.0])), 0);
    rig.dev.close(c);
    assert_eq!(rig.dev.counts().2, 1, "the running job still holds its command list");
    rig.finish(Unit::Bin);
    rig.finish(Unit::Render);
    assert_eq!(rig.dev.counts().2, 0);
    assert_eq!(rig.dev.memory().0, free);
    assert_eq!(rig.io(c, 3, NR_GET_PARAM, &words(&[0, 0, 0, 0])).0, ENODEV);
}
