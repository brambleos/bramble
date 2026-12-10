use std::collections::BTreeMap;

use crate::hw::*;

pub const INT_MSK_STS: u32 = 0x05C;
pub const MRDONE: u32 = 1 << 4;
pub const SMS_OFF: u32 = 0xD;
pub const MMU_STICKY: u32 = 1 << 12 | 1 << 20 | 1 << 27;

#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Write(Block, u32, u32),
    Clock(bool),
    Barrier,
}

pub struct FakeBus {
    pub soc: Soc,
    pub regs: BTreeMap<(Block, u32), u32>,
    pub ops: Vec<Op>,
    pub lines: Vec<String>,
    pub bad: Vec<String>,
    pub now: u64,
    pub tick: u64,
    pub reads: u64,
    pub clock_on: bool,
    pub clock_works: bool,
    pub stuck: Vec<(Block, u32)>,
    pub latched: Vec<(Block, u32)>,
}

impl FakeBus {
    pub fn new(soc: Soc) -> FakeBus {
        let mut regs = BTreeMap::new();
        regs.insert((Block::Pm, PM_GRAFX), ISLAND_ON | MRDONE | 1 << 3);
        let ident: [(Block, u32, u32); 8] = match soc {
            Soc::Bcm2711 => {
                regs.insert((Block::Asb, ASB_BRDG_ID), ASB_ID);
                regs.insert((Block::Asb, ASB_M_CTRL), REQ_STOP | ACK);
                regs.insert((Block::Asb, ASB_S_CTRL), REQ_STOP | ACK);
                [
                    (Block::Hub, HUB_UIFCFG, 0x45),
                    (Block::Hub, HUB_IDENT1, 0x000E_1124),
                    (Block::Hub, HUB_IDENT2, 0x0000_0100),
                    (Block::Hub, HUB_IDENT3, 0x0000_0E00),
                    (Block::Core, CORE_IDENT0, 0x0444_3356),
                    (Block::Core, CORE_IDENT1, 0x8100_1422),
                    (Block::Core, CORE_IDENT2, 0x4007_8121),
                    (Block::Hub, MMU_DEBUG_INFO, 0x0000_0621),
                ]
            }
            Soc::Bcm2712 => {
                regs.insert((Block::Sms, SMS_TEE_CS), SMS_OFF);
                [
                    (Block::Hub, HUB_UIFCFG, 0x45),
                    (Block::Hub, HUB_IDENT1, 0x0008_1117),
                    (Block::Hub, HUB_IDENT2, 0x0000_1900),
                    (Block::Hub, HUB_IDENT3, 0x0000_0700),
                    (Block::Core, CORE_IDENT0, 0x0744_3356),
                    (Block::Core, CORE_IDENT1, 0x8100_1441),
                    (Block::Core, CORE_IDENT2, 0xC007_8101),
                    (Block::Hub, MMU_DEBUG_INFO, 0x0000_0641),
                ]
            }
        };
        for (b, r, v) in ident {
            regs.insert((b, r), v);
        }
        FakeBus {
            soc,
            regs,
            ops: Vec::new(),
            lines: Vec::new(),
            bad: Vec::new(),
            now: 0,
            tick: 100,
            reads: 0,
            clock_on: false,
            clock_works: true,
            stuck: Vec::new(),
            latched: Vec::new(),
        }
    }

    pub fn reg(&self, block: Block, offset: u32) -> u32 {
        self.regs.get(&(block, offset)).copied().unwrap_or(0)
    }

    pub fn set(&mut self, block: Block, offset: u32, value: u32) {
        self.regs.insert((block, offset), value);
    }

    pub fn ready(&self) -> bool {
        let island = self.reg(Block::Pm, PM_GRAFX) & ISLAND_ON == ISLAND_ON;
        let reset = self.reg(Block::Pm, self.soc.reset_reg()) & V3DRSTN != 0;
        let bridge = self.soc != Soc::Bcm2711 || (self.reg(Block::Asb, ASB_M_CTRL) | self.reg(Block::Asb, ASB_S_CTRL)) & (REQ_STOP | ACK) == 0;
        island && reset && bridge && self.clock_on
    }

