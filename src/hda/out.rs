//! The HD Audio output the mixer feeds, on the Wyse.
//!
//! The codec walk ends with an output path: a pin, the widgets behind it, and a
//! DAC to feed it. This module binds that DAC to one output stream, lays a ring of
//! period buffers in coherent memory, and refills the period the controller has
//! just finished playing from [`crate::sound::pull`] in that stream's
//! buffer-completion message. The mixer sees an output like any other; this driver
//! sees the mixer as the only source of samples it has, and knows nothing about
//! streams, volumes or programs.
//!
//! # Where the work runs, and what it costs
//!
//! [`crate::hda::kern`] routes the controller's message away from core 0 (MSI-X if
//! the function has entries, else MSI, to the quietest core that is not the boot
//! core), and every sample this driver moves is moved by that message. At the
//! mixer's rate a period is 10 ms, so a running stream costs one message and one
//! refill per period: 100 a second, none of them on core 0. A refill is one mixer
//! render written straight into the period the controller has just finished with,
//! timed in TSC ticks; `report` prints the average when the stream stops, which is
//! the number to read against the 10 ms the period has to fit inside.
//!
//! Nothing is left running. A ring of silence means nothing is playing, so RUN
//! comes off and the stream's interrupt enable comes off with it: while the mixer
//! has no data this driver takes no messages and no timer wake at all. Starting
//! costs one fill of the ring, on the core that runs the run loop, and after that
//! samples move only on the message.
//!
//! Spec references are the Intel High Definition Audio Specification 1.0a: the
//! stream descriptor sequence is 3.3.35 onwards, the buffer descriptor list is
//! 3.6.2 and 3.6.3, the format word is 3.7.1, and the interrupt bits are 3.3.14,
//! 3.3.15 and 3.3.36.

use core::sync::atomic::{AtomicU64, AtomicU8, Ordering::Relaxed};

use crate::hda::codec;
use crate::hda::codec::MAX_PATHS;
use crate::hda::MAX_POWER_VERBS;
use crate::hda::irq as hiq;
use crate::hda::regs as R;
use crate::hda::stream as hs;
use crate::hda::{kern, Regs};
use crate::sound;
use crate::{println, timer};

/// The mixer's rate, which is what the stream is programmed for, so no stream
/// reaching this output needs resampling.
const RATE: u32 = 48_000;
/// Frames in a period: 10 ms at 48 kHz. s16 stereo, so 1920 bytes.
const PERIOD: usize = 480;
const BYTES: usize = PERIOD * 4;
/// Periods in the ring. Four of them is the 40 ms the driver allows itself to ride
/// out a stall, and the same 40 ms of silence it waits before calling a stream idle
/// and taking RUN off it.
const RING: usize = 4;
const ALL: usize = BYTES * RING;
/// 48 kHz, multiplier 1, divisor 1, 16-bit, 2 channels (spec 3.7.1).
const FMT: u16 = 0x0011;
/// The link stream the DAC is bound to. Zero means unbound (spec 3.3.35 STRM), so
/// the driver takes the first one that is not.
const TAG: u8 = 1;
/// Tags the driver numbers its jack reports from. Low enough to leave the whole
/// upper half of the six-bit field to anything the BIOS armed and this driver did
/// not, and the tags it uses are the first `n` above this (spec 7.3.3.14).
const TAG_BASE: u8 = 8;
/// Budget for each of the two stream-reset read-backs. The specification bounds
/// nothing here; this is the same ceiling [`hs::T_SRST_US`] puts on the sequence.
const T_SRST: u64 = 1_000;
/// Budget for the rate query's answer. A codec that has just answered a dozen verbs
/// in 20 ms will answer this one in far less than half a millisecond.
const T_QUERY: u64 = 500;

/// Where the output is. `DEAD` covers both "this machine has no output path" and
/// "the path would not come up": either way the null output stays, and nothing here
/// is armed again this boot.
const S_DEAD: u8 = 0;
const S_RESET1: u8 = 1;
const S_RESET0: u8 = 2;
const S_ARMED: u8 = 3;
const S_RUN: u8 = 4;
const S_QUERY: u8 = 5;

