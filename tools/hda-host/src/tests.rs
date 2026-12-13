//! Host tests for the HDA driver core: a simulated controller (FakeRegs +
//! FakeDma inside FakeController) and simulated codecs answer verbs from
//! widget tables modelled on a thin-client analogue codec plus a display
//! codec, per the task brief.

use crate::hda::codec::{self, select_paths, Transport, WidgetType};
use crate::hda::corb::{
    cmd, cmd_cad, cmd_nid, cmd_verb_payload, cmd_wide, corb_rp, ring_cap_supported, ring_entries,
    rint_ack, rint_count, rint_pending, unsol_subtag, unsol_tag, CONN_SEL_SET, CONV_CTRL_SET,
    Corb, EAPD_SET, GET_PARAMETER, PIN_CTRL_SET, PWR_SET, Rirb, SET_AMP, SET_STREAM_FMT,
};
use crate::hda::irq::{
    gsts_fsts_ack, intctl_decode, intctl_encode, intsts_decode, rirb_sts_ack, rirb_sts_decode,
    sd_sts_ack, sd_sts_decode, stream_bit_pos, StreamKind,
};
use crate::hda::regs::{self, CORBWP, GCTL, GCTL_CRST, INTSTS, STATESTS};
use crate::hda::reset::{Phase, ResetSeq, Step, Timeout};
use crate::hda::stream::{
    apply_setup, bdle_valid, bdle_write, fmt_decode, fmt_encode, fmt_rate, fmt_valid, fmt_words,
    pos_read, run, stop, Bdle, Bdl, Fmt, SdReset, SdStep, SdSetup, BUF_ALIGN,
};
use crate::hda::{Dma, Regs};

// --- Raw-value builders (independent of the kernel decoders) ---------------

/// Audio Widget Capabilities raw word (spec 7.3.4.6, Figure 86).
fn wcaps(
    wtype: u8,
    chan_lsb: bool,
    conn_list: bool,
    power: bool,
    digital: bool,
    amp_override: bool,
    out_amp: bool,
    in_amp: bool,
    stereo: bool,
) -> u32 {
    (u32::from(wtype) << 20)
        | u32::from(chan_lsb)
        | u32::from(conn_list) << 12
        | u32::from(power) << 10
        | u32::from(digital) << 9
        | u32::from(amp_override) << 5
        | u32::from(out_amp) << 4
        | u32::from(in_amp) << 3
        | u32::from(stereo) << 2
}

/// Pin Capabilities raw word (spec 7.3.4.9, Figure 89).
fn pcap(
    hbr: bool,
    dp: bool,
    hdmi: bool,
    eapd: bool,
    in_cap: bool,
    out_cap: bool,
    hp_drive: bool,
    presence: bool,
    impedance: bool,
) -> u32 {
    u32::from(hbr) << 27
        | u32::from(dp) << 24
        | u32::from(hdmi) << 16
        | u32::from(eapd) << 7
        | u32::from(in_cap) << 5
        | u32::from(out_cap) << 4
        | u32::from(hp_drive) << 3
        | u32::from(presence) << 2
        | u32::from(impedance)
}

/// Configuration Default raw word (spec 7.3.3.31, Figure 74).
fn cfg(port_conn: u8, location: u8, device: u8, conn_type: u8, color: u8, assoc: u8, seq: u8) -> u32 {
    (u32::from(port_conn) << 30)
        | (u32::from(location) << 24)
        | (u32::from(device) << 20)
        | (u32::from(conn_type) << 16)
        | (u32::from(color) << 12)
        | (u32::from(assoc) << 4)
        | u32::from(seq)
}

/// Amplifier Capabilities raw word (spec 7.3.4.10, Figure 91).
fn acaps(mute: bool, step: u8, steps: u8, offset: u8) -> u32 {
    (u32::from(mute) << 31) | (u32::from(step) << 16) | (u32::from(steps) << 8) | u32::from(offset)
}

/// One parameter of the simulated codec: (nid, parameter id, value).
#[derive(Debug, Clone, Copy)]
struct Param(u8, u8, u32);

/// One connection list: (nid, entries, long form). Each entry is
/// (nid, range indicator).
#[derive(Debug, Clone, Copy)]
struct ConnList(u8, [(u8, bool); 8], u8, bool);

/// Pad a connection list to the fixed eight-entry table.
const fn conns(entries: &[(u8, bool)]) -> [(u8, bool); 8] {
    let mut out = [(0u8, false); 8];
    let mut i = 0;
    while i < entries.len() {
        out[i] = entries[i];
        i += 1;
    }
    out
}

/// A simulated codec: a parameter table, connection lists, Configuration
/// Defaults and an implementation id. Only the read verbs the enumeration
/// walk uses are answered; everything else returns 0.
struct FakeCodec {
    cad: u8,
    impl_id: u32,
    params: [Param; 128],
    nparams: usize,
    conns: [ConnList; 16],
    nconns: usize,
    configs: [(u8, u32); 16],
    nconfigs: usize,
}

impl FakeCodec {
    const fn new(cad: u8, impl_id: u32) -> Self {
        FakeCodec {
            cad,
            impl_id,
            params: [Param(0, 0, 0); 128],
            nparams: 0,
            conns: [ConnList(0, [(0, false); 8], 0, false); 16],
            nconns: 0,
            configs: [(0, 0); 16],
            nconfigs: 0,
        }
    }

    fn param(&mut self, nid: u8, id: u8, v: u32) {
        self.params[self.nparams] = Param(nid, id, v);
        self.nparams += 1;
    }

    fn conn(&mut self, list: ConnList) {
        self.conns[self.nconns] = list;
        self.nconns += 1;
    }

    fn config(&mut self, nid: u8, v: u32) {
        self.configs[self.nconfigs] = (nid, v);
        self.nconfigs += 1;
    }

    /// Answer one verb (command already carries codec address and NID).
    fn respond(&self, nid: u8, verb: u32) -> u32 {
        let vp = cmd_verb_payload(verb);
        match vp & 0xFFF00 {
            // Get Parameter: verb F00h, payload = parameter id.
            _ if vp >> 8 == 0xF00 => self
                .params
                .iter()
                .find(|p| p.0 == nid && p.1 == (vp & 0xFF) as u8)
                .map(|p| p.2)
                .unwrap_or(0),
            // Configuration Default: verb F1Ch.
            _ if vp >> 8 == 0xF1C => self
                .configs
                .iter()
                .find(|c| c.0 == nid)
                .map(|c| c.1)
                .unwrap_or(0),
            // Get Connection List Entry: verb F02h, payload = index.
            _ if vp >> 8 == 0xF02 => {
                let idx = (vp & 0xFF) as usize;
                let Some(list) = self.conns.iter().find(|c| c.0 == nid) else {
                    return 0;
                };
                if list.3 {
                    // Long form: two 16-bit entries, index even.
                    let mut out = 0u32;
                    for (k, slot) in [idx, idx + 1].into_iter().enumerate() {
                        let raw = if slot < list.2 as usize {
                            let (n, r) = list.1[slot];
                            (u32::from(r) << 15) | (n as u32 & 0x7FFF)
                        } else {
                            0
                        };
                        out |= raw << (16 * k);
                    }
                    out
                } else {
                    // Short form: four 8-bit entries.
                    let mut out = 0u32;
                    for k in 0..4 {
                        let slot = idx + k;
                        let raw = if slot < list.2 as usize {
                            let (n, r) = list.1[slot];
                            (u32::from(r) << 7) | (n as u32 & 0x7F)
                        } else {
                            0
                        };
                        out |= raw << (8 * k);
                    }
                    out
                }
            }
            // Implementation Identification: verb F20h.
            _ if vp >> 8 == 0xF20 => self.impl_id,
            _ => 0,
        }
    }
}
// --- Simulated codec models ------------------------------------------------