    pub fn writes(&self, block: Block) -> Vec<(u32, u32)> {
        self.ops
            .iter()
            .filter_map(|op| match op {
                Op::Write(b, r, v) if *b == block => Some((*r, *v)),
                _ => None,
            })
            .collect()
    }

    pub fn wrote(&self, block: Block, offset: u32) -> Vec<u32> {
        self.writes(block).into_iter().filter(|w| w.0 == offset).map(|w| w.1).collect()
    }

    pub fn clear(&mut self) {
        self.ops.clear();
    }

    fn stuck(&self, block: Block, offset: u32) -> bool {
        self.stuck.contains(&(block, offset))
    }
}

impl Bus for FakeBus {
    fn read(&mut self, block: Block, offset: u32) -> u32 {
        self.reads += 1;
        if block.in_gpu() && !self.ready() {
            self.bad.push(format!("read {block:?} {offset:#x} while the V3D was not ready"));
        }
        self.reg(block, offset)
    }

    fn write(&mut self, block: Block, offset: u32, value: u32) {
        self.ops.push(Op::Write(block, offset, value));
        if block.in_gpu() && !self.ready() {
            self.bad.push(format!("wrote {block:?} {offset:#x} while the V3D was not ready"));
        }
        let old = self.reg(block, offset);
        let stuck = self.stuck(block, offset);
        let new = match (block, offset) {
            (Block::Pm, _) | (Block::Asb, _) if value >> 24 != PASSWORD >> 24 => {
                self.bad.push(format!("wrote {block:?} {offset:#x} without the password"));
                old
            }
            (Block::Pm, _) => (old & (POWOK | MRDONE)) | (value & PM_KEEP & !(POWOK | MRDONE)),
            (Block::Asb, _) => {
                let v = value & PM_KEEP & !ACK;
                let latched = self.latched.contains(&(block, offset)) && old & ACK != 0;
                if stuck { v | (old & ACK) } else { v | if v & REQ_STOP != 0 || latched { ACK } else { 0 } }
            }
            (Block::Sms, SMS_TEE_CS) if value == SMS_CLEAR_POWER_OFF => {
                if stuck {
                    SMS_OFF
                } else {
                    SMS_IDLE
                }
            }
            (Block::Sms, SMS_REE_CS) if value == SMS_RESET => {
                if stuck {
                    SMS_RESETTING
                } else {
                    SMS_IDLE
                }
            }
            (Block::Hub, MMUC_CONTROL) => (value & MMUC_ENABLE) | if value & MMUC_FLUSH != 0 && stuck { MMUC_FLUSHING } else { 0 },
            (Block::Hub, MMU_CTL) => (value & !(TLB_CLEAR | MMU_STICKY)) | if value & TLB_CLEAR != 0 && stuck { TLB_CLEARING } else { 0 },
            (Block::Core, L2TCACTL) => {
                if stuck {
                    value
                } else {
                    value & !(L2TFLS | TMUWCF)
                }
            }
            (_, INT_CLR) => {
                let sts = self.reg(block, INT_STS) & !value;
                self.set(block, INT_STS, sts);
                return;
            }
            (_, INT_MSK_SET) => {
                let m = self.reg(block, INT_MSK_STS) | value;
                self.set(block, INT_MSK_STS, m);
                return;
            }
            (_, INT_MSK_CLR) => {
                let m = self.reg(block, INT_MSK_STS) & !value;
                self.set(block, INT_MSK_STS, m);
                return;
            }
            _ => value,
        };
        self.set(block, offset, new);
    }

    fn now_ns(&mut self) -> u64 {
        self.now += self.tick;
        self.now
    }

    fn clock(&mut self, on: bool) -> bool {
        self.ops.push(Op::Clock(on));
        if on && !self.clock_works {
            return false;
        }
        self.clock_on = on;
        true
    }

    fn barrier(&mut self) {
        self.ops.push(Op::Barrier);
    }

    fn log(&mut self, line: &str) {
        self.lines.push(line.to_string());
    }
}