static PHASE: AtomicU8 = AtomicU8::new(S_DEAD);
static TRIED: AtomicU8 = AtomicU8::new(0);
/// The mixer's id for this output, the stream's register-set index, and the bit its
/// completion sets in INTCTL and INTSTS (spec 3.3.14: the index is the bit).
static OUT: AtomicU64 = AtomicU64::new(u64::MAX);
static DESC: AtomicU64 = AtomicU64::new(0);
static BIT: AtomicU64 = AtomicU64::new(0);
/// The ring and its descriptor list, virtual and bus address of each. The kernel is
/// identity-mapped, so the two are one number: what the BDL entry holds is what the
/// mixer writes.
static BUF: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static BDL: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// The period the next completion will owe, and the completions since the ring held
/// nothing but silence.
static NEXT: AtomicU8 = AtomicU8::new(0);
static QUIET: AtomicU8 = AtomicU8::new(0);
/// Deadline of the reset read-back in flight, and the numbers behind the average:
/// refills done, the TSC ticks they took, starts, and the stream errors seen.
static UNTIL: AtomicU64 = AtomicU64::new(0);
static FILL: AtomicU64 = AtomicU64::new(0);
static TICKS: AtomicU64 = AtomicU64::new(0);
static STARTS: AtomicU64 = AtomicU64::new(0);
static FAULTS: AtomicU64 = AtomicU64::new(0);
/// Completions that arrived for this stream while it was not running. There should
/// be none: stopping clears the arm bit, so an unarmed stream has no reason to raise
/// a message. Counted rather than assumed, because an output that wakes its core
/// while nothing plays is the exact thing this driver must not do.
static SPURIOUS: AtomicU64 = AtomicU64::new(0);
/// Refill cost since boot, so `sound` can be asked at any time and the average it
/// prints is over everything the stream has played rather than its last run.
static ALL_FILL: AtomicU64 = AtomicU64::new(0);
static ALL_TICKS: AtomicU64 = AtomicU64::new(0);
/// A line the message wants on the console. The console belongs to core 0 while the
/// run loop is on it, so the handler sets this and the next lap prints it; one bit,
/// so a handler that finds it already set has nothing new to say.
static LINE: AtomicU8 = AtomicU8::new(0);
static LINE_TICKS: AtomicU64 = AtomicU64::new(0);
static LINE_FILL: AtomicU64 = AtomicU64::new(0);
/// The codec's PCM_SIZES_SUPP answer (bit 63 set once it has arrived), the codec
/// address and the two widget numbers the report line prints, and the conversion
/// index the rate list gave for 48 kHz.
static SIZES: AtomicU64 = AtomicU64::new(0);
static CAD: AtomicU64 = AtomicU64::new(0);
static PIN: AtomicU64 = AtomicU64::new(0);
static DAC: AtomicU64 = AtomicU64::new(0);
static CONV: AtomicU64 = AtomicU64::new(0);
/// Answers the arm batch still owes, and how many have been taken.
static ARM_TOTAL: AtomicU8 = AtomicU8::new(0);
static ARM_DONE: AtomicU8 = AtomicU8::new(0);
/// The widget the rate query was aimed at, for the line that says what answered.
static QNID: AtomicU64 = AtomicU64::new(0);
// --- What is plugged in, and which pin the stream is driven out of -------------
//
// The path the stream is driven out of is the chooser's answer for the pins that
// can report their own state, so it is a decision with an expiry date: pulling a
// plug out changes it. The driver therefore arms every pin that can speak
// (spec 7.3.3.14) once, at attach, and each one's answer - the sense word of spec
// 7.3.3.15 - is kept beside it. A jack event arrives as an unsolicited response,
// which names its pin by tag and nothing else, and the answer to acting on it is
// a fresh sense read of that pin and a new decision.
//
// Cost: one verb per pin at attach, then nothing at all until a plug moves -
// `lap` reads one counter to find out whether anything moved, and a codec with
// nothing to say leaves it at zero. A plug event costs one sense verb, and a
// route change costs one power-up batch on the doorbell. None of it is on core 0:
// the message is aimed at the interrupt core and the verbs are rung from the lap
// that reads the event.
/// Pin the stream is driven out of now, by its number, so `report` can say which
/// socket the machine decided on.
static LIVE_ROLE: AtomicU64 = AtomicU64::new(0);
/// The pins the driver armed, in the order it gave them tags, and what each last
/// said. `ARMED` is zero until the batch is through.
static ARMED: AtomicU8 = AtomicU8::new(0);
static ARM_PIN: [AtomicU64; MAX_PATHS] = [const { AtomicU64::new(0) }; MAX_PATHS];
static ARM_SENSE: [AtomicU64; MAX_PATHS] = [const { AtomicU64::new(0) }; MAX_PATHS];
/// Answers still expected from the arm batch, and the pin the next one is for.
static ARM_ASK: AtomicU8 = AtomicU8::new(0);
/// A sense read outstanding after a jack event, as the slot it is for, plus one;
/// zero for none. One at a time, because a route only has to be re-decided once
/// however many plugs moved.
static ASK_SLOT: AtomicU8 = AtomicU8::new(0);
/// Four verbs outstanding for a display sink's ELD header, and the answer store
/// (spec 7.3.3.34: one byte per Get ELD Data verb, bit 31 of every one of them
/// the valid flag). Only read when the display is what the stream is driven into,
/// because it is only then that anything depends on it.
static ELD_PIN: AtomicU64 = AtomicU64::new(0);
static ELD_ANS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Answers still expected from the ELD query.
static ELD_LEFT: AtomicU8 = AtomicU8::new(0);
/// Jack events seen, and route changes made from them: the numbers a listener who
/// moved a plug wants next to the sound they heard.
static JACKS: AtomicU64 = AtomicU64::new(0);
static SWITCHES: AtomicU64 = AtomicU64::new(0);
/// Whether the path table is the one the stream is using. Written once at attach.
static PATHS: Paths = Paths::new();

/// A `PathSet` in a static. One writer - the lap that attached the output - and
/// readers on both the message's core and the run loop, all of them after the
/// `ARMED`/`PHASE` flags that publish it, which is what orders them.
struct Paths(core::cell::UnsafeCell<Option<codec::PathSet>>);
// Safety: written once, before the pointer to it is ever handed to another core,
// and read-only afterwards.
unsafe impl Sync for Paths {}
impl Paths {
    const fn new() -> Self {
        Paths(core::cell::UnsafeCell::new(None))
    }
    fn set(&self, p: codec::PathSet) {
        unsafe { *self.0.get() = Some(p) };
    }
    fn get(&self) -> Option<codec::PathSet> {
        unsafe { *self.0.get() }
    }
}