/// Analogue codec of a thin client: stereo DACs, ADCs, a mixer, a selector
/// and four jacks. NID map: 0 root, 2 audio FG, 4 DAC1, 5 DAC2, 6 ADC1,
/// 7 ADC2, 8 mixer, 9 selector, 10 HP out, 11 line out, 12 speaker, 13 mic.
fn analog_codec() -> FakeCodec {
    let mut c = FakeCodec::new(0, 0x10141001);
    // Root node: vendor/device, revision, subordinate count.
    c.param(0, 0x00, (0x2555 << 16) | 0x10EC);
    c.param(0, 0x02, (1 << 20) | (0x10 << 8));
    c.param(0, 0x04, (2 << 16) | 1);
    // Audio Function Group.
    c.param(2, 0x05, 0x01);
    c.param(2, 0x04, (4 << 16) | 10);
    c.param(2, 0x12, acaps(true, 1, 0x1E, 0x10));
    // Widget capabilities.
    c.param(4, 0x09, wcaps(0, true, false, true, false, true, true, false, true));
    c.param(5, 0x09, wcaps(0, true, false, true, false, true, true, false, true));
    c.param(6, 0x09, wcaps(1, true, true, true, false, false, false, true, true));
    c.param(7, 0x09, wcaps(1, true, true, true, false, false, false, true, true));
    c.param(8, 0x09, wcaps(2, true, true, true, false, false, true, false, true));
    c.param(9, 0x09, wcaps(3, true, true, true, false, false, false, false, true));
    c.param(10, 0x09, wcaps(4, true, true, true, false, true, true, false, true));
    c.param(11, 0x09, wcaps(4, true, true, true, false, true, true, false, true));
    c.param(12, 0x09, wcaps(4, true, true, true, false, false, true, false, true));
    c.param(13, 0x09, wcaps(4, true, false, true, false, false, false, true, true));
    // Pin capabilities and configuration defaults.
    c.param(10, 0x0C, pcap(false, false, false, true, false, true, true, true, true));
    c.config(
        10,
        cfg(0, 0x02, 2, 1, 4, 0, 0), // HP out, front, green.
    );
    c.param(11, 0x0C, pcap(false, false, false, false, false, true, false, true, true));
    c.config(
        11,
        cfg(0, 0x01, 0, 1, 4, 0, 1), // Line out, rear, green.
    );
    c.param(12, 0x0C, pcap(false, false, false, false, false, true, false, true, true));
    c.config(
        12,
        cfg(0, 0x10, 1, 7, 1, 0, 2), // Internal speaker.
    );
    c.param(13, 0x0C, pcap(false, false, false, false, true, false, false, true, true));
    c.config(
        13,
        cfg(2, 0x10, 0xA, 7, 9, 0, 0), // Internal mic.
    );
    // Amplifier caps of the override widgets: DACs at offset 0x18,
    // HP at offset 0, line at offset 8.
    c.param(4, 0x12, acaps(true, 2, 0x2A, 0x18));
    c.param(5, 0x12, acaps(true, 2, 0x2A, 0x18));
    c.param(10, 0x12, acaps(true, 1, 0x1E, 0x00));
    c.param(11, 0x12, acaps(true, 1, 0x1E, 0x08));
    // Connection list lengths (parameter 0Eh): bit 7 selects the long
    // (16-bit entry) form.
    c.param(6, 0x0E, 0x01);
    c.param(7, 0x0E, 0x81); // long form
    c.param(8, 0x0E, 0x02);
    c.param(9, 0x0E, 0x02);
    c.param(10, 0x0E, 0x01);
    c.param(11, 0x0E, 0x01);
    c.param(12, 0x0E, 0x01);
    // Connection lists. The mixer exercises range expansion: entries are
    // [4 independent, 6 range] which must expand to 4, 5, 6.
    c.conn(ConnList(6, conns(&[(13, false)]), 1, false));
    c.conn(ConnList(7, conns(&[(13, false)]), 1, true));
    c.conn(ConnList(8, conns(&[(4, false), (6, true)]), 2, false));
    c.conn(ConnList(9, conns(&[(4, false), (5, false)]), 2, false));
    c.conn(ConnList(10, conns(&[(9, false)]), 1, false));
    c.conn(ConnList(11, conns(&[(5, false)]), 1, false));
    c.conn(ConnList(12, conns(&[(8, false)]), 1, false));
    c
}

/// Display codec: three digital converters and three digital pins, each
/// converter wired to exactly one pin. NID map: 0 root, 2 audio FG, 4, 5,
/// 6 converters, 7 HDMI, 8 DP, 9 HDMI2.
fn display_codec() -> FakeCodec {
    let mut c = FakeCodec::new(1, 0x10142002);
    c.param(0, 0x00, 0x00008086);
    c.param(0, 0x02, (1 << 20) | (0x10 << 8));
    c.param(0, 0x04, (2 << 16) | 1);
    c.param(2, 0x05, 0x01);
    c.param(2, 0x04, (4 << 16) | 6);
    c.param(2, 0x12, 0);
    c.param(4, 0x09, wcaps(0, true, false, true, true, false, false, false, false));
    c.param(5, 0x09, wcaps(0, true, false, true, true, false, false, false, false));
    c.param(6, 0x09, wcaps(0, true, false, true, true, false, false, false, false));
    c.param(7, 0x09, wcaps(4, true, true, true, false, false, false, false, false));
    c.param(7, 0x0C, pcap(true, false, true, false, false, true, false, true, false));
    c.param(7, 0x0E, 0x01);
    c.config(7, cfg(0, 0x38, 5, 6, 0, 0, 0));
    c.param(8, 0x09, wcaps(4, true, true, true, false, false, false, false, false));
    c.param(8, 0x0C, pcap(false, true, false, false, false, true, false, true, false));
    c.param(8, 0x0E, 0x01);
    c.config(8, cfg(0, 0x38, 5, 6, 0, 0, 1));
    c.param(9, 0x09, wcaps(4, true, true, true, false, false, false, false, false));
    c.param(9, 0x0C, pcap(true, false, true, false, false, true, false, true, false));
    c.param(9, 0x0E, 0x01);
    c.config(9, cfg(0, 0x38, 5, 6, 0, 0, 2));
    c.conn(ConnList(7, conns(&[(4, false)]), 1, false));
    c.conn(ConnList(8, conns(&[(5, false)]), 1, false));
    c.conn(ConnList(9, conns(&[(6, false)]), 1, false));
    c
}

