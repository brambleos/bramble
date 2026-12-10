use crate::bus::*;
use crate::drm::{self, *};
use crate::fake::{FakeEnv, FakeUser, BUS_OFFSET, POOL, POOL_SIZE, USER_BASE, VA_END};
use crate::heap::PAGE;
use crate::hw::*;

const ARG: u64 = USER_BASE;
const LIST: u64 = USER_BASE + 0x1000;

type Real = Device<Gpu<FakeBus>, FakeEnv>;

fn gpu(soc: Soc) -> Gpu<FakeBus> {
    let g = Gpu::start(FakeBus::new(soc), soc).unwrap();
    assert!(g.bus.bad.is_empty(), "{:?}", g.bus.bad);
    g
}

fn device(soc: Soc) -> Real {
    let layout = Layout::new(POOL, POOL + POOL_SIZE, VA_END).unwrap();
    Device::new(gpu(soc), FakeEnv::default(), layout).unwrap()
}

fn words(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn io(dev: &mut Real, user: &mut FakeUser, client: u32, dir: u64, nr: u64, arg: &[u8], now: u64) -> (i64, Vec<u8>) {
    user.put(ARG, arg);
    let request = dir << 30 | (arg.len() as u64) << 16 | DRM_TYPE << 8 | nr;
    let mut retry = None;
    let r = match drm::parse(request, ARG, user) {
        Err(e) => e,
        Ok(mut call) => {
            let r = dev.call(client, &mut call, now, &mut retry);
            drm::finish(&call, ARG, r, user)
        }
    };
    (r, user.get(ARG, arg.len()))
}

fn create(dev: &mut Real, user: &mut FakeUser, client: u32, size: u32) -> (u32, u32) {
    let (r, b) = io(dev, user, client, 3, NR_CREATE_BO, &words(&[size, 0, 0, 0]), 0);
    assert_eq!(r, 0);
    (get_u32(&b, 8), get_u32(&b, 12))
}

fn submit(dev: &mut Real, user: &mut FakeUser, client: u32, bo: (u32, u32), now: u64) -> i64 {
    user.put(LIST, &words(&[bo.0]));
    let mut b = words(&[bo.1, bo.1 + 64, bo.1 + 128, bo.1 + 256, 0, 0, 0, 0, 0, 0]);
    b.extend(LIST.to_le_bytes());
    b.extend(words(&[1, 0, 0, 0]));
    b.extend(0u64.to_le_bytes());
    io(dev, user, client, 3, NR_SUBMIT_CL, &b, now).0
}

fn wait_bo(dev: &mut Real, user: &mut FakeUser, client: u32, handle: u32, now: u64) -> i64 {
    let mut b = words(&[handle, 0]);
    b.extend(0u64.to_le_bytes());
    io(dev, user, client, 3, NR_WAIT_BO, &b, now).0
}

#[test]
fn pi4_power_up_follows_the_firmware_owned_island_steps() {
    let g = gpu(Soc::Bcm2711);
    let power: Vec<Op> = g.bus.ops.iter().filter(|op| !matches!(op, Op::Write(b, ..) if b.in_gpu())).cloned().collect();
    let pm = PASSWORD | ISLAND_ON | MRDONE | 1 << 3;
    assert_eq!(
        power,
        vec![
            Op::Clock(true),
            Op::Clock(false),
            Op::Write(Block::Pm, PM_GRAFX, pm | V3DRSTN),
            Op::Clock(true),
            Op::Write(Block::Asb, ASB_M_CTRL, PASSWORD | ACK),
            Op::Write(Block::Asb, ASB_S_CTRL, PASSWORD | ACK),
        ]
    );
    assert!(g.up());
    assert_eq!(g.ident().version(), (4, 2));
    assert_eq!(g.ident().qpus(), 8);
    assert_eq!(g.ident().hub, [0, 0x000E_1124, 0x100, 0xE00]);
    assert_eq!((g.reach(), g.va_bits()), (1 << 36, 32));
    assert!(g.bus.lines.is_empty());
}

#[test]
fn pi5_power_up_never_drives_the_island() {
    let g = gpu(Soc::Bcm2712);
    assert!(g.bus.wrote(Block::Pm, PM_GRAFX).is_empty(), "the GRAFX island belongs to the firmware");
    assert_eq!(g.bus.wrote(Block::Pm, PM_GRAFX_2712), vec![PASSWORD | V3DRSTN]);
    assert_eq!(g.bus.wrote(Block::Sms, SMS_TEE_CS), vec![SMS_CLEAR_POWER_OFF]);
    assert_eq!(g.bus.wrote(Block::Sms, SMS_REE_CS), vec![SMS_RESET]);
    let clock = g.bus.ops.iter().position(|op| *op == Op::Clock(true)).unwrap();
    let reset = g.bus.ops.iter().position(|op| matches!(op, Op::Write(Block::Pm, ..))).unwrap();
    assert!(clock < reset, "the clock runs while the reset is held");
    assert_eq!(g.ident().version(), (7, 1));
    assert_eq!(g.ident().qpus(), 16);
    assert!(g.warning.is_none());
}

#[test]
fn an_island_the_firmware_left_off_is_only_looked_at() {
    for soc in [Soc::Bcm2711, Soc::Bcm2712] {
        for island in [0, POWUP, POWUP | POWOK, ISLAND_ON & !ISFUNC] {
            let mut bus = FakeBus::new(soc);
            bus.set(Block::Pm, PM_GRAFX, island);
            let Err(r) = Gpu::start(bus, soc) else { panic!("{soc:?} started with PM_GRAFX {island:#x}") };
            assert_eq!(r, Refused("the firmware has not powered the GRAFX island", island));
        }
    }
}

#[test]
fn a_refused_start_touches_nothing_inside_the_gpu() {
    for soc in [Soc::Bcm2711, Soc::Bcm2712] {
        let mut bus = FakeBus::new(soc);
        bus.set(Block::Pm, PM_GRAFX, 0);
        let (_, bus) = refused(bus, soc);
        assert!(bus.ops.is_empty(), "{:?}", bus.ops);
        assert_eq!(bus.reads, 1, "only PM_GRAFX is read");
    }
}

fn refused(bus: FakeBus, soc: Soc) -> (Refused, FakeBus) {
    let shared = std::rc::Rc::new(std::cell::RefCell::new(None));
    let r = Gpu::start(Spy(bus, shared.clone()), soc).err().unwrap();
    let bus = shared.borrow_mut().take().unwrap();
    (r, bus)
}

struct Spy(FakeBus, std::rc::Rc<std::cell::RefCell<Option<FakeBus>>>);

impl Drop for Spy {
    fn drop(&mut self) {
        let soc = self.0.soc;
        *self.1.borrow_mut() = Some(std::mem::replace(&mut self.0, FakeBus::new(soc)));
    }
}

impl Bus for Spy {
    fn read(&mut self, block: Block, offset: u32) -> u32 {
        self.0.read(block, offset)
    }
    fn write(&mut self, block: Block, offset: u32, value: u32) {
        self.0.write(block, offset, value)
    }
    fn now_ns(&mut self) -> u64 {
        self.0.now_ns()
    }
    fn clock(&mut self, on: bool) -> bool {
        self.0.clock(on)
    }
    fn barrier(&mut self) {
        self.0.barrier()
    }
    fn log(&mut self, line: &str) {
        self.0.log(line)
    }
}

fn halted(bus: &FakeBus) {
    assert!(!bus.clock_on, "the clock is off again");
    assert_eq!(bus.reg(Block::Pm, bus.soc.reset_reg()) & V3DRSTN, 0, "the V3D is held in reset again");
    assert!(bus.bad.is_empty(), "{:?}", bus.bad);
    assert_eq!(bus.reg(Block::Pm, PM_GRAFX) & ISLAND_ON, ISLAND_ON, "the island is left as the firmware set it");
}

#[test]
fn the_wrong_gpu_is_refused_and_held_in_reset() {
    let mut bus = FakeBus::new(Soc::Bcm2711);
    bus.set(Block::Hub, HUB_IDENT1, 0x0008_1117);
    let (r, bus) = refused(bus, Soc::Bcm2711);
    assert_eq!(r, Refused("the GPU is not the V3D this board should have", 0x0008_1117));
    halted(&bus);
    assert_eq!(bus.reg(Block::Asb, ASB_M_CTRL) & ACK, ACK, "the bridge is closed again");
    let mut bus = FakeBus::new(Soc::Bcm2712);
    bus.set(Block::Core, CORE_IDENT0, 0x0744_0000);
    let (r, bus) = refused(bus, Soc::Bcm2712);
    assert_eq!(r.0, "core 0 of the V3D did not answer");
    halted(&bus);
    let mut bus = FakeBus::new(Soc::Bcm2712);
    bus.set(Block::Hub, HUB_IDENT2, 0);
    assert_eq!(refused(bus, Soc::Bcm2712).0.0, "the V3D reports no MMU");
}

#[test]
fn a_bridge_that_will_not_open_is_given_up_within_its_timeout() {
    for (reg, why) in [(ASB_M_CTRL, "the V3D bridge master did not open"), (ASB_S_CTRL, "the V3D bridge slave did not open")] {
        let mut bus = FakeBus::new(Soc::Bcm2711);
        bus.stuck.push((Block::Asb, reg));
        let (r, bus) = refused(bus, Soc::Bcm2711);
        assert_eq!(r.0, why);
        halted(&bus);
        assert!(bus.now < 3 * ASB_POLL_NS, "each bridge poll gives up after 100 us");
    }
    let mut bus = FakeBus::new(Soc::Bcm2711);
    bus.set(Block::Asb, ASB_BRDG_ID, 0);
    let (r, bus) = refused(bus, Soc::Bcm2711);
    assert_eq!(r, Refused("the V3D bridge did not answer", 0));
    assert!(bus.ops.is_empty());
}

#[test]
fn a_state_manager_that_will_not_power_up_is_given_up() {
    let mut bus = FakeBus::new(Soc::Bcm2712);
    bus.stuck.push((Block::Sms, SMS_TEE_CS));
    let (r, bus) = refused(bus, Soc::Bcm2712);
    assert_eq!(r, Refused("the V3D state manager did not power it up", SMS_OFF));
    halted(&bus);
    assert!(bus.now <= SLOW_POLL_NS + 1_000_000);
    let mut bus = FakeBus::new(Soc::Bcm2712);
    bus.stuck.push((Block::Sms, SMS_REE_CS));
    let g = Gpu::start(bus, Soc::Bcm2712).unwrap();
    assert!(g.warning.is_some(), "a slow state-manager reset is reported and the start goes on");
}

#[test]
fn a_firmware_that_will_not_start_the_clock_stops_the_start() {
    for soc in [Soc::Bcm2711, Soc::Bcm2712] {
        let mut bus = FakeBus::new(soc);
        bus.clock_works = false;
        let (r, bus) = refused(bus, soc);
        assert_eq!(r.0, "the firmware did not start the V3D clock");
        halted(&bus);
        assert!(!bus.ops.iter().any(|op| matches!(op, Op::Write(b, ..) if b.in_gpu())));
    }
}

#[test]
fn polls_end_even_when_time_stands_still() {
    let mut g = gpu(Soc::Bcm2711);
    g.bus.tick = 0;
    g.bus.stuck.push((Block::Hub, MMUC_CONTROL));
    let reads = g.bus.reads;
    assert_eq!(g.flush_tlb(), Err("the MMU cache did not flush"));
    assert!(g.bus.reads - reads <= POLL_READS as u64 + 4);
}

#[test]
fn the_mmu_is_pointed_at_the_table_and_flushed() {
    for soc in [Soc::Bcm2711, Soc::Bcm2712] {
        let d = device(soc);
        let bus = &d.hw.bus;
        let table = POOL + BUS_OFFSET;
        let scratch = table + VA_END / PAGE * 4;
        assert_eq!(bus.wrote(Block::Hub, MMU_PT_PA_BASE), vec![(table >> 12) as u32]);
        assert_eq!(bus.wrote(Block::Hub, MMU_CTL)[0], 0x060D_0C01);
        assert_eq!(bus.wrote(Block::Hub, MMU_CTL)[1] & TLB_CLEAR, TLB_CLEAR);
        assert_eq!(bus.wrote(Block::Hub, MMU_ILLEGAL_ADDR), vec![0x8000_0000 | (scratch >> 12) as u32]);
        assert_eq!(bus.wrote(Block::Hub, MMUC_CONTROL), vec![MMUC_ENABLE, MMUC_ENABLE | MMUC_FLUSH]);
        assert_eq!(bus.wrote(Block::Core, L2TFLSTA), vec![0]);
        assert_eq!(bus.wrote(Block::Core, L2TFLEND), vec![u32::MAX]);
        let (core, hub) = match soc {
            Soc::Bcm2711 => (0xA7, 0x3A),
            Soc::Bcm2712 => (0x47, 0x7A),
        };
        assert_eq!(bus.wrote(Block::Core, INT_MSK_CLR), vec![core]);
        assert_eq!(bus.wrote(Block::Hub, INT_MSK_CLR), vec![hub]);
        assert_eq!(bus.reg(Block::Core, INT_MSK_STS), !core);
        assert_eq!(bus.reg(Block::Hub, INT_MSK_STS), !hub);
        assert!(bus.bad.is_empty());
        let barrier = bus.ops.iter().rposition(|op| *op == Op::Barrier).unwrap();
        let flush = bus.ops.iter().rposition(|op| *op == Op::Write(Block::Hub, MMUC_CONTROL, 3)).unwrap();
        assert!(barrier < flush, "table writes reach memory before the flush");
    }
}

#[test]
fn page_table_entries_hold_the_page_number_and_access_bits() {
    let g = gpu(Soc::Bcm2712);
    assert_eq!(g.pte(0x1234_5000), 0x3001_2345);
    assert_eq!(g.pte_none(), 0);
    assert_eq!(g.reach(), 1 << 36);
    let mut bus = FakeBus::new(Soc::Bcm2711);
    bus.set(Block::Hub, MMU_DEBUG_INFO, 0x0000_0021);
    let mut g = Gpu::start(bus, Soc::Bcm2711).unwrap();
    assert_eq!(g.reach(), 1 << 30);
    assert_eq!(g.setup(1 << 30, 0x1000), Err("its page table lies outside what the GPU can reach"));
    assert_eq!(g.setup(0x2000_0800, 0x1000), Err("its page table lies outside what the GPU can reach"));
    let layout = Layout::new(POOL, POOL + POOL_SIZE, VA_END).unwrap();
    assert!(Device::new(g, FakeEnv::default(), layout).is_err(), "buffers above the GPU's reach are refused");
}

#[test]
fn bin_and_render_jobs_start_after_the_caches_are_invalidated() {
    for soc in [Soc::Bcm2711, Soc::Bcm2712] {
        let mut g = gpu(soc);
        g.bus.clear();
        assert_eq!(g.start(&Step::Bin { start: 0x10000, end: 0x10040, qma: 0x20000, qms: 0x3000, qts: 0x30000 }), Ok(false));
        let c = |r, v| Op::Write(Block::Core, r, v);
        assert_eq!(
            g.bus.ops,
            vec![
                c(PTB_BPOS, 0),
                c(L2TCACTL, L2TFLS),
                c(SLCACTL, 0x0F0F_0F0F),
                c(CT0QMA, 0x20000),
                c(CT0QMS, 0x3000),
                c(CT0QTS, 0x30002),
                c(CT0QBA, 0x10000),
                Op::Barrier,
                c(CT0QEA, 0x10040),
            ]
        );
        g.bus.clear();
        assert_eq!(g.start(&Step::Bin { start: 0x10000, end: 0x10040, qma: 0, qms: 0, qts: 0 }), Ok(false));
        assert!(g.bus.wrote(Block::Core, CT0QMA).is_empty() && g.bus.wrote(Block::Core, CT0QTS).is_empty());
        g.bus.clear();
        assert_eq!(g.start(&Step::Render { start: 0x10080, end: 0x10100 }), Ok(false));
        assert_eq!(g.bus.ops, vec![c(L2TCACTL, L2TFLS), c(SLCACTL, 0x0F0F_0F0F), c(CT1QBA, 0x10080), Op::Barrier, c(CT1QEA, 0x10100)]);
    }
}

#[test]
fn a_busy_l2t_holds_back_the_next_operation_on_4_2() {
    let mut g = gpu(Soc::Bcm2711);
    g.bus.set(Block::Core, L2TCACTL, L2TFLS);
    g.bus.stuck.push((Block::Core, L2TCACTL));
    g.bus.clear();
    assert_eq!(g.start(&Step::Render { start: 0x10080, end: 0x10100 }), Err("the L2T cache stayed busy"));
    assert!(g.bus.ops.is_empty(), "nothing is written while an earlier L2T operation runs");
    let mut g = gpu(Soc::Bcm2712);
    g.bus.set(Block::Core, L2TCACTL, L2TFLS);
    g.bus.clear();
    assert_eq!(g.start(&Step::Render { start: 0x10080, end: 0x10100 }), Ok(false), "7.1 has no such erratum");
}

#[test]
fn tfu_registers_follow_each_version() {
    let r = TfuRegs { icfg: 0x100, iia: 1, iis: 2, ica: 3, iua: 4, ioa: 5, ios: 6, ioc: 7, coef: [8, 9, 10, 11] };
    let mut g = gpu(Soc::Bcm2711);
    g.bus.clear();
    assert_eq!(g.start(&Step::Tfu(r)), Ok(false));
    let h = |o, v| Op::Write(Block::Hub, o, v);
    assert_eq!(g.bus.ops, vec![h(0x40C, 1), h(0x414, 2), h(0x410, 3), h(0x418, 4), h(0x41C, 5), h(0x420, 6), h(0x424, 8), Op::Barrier, h(0x408, 0x101)]);
    g.bus.clear();
    let mut own = r;
    own.coef[0] |= TFU_USECOEF;
    g.start(&Step::Tfu(own)).unwrap();
    assert_eq!(g.bus.writes(Block::Hub)[7..10], [(0x428, 9), (0x42C, 10), (0x430, 11)]);
    let mut g = gpu(Soc::Bcm2712);
    g.bus.clear();
    g.start(&Step::Tfu(r)).unwrap();
    assert_eq!(
        g.bus.ops,
        vec![
            h(0x70C, 1),
            h(0x714, 2),
            h(0x710, 3),
            h(0x718, 4),
            h(0x720, 5),
            h(0x71C, 7),
            h(0x724, 6),
            h(0x728, 8),
            h(0x72C, 9),
            h(0x730, 10),
            h(0x734, 11),
            Op::Barrier,
            h(0x708, 0x101),
        ]
    );
}

#[test]
fn compute_dispatches_follow_each_version() {
    let cfg = [2 << 16, 1 << 16, 1 << 16, 3, 4, 0x50001, 0x60000];
    let mut g = gpu(Soc::Bcm2711);
    g.bus.clear();
    assert_eq!(g.start(&Step::Csd(cfg)), Ok(false));
    let w = g.bus.writes(Block::Core);
    assert_eq!(w[2..], [(0x908, 1 << 16), (0x90C, 1 << 16), (0x910, 3), (0x914, 4), (0x918, 0x50001), (0x91C, 0x60000), (0x904, 2 << 16)]);
    let mut g = gpu(Soc::Bcm2712);
    g.bus.clear();
    g.start(&Step::Csd(cfg)).unwrap();
    let w = g.bus.writes(Block::Core);
    assert_eq!(w[2..], [(0x934, 1 << 16), (0x938, 1 << 16), (0x93C, 3), (0x940, 4), (0x944, 0x50001), (0x948, 0x60000), (0x94C, 0), (0x930, 2 << 16)]);
    for zero in 0..3 {
        let mut c = cfg;
        c[zero] = 0xFFFF;
        g.bus.clear();
        assert_eq!(g.start(&Step::Csd(c)), Ok(true));
        assert!(g.bus.ops.is_empty(), "a zero workgroup count is never started");
    }
}

#[test]
fn a_clean_drains_the_write_combiner_then_cleans_the_l2t() {
    for soc in [Soc::Bcm2711, Soc::Bcm2712] {
        let mut g = gpu(soc);
        g.bus.clear();
        assert_eq!(g.start(&Step::Clean), Ok(true));
        assert_eq!(g.bus.wrote(Block::Core, L2TCACTL), vec![TMUWCF, 0x5]);
        let mut g = gpu(soc);
        g.bus.stuck.push((Block::Core, L2TCACTL));
        assert!(g.start(&Step::Clean).is_err());
    }
}

#[test]
fn interrupts_name_the_unit_that_finished() {
    let mut g = gpu(Soc::Bcm2711);
    g.bus.set(Block::Core, INT_STS, FLDONE | OUTOMEM | 1 << 7);
    g.bus.set(Block::Hub, INT_STS, TFUC);
    let ev = g.events();
    assert_eq!(ev.done, vec![Unit::Bin, Unit::Csd, Unit::Tfu]);
    assert!(ev.out_of_memory && ev.fault.is_none());
    assert_eq!((g.bus.reg(Block::Core, INT_STS), g.bus.reg(Block::Hub, INT_STS)), (0, 0), "every seen bit is acknowledged");
    let mut g = gpu(Soc::Bcm2712);
    g.bus.set(Block::Core, INT_STS, FRDONE | 1 << 6 | 1 << 7);
    assert_eq!(g.events().done, vec![Unit::Render, Unit::Csd]);
    g.bus.set(Block::Core, INT_STS, 1 << 7);
    assert!(g.events().done.is_empty(), "bit 7 is not compute on 7.1");
}

#[test]
fn mmu_faults_are_decoded_and_their_status_cleared() {
    let mut g = gpu(Soc::Bcm2711);
    g.bus.set(Block::Hub, INT_STS, MMU_PTI);
    g.bus.set(Block::Hub, MMU_VIO_ID, 0x81);
    g.bus.set(Block::Hub, MMU_VIO_ADDR, 0x0012_3400);
    g.bus.set(Block::Hub, MMU_CTL, MMU_SETUP | 1 << 20);
    g.bus.clear();
    let ev = g.events();
    assert_eq!(ev.fault.as_deref(), Some("an access to an unmapped page at 0x123400 by the CLE (AXI ID 0x81)"));
    assert_eq!(g.bus.wrote(Block::Hub, MMU_CTL), vec![MMU_SETUP | 1 << 20], "the sticky status is written back");
    let mut bus = FakeBus::new(Soc::Bcm2712);
    bus.set(Block::Hub, MMU_DEBUG_INFO, 0x0000_0661);
    let mut g = Gpu::start(bus, Soc::Bcm2712).unwrap();
    g.bus.set(Block::Hub, INT_STS, MMU_WRV);
    g.bus.set(Block::Hub, MMU_VIO_ID, 0x3A);
    g.bus.set(Block::Hub, MMU_VIO_ADDR, 0x0100_0000);
    assert_eq!(g.events().fault.as_deref(), Some("a write to a read-only page at 0x10000000 by the CSD (AXI ID 0x3a)"));
    g.bus.set(Block::Hub, INT_STS, HUB_GMPV);
    g.bus.set(Block::Hub, 0x608, 0xABC000);
    assert_eq!(g.events().fault.as_deref(), Some("a GMP violation at 0xabc000"));
}

#[test]
fn binner_memory_is_handed_over_address_first() {
    let mut g = gpu(Soc::Bcm2712);
    g.bus.clear();
    g.give_memory(0x40000, 0x40000);
    assert_eq!(g.bus.ops, vec![Op::Write(Block::Core, PTB_BPOA, 0x40000), Op::Write(Block::Core, PTB_BPOS, 0x40000)]);
    g.bus.clear();
    g.refuse_memory();
    assert!(g.bus.ops.is_empty());
}

#[test]
fn progress_comes_from_the_control_list_and_dispatch_counters() {
    let mut g = gpu(Soc::Bcm2711);
    g.bus.set(Block::Core, CT0CA, 0x100);
    g.bus.set(Block::Core, CT0RA, 0x200);
    g.bus.set(Block::Core, CT1CA, 0x300);
    g.bus.set(Block::Core, 0x930, 17);
    assert_eq!(g.progress(Unit::Bin), Some(0x200_0000_0100));
    assert_eq!(g.progress(Unit::Render), Some(0x300));
    assert_eq!(g.progress(Unit::Csd), Some(17));
    assert_eq!(g.progress(Unit::Tfu), None, "a TFU job has no progress to watch");
}

#[test]
fn a_hung_job_resets_the_gpu_through_its_power_steps() {
    for soc in [Soc::Bcm2711, Soc::Bcm2712] {
        let mut d = device(soc);
        let mut user = FakeUser::new();
        let c = d.open().unwrap();
        let bo = create(&mut d, &mut user, c, 4096);
        assert_eq!(submit(&mut d, &mut user, c, bo, 0), 0);
        assert_eq!(d.hw.bus.wrote(Block::Core, CT0QEA), vec![bo.1 + 64]);
        d.hw.bus.set(Block::Core, ERR_STAT, 0x20);
        d.hw.bus.clear();
        d.service(WATCHDOG_NS);
        let bus = &d.hw.bus;
        assert!(bus.lines.iter().any(|l| l.contains("ERR_STAT 0x20")));
        assert_eq!(bus.ops[0], Op::Write(Block::Core, INT_MSK_SET, u32::MAX), "interrupts are masked first");
        let off = bus.ops.iter().position(|op| *op == Op::Clock(false)).unwrap();
        let on = bus.ops.iter().rposition(|op| *op == Op::Clock(true)).unwrap();
        assert!(off < on);
        if soc == Soc::Bcm2711 {
            let stops: Vec<_> = bus.writes(Block::Asb).into_iter().take(2).collect();
            assert_eq!(stops, vec![(ASB_S_CTRL, PASSWORD | REQ_STOP), (ASB_M_CTRL, PASSWORD | REQ_STOP)], "the bridge stops before the reset");
        } else {
            assert_eq!(bus.writes(Block::Sms)[0], (SMS_REE_CS, SMS_RESET), "the state manager resets first");
        }
        let resets = bus.wrote(Block::Pm, soc.reset_reg());
        assert_eq!(resets.iter().map(|v| v & V3DRSTN).collect::<Vec<_>>(), vec![0, V3DRSTN]);
        assert_eq!(bus.wrote(Block::Hub, MMU_PT_PA_BASE).len(), 1, "the MMU is set up again");
        assert!(bus.bad.is_empty(), "{:?}", bus.bad);
        assert_eq!(d.stats.resets, 1);
        assert_eq!(wait_bo(&mut d, &mut user, c, bo.0, WATCHDOG_NS), 0);
        assert!(d.dead().is_none());
        assert_eq!(submit(&mut d, &mut user, c, bo, WATCHDOG_NS), 0);
        d.hw.bus.set(Block::Core, INT_STS, FLDONE);
        d.interrupt(WATCHDOG_NS);
        d.hw.bus.set(Block::Core, INT_STS, FRDONE);
        d.interrupt(WATCHDOG_NS);
        assert_eq!(wait_bo(&mut d, &mut user, c, bo.0, WATCHDOG_NS), 0);
        assert_eq!(d.stats.failed, 1);
        assert_eq!(d.stats.finished, 2);
    }
}

#[test]
fn a_moving_control_list_is_not_reset() {
    let mut d = device(Soc::Bcm2712);
    let mut user = FakeUser::new();
    let c = d.open().unwrap();
    let bo = create(&mut d, &mut user, c, 4096);
    assert_eq!(submit(&mut d, &mut user, c, bo, 0), 0);
    d.hw.bus.set(Block::Core, CT0CA, bo.1 + 16);
    d.service(WATCHDOG_NS);
    assert_eq!(d.stats.resets, 0);
    d.service(2 * WATCHDOG_NS);
    assert_eq!(d.stats.resets, 1);
}

#[test]
fn a_gpu_whose_mmu_will_not_flush_is_silenced() {
    let mut d = device(Soc::Bcm2711);
    let mut user = FakeUser::new();
    let c = d.open().unwrap();
    let bo = create(&mut d, &mut user, c, 4096);
    d.hw.bus.stuck.push((Block::Hub, MMUC_CONTROL));
    assert_eq!(io(&mut d, &mut user, c, 1, NR_GEM_CLOSE, &words(&[bo.0, 0]), 0).0, 0);
    assert!(d.dead().is_some());
    assert_eq!(d.hw.bus.reg(Block::Core, INT_MSK_STS), u32::MAX);
    assert_eq!(d.hw.bus.reg(Block::Hub, INT_MSK_STS), u32::MAX);
    assert!(d.env.logs.iter().any(|l| l.contains("the GPU is off") && l.contains("the MMU cache did not flush")));
}

#[test]
fn a_reset_that_fails_leaves_the_gpu_off() {
    let mut d = device(Soc::Bcm2711);
    let mut user = FakeUser::new();
    let c = d.open().unwrap();
    let bo = create(&mut d, &mut user, c, 4096);
    assert_eq!(submit(&mut d, &mut user, c, bo, 0), 0);
    d.hw.bus.stuck.push((Block::Asb, ASB_S_CTRL));
    d.service(WATCHDOG_NS);
    assert!(d.dead().is_some());
    assert!(d.env.logs.iter().any(|l| l.contains("did not come back after a reset") && l.contains("bridge slave did not stop")));
    assert!(d.hw.bus.bad.is_empty(), "{:?}", d.hw.bus.bad);
    assert!(d.hw.up(), "the bridge opened again, so the GPU's interrupts could be masked");
    assert_eq!(d.hw.bus.reg(Block::Core, INT_MSK_STS), u32::MAX);
    assert_eq!(wait_bo(&mut d, &mut user, c, bo.0, WATCHDOG_NS), 0);
    let mut d = device(Soc::Bcm2711);
    let c = d.open().unwrap();
    let bo = create(&mut d, &mut user, c, 4096);
    assert_eq!(submit(&mut d, &mut user, c, bo, 0), 0);
    d.hw.bus.stuck.push((Block::Asb, ASB_M_CTRL));
    d.hw.bus.latched.push((Block::Asb, ASB_S_CTRL));
    d.service(WATCHDOG_NS);
    assert!(d.env.logs.iter().any(|l| l.contains("bridge master did not stop")));
    assert!(d.dead().is_some());
    assert!(!d.hw.up(), "a bridge that is not confirmed open blocks every further GPU access");
    assert!(d.hw.bus.bad.is_empty(), "{:?}", d.hw.bus.bad);
}

#[test]
fn nothing_inside_the_gpu_is_touched_once_it_is_powered_off() {
    let mut g = gpu(Soc::Bcm2712);
    let mut bus = FakeBus::new(Soc::Bcm2712);
    bus.stuck.push((Block::Sms, SMS_TEE_CS));
    g.bus = bus;
    g.bus.set(Block::Pm, PM_GRAFX_2712, V3DRSTN);
    g.bus.clock_on = true;
    assert!(g.reset().is_err());
    assert!(!g.up());
    g.bus.clear();
    assert!(g.events().done.is_empty());
    assert_eq!(g.start(&Step::Render { start: 1, end: 2 }), Err("the GPU is powered off"));
    assert_eq!(g.flush_tlb(), Err("the GPU is powered off"));
    assert_eq!(g.progress(Unit::Bin), None);
    g.quiesce();
    g.give_memory(1, 2);
    assert_eq!(g.state(), "powered off");
    assert!(g.bus.ops.is_empty());
    assert!(g.bus.bad.is_empty());
}

#[test]
fn gpu3d_off_in_cmdline_txt_is_the_kill_switch() {
    use crate::switch::off;
    assert!(off(b"console=serial0,115200 gpu3d=off"));
    assert!(off(b"gpu3d=0\n"));
    assert!(off(b"quiet\tgpu3d=no\0junk"));
    assert!(!off(b""));
    assert!(!off(b"gpu3d=on"));
    assert!(!off(b"xgpu3d=off"));
    assert!(!off(b"gpu3d=offline"));
    assert!(!off(b"gpu3d=off gpu3d=on"), "the last setting wins");
    assert!(off(b"gpu3d=on gpu3d=off"));
}

#[test]
fn stopping_the_gpu_masks_it_and_holds_it_in_reset() {
    for soc in [Soc::Bcm2711, Soc::Bcm2712] {
        let mut g = gpu(soc);
        g.stop();
        assert!(!g.up());
        assert_eq!(g.bus.reg(Block::Core, INT_MSK_STS), u32::MAX);
        halted(&g.bus);
    }
}