/// Stand this machine's output path up as a mixer output: take the path the walk
/// found, bring the stream descriptor out of reset, bind the DAC to it, hand the
/// controller the ring, and register. Once per boot, from the run loop, after the
/// walk has published what it found.
///
/// Cost, once: two page allocations, one stream reset (two read-backs over at most
/// a couple of laps), four descriptor writes, and a dozen verbs whose answers the
/// next message reads and throws away. Nothing on any later path.
pub fn attach() {
    // The run loop calls this on every lap, from before the walk has published and
    // for ever after. It settles the question once the answer is final either way,
    // and not at all while there is still a chance the walk will answer: a heap
    // momentarily spoken for must not cost the machine its output.
    if TRIED.load(Relaxed) != 0 || kern::walk_failed() {
        return;
    }
    let Some((info, in_streams, out_streams)) = kern::walked() else {
        return;
    };
    let paths = codec::select_paths(info);
    if paths.n == 0 {
        TRIED.store(1, Relaxed);
        println!("hda: no output path in the codec; sound stays mixed and dropped");
        return;
    }
    let path = &paths.paths[0];
    let Some(bit) = hiq::stream_bit_pos(hiq::StreamKind::Out, 0, in_streams, out_streams) else {
        TRIED.store(1, Relaxed);
        println!("hda: the controller has no output stream; sound stays mixed and dropped");
        return;
    };
    // Three pages out of the same pool the codec rings came from, page-aligned, so
    // the alignment the descriptor list asks for is already had. A `None` here is
    // the heap being spoken for on another core, and the next lap asks again.
    let (Some(regs), Some(bdl), Some(buf)) = (kern::window(), kern::alloc(1), kern::alloc(2)) else {
        return;
    };
    if buf % hs::BUF_ALIGN as u64 != 0 || bdl % hs::BUF_ALIGN as u64 != 0 {
        TRIED.store(1, Relaxed);
        println!("hda: output: the ring came back misaligned; sound stays mixed and dropped");
        return;
    }
    let _ = regs;
    TRIED.store(1, Relaxed);
    let desc = R::sd_index_out(0, in_streams);
    DESC.store(desc as u64, Relaxed);
    BIT.store(bit as u64, Relaxed);
    BUF[0].store(buf, Relaxed);
    BUF[1].store(buf, Relaxed);
    BDL[0].store(bdl, Relaxed);
    BDL[1].store(bdl, Relaxed);
    CAD.store(u64::from(info.cad), Relaxed);
    PIN.store(u64::from(path.pin), Relaxed);
    DAC.store(u64::from(path.dac), Relaxed);
    // The one thing this driver cannot know is which entry of this codec's rate list
    // 48 kHz is, and Set Conversion takes the entry rather than the rate (see
    // `conv_index`). So it asks, once, and the answer arrives in a message. The
    // widget asked is the DAC when it carries its own format information and the
    // Audio Function Group when it does not, which is what widget caps bit 6 means
    // (spec 7.3.4.6: a converter without SFCG inherits the function group's).
    // Both widgets, in that order, in one batch: the converter first because its own
    // list is the one that binds, and the Audio Function Group behind it because a
    // converter that carries its own format information need not fill the parameter
    // in (spec 7.3.4.6, widget caps bit 6) and some codecs answer zero there.
    let nid = if info.node(path.dac).is_some_and(|n| n.caps.fmt_override) {
        path.dac
    } else {
        info.afg
    };
    QNID.store(u64::from(nid), Relaxed);
    // Armed before the verbs are sent, not after: the answers can be in the ring and
    // read by the message before this call returns, and a handler that finds the
    // output not yet asking would throw them away.
    UNTIL.store(timer::deadline_us(T_QUERY), Relaxed);
    PHASE.store(S_QUERY, Relaxed);
    let ask: [u32; 8] = core::array::from_fn(|i| {
        crate::hda::corb::cmd(info.cad, path.dac, crate::hda::corb::GET_PARAMETER, i as u8)
    });
    if !kern::verbs_batch(info.cad, &ask) {
        println!("hda: output: the codec would not take the rate query");
        PHASE.store(S_DEAD, Relaxed);
    }
}

/// The response to the rate query, from the message that read the RIRB. Only the
/// low half of PCM_SIZES_SUPP matters: it is the mask of sample rates.
#[cfg(feature = "wyse")]
pub fn answered(taken: u64, resp: &[u32; 8]) {
    if taken == 0 {
        return;
    }
    // The arm batch's answers come whatever phase the stream is in, because
    // arming is not on the path to running: the stream does not wait for the pins
    // to say what is in them, and a jack event later re-reads one pin anyway.
    let taken = taken.min(8) as usize;
    arm_answers(resp, taken);
    ask_answer(resp, taken);
    eld_answer(resp, taken);
    if PHASE.load(Relaxed) != S_QUERY {
        return;
    }
    // The first answer that named any rates. A widget that answers this query with
    // zero has no list to index into, which is recorded here as a zero mask and
    // handled by `step_query`; a message that found nothing in the ring is not an
    // answer at all and is left for the next look.
    let mask = resp[..taken.min(8) as usize]
        .iter()
        .find(|r| **r & 0xFFFF != 0)
        .copied()
        .unwrap_or(0);
    SIZES.store((1u64 << 63) | u64::from(mask), Relaxed);
}