// --- Simulated DMA and controller ------------------------------------------

const DMA_BASE: u64 = 0x1000_0000;
const REG_SIZE: usize = 0x2100;
const ARENA_SIZE: usize = 16 * 1024;

/// Simulated DMA: a bump-allocated arena; `virt` is the arena offset and
/// `phys` the same offset shifted by DMA_BASE (spec 3.2: bus addresses are
/// 32-bit with the position/BDL buffers 128-byte aligned).
struct FakeDma {
    arena: Vec<u8>,
    next: usize,
}

impl FakeDma {
    fn new() -> Self {
        FakeDma {
            arena: vec![0; ARENA_SIZE],
            next: BUF_ALIGN,
        }
    }

    fn bytes(&self, virt: usize, off: usize, len: usize) -> &[u8] {
        let s = virt + off;
        &self.arena[s..s + len]
    }
}

impl Dma for FakeDma {
    fn alloc(&mut self, bytes: usize, align: usize) -> Option<(usize, u64)> {
        let align = align.next_power_of_two();
        let virt = (self.next + align - 1) & !(align - 1);
        if virt + bytes > ARENA_SIZE {
            return None;
        }
        self.next = virt + bytes;
        Some((virt, (virt as u64) + DMA_BASE))
    }

    fn write32(&mut self, virt: usize, off: usize, v: u32) {
        let s = virt + off;
        self.arena[s..s + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn write16(&mut self, virt: usize, off: usize, v: u16) {
        let s = virt + off;
        self.arena[s..s + 2].copy_from_slice(&v.to_le_bytes());
    }

    fn write8(&mut self, virt: usize, off: usize, v: u8) {
        let s = virt + off;
        self.arena[s] = v;
    }

    fn read32(&mut self, virt: usize, off: usize) -> u32 {
        let s = virt + off;
        u32::from_le_bytes(self.arena[s..s + 4].try_into().unwrap())
    }

    fn read16(&mut self, virt: usize, off: usize) -> u16 {
        let s = virt + off;
        u16::from_le_bytes(self.arena[s..s + 2].try_into().unwrap())
    }

    fn read8(&mut self, virt: usize, off: usize) -> u8 {
        let s = virt + off;
        self.arena[s]
    }
}
// --- Simulated controller ---------------------------------------------------

/// Simulated controller: a register file, a DMA arena, a CORB/RIRB engine
/// that answers verbs synchronously when CORBWP is written, and two codecs.
/// Models GCTL.CRST read-back, STATESTS (write-1-to-clear, set when reset
/// is released) and the write-1-to-clear status registers.
struct FakeController {
    dma: FakeDma,
    regs: [u8; REG_SIZE],
    codecs: [FakeCodec; 2],
    /// Codec lines reported in STATESTS when the controller leaves reset.
    reset_codec_mask: u16,
    pub reads: usize,
    pub writes: usize,
    pub corbwp_writes: usize,
    /// (offset, value) log of every register write, for order assertions.
    write_log: [(u32, u32); 1024],
    nlog: usize,
    /// Hardware CORB read pointer (advanced by the doorbell processing).
    rp: u8,
    /// Hardware RIRB write pointer (entry index).
    rirb_wp: u8,
}

impl FakeController {
    fn new(codec_mask: u16) -> Self {
        let mut c = FakeController {
            dma: FakeDma::new(),
            regs: [0; REG_SIZE],
            codecs: [analog_codec(), display_codec()],
            reset_codec_mask: codec_mask,
            reads: 0,
            writes: 0,
            corbwp_writes: 0,
            write_log: [(0, 0); 1024],
            nlog: 0,
            rp: 0,
            rirb_wp: 0,
        };
        // GCAP: two inputs, two outputs, no bidirectional, 64-bit OK.
        c.regs16(regs::GCAP, 0x2201);
        // CORBSIZE / RIRBSIZE: 256-entry capability selected.
        c.regs[regs::CORBSIZE as usize] = 0x42;
        c.regs[regs::RIRBSIZE as usize] = 0x42;
        c
    }

    fn regs16(&mut self, off: u32, v: u16) {
        self.regs[off as usize..off as usize + 2].copy_from_slice(&v.to_le_bytes());
    }

    fn rd8(&self, off: u32) -> u8 {
        self.regs[off as usize]
    }

    fn rd16(&self, off: u32) -> u16 {
        u16::from_le_bytes([self.regs[off as usize], self.regs[off as usize + 1]])
    }

    fn rd32(&self, off: u32) -> u32 {
        u32::from_le_bytes(
            self.regs[off as usize..off as usize + 4]
                .try_into()
                .unwrap(),
        )
    }

    fn wr(&mut self, off: u32, v: u32, w: u32) {
        if self.nlog < self.write_log.len() {
            self.write_log[self.nlog] = (off, v);
            self.nlog += 1;
        }
        for i in 0..w as usize {
            self.regs[off as usize + i] = (v >> (8 * i)) as u8;
        }
    }

    /// (virtual, bus) address and entry count of the CORB, derived from
    /// the programmed base and size registers.
    fn corb_layout(&self) -> (usize, usize) {
        let phys =
            (self.rd32(regs::CORBLBASE) as u64) | ((self.rd32(regs::CORBUBASE) as u64) << 32);
        let virt = (phys - DMA_BASE) as usize;
        let entries = ring_entries(self.rd8(regs::CORBSIZE)).unwrap();
        (virt, entries)
    }

    fn rirb_layout(&self) -> (usize, usize) {
        let phys =
            (self.rd32(regs::RIRBLBASE) as u64) | ((self.rd32(regs::RIRBUBASE) as u64) << 32);
        let virt = (phys - DMA_BASE) as usize;
        let entries = ring_entries(self.rd8(regs::RIRBSIZE)).unwrap();
        (virt, entries)
    }

    /// Publish one RIRB entry, bump RIRBWP/RINTCNT and raise the interrupt
    /// status bits.
    fn publish(&mut self, resp: u32, ex: u32) {
        let (rvirt, rentries) = self.rirb_layout();
        let mask = (rentries - 1) as u8;
        self.rirb_wp = (self.rirb_wp + 1) & mask;
        let idx = self.rirb_wp as usize;
        self.dma.write32(rvirt, idx * 8, resp);
        self.dma.write32(rvirt, idx * 8 + 4, ex);
        self.wr(regs::RIRBWP, u32::from(self.rirb_wp) << 8, 2);
        let rint = self.rd8(regs::RINTCNT as usize as u32);
        self.wr(regs::RINTCNT, u32::from((rint.wrapping_add(1)) & 0xFF), 1);
        let sts = self.rd8(regs::RIRBSTS as usize as u32);
        self.wr(regs::RIRBSTS, u32::from(sts | 1), 1);
        let ist = self.rd32(INTSTS);
        self.wr(INTSTS, ist | 0xC000_0000, 4);
    }

    /// Fetch and answer every CORB entry between the read pointer and the
    /// write pointer just rung.
    fn process_corb(&mut self, wp: u8) {
        self.corbwp_writes += 1;
        let (cvirt, centries) = self.corb_layout();
        let cmask = (centries - 1) as u8;
        while self.rp != wp {
            self.rp = (self.rp + 1) & cmask;
            let verb = self.dma.read32(cvirt, self.rp as usize * 4);
            let cad = cmd_cad(verb);
            let nid = cmd_nid(verb);
            let resp = if (cad as usize) < self.codecs.len() {
                self.codecs[cad as usize].respond(nid, verb)
            } else {
                0
            };
            self.publish(resp, (cad as u32) & 0xF);
        }
        self.wr(regs::CORBRP, u32::from(self.rp), 2);
    }

    /// Inject an unsolicited response as if a codec raised one (spec
    /// 4.4.2: Resp_Ex bit 4 set, codec line in bits 3:0; the response word
    /// carries the tag in bits 31:26 and subtag in bits 25:21, spec
    /// 7.3.3.14).
    fn inject_unsol(&mut self, cad: u8, tag: u8, subtag: u8) {
        let resp = (u32::from(tag) << 26) | (u32::from(subtag) << 21);
        self.publish(resp, (cad as u32 & 0xF) | 0x10);
    }

    /// Writes logged so far, oldest first.
    fn log(&self) -> &[(u32, u32)] {
        &self.write_log[..self.nlog]
    }
}

impl Regs for FakeController {
    fn read8(&mut self, off: u32) -> u8 {
        self.reads += 1;
        self.regs[off as usize]
    }

    fn read16(&mut self, off: u32) -> u16 {
        self.reads += 1;
        self.rd16(off)
    }

    fn read32(&mut self, off: u32) -> u32 {
        self.reads += 1;
        self.rd32(off)
    }

    fn write8(&mut self, off: u32, v: u8) {
        self.writes += 1;
        // RIRBSTS and the stream descriptor STS bytes are
        // write-1-to-clear (spec 3.3.30, 3.3.36).
        let is_sd_sts = off >= regs::SD_BASE0
            && off < regs::SD_BASE0 + 8 * regs::SD_STRIDE
            && (off - regs::SD_BASE0) % regs::SD_STRIDE == 3;
        match off {
            o if o == regs::RIRBSTS || is_sd_sts => {
                let s = self.rd8(o) & !v;
                self.wr(o, u32::from(s), 1);
            }
            o if o == regs::GSTS => {
                let s = self.rd32(o) & !(v as u32);
                self.wr(o, s, 4);
            }
            _ => self.wr(off, u32::from(v), 1),
        }
    }

    fn write16(&mut self, off: u32, v: u16) {
        self.writes += 1;
        let old = self.rd16(off);
        self.wr(off, u32::from(v), 2);
        match off {
            o if o == GCTL => {
                // Codec reset exit: STATESTS lines appear once CRST is 1.
                if old & GCTL_CRST == 0 && v & GCTL_CRST != 0 {
                    let s = self.rd16(STATESTS) | self.reset_codec_mask;
                    self.wr(STATESTS, u32::from(s), 2);
                }
            }
            o if o == STATESTS => {
                let s = self.rd16(o) & !v;
                self.wr(o, u32::from(s), 2);
            }
            o if o == CORBWP => self.process_corb((v & 0xFF) as u8),
            _ => {}
        }
    }

    fn write32(&mut self, off: u32, v: u32) {
        self.writes += 1;
        // INTSTS and the stream descriptor status fields are
        // write-1-to-clear (spec 3.3.15, 3.3.37).
        if off == INTSTS {
            let s = self.rd32(off) & !v;
            self.wr(off, s, 4);
            return;
        }
        self.wr(off, v, 4);
    }
}

impl Dma for FakeController {
    fn alloc(&mut self, bytes: usize, align: usize) -> Option<(usize, u64)> {
        self.dma.alloc(bytes, align)
    }

    fn write8(&mut self, virt: usize, off: usize, v: u8) {
        self.dma.write8(virt, off, v)
    }

    fn write16(&mut self, virt: usize, off: usize, v: u16) {
        self.dma.write16(virt, off, v)
    }

    fn write32(&mut self, virt: usize, off: usize, v: u32) {
        self.dma.write32(virt, off, v)
    }

    fn read8(&mut self, virt: usize, off: usize) -> u8 {
        self.dma.read8(virt, off)
    }

    fn read16(&mut self, virt: usize, off: usize) -> u16 {
        self.dma.read16(virt, off)
    }

    fn read32(&mut self, virt: usize, off: usize) -> u32 {
        self.dma.read32(virt, off)
    }
}

/// Verb transport for the enumeration walk: push to CORB, ring the
/// doorbell once, read back the solicited response the simulated
/// controller produced synchronously.
struct WalkTransport<'a> {
    ctl: &'a mut FakeController,
    corb: Corb,
    rirb: Rirb,
}

/// Allocate and program a 256-entry CORB and RIRB in the controller.
fn ring_setup(ctl: &mut FakeController) -> (Corb, Rirb) {
    let (cvirt, cphys) = ctl.dma.alloc(256 * 4, BUF_ALIGN).unwrap();
    let (rvirt, rphys) = ctl.dma.alloc(256 * 8, BUF_ALIGN).unwrap();
    let corb = Corb::new(cvirt, cphys, 256).unwrap();
    let rirb = Rirb::new(rvirt, rphys, 256).unwrap();
    corb.program(ctl, 0x42);
    rirb.program(ctl, 0x42);
    (corb, rirb)
}

impl<'a> WalkTransport<'a> {
    fn new(ctl: &'a mut FakeController, corb: Corb, rirb: Rirb) -> Self {
        WalkTransport { ctl, corb, rirb }
    }