/// Hand an answer of the arm batch to the slot it belongs to. The batch is
/// `Set Unsolicited` then `Get Pin Sense` per pin, so every even answer is a Set
/// acknowledge and every odd one the sense word of the pin before it; the ring
/// keeps the order the verbs were sent in (spec 4.4.1.3).
fn arm_answers(resp: &[u32; 8], taken: usize) {
    let total = ARM_TOTAL.load(Relaxed);
    let mut at = ARM_DONE.load(Relaxed);
    if total == 0 || at >= total {
        return;
    }
    let mut i = 0;
    while i < taken && at < total {
        if at & 1 == 1 {
            // Bit 32 says this slot has an answer; a sense word of zero is an
            // answer, not a silence, and the chooser has to be able to tell a pin
            // read empty from a pin never read.
            ARM_SENSE[(at / 2) as usize].store(0x1_0000_0000 | u64::from(resp[i]), Relaxed);
        }
        at += 1;
        i += 1;
    }
    ARM_DONE.store(at, Relaxed);
}

/// The answer to the one sense read a jack event asked for. One outstanding at a
/// time, and it is the last response of the batch that carried it, which is the
/// only reason the answer can be picked out at all.
fn ask_answer(resp: &[u32; 8], taken: usize) {
    let slot = ASK_SLOT.load(Relaxed);
    if slot == 0 {
        return;
    }
    ASK_SLOT.store(0, Relaxed);
    ARM_SENSE[(slot - 1) as usize].store(0x1_0000_0000 | u64::from(resp[taken - 1]), Relaxed);
}

/// The four answers to a display sink's ELD header, taken from the tail of the
/// batch that carried them. Kept whole or not at all: four bytes are the minimum
/// that says whether the rest of the structure is there to read.
fn eld_answer(resp: &[u32; 8], taken: usize) {
    let left = ELD_LEFT.load(Relaxed);
    if left == 0 || (left as usize) < taken.min(4) {
        return;
    }
    if taken < 4 {
        return;
    }
    // Bit 32 again says "an answer arrived", the same convention as the armed
    // pins' sense words: an ELD byte of zero is a real byte.
    for (i, a) in resp[taken - 4..taken].iter().enumerate() {
        ELD_ANS[i].store(0x1_0000_0000 | u64::from(*a), Relaxed);
    }
    ELD_LEFT.store(0, Relaxed);
    let eld = codec::Eld::decode(&[
        ELD_ANS[0].load(Relaxed) as u32,
        ELD_ANS[1].load(Relaxed) as u32,
        ELD_ANS[2].load(Relaxed) as u32,
        ELD_ANS[3].load(Relaxed) as u32,
    ]);
    let pin = ELD_PIN.load(Relaxed) as u8;
    if !eld.valid {
        println!("hda: output: pin {pin:#04x} says the display's ELD is not in the codec");
    } else if eld.canned() {
        println!("hda: output: pin {pin:#04x}: the display's ELD is the codec's own placeholder, not a sink's");
    } else {
        println!(
            "hda: output: pin {pin:#04x}: display ELD ver {ver}, {sad} short audio descriptor(s) from byte {start}, connector type {conn}",
            ver = eld.ver,
            sad = eld.sad_count,
            start = eld.sad_start(),
            conn = eld.conn_type,
        );
    }
}

/// What the pins last said, as the chooser wants it: a pin never read is absent
/// from the table rather than read empty, which is the difference between a codec
/// that cannot tell and one that has told the driver to move.
fn sense_table(set: &codec::PathSet) -> [codec::Sense; MAX_PATHS] {
    let mut list = [codec::Sense { nid: 0, resp: 0 }; MAX_PATHS];
    let armed = ARMED.load(Relaxed) as usize;
    for p in &set.paths[..set.n] {
        // A slot whose sense word is still zero was never answered: no pin answers
        // a sense query with nothing and also has a jack, and the chooser treats an
        // unread pin as unknown rather than empty.
        let Some(s) = (0..armed).find(|s| {
            ARM_PIN[*s].load(Relaxed) as u8 == p.pin && ARM_SENSE[*s].load(Relaxed) >> 32 != 0
        }) else {
            continue;
        };
        if let Some(at) = list.iter().position(|x| x.nid == 0) {
            list[at] = codec::Sense {
                nid: p.pin,
                resp: ARM_SENSE[s].load(Relaxed) as u32,
            };
        }
    }
    list
}

/// Arm every pin of the chosen set that can report, and read what is in it now.
/// One batch, at attach: two verbs per pin, one doorbell.
fn arm(info: &codec::CodecInfo, set: &codec::PathSet) {
    let rep = codec::report_verbs(info, set, TAG_BASE);
    let senses = rep.senses();
    if senses == 0 {
        println!("hda: output: no pin of this codec can say what is plugged into it");
        return;
    }
    for s in 0..senses {
        ARM_PIN[s].store(u64::from(rep.tag_pin[s]), Relaxed);
        ARM_SENSE[s].store(0, Relaxed);
    }
    ARMED.store(senses as u8, Relaxed);
    ARM_TOTAL.store((senses * 2) as u8, Relaxed);
    ARM_DONE.store(0, Relaxed);
    if !kern::verbs_batch(info.cad, &rep.cmds[..rep.n]) {
        println!("hda: output: the codec would not take the jack-report batch");
        ARMED.store(0, Relaxed);
        ARM_TOTAL.store(0, Relaxed);
    }
}

/// A jack moved. Take the events, ask the pin that raised one what is in its
/// socket now, and let the answer re-decide the route on the lap after. Costs one
/// verb per event, and a codec raising nothing costs this whole function one load.
fn jacks() {
    let (q, n) = kern::unsol_take();
    if n == 0 {
        return;
    }
    JACKS.fetch_add(n as u64, Relaxed);
    let Some(info) = kern::codec_info() else { return };
    let armed = ARMED.load(Relaxed) as usize;
    for r in &q[..n] {
        // The tag is bits 31:26 and the sub tag - 0 for a presence or ELD event -
        // bits 25:21 (spec 7.3.3.14, Figure 69). Tags were handed out in armed-slot
        // order, so the tag is the slot.
        if (r >> 21) & 0x1F != 0 {
            continue;
        }
        let tag = (*r >> 26) as u8;
        if tag < TAG_BASE {
            continue;
        }
        let slot = (tag - TAG_BASE) as usize;
        let Some(pin) = ARM_PIN.get(slot).map(|p| p.load(Relaxed) as u8).filter(|p| *p != 0) else {
            continue;
        };
        if slot >= armed || ASK_SLOT.load(Relaxed) != 0 {
            continue;
        }
        // The pin has said something; what it said is only in Get Pin Sense, and
        // the event's own word carries the presence bit too (spec 7.3.3.14 says
        // the codec may, and this driver does not trust a bit it has not read).
        ASK_SLOT.store(slot as u8 + 1, Relaxed);
        let ask = [crate::hda::corb::cmd(info.cad, pin, crate::hda::corb::PIN_SENSE, 0)];
        if !kern::verbs_batch(info.cad, &ask) {
            ASK_SLOT.store(0, Relaxed);
        }
    }
}

/// Read a display sink's ELD header when the stream is driven into one, once per
/// display. Four verbs of one batch, on the lap after the path became a display
/// so it cannot interleave with the re-route batch whose answers it would have to
/// share a tail with. Nothing else asks, because nothing else depends on it: the
/// gate that decides whether the pin is an output at all is the ELD-valid bit of
/// Get Pin Sense, which the arm batch and every jack event already read.
fn ask_eld() {
    let Some(set) = PATHS.get() else { return };
    let Some(path) = set.paths[..set.n].iter().find(|p| p.pin == PIN.load(Relaxed) as u8) else {
        return;
    };
    if path.role != codec::Port::DigitalDisplay || ELD_LEFT.load(Relaxed) != 0 {
        return;
    }
    if ELD_PIN.load(Relaxed) as u8 == path.pin && ELD_ANS[0].load(Relaxed) >> 32 != 0 {
        return;
    }
    let Some(info) = kern::codec_info() else { return };
    let verbs = codec::eld_verbs(info.cad, path.pin);
    ELD_PIN.store(u64::from(path.pin), Relaxed);
    ELD_LEFT.store(4, Relaxed);
    if !kern::verbs_batch(info.cad, &verbs) {
        ELD_LEFT.store(0, Relaxed);
    }
}

/// Re-decide which pin the stream drives, now that a pin has said something. If
/// the answer is a different one, the DAC behind it is different too, so the
/// whole path is powered and wired again in one batch and the stream tag moves
/// with it; the ring and the descriptor list do not change, so no sample is
/// re-filled and the controller does not notice anything but the wires.
fn redecide() {
    let Some(set) = PATHS.get() else { return };
    let Some(info) = kern::codec_info() else { return };
    let list = sense_table(&set);
    let Some(want) = codec::choose_path(&set, &list) else {
        return;
    };
    let want = *want;
    if want.pin == PIN.load(Relaxed) as u8 {
        return;
    }
    let conv = CONV.load(Relaxed) as u8;
    let Ok(up) = codec::power_upverbs(info, &want, FMT, TAG, conv) else {
        return;
    };
    let mut cmds = [0u32; MAX_POWER_VERBS];
    let n = up.n.min(MAX_POWER_VERBS);
    for (c, pv) in cmds[..n].iter_mut().zip(&up.verbs[..n]) {
        *c = pv.cmd;
    }
    if !kern::verbs_batch(info.cad, &cmds[..n]) {
        println!("hda: output: the codec would not take the re-route batch");
        return;
    }
    let old = PIN.load(Relaxed) as u8;
    PIN.store(u64::from(want.pin), Relaxed);
    DAC.store(u64::from(want.dac), Relaxed);
    LIVE_ROLE.store(u64::from(want.role.rank()), Relaxed);
    SWITCHES.fetch_add(1, Relaxed);
    // The conversion index is the one the attach-time query named, and it is
    // re-used here: every converter of one function group indexes the function
    // group's list the same way (spec 7.3.4.6), which is what makes the number
    // portable from one DAC to the next. A codec whose converters each carry
    // their own list - caps bit 6, a different rate mask per DAC - would need
    // the query rung again, and the line says which converter was taken.
    let own = info
        .node(want.dac)
        .is_some_and(|nd| nd.caps.fmt_override);
    println!(
        "hda: output: jack on pin {old:#04x}, stream now on pin {pin:#04x} ({role}) through dac {dac:#04x}{own}",
        pin = want.pin,
        role = want.role,
        dac = want.dac,
        own = if own { ", its own rate list" } else { "" },
    );
}