    fn send(&mut self, cad: u8, _nid: u8, verb: u32) -> Result<u32, codec::WalkError> {
        let rp = corb_rp(self.ctl);
        self.corb
            .push(self.ctl, rp, verb)
            .map_err(|_| codec::WalkError::Verb)?;
        self.corb.doorbell(self.ctl);
        let wp = Rirb::read_wp(self.ctl);
        match self.rirb.read(self.ctl, wp) {
            Some(r) if !r.unsolicited && r.codec == cad => Ok(r.resp),
            _ => Err(codec::WalkError::Verb),
        }
    }
}

impl Transport for WalkTransport<'_> {
    fn verb(&mut self, cad: u8, nid: u8, verb: u32) -> Result<u32, codec::WalkError> {
        self.send(cad, nid, verb)
    }
}

// --- Test 1: the simulated controller answers a full enumeration -----------

#[test]
fn simulated_controller_walks_both_codecs() {
    let mut ctl = FakeController::new(0x3);
    let (corb, rirb) = ring_setup(&mut ctl);
    let mut tr = WalkTransport::new(&mut ctl, corb, rirb);

    let a = codec::walk(&mut tr, 0).expect("analogue codec walk");
    assert_eq!(a.cad, 0);
    assert_eq!(a.vendor, 0x10EC);
    assert_eq!(a.device, 0x2555);
    assert_eq!(a.impl_id, 0x10141001);
    assert_eq!(a.afg, 2);
    assert_eq!(a.n, 11); // AFG plus ten widgets.
    assert_eq!(a.node(4).unwrap().caps.wtype, WidgetType::Output);
    assert_eq!(a.node(5).unwrap().caps.wtype, WidgetType::Output);
    assert_eq!(a.node(6).unwrap().caps.wtype, WidgetType::Input);
    assert_eq!(a.node(7).unwrap().caps.wtype, WidgetType::Input);
    assert_eq!(a.node(8).unwrap().caps.wtype, WidgetType::Mixer);
    assert_eq!(a.node(9).unwrap().caps.wtype, WidgetType::Selector);
    for pin in [10, 11, 12, 13] {
        assert_eq!(a.node(pin).unwrap().caps.wtype, WidgetType::Pin);
    }
    let dac = a.node(4).unwrap();
    assert_eq!(dac.caps.max_chans, 2);
    assert!(dac.caps.stereo);

    let d = codec::walk(&mut tr, 1).expect("display codec walk");
    assert_eq!(d.cad, 1);
    assert_eq!(d.vendor, 0x8086);
    assert_eq!(d.afg, 2);
    assert_eq!(d.n, 7);
    for nid in [4, 5, 6] {
        let node = d.node(nid).unwrap();
        assert_eq!(node.caps.wtype, WidgetType::Output);
        assert!(node.caps.digital);
    }
    for pin in [7, 8, 9] {
        assert_eq!(d.node(pin).unwrap().caps.wtype, WidgetType::Pin);
    }
    // Every verb travelled through the simulated CORB/RIRB.
    assert!(ctl.corbwp_writes > 0);
}

// --- Test 2: bounded, correctly ordered reset sequences ---------------------

#[test]
fn controller_reset_sequence_is_bounded_and_ordered() {
    let mut ctl = FakeController::new(0x3);
    let mut seq = ResetSeq::new();
    let mut now = 0u64;
    let mut steps = 0;
    let codecs = loop {
        steps += 1;
        assert!(steps <= 8, "reset did not terminate");
        let reads_before = ctl.reads;
        let step = seq.step(&mut ctl, now);
        assert!(
            ctl.reads - reads_before <= 1,
            "more than one register read in one step"
        );
        match step {
            Step::Done { codecs } => break codecs,
            Step::TimedOut(t) => panic!("reset timed out: {t:?}"),
            Step::Progress => now += 10,
        }
    };
    assert_eq!(codecs, 0x3);
    assert_eq!(seq.phase(), Phase::Done);

    // Order: CRST=0, STATESTS cleared, CRST=1.
    let log = ctl.log();
    let g0 = log.iter().position(|(o, _)| *o == GCTL).unwrap();
    let g1 = log.iter().rposition(|(o, _)| *o == GCTL).unwrap();
    let sts = log.iter().position(|(o, _)| *o == STATESTS).unwrap();
    assert_eq!(log[g0].1, 0);
    assert_eq!(log[g1].1 & u32::from(GCTL_CRST), u32::from(GCTL_CRST));
    assert_eq!(log[sts].1, 0x7FFF);
    assert!(g0 < sts && sts < g1);
}

#[test]
fn controller_reset_times_out_when_no_codec_answers() {
    let mut ctl = FakeController::new(0); // no codec lines present
    let mut seq = ResetSeq::new();
    let mut now = 0u64;
    let mut steps = 0;
    let outcome = loop {
        steps += 1;
        assert!(steps <= 64, "reset did not terminate");
        match seq.step(&mut ctl, now) {
            Step::Done { .. } => panic!("should not complete without codecs"),
            Step::TimedOut(t) => break t,
            Step::Progress => now += 100,
        }
    };
    assert_eq!(outcome, Timeout::Sts);
}

#[test]
fn stream_reset_reads_back_srst() {
    let mut ctl = FakeController::new(0x3);
    let mut srst = SdReset::new(1);
    let mut now = 0u64;
    let mut steps = 0;
    loop {
        steps += 1;
        assert!(steps <= 16, "stream reset did not terminate");
        let reads_before = ctl.reads;
        match srst.step(&mut ctl, now) {
            SdStep::Done => break,
            SdStep::TimedOut(t) => panic!("{t:?}"),
            SdStep::Progress => now += 10,
        }
        assert!(ctl.reads - reads_before <= 1);
    }
    // SRST asserted with RUN clear, then cleared.
    let sd1_ctl = regs::SD_BASE0 + regs::SD_STRIDE * 1;
    let writes: Vec<u32> = ctl
        .log()
        .iter()
        .filter(|(o, _)| *o == sd1_ctl)
        .map(|(_, v)| *v)
        .collect();
    assert_eq!(writes.len(), 2);
    assert_eq!(writes[0] & 1, 1);
    assert_eq!(writes[1] & 1, 0);
}

// --- Test 3: CORB/RIRB rings -------------------------------------------------

#[test]
fn verb_encodings_match_spec_examples() {
    // Spec 7.1.2, Figure 52: CAd 31:28, NID 26:20, verb+payload 19:0.
    // Get Parameter (F00h) to NID 0x12 on codec 0, payload 04h.
    assert_eq!(cmd(0, 0x12, GET_PARAMETER, 0x04), 0x012F_0004);
    // Set Stream Format (2h, wide) with payload 0011h, codec 0, NID 2.
    assert_eq!(cmd_wide(0, 2, SET_STREAM_FMT, 0x0011), 0x0022_0011);
    // Function Reset (7FFh) to NID 2 on codec 0.
    assert_eq!(cmd(0, 2, 0x7FF, 0), 0x0027_FF00);
    // Broadcast address and field extraction round-trip.
    let v = cmd(15, 0x1F, PWR_SET, 0);
    assert_eq!(cmd_cad(v), 15);
    assert_eq!(cmd_nid(v), 0x1F);
    assert_eq!(cmd_verb_payload(v) >> 8, u32::from(PWR_SET));
}

#[test]
fn corb_and_rirb_wrap_correctly() {
    let mut ctl = FakeController::new(0x3);
    // A 2-entry CORB and RIRB exercise the pointer wrap in both rings:
    // size select 00 with the 8-byte capability set (spec 3.3.24/3.3.31).
    ctl.regs[regs::CORBSIZE as usize] = 0x10;
    ctl.regs[regs::RIRBSIZE as usize] = 0x10;
    let (cvirt, cphys) = ctl.dma.alloc(2 * 4, BUF_ALIGN).unwrap();
    let (rvirt, rphys) = ctl.dma.alloc(2 * 8, BUF_ALIGN).unwrap();
    let mut corb = Corb::new(cvirt, cphys, 2).unwrap();
    let mut rirb = Rirb::new(rvirt, rphys, 2).unwrap();
    corb.program(&mut ctl, 0x10);
    rirb.program(&mut ctl, 0x10);
    assert!(ring_cap_supported(ctl.rd8(regs::CORBSIZE), 2));
    assert_eq!(ring_entries(ctl.rd8(regs::CORBSIZE)).unwrap(), 2);

    // Three verbs through a 2-entry ring: the pointers wrap twice. Each
    // verb reads a distinct parameter so the responses are distinguishable.
    let verbs = [
        cmd(0, 2, GET_PARAMETER, 0x05), // audio FG type
        cmd(0, 4, GET_PARAMETER, 0x09), // DAC widget caps
        cmd(0, 2, GET_PARAMETER, 0x04), // widget start/count
    ];
    let expected = [
        0x01u32,
        wcaps(0, true, false, true, false, true, true, false, true),
        (4 << 16) | 10,
    ];
    for (i, verb) in verbs.iter().enumerate() {
        let rp = corb_rp(&mut ctl);
        corb.push(&mut ctl, rp, *verb).unwrap();
        corb.doorbell(&mut ctl);
        // The simulated controller answered synchronously.
        let wp = Rirb::read_wp(&mut ctl);
        let r = rirb.read(&mut ctl, wp).expect("response");
        assert_eq!(r.resp, expected[i], "verb {i}");
        assert_eq!(r.codec, 0);
        assert!(!r.unsolicited);
    }
    // Pointers agree after the wraps: wp 1, 0, 1 in lockstep.
    assert_eq!(corb_rp(&mut ctl), corb.wp);
    assert_eq!(corb.wp, 1);
    assert_eq!(Rirb::read_wp(&mut ctl), rirb.rp);
}