/// The rate query's answer, the conversion index it names for 48 kHz, the verbs
/// that say so, and the stream out of reset. All on the run loop's core, because
/// that is the core the command ring's write pointer belongs to.
fn step_query() {
    // The message reads the ring too, and the two do not wait for each other: a
    // response that landed between one lap and the next is taken here rather than
    // left to a message that has already been and gone.
    if SIZES.load(Relaxed) >> 63 == 0 {
        let (taken, resp) = kern::rirb_take();
        answered(taken, &resp);
    }
    let sizes = SIZES.load(Relaxed);
    if sizes >> 63 == 0 {
        if timer::now() >= UNTIL.load(Relaxed) {
            println!("hda: output: the codec never answered the rate query");
            PHASE.store(S_DEAD, Relaxed);
        }
        return;
    }
    let rates = (sizes & 0xFFFF) as u32;
    // A widget that answers this query with nothing has no rate list to index into,
    // so index 0 is the only conversion it can be given and the stream's own format
    // word is what sets the rate. A widget that answers with a list which does not
    // contain the mixer's rate cannot play that rate at all, and says so.
    let conv = if rates == 0 {
        // The widget claims its own format information and still answers the rate
        // query with nothing, so there is no list to count along and no way to know
        // what entry 0 is. Entry 0 is where a widget's own reset leaves it (spec
        // 7.3.3.11), and writing any other number is a guess this driver can make
        // worse: QEMU's own output codec stops producing sound altogether when
        // pointed at an entry its list has not got. The conversion is therefore left
        // alone and the stream is played at whatever the codec's first entry is,
        // which the line below says out loud rather than hiding.
        println!(
            "hda: output: widget {nid:#x} named no rate list at all; the conversion stays at entry 0, where its reset leaves it, and {RATE} Hz rests on the stream's format word",
            nid = QNID.load(Relaxed) as u8,
        );
        0
    } else {
        match codec::conv_index(rates, RATE) {
            Some(c) => c,
            None => {
                println!(
                    "hda: output: widget {nid:#x} cannot do {RATE} Hz (rate mask {rates:#06x}); sound stays mixed and dropped",
                    nid = QNID.load(Relaxed) as u8,
                );
                PHASE.store(S_DEAD, Relaxed);
                return;
            }
        }
    };
    CONV.store(u64::from(conv), Relaxed);
    let Some(info) = kern::codec_info() else {
        PHASE.store(S_DEAD, Relaxed);
        return;
    };
    let paths = codec::select_paths(info);
    let path = &paths.paths[0];
    // The function group and the widgets on the path to D0, the DAC's format and
    // its binding to this link stream with the conversion index beside it, the
    // amplifiers open, the pin driving out. The answers land in the RIRB, where the
    // message that got here already knows to throw them away.
    let mut cmds = [0u32; MAX_POWER_VERBS];
    let n = match codec::power_upverbs(info, path, FMT, TAG, conv) {
        Ok(up) => {
            let n = up.n.min(MAX_POWER_VERBS);
            for (c, pv) in cmds[..n].iter_mut().zip(&up.verbs[..n]) {
                *c = pv.cmd;
            }
            n
        }
        Err(e) => {
            println!("hda: output: no power-up list: {e:?}");
            PHASE.store(S_DEAD, Relaxed);
            return;
        }
    };
    if !kern::verbs_batch(info.cad, &cmds[..n]) {
        println!("hda: output: the codec would not take the power-up batch");
        PHASE.store(S_DEAD, Relaxed);
        return;
    }
    // Every pin that can say what is in it is armed here, once, and read once: the
    // batch's second verb per pin is the sense query, so the first answer about a
    // jack needs no second round trip.
    arm(info, &paths);
    let Some(mut regs) = kern::window() else {
        PHASE.store(S_DEAD, Relaxed);
        return;
    };
    let desc = DESC.load(Relaxed) as u32;
    // Spec 3.3.35: RUN clear, SRST set, and the two read-backs in the laps that
    // follow, one register read each.
    let v = regs.read32(R::sd_ctl(desc));
    regs.write32(R::sd_ctl(desc), (v & !R::SD_CTL_RUN) | R::SD_CTL_SRST);
    UNTIL.store(timer::deadline_us(T_SRST), Relaxed);
    PHASE.store(S_RESET1, Relaxed);
    // What the mixer calls this output. The key is what `sound output hda` and the
    // saved preference match on, and `auto` says it is the machine's own.
    OUT.store(u64::from(sound::register("hda", "Built-in audio", RATE)), Relaxed);
    PATHS.set(paths);
    LIVE_ROLE.store(u64::from(path.role.rank()), Relaxed);
    println!(
        "hda: output: codec {cad:#04x} pin {pin:#04x} ({role}) dac {dac:#04x} on {n} verb(s), stream {desc} at {RATE} Hz on entry {conv} {clause}, {RING} x {BYTES} B periods, refilled on core {core}",
        cad = info.cad,
        pin = path.pin,
        role = path.role,
        dac = path.dac,
        core = kern::irq_core(),
        clause = rate_clause(),
    );
}
/// Whether the conversion written came from a list the codec named or only from the
/// stream's own format word, said the way the attach line wants it.
fn rate_clause() -> &'static str {
    let sizes = SIZES.load(Relaxed);
    if sizes >> 63 != 0 && (sizes & 0xFFFF) != 0 {
        "of the codec's rate list"
    } else {
        "with no rate list from the codec"
    }
}