#[test]
fn unsolicited_responses_are_routed_and_tagged() {
    let mut ctl = FakeController::new(0x3);
    let (corb, mut rirb) = ring_setup(&mut ctl);
    let mut tr = WalkTransport::new(&mut ctl, corb, rirb);
    // A solicited verb first, then an injected unsolicited on codec 1.
    let r = tr.send(0, 2, cmd(0, 2, GET_PARAMETER, 0x05)).unwrap();
    assert_eq!(r, 0x01);
    ctl.inject_unsol(1, 0x3A, 0x12);
    let wp = Rirb::read_wp(&mut ctl);
    let mut r = rirb.read(&mut ctl, wp).unwrap();
    assert!(!r.unsolicited);
    assert_eq!(r.codec, 0);
    r = rirb.read(&mut ctl, wp).unwrap();
    assert!(r.unsolicited);
    assert_eq!(r.codec, 1);
    assert_eq!(unsol_tag(r.resp), 0x3A);
    assert_eq!(unsol_subtag(r.resp), 0x12);
    // The response interrupt is pending and acknowledged by write-1-to-clear.
    assert!(rint_pending(&mut ctl));
    let sts = ctl.rd8(regs::RIRBSTS);
    rint_ack(&mut ctl, sts);
    assert!(!rint_pending(&mut ctl));
}

#[test]
fn sixteen_verbs_in_one_doorbell() {
    let mut ctl = FakeController::new(0x3);
    let (corb, rirb) = ring_setup(&mut ctl);
    let mut corb = corb;
    let mut rirb = rirb;
    // Queue sixteen verbs, then ring once: one doorbell for the batch.
    for _ in 0..16 {
        let rp = corb_rp(&mut ctl);
        corb.push(&mut ctl, rp, cmd(0, 2, GET_PARAMETER, 0x05)).unwrap();
    }
    let before = ctl.corbwp_writes;
    corb.doorbell(&mut ctl);
    assert_eq!(ctl.corbwp_writes, before + 1);
    let wp = Rirb::read_wp(&mut ctl);
    let mut n = 0;
    while let Some(r) = rirb.read(&mut ctl, wp) {
        assert_eq!(r.resp, 0x01);
        n += 1;
    }
    assert_eq!(n, 16);
    // RINTCNT counts responses since the last interrupt acknowledge.
    assert_eq!(rint_count(&mut ctl), 16);
}

// --- Test 4: connection lists and configuration defaults --------------------

#[test]
fn walk_decodes_connection_lists_and_config_defaults() {
    let mut ctl = FakeController::new(0x3);
    let (corb, rirb) = ring_setup(&mut ctl);
    let mut tr = WalkTransport::new(&mut ctl, corb, rirb);
    let a = codec::walk(&mut tr, 0).unwrap();

    // Short form list: HP pin 10 connects to selector 9.
    let hp = a.node(10).unwrap();
    assert_eq!(hp.conn_len, 1);
    assert_eq!(hp.conn[0], 9);
    // Range expansion: mixer 8 lists [4 independent, 6 range], which must
    // expand to 4, 5, 6 (spec 7.1.2: a range covers the previous
    // independent entry and the entry carrying the indicator).
    let mix = a.node(8).unwrap();
    assert_eq!(mix.conn_len, 3);
    assert_eq!(mix.conn[..3], [4, 5, 6]);
    // Long form list: ADC2 (7) uses the 16-bit entry form.
    let adc2 = a.node(7).unwrap();
    assert_eq!(adc2.conn_len, 1);
    assert_eq!(adc2.conn[0], 13);

    // Configuration defaults decode exactly (spec 7.3.3.31, Tables
    // 109-114).
    let hp_cfg = hp.config.unwrap();
    assert_eq!(hp_cfg.port_conn, 0); // jack
    assert_eq!(hp_cfg.location, 0x02); // external, front
    assert_eq!(hp_cfg.device, 2); // HP out
    assert_eq!(hp_cfg.conn_type, 1); // 1/8" jack
    assert_eq!(hp_cfg.color, 4); // green
    assert_eq!(hp_cfg.assoc, 0);
    assert_eq!(hp_cfg.seq, 0);
    let mic_cfg = a.node(13).unwrap().config.unwrap();
    assert_eq!(mic_cfg.port_conn, 2); // fixed device
    assert_eq!(mic_cfg.location, 0x10); // internal
    assert_eq!(mic_cfg.device, 0xA); // mic in
    assert_eq!(mic_cfg.conn_type, 7);
    assert_eq!(mic_cfg.color, 9);

    // Pin capabilities decode exactly.
    let hpc = hp.pin.unwrap();
    assert!(hpc.eapd);
    assert!(hpc.hp_drive);
    assert!(hpc.presence);
    assert!(hpc.out_cap);
    assert!(!hpc.in_cap);
    let micc = a.node(13).unwrap().pin.unwrap();
    assert!(micc.in_cap);
    assert!(!micc.out_cap);

    // Display codec: HDMI/DP pin capabilities.
    let d = codec::walk(&mut tr, 1).unwrap();
    let hdmi = d.node(7).unwrap().pin.unwrap();
    assert!(hdmi.hdmi);
    assert!(hdmi.hbr);
    assert!(!hdmi.dp);
    let dp = d.node(8).unwrap().pin.unwrap();
    assert!(dp.dp);
    assert!(!dp.hdmi);
}

// --- Test 5: path selection and the exact power-up verb list ----------------

#[test]
fn path_selection_prefers_unshared_dacs() {
    let mut ctl = FakeController::new(0x3);
    let (corb, rirb) = ring_setup(&mut ctl);
    let mut tr = WalkTransport::new(&mut ctl, corb, rirb);
    let a = codec::walk(&mut tr, 0).unwrap();
    let set = select_paths(&a);
    // Three output pins reach DACs (the mic is input only), ordered by
    // (association, sequence): HP seq 0, line seq 1, speaker seq 2.
    assert_eq!(set.n, 3);
    assert_eq!(set.paths[0].pin, 10);
    assert_eq!(set.paths[1].pin, 11);
    assert_eq!(set.paths[2].pin, 12);
    // HP takes the selector's first input (DAC1, nid 4); line is forced to
    // DAC2 (nid 5): the two analogue paths use different DACs.
    let hp = &set.paths[0];
    let line = &set.paths[1];
    assert_eq!(hp.dac, 4);
    assert_eq!(line.dac, 5);
    assert_eq!(hp.sel, Some((9, 0)));
    assert_eq!(line.chain_len, 1);
    assert_eq!(line.chain[0], 5);
    // Speaker goes through the mixer to a DAC.
    let spk = &set.paths[2];
    assert_eq!(spk.chain_len, 2);
    assert_eq!(spk.chain[0], 8);
    assert!(spk.dac == 4 || spk.dac == 5);

    // Display codec: three pins, three unshared digital converters.
    let d = codec::walk(&mut tr, 1).unwrap();
    let dset = select_paths(&d);
    assert_eq!(dset.n, 3);
    assert_eq!(dset.paths[0].dac, 4);
    assert_eq!(dset.paths[1].dac, 5);
    assert_eq!(dset.paths[2].dac, 6);
    for p in dset.paths[..3].iter() {
        assert_eq!(p.score, 1);
        assert_eq!(p.sel, None);
    }
}

#[test]
fn power_up_verb_list_is_exact() {
    let mut ctl = FakeController::new(0x3);
    let (corb, rirb) = ring_setup(&mut ctl);
    let mut tr = WalkTransport::new(&mut ctl, corb, rirb);
    let a = codec::walk(&mut tr, 0).unwrap();
    let set = select_paths(&a);
    let hp = &set.paths[0];
    assert_eq!(hp.pin, 10);
    assert_eq!(hp.dac, 4);
    // 48 kHz, 16-bit, stereo: format word 0x0011 (spec 3.7.1), output
    // stream 1, channel 0.
    let up = codec::power_upverbs(&a, hp, 0x0011, 1, 0).unwrap();
    let got: Vec<(u8, u8, u32)> =
        up.verbs[..up.n].iter().map(|v| (v.cad, v.nid, v.cmd)).collect();
    let want: Vec<(u8, u8, u32)> = vec![
        (0, 2, cmd(0, 2, PWR_SET, 0)),                   // AFG to D0
        (0, 4, cmd(0, 4, PWR_SET, 0)),                   // DAC1 to D0
        (0, 9, cmd(0, 9, PWR_SET, 0)),                   // selector to D0
        (0, 4, cmd_wide(0, 4, SET_STREAM_FMT, 0x0011)),  // DAC format
        (0, 4, cmd(0, 4, CONV_CTRL_SET, (1 << 4) | 0)),  // stream 1, chan 0
        (0, 4, cmd_wide(0, 4, SET_AMP, 0xB018)),         // DAC amp, offset 0x18
        (0, 10, cmd_wide(0, 10, SET_AMP, 0xB000)),       // HP amp, offset 0
        (0, 9, cmd(0, 9, CONN_SEL_SET, 0)),              // selector input 0
        (0, 10, cmd(0, 10, PIN_CTRL_SET, 0xC0)),         // H-Phn + out enable
        (0, 10, cmd(0, 10, EAPD_SET, 1 << 1)),           // EAPD on
    ];
    assert_eq!(got, want);

    // The speaker path exercises the mixer: its amplifier takes the
    // function group default (spec 7.3.4.10), and the pin has no EAPD.
    let spk = &set.paths[2];
    assert_eq!(spk.pin, 12);
    assert_eq!(spk.dac, 4);
    let up2 = codec::power_upverbs(&a, spk, 0x0011, 1, 0).unwrap();
    let got2: Vec<(u8, u8, u32)> =
        up2.verbs[..up2.n].iter().map(|v| (v.cad, v.nid, v.cmd)).collect();
    let want2: Vec<(u8, u8, u32)> = vec![
        (0, 2, cmd(0, 2, PWR_SET, 0)),                  // AFG to D0
        (0, 4, cmd(0, 4, PWR_SET, 0)),                  // DAC1 to D0
        (0, 8, cmd(0, 8, PWR_SET, 0)),                  // mixer to D0
        (0, 4, cmd_wide(0, 4, SET_STREAM_FMT, 0x0011)), // DAC format
        (0, 4, cmd(0, 4, CONV_CTRL_SET, (1 << 4) | 0)), // stream 1, chan 0
        (0, 4, cmd_wide(0, 4, SET_AMP, 0xB018)),        // DAC amp
        (0, 8, cmd_wide(0, 8, SET_AMP, 0xB010)),        // mixer amp, AFG default
        (0, 12, cmd_wide(0, 12, SET_AMP, 0xB010)),      // speaker amp, AFG default
        (0, 12, cmd(0, 12, PIN_CTRL_SET, 1 << 6)),      // out enable only
    ];
    assert_eq!(got2, want2);
}

// --- Test 6: PCM format words -----------------------------------------------

#[test]
fn pcm_format_words_match_spec_examples() {
    // Spec 3.7.1 golden words: TYPE 0, BASE bit 14, MULT 13:11, DIV 10:8,
    // BITS 7:4, CHAN 3:0.
    let f48 = Fmt { base44: false, mult: 0, div: 1, bits: 16, chans: 2 };
    let f44 = Fmt { base44: true, mult: 0, div: 1, bits: 16, chans: 2 };
    let f24 = Fmt { base44: false, mult: 0, div: 1, bits: 24, chans: 2 };
    let f96 = Fmt { base44: false, mult: 1, div: 1, bits: 16, chans: 2 };
    assert_eq!(fmt_encode(&f48), Some(0x0011));
    assert_eq!(fmt_encode(&f44), Some(0x4011));
    assert_eq!(fmt_encode(&f24), Some(0x0031));
    assert_eq!(fmt_encode(&f96), Some(0x0811));
    // Rates: base * (MULT+1) / DIV.
    assert_eq!(fmt_rate(0x0011), 48_000);
    assert_eq!(fmt_rate(0x4011), 44_100);
    assert_eq!(fmt_rate(0x0811), 96_000);
    // DIV 7 (/8) and CHAN 15 (16 channels) are defined encodings, not
    // reserved: only MULT 100b..111b and BITS 101b..111b are.
    let fdiv8 = Fmt { base44: false, mult: 0, div: 8, bits: 16, chans: 2 };
    assert_eq!(fmt_encode(&fdiv8), Some(0x0711));
    assert!(fmt_valid(0x0711));
    assert_eq!(fmt_rate(0x0711), 6_000);
    let f16ch = Fmt { base44: false, mult: 0, div: 1, bits: 16, chans: 16 };
    assert_eq!(fmt_encode(&f16ch), Some(0x001F));
    assert!(fmt_valid(0x001F));
    assert_eq!(fmt_words(0x001F), 16);
    // Reserved encodings are refused by the encoder and decode to rate 0.
    assert_eq!(fmt_encode(&Fmt { base44: false, mult: 5, div: 1, bits: 16, chans: 2 }), None);
    assert_eq!(fmt_encode(&Fmt { base44: false, mult: 0, div: 1, bits: 40, chans: 2 }), None);
    assert!(!fmt_valid(0x2811)); // MULT 101b reserved.
    assert_eq!(fmt_rate(0x2811), 0);
    assert!(!fmt_valid(0x0051)); // BITS 101b reserved.
    assert_eq!(fmt_words(0x0051), 0);
    // Words per sample block: bits * channels / 16.
    assert_eq!(fmt_words(0x0011), 2);
    assert_eq!(fmt_words(0x0031), 3);
    // Round trip.
    for v in [0x0011u16, 0x4011, 0x0031, 0x0811, 0x0711, 0x001F] {
        assert_eq!(fmt_encode(&fmt_decode(v)), Some(v));
    }
}