/// One look at the output from the run loop: the line a stop left for the console,
/// the two reset read-backs, and the start when the mixer has something for a
/// stream that is standing still. On a machine with no output this is one load of
/// one byte and a compare.
pub fn lap() {
    report();
    // One counter, and the common answer is that it is empty.
    if ARMED.load(Relaxed) != 0 {
        jacks();
        if ASK_SLOT.load(Relaxed) == 0 {
            redecide();
            ask_eld();
        }
    }
    match PHASE.load(Relaxed) {
        S_QUERY => step_query(),
        S_RESET1 | S_RESET0 => step_reset(),
        S_ARMED => {
            // The mixer's own count first, because taking its lock to find an empty
            // list on every lap of an idle machine is the cost this avoids.
            if sound::open_streams() != 0 && sound::busy() {
                start();
            }
        }
        _ => {}
    }
}

/// The stream reset read-backs: one register read per call, and a deadline that
/// gives up in a millisecond rather than arming a stream that will not start.
fn step_reset() {
    let Some(mut regs) = kern::window() else {
        PHASE.store(S_DEAD, Relaxed);
        return;
    };
    let desc = DESC.load(Relaxed) as u32;
    let ctl = regs.read32(R::sd_ctl(desc));
    let want = PHASE.load(Relaxed) == S_RESET1;
    if (ctl & R::SD_CTL_SRST != 0) != want {
        if timer::now() >= UNTIL.load(Relaxed) {
            println!("hda: output: stream {desc} never answered its reset (SDCTL={ctl:#010x})");
            PHASE.store(S_DEAD, Relaxed);
        }
        return;
    }
    if want {
        regs.write32(R::sd_ctl(desc), 0);
        UNTIL.store(timer::deadline_us(T_SRST), Relaxed);
        PHASE.store(S_RESET0, Relaxed);
        return;
    }
    // Out of reset. Hand the controller the ring and the format, and leave RUN
    // clear: CBL, LVI and the BDL pointer may only move while RUN is 0 (3.3.38,
    // 3.3.39, 3.3.42), which is what lets `start` run the stream again later without
    // programming anything a second time.
    let mut dma = kern::pool();
    let list = BDL[0].load(Relaxed) as usize;
    for i in 0..RING {
        let e = hs::Bdle { addr: BUF[1].load(Relaxed) + i as u64 * BYTES as u64, len: BYTES as u32, ioc: true };
        hs::bdle_write(&mut dma, list, i, &e);
    }
    let setup = hs::SdSetup {
        tag: TAG,
        cbl: ALL as u32,
        lvi: (RING - 1) as u8,
        fmt: FMT,
        bdl_phys: BDL[1].load(Relaxed),
        ioce: true,
    };
    hs::apply_setup(&mut regs, desc, &setup);
    regs.write8(R::sd_sts(desc), R::SD_STS_BCIS | R::SD_STS_FIFOE | R::SD_STS_DESE);
    PHASE.store(S_ARMED, Relaxed);
}

/// Fill the ring and run the stream. From the run loop, never from a message: the
/// whole 40 ms is filled here, which is what a stream coming back from an idle stop
/// needs before it can be trusted to the per-period refill.
fn start() {
    let Some(mut regs) = kern::window() else { return };
    let desc = DESC.load(Relaxed) as u32;
    let id = OUT.load(Relaxed) as u32;
    for i in 0..RING {
        fill(i, id);
    }
    NEXT.store(0, Relaxed);
    QUIET.store(0, Relaxed);
    STARTS.fetch_add(1, Relaxed);
    FILL.store(0, Relaxed);
    TICKS.store(0, Relaxed);
    // This stream's completion message is armed only while it runs, so a stopped
    // stream cannot wake anything (spec 3.3.14).
    let ctl = regs.read32(R::INTCTL);
    regs.write32(R::INTCTL, ctl | (1 << BIT.load(Relaxed)));
    regs.write8(R::sd_sts(desc), R::SD_STS_BCIS | R::SD_STS_FIFOE | R::SD_STS_DESE);
    hs::run(&mut regs, desc);
    PHASE.store(S_RUN, Relaxed);
}

/// Take the stream off the bus: no DMA, no message, no wake. What was programmed
/// stays programmed, so `lap` can start it again with one fill.
fn stop(tally: bool) {
    if let Some(mut regs) = kern::window() {
        let desc = DESC.load(Relaxed) as u32;
        hs::stop(&mut regs, desc);
        let ctl = regs.read32(R::INTCTL);
        regs.write32(R::INTCTL, ctl & !(1 << BIT.load(Relaxed)));
    }
    PHASE.store(S_ARMED, Relaxed);
    if tally {
        LINE_TICKS.store(TICKS.load(Relaxed), Relaxed);
        LINE_FILL.store(FILL.load(Relaxed), Relaxed);
        LINE.store(1, Relaxed);
    }
    ALL_TICKS.fetch_add(TICKS.load(Relaxed), Relaxed);
    ALL_FILL.fetch_add(FILL.load(Relaxed), Relaxed);
    FILL.store(0, Relaxed);
    TICKS.store(0, Relaxed);
}

/// One period, straight from the mixer into the block the controller owns. The
/// period being written is the one the controller has just finished with, so
/// nothing is reading it, and the kernel is identity-mapped, so the address in the
/// BDL entry is the address that may be written. There is no copy and no
/// allocation: the mixer's own scratch is sized by the first fill in `start`, which
/// runs with interrupts open, and a stream that has run dry is padded where it is
/// closed rather than here.
fn fill(at: usize, id: u32) -> bool {
    let base = BUF[0].load(Relaxed) as usize;
    if base == 0 {
        return false;
    }
    let dst = unsafe {
        core::slice::from_raw_parts_mut((base + at * BYTES) as *mut i16, BYTES / 2)
    };
    sound::pull(id, RATE, dst)
}