// --- Test 7: buffer descriptor list and DMA position ------------------------

#[test]
fn buffer_descriptor_list_and_position() {
    let mut ctl = FakeController::new(0x3);
    let (bdl_virt, bdl_phys) = ctl.dma.alloc(4 * 16, BUF_ALIGN).unwrap();
    assert_eq!(bdl_virt % BUF_ALIGN, 0);
    // Spec 3.6.2: two to 256 entries.
    assert!(Bdl::new(bdl_virt, bdl_phys, 1).is_none());
    assert!(Bdl::new(bdl_virt, bdl_phys, 257).is_none());
    let bdl = Bdl::new(bdl_virt, bdl_phys, 4).unwrap();
    assert_eq!(bdl.lvi(), 3);
    // Four entries, the last with IOC set.
    for i in 0..4u64 {
        let e = Bdle {
            addr: bdl_phys + i * 256,
            len: 256,
            ioc: i == 3,
        };
        assert!(bdle_valid(&e));
        bdle_write(&mut ctl, bdl_virt, i as usize, &e);
    }
    // Read the entries back straight from the DMA arena: 64-bit address,
    // 32-bit length, IOC in bit 0 of the flags word (spec 3.6.3).
    for i in 0..4usize {
        let off = i * 16;
        let lo = ctl.dma.read32(bdl_virt, off);
        let hi = ctl.dma.read32(bdl_virt, off + 4);
        let addr = (u64::from(hi) << 32) | u64::from(lo);
        assert_eq!(addr, bdl_phys + (i as u64) * 256);
        assert_eq!(ctl.dma.read32(bdl_virt, off + 8), 256);
        assert_eq!(ctl.dma.read32(bdl_virt, off + 12) & 1, (i == 3) as u32);
    }
    // Invalid entries are refused: misaligned, odd length, too short.
    assert!(!bdle_valid(&Bdle { addr: bdl_phys + 1, len: 256, ioc: false }));
    assert!(!bdle_valid(&Bdle { addr: bdl_phys, len: 3, ioc: false }));
    assert!(!bdle_valid(&Bdle { addr: bdl_phys, len: 0, ioc: false }));

    // Stream descriptor programming: CBL (sum of entry lengths), LVI,
    // format and BDL pointers land in the right registers; RUN starts and
    // stops the stream.
    let idx = 2u32;
    let sd = regs::SD_BASE0 + regs::SD_STRIDE * idx;
    apply_setup(
        &mut ctl,
        idx,
        &SdSetup {
            tag: 1,
            cbl: 1024,
            lvi: bdl.lvi(),
            fmt: 0x0011,
            bdl_phys,
            ioce: true,
        },
    );
    assert_eq!(ctl.rd32(sd), (1 << 20) | 0x10 | 0x08 | 0x04); // STRM, DEIE, FEIE, IOCE
    assert_eq!(ctl.rd32(sd + 8), 1024); // CBL
    assert_eq!(ctl.rd16(sd + 0x0C), 3); // LVI
    assert_eq!(ctl.rd16(sd + 0x12), 0x0011); // FMT
    assert_eq!(ctl.rd32(sd + 0x18), (bdl_phys as u32) & !0x7F); // BDPL
    assert_eq!(ctl.rd32(sd + 0x1C), (bdl_phys >> 32) as u32); // BDPU
    run(&mut ctl, idx);
    assert_eq!(ctl.rd32(sd) & 2, 2);
    stop(&mut ctl, idx);
    assert_eq!(ctl.rd32(sd) & 2, 0);

    // The play position comes from the DMA position buffer (spec 3.6.1:
    // Dword 2*n), never from an LPIB poll.
    let (pos_virt, _pos_phys) = ctl.dma.alloc(2 * 8, BUF_ALIGN).unwrap();
    ctl.dma.write32(pos_virt, 1 * 8, 0x0000_0200);
    assert_eq!(pos_read(&mut ctl, pos_virt, 1), 0x200);
    assert_eq!(pos_read(&mut ctl, pos_virt, 0), 0);
}

// --- Test 8: interrupt status decode and stream bit mapping ------------------

#[test]
fn interrupt_status_and_stream_bit_mapping() {
    // INTSTS: GIS bit 31, CIS bit 30, SIS bits 29:0 (spec 3.3.15).
    let raw = (1 << 31) | (1 << 30) | (1 << 5) | (1 << 2);
    let st = intsts_decode(raw);
    assert!(st.gis);
    assert!(st.cis);
    assert_eq!(st.sis, (1 << 5) | (1 << 2));
    assert!(!intsts_decode(0).gis);
    // INTCTL encode/decode round trip (spec 3.3.14).
    let ctl = intctl_encode(true, true, 0b1010);
    assert_eq!(ctl & (1 << 31), 1 << 31); // GIE
    assert_eq!(ctl & (1 << 30), 1 << 30); // CIE
    assert_eq!(ctl & 0x0FFF_FFFF, 0b1010);
    let (gie, cie, sie) = intctl_decode(ctl);
    assert!(gie && cie);
    assert_eq!(sie, 0b1010);
    // Stream bit positions: inputs first, then outputs, then
    // bidirectional (spec 3.3.14). With 2 in and 2 out, output stream 1
    // is bit 3.
    assert_eq!(stream_bit_pos(StreamKind::In, 0, 2, 2), Some(0));
    assert_eq!(stream_bit_pos(StreamKind::In, 1, 2, 2), Some(1));
    assert_eq!(stream_bit_pos(StreamKind::Out, 0, 2, 2), Some(2));
    assert_eq!(stream_bit_pos(StreamKind::Out, 1, 2, 2), Some(3));
    assert_eq!(stream_bit_pos(StreamKind::Bidi, 0, 2, 2), Some(4));
    assert_eq!(stream_bit_pos(StreamKind::Out, 2, 2, 2), None);
    // Stream status decode and write-1-to-clear acknowledgement.
    let sts = sd_sts_decode(0x08 | 0x10); // FIFOE | DESE
    assert!(sts.fifoe && sts.dese);
    assert!(!sts.bcis && !sts.fifordy);
    assert_eq!(sd_sts_ack(sts), 0x18);
    // RIRB status: RIRBOIS bit 2, RINTFL bit 0 (spec 3.3.30).
    let (ois, rintfl) = rirb_sts_decode(0x05);
    assert!(ois && rintfl);
    assert_eq!(rirb_sts_ack(ois, rintfl), 0x05);
    // GSTS.FSTS is bit 1, write-1-to-clear (spec 3.3.10).
    assert_eq!(gsts_fsts_ack(), 0x2);
}