/// The buffer-completion message. `idx` names the stream whose period the controller
/// has just played, and that period is this driver's to refill before it comes round
/// again. False means the message was somebody else's - the proof build's tone, or a
/// stream this driver never started - and the caller's counting of it is untouched.
///
/// This is the whole of the audio path's work per period, and it runs on the core the
/// message named. The mixer's lock is taken with interrupts off and let go in the
/// same call, and nothing here allocates.
pub fn refill(idx: u32) -> bool {
    let phase = PHASE.load(Relaxed);
    if idx as u64 != DESC.load(Relaxed) {
        // Somebody else's stream: the proof build's tone, or a stream this driver
        // never started. Nothing of ours to count or refill.
        return false;
    }
    if phase != S_RUN {
        // A completion for *our* stream while it is not running. The arm bit was
        // cleared when the stream stopped, so this is the idle wake this driver
        // promises not to cause, and the number `sound` prints.
        SPURIOUS.fetch_add(1, Relaxed);
        return false;
    }
    let began = timer::now();
    let at = NEXT.load(Relaxed) as usize;
    let live = fill(at, OUT.load(Relaxed) as u32);
    NEXT.store(((at + 1) % RING) as u8, Relaxed);
    FILL.fetch_add(1, Relaxed);
    TICKS.fetch_add(timer::now().wrapping_sub(began), Relaxed);
    if live {
        QUIET.store(0, Relaxed);
    } else if QUIET.fetch_add(1, Relaxed) + 1 >= RING as u8 {
        stop(true);
    }
    true
}

/// A stream-status posting that was not a completion. A descriptor error stops the
/// hardware by itself (spec 3.3.36), so the driver calls that a stop too and lets
/// `lap` bring the stream back if the mixer still has something on its hands.
pub fn faulted(idx: u32) {
    if idx as u64 == DESC.load(Relaxed) && PHASE.load(Relaxed) == S_RUN {
        FAULTS.fetch_add(1, Relaxed);
        stop(false);
    }
}

/// Give the output back: for a machine on its way down, and for the proof build,
/// which wants the stream and its buffers to itself.
pub fn release() {
    if PHASE.load(Relaxed) == S_DEAD {
        return;
    }
    if PHASE.load(Relaxed) == S_RUN {
        stop(false);
    }
    let id = OUT.load(Relaxed);
    if id != u64::MAX {
        sound::unregister(id as u32);
    }
    OUT.store(u64::MAX, Relaxed);
    PHASE.store(S_DEAD, Relaxed);
}

/// What the last stop left for the console, printed by the run loop and not by the
/// message that stopped the stream. The average is the number the design is judged
/// on: it is what one period of audio costs the core that takes the message, and at
/// 100 periods a second it is that many microseconds of every second of that core.
/// What the output stream has cost, for `sound` to print: the core that takes the
/// completion message, what one period costs it, and the controller's own running
/// message count, which is the number that has to stand still while nothing plays.
/// What is plugged into this machine, as far as the codec has told the driver:
/// the pin the stream is driven out of and what it is, how many jack events have
/// arrived and how many of them moved the stream. Read by `sound`'s line on the
/// Wyse, and cheap enough to read at any time - eight atomic loads.
pub fn jacks_seen() -> (u8, u8, codec::Port, u64, u64, u64) {
    let armed = ARMED.load(Relaxed) as u64;
    let pin = PIN.load(Relaxed) as u8;
    let role = PATHS
        .get()
        .and_then(|set| set.paths[..set.n].iter().find(|p| p.pin == pin).map(|p| p.role))
        .unwrap_or(codec::Port::Dead);
    (
        pin,
        DAC.load(Relaxed) as u8,
        role,
        armed,
        JACKS.load(Relaxed),
        SWITCHES.load(Relaxed),
    )
}

pub fn counters() -> Option<(usize, u32, u64, u64, u64, u64)> {
    if PHASE.load(Relaxed) == S_DEAD {
        return None;
    }
    let live = FILL.load(Relaxed);
    let fills = ALL_FILL.load(Relaxed) + live;
    let ticks = ALL_TICKS.load(Relaxed) + TICKS.load(Relaxed);
    Some((
        kern::irq_core(),
        OUT.load(Relaxed) as u32,
        fills,
        ticks.checked_div(fills).map_or(0, timer::ticks_to_us),
        SPURIOUS.load(Relaxed),
        kern::irq_count(),
    ))
}

pub fn report() {
    if LINE.swap(0, Relaxed) == 0 {
        return;
    }
    let fills = LINE_FILL.load(Relaxed).max(1);
    let per_us = timer::ticks_to_us(LINE_TICKS.load(Relaxed) / fills);
    println!(
        "hda: output: idle after {fills} refill(s) at {per_us} us on core {} ({:.2} ms of that core per second of audio), {} start(s), {} stream fault(s), {} completion(s) while stopped",
        kern::irq_core(),
        per_us as f64 * 100.0 / 1000.0,
        STARTS.load(Relaxed),
        FAULTS.load(Relaxed),
        SPURIOUS.load(Relaxed),
    );
}
