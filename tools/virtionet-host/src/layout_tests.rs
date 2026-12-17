//! The split-ring geometry and the descriptor table's integrity.
//!
//! These exist because of a real boot that took exactly one frame per boot: the
//! driver's `set_desc` cleared the descriptor's `next` field with a 32-bit write
//! at offset +16, and a split-ring entry is 16 bytes, so every write cleared the
//! *following* descriptor's address. The first entry survived, the rest were null
//! buffers, the device consumed them anyway and reported the packet's true length,
//! and the driver copied a page of zeroes up the stack. Nothing above the driver
//! could tell the difference. A round-trip test cannot catch it either, because
//! the first frame always works: the check has to be the whole table, read back
//! from memory the way the device will read it.
//!
//! The ring addresses come from `fake::State::queues`, which is the snapshot the
//! fake device took of the driver's `write64` of `QueueDesc` / `QueueDriver` /
//! `QueueDevice` (4.1.4.3). That is where a real device gets them, so the test
//! reads the table from the same place the hardware would, and the driver's
//! bookkeeping never enters into it.

use std::sync::{Arc, Mutex};

use super::dma;
use super::fake;
use super::net::virtio;

/// A receive buffer as the driver sets it up: 1536 bytes, writable, unchained.
/// Mirrors `virtio::BUF` and `DESC_WRITE`; a split-ring entry is addr u64 at
/// +0, len u32 at +8, flags u16 at +12, next u16 at +14 (2.7.5).
const RX_BUF: u32 = 1536;
/// The depth the driver asks the device for. The tests take it from the driver so a
/// change to the ring size cannot silently make an assertion mean something else.
/// The depth a PCI device dictates and the driver must match. The fake advertises
/// 256; a test that hardcoded a different number would silently stop testing the
/// ring the driver actually builds.
const RX_SLOTS: usize = 256;
/// Receive buffers the driver posts, fewer than the ring has slots: an unfilled slot
/// is legal, a descriptor with no buffer behind it is not.
const POSTED: usize = virtio::RX_BUFFERS_POSTED as usize;
const WRITE: u16 = 2;

/// One 16-bit read from the ring memory, the width the ring's counters are
/// kept at. The kernel's `dma` has no `read16` (the driver has its own), so the
/// test does too.
fn read16(addr: usize) -> u16 {
    unsafe { core::ptr::read_volatile(addr as *const u16) }
}

/// The available ring's flags word and `idx`, read as one 32-bit word: the
/// device reads them together the same way (2.7.6).
/// The used ring's index, from the same word as its flags (2.7.6: flags then idx).
fn used_idx(q: &fake::Queue) -> u16 {
    (dma::read32(q.used) >> 16) as u16
}

fn avail_head(q: &fake::Queue) -> (u16, u16) {
    let w = dma::read32(q.avail);
    (w as u16, (w >> 16) as u16)
}

fn read_desc(q: &fake::Queue, id: usize) -> (u64, u32, u16, u16) {
    let at = q.desc + 16 * id;
    let word = dma::read32(at + 12);
    (dma::read64(at), dma::read32(at + 8), word as u16, (word >> 16) as u16)
}

/// Every receive descriptor names its own buffer, is marked writable, and
/// carries no chain - the whole table, entry by entry, not the one entry a
/// round-trip test happens to touch. `what` names the moment of the snapshot so
/// a failure says whether the fill or a later re-post did the damage.
///
/// This is the test that catches the offset-one-descriptor stomp that cost a
/// boot its DHCP acknowledgement. The stomp cannot show up in the fill itself:
/// the fill writes descriptor `id`, clears `id + 1`, and the next iteration
/// writes `id + 1` back, so the table looks whole at the end of it. What it
/// leaves broken is the descriptor *after* the one a completion re-arms, and
/// that is only visible in a ring filled once at attach and re-armed one buffer
/// at a time for the life of the boot - which is exactly the receive ring.
/// `check_receive_table` as a value rather than an assertion, so a failing test can
/// print what the ring looked like instead of only where it gave up.
/// Run the same check and hand back what it found, so an assertion that fails for a
/// different reason can print the ring rather than only the place it gave up. The
/// stub this replaces reported "ring table consistent" whatever happened, which made
/// every failure message that quoted it a lie.
fn check_receive_table_msg(q: &fake::Queue) -> String {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check_receive_table(q, "wrap probe")))
        .err()
        .map(|e| {
            e.downcast_ref::<String>()
                .cloned()
                .or_else(|| e.downcast_ref::<&str>().map(|s| (*s).to_string()))
                .unwrap_or_else(|| String::from("panicked without a message"))
        })
        .unwrap_or_else(|| String::from("ring table consistent"))
}

fn check_receive_table(q: &fake::Queue, what: &str) {
    let (addr0, len0, flags0, next0) = read_desc(q, 0);
    assert_ne!(addr0, 0, "{what}: descriptor 0 names no buffer");
    assert_eq!(flags0 & WRITE, WRITE, "{what}: a receive buffer must be writable");
    assert_eq!(next0, 0, "{what}: flags and next share a word and next must be clear");
    assert_eq!(len0, RX_BUF, "{what}: a receive buffer should be a full {RX_BUF} bytes");
    assert_eq!(q.size as usize, RX_SLOTS, "{what}: the driver took a ring shorter than the device advertised");

    // Only the posted range is the driver's to fill: a PCI device fixes the ring at
    // its own QueueSize and the driver posts as much of it as the pool carries. The
    // stomp this loop guards lives inside the posted range - a re-post clearing the
    // descriptor after the one it arms - so walking the posted range keeps its teeth.
    let posted = (q.size as usize).min(POSTED);
    for id in 0..posted {
        let (addr, len, flags, next) = read_desc(q, id);
        assert_eq!(
            addr,
            addr0 + id as u64 * len0 as u64,
            "{what}: descriptor {id} points at {addr:#x}, not its own buffer - a neighbour's write landed on its address"
        );
        assert_eq!(len, len0, "{what}: descriptor {id} has a different buffer length");
        assert_eq!(flags & WRITE, WRITE, "{what}: descriptor {id} is not writable");
        assert_eq!(next, 0, "{what}: descriptor {id} chains to nowhere with no NEXT flag");
    }
    // And the slots the driver did not post stay unoffered. Handing the device a
    // descriptor with no buffer behind it is not a shallower ring, it is a write
    // outside the allocation - which is the mistake this file used to encourage by
    // assuming one buffer per slot.
    for id in posted..q.size as usize {
        let (addr, _, _, _) = read_desc(q, id);
        assert_eq!(addr, 0, "{what}: descriptor {id} was offered with no buffer mapped behind it");
    }

    // How many buffers stand offered and unconsumed, which is the only number the
    // device acts on and the only one that survives the counters wrapping. It cannot
    // exceed what we own: an available ring offering more buffers than exist means an
    // id went in twice, and the device will write a buffer the stack is still holding.
    let (flags, avail_idx) = avail_head(q);
    let outstanding = avail_idx.wrapping_sub(used_idx(q)) as usize;
    assert!(
        outstanding > 0,
        "{what}: the available ring offers nothing, so the device has nowhere to put a frame"
    );
    assert!(
        outstanding <= posted,
        "{what}: the available ring offers {outstanding} buffers and the driver owns {posted}"
    );
    let _ = flags;
}

/// Complete one buffer the way the device would, at slot `slot` of the used
/// ring, echoing descriptor `id` and reporting `len` bytes written.
fn complete(q: &fake::Queue, slot: usize, id: u16, len: u32) {
    dma::write32(q.used + 4 + 8 * slot, u32::from(id));
    dma::write32(q.used + 4 + 8 * slot + 4, len);
    dma::write16(q.used + 2, (slot + 1) as u16);
}

/// The three split-ring regions get their full sizes and never overlap, for
/// every queue size a device offers (2.7).
///
/// The two event words are what gets forgotten. In `struct virtq_avail` the
/// order is `flags`, `idx`, `ring[n]`, `used_event`, so the field sits at
/// `avail + 4 + 2*n` and the region it belongs to is `6 + 2*n` bytes wide - a
/// reservation of `6 + 2*n` from the region start ends exactly on the field,
/// and one of `6 + 2*n` *as an offset for the field* ends two bytes late, on
/// whatever follows. Same shape in the used ring: `avail_event` at
/// `used + 4 + 8*n` inside a region of `6 + 8*n`. Page-rounding hid all of it
/// here, and it is exactly the kind of thing a layout function should not have
/// to rely on.
#[test]
fn ring_regions_cover_their_event_fields_and_do_not_overlap() {
    for n in [64usize, 128, 256] {
        let (desc, avail, used, total) = virtio::ring_layout(n);
        let desc_end = desc + 16 * n;
        let avail_end = avail + 6 + 2 * n;
        let used_end = used + 6 + 8 * n;

        // Spec alignments, asked for by name rather than assumed from rounding.
        assert_eq!(desc % 16, 0, "descriptor table align 16, n {n}");
        assert_eq!(avail % 2, 0, "available ring align 2, n {n}");
        assert_eq!(used % 4, 0, "used ring align 4, n {n}");

        assert!(avail >= desc_end, "available ring at {avail} overlaps descriptors ending {desc_end}, n {n}");
        assert!(used >= avail_end, "used ring at {used} overlaps the available ring ending {avail_end}, n {n}");
        assert!(total >= used_end, "allocation of {total} bytes cuts the used ring ending {used_end}, n {n}");

        // Each event word is inside its own region, at its spec offset.
        let used_event = avail + 4 + 2 * n;
        assert!(used_event + 2 <= avail_end, "used_event at {used_event} falls outside the available region ending {avail_end}, n {n}");
        let avail_event = used + 4 + 8 * n;
        assert!(avail_event + 2 <= used_end, "avail_event at {avail_event} falls outside the used region ending {used_end}, n {n}");

        // And the event words the driver actually arms are the ones the layout
        // reserved room for - the two functions must not drift apart.
        assert_eq!(used_event - avail, virtio::AVAIL_USED_EVENT + 2 * n, "used_event offset and the constant the driver writes at, n {n}");
    }
}

/// One boot's worth of receive setup: the ring is filled once at attach, every
/// descriptor is in the available ring, the ring is left un-masked, and the
/// table is still whole after a completion re-posts a buffer.
#[test]
fn every_receive_descriptor_keeps_its_address_after_fill_and_repost() {
    dma::reset();
    let (dev, _neg, st) = fake::bring_up(1, 1, Some(&[0u32, 1, 2, 3]));
    let mut dev = dev.expect("the fake device should come up");
    let q = rx_queue(&st);

    check_receive_table(&q, "after the fill");
    let (addr0, _, _, _) = read_desc(&q, 0);
    let (flags, idx) = avail_head(&q);
    assert_eq!(flags, 0, "a receive ring left masked is a receive ring that never interrupts");
    assert_eq!(idx as usize, POSTED, "the fill should have offered every posted descriptor");

    // One completion, id 3, at the length a DHCP reply arrives at, header
    // included. The driver must hand that buffer back - and its neighbours must
    // survive it.
    complete(&q, 0, 3, 602);
    let frame = dev.receive().expect("the completion should reach the driver");
    assert_eq!(frame.len(), 602 - 12, "the driver should strip its header and nothing else");

    check_receive_table(&q, "after a re-post");
    let (again, _, _, _) = read_desc(&q, 0);
    assert_eq!(again, addr0, "the buffer array moved between the fill and the re-post");
    // The device was told about the queue in one place only; the driver's own
    // idea of where its rings live has to agree with it.
    assert_eq!(rx_queue(&st).desc, q.desc, "the queue addresses changed under the device");
}

/// A burst of completions, each re-posting a different buffer, because the
/// re-post path is where the ring is actually maintained: `receive` rotates the
/// buffer it holds back against the one just consumed, so consecutive frames
/// touch consecutive descriptors, and a one-off test only ever walks two.
#[test]
fn the_receive_table_survives_a_burst_of_reposts() {
    dma::reset();
    let (dev, _neg, st) = fake::bring_up(1, 1, Some(&[0u32, 1, 2, 3]));
    let mut dev = dev.expect("the fake device should come up");
    let q = rx_queue(&st);
    check_receive_table(&q, "after the fill");

    // Out of order and non-adjacent on purpose: the driver takes entries in the
    // device's order but re-posts by the id the device echoed, so ids that skip
    // about are what makes a write landing on the wrong entry show up.
    for (slot, id) in [3u16, 17, 40, 5, 0, 63, 62, 61].iter().enumerate() {
        complete(&q, slot, *id, RX_BUF - 4);
        let frame = dev.receive().unwrap_or_else(|| panic!("completion {slot} for id {id} never reached the driver"));
        assert_eq!(frame.len(), RX_BUF as usize - 4 - 12, "completion {slot} reported a length the copy did not match");
        check_receive_table(&q, &format!("after re-posting id {id}"));
    }

    // And the ring is armed the way the device reads it. Under moderation the
    // driver leaves it masked at the end of a receive burst - the mask goes up on
    // the way through `receive` and comes down at the end of the pass, in `poll`
    // - so the state to check here is the one a device sees between passes.
    dev.poll(0);
    let (flags, idx) = avail_head(&q);
    assert_eq!(flags, 0, "the ring stayed masked after the pass that drained it");
        // Eight completions, eight offers, one per take. The count is the invariant: a
    // ninth offer would mean an id was put in the ring twice, which reads as a full
    // ring and is actually the device writing a buffer the stack still holds.
    assert_eq!(idx as usize, POSTED + 8, "eight completions should have produced exactly eight re-posts");
    check_receive_table(&q, "after the pass ended");
}

/// What the receive moderation actually does, in the order a burst does it: one
/// completion announces itself, the ones that land while the ring still holds
/// announced traffic do not, every frame still reaches the stack, and the queue is
/// live again the moment the ring runs empty - so the next burst is announced by
/// its first frame rather than by a timer.
///
/// This is the test for the change itself. The hazard is the second and third
/// clauses together: coalescing that swallows a message is only safe while the
/// driver can see the frame the message was for, and a driver that cannot is a
/// stall dressed up as moderation.
#[test]
fn moderation_announces_a_burst_once_and_loses_nothing() {
    dma::reset();
    let (dev, _neg, st) = fake::bring_up(1, 1, Some(&[0u32, 1, 2, 3]));
    let mut dev = dev.expect("the fake device should come up");
    let q = rx_queue(&st);
    let masked = virtio::masked_behind();

    // The device decides whether to signal by the available ring's flags, read
    // after it has written its used entry (2.7.7.2), so that is what this records
    // for each completion: not what the driver hoped, what the device saw.
    let announced = |q: &fake::Queue, slot: usize, id: u16| {
        complete(q, slot, id, RX_BUF - 4);
        avail_head(q).0 == 0
    };

    assert!(announced(&q, 0, 7), "the first completion of a quiet queue must be announced");
    assert!(dev.receive().is_some(), "the announced frame never reached the driver");
    for (slot, id) in [1u16, 2, 3, 4].iter().enumerate() {
        assert!(!announced(&q, slot + 1, *id), "a completion under the mask must not be announced");
        assert!(dev.receive().is_some(), "a frame behind the mask was lost: id {id}");
        assert!(!dev.quiet(0), "a queue holding a frame under the mask must not read quiet");
    }
    // Four frames rode on that one message. A lower bound rather than an equal
    // because the counter is the driver's own, shared by every test thread that is
    // holding a device at the time, and another card's burst may land inside the
    // window. What must never happen is the count coming up short: a frame behind
    // a mask that the count does not know about is a frame nobody is looking for.
    assert!(
        virtio::masked_behind() - masked >= 4,
        "four frames rode on one message and the count did not see them all"
    );

    // The ring is empty now, so the pass that ends here lifts the mask, and the
    // next frame is announced the way the first one was.
    dev.poll(0);
    assert!(dev.quiet(0), "a drained, unmasked queue has to read quiet");
    assert!(announced(&q, 5, 11), "the queue stayed masked after the ring ran empty");
    assert!(dev.receive().is_some(), "the frame after the unmask never reached the driver");
    check_receive_table(&q, "after a moderated burst");
}

/// The acknowledge the interrupt handler performs, on the addresses the driver
/// reports through `Device::signal_addrs`: clear the mask, and ask for the next
/// used entry by the number the *memory* holds, never a cached counter. Armed
/// from a stale copy, the device has already passed the event index and signals
/// again at once - which is the interrupt storm that killed the boot between
/// `ready in` and the login prompt.
#[test]
fn the_receive_ring_arms_from_the_used_count_in_memory() {
    dma::reset();
    let (dev, _neg, st) = fake::bring_up(1, 1, Some(&[0u32, 1, 2, 3]));
    let dev = dev.expect("the fake device should come up");
    let q = rx_queue(&st);

    let (avail, used_event, used_idx) = dev.signal_addrs(0).expect("a virtio device names its acknowledge addresses");
    assert_eq!(avail, q.avail, "signal_addrs should name the available ring the device was given");
    assert_eq!(used_idx, q.used + 2, "signal_addrs should point at used.idx, not the ring");
    assert_eq!(
        used_event,
        q.avail + 4 + 2 * q.size as usize,
        "signal_addrs should point at used_event, which follows the ring (2.7.6)"
    );

    // Mask it, as `Queue::new` does, and move the used count to a value no
    // cached copy of the driver's holds.
    dma::write16(avail, 1);
    dma::write16(used_idx, 41);
    virtio::arm((avail, used_event, used_idx));
    if virtio::RX_MODERATION {
        // The mask belongs to the drain pass, so the handler that cannot see the
        // pass must leave it alone: clearing it here would cost a message for the
        // next frame of the same burst, which is the behaviour the moderation is
        // there to stop. The event index still moves, because the device reads it
        // whether or not a mask is down.
        assert_eq!(dma::read32(avail) as u16, 1, "arm must leave a moderated ring masked");
    } else {
        assert_eq!(dma::read32(avail) as u16, 0, "arm must clear the receive ring's mask");
    }
    assert_eq!(read16(used_event), 42, "arm must ask for the entry after the one in memory, not the one it remembers");

    // A count of 0xFFFF arms to 0 by wrapping, which is what a 16-bit event
    // index needs to stay comparable (2.7).
    dma::write16(used_idx, u16::MAX);
    virtio::arm((avail, used_event, used_idx));
    assert_eq!(read16(used_event), 0, "the event index wraps with the used counter");
}

/// The receive queue of pair 0 as the fake device remembers being given it.
fn queue_at(st: &Arc<Mutex<fake::State>>, i: usize) -> fake::Queue {
    let s = st.lock().unwrap();
    s.queues[i]
}

fn rx_queue(st: &Arc<Mutex<fake::State>>) -> fake::Queue {
    let s = st.lock().unwrap();
    s.queues.first().copied().expect("the driver should have programmed queue 0")
}

/// One buffer must be waiting for every frame the device wants to deliver, for as
/// long as the link is up - not just for the first ring's worth. This test exists
/// because a real boot through QEMU took exactly `RX_SLOTS` frames and then went
/// silent for good, with the device reporting `bogus descriptor or out of
/// resources` on the way down: the refill stopped being visible to the device
/// somewhere around the wrap, and a receive ring that the device believes empty is
/// not a slow link, it is a dead one. Each round asks the device to deliver
/// whatever the driver has offered since the last look, drains it, and ends the
/// pass - so a refill that stops showing up in the available ring fails the round
/// it stops in, with the frame count in the message.
#[test]
fn the_receive_ring_offers_a_buffer_for_every_frame_across_the_wrap() {
    dma::reset();
    let (dev, _neg, st) = fake::bring_up(1, 1, Some(&[0u32, 1, 2, 3]));
    let mut dev = dev.expect("the fake device should come up");
    let q = rx_queue(&st);
    let mut got = 0usize;

    for round in 0..(3 * RX_SLOTS) {
        fake::step(&st, 0);
        while let Some(_frame) = dev.receive() {
            got += 1;
        }
        dev.poll(0);
        assert!(
            got > round,
            "round {round}: the device had no buffer to write into after {got} frames \
             (ring size {RX_SLOTS}, posted {POSTED}); check_receive_table says: {:?}",
            check_receive_table_msg(&q)
        );
    }
    // The indices are 16-bit and this test drives the ring around it many times, so
    // the question is never what the counters say but the gap between them: how many
    // buffers stand offered and unconsumed right now. That gap is what the device
    // sees, and it has to stay at the posted depth however far the counters have run.
    let (flags, avail_idx) = avail_head(&q);
    let used_idx = used_idx(&q);
    let outstanding = avail_idx.wrapping_sub(used_idx) as usize;
    assert_eq!(flags, 0, "the ring stayed masked at the end of a drained pass");
    assert!(
        outstanding <= POSTED,
        "one offer per take: {outstanding} buffers stand offered and we own {POSTED}, so an id          was put in the ring twice and the device can write a buffer the stack still holds"
    );
    assert!(
        outstanding >= POSTED - 1,
        "the ring should still offer all but at most the one buffer a pass is holding, saw {outstanding}"
    );
    assert!(got >= 3 * POSTED, "every frame the device wrote should reach the stack, got {got}");
}


/// A transmit tells the device the frame is there and asks not to be told back.
///
/// The completion is read from the used ring on the next reclaim, which the transmit
/// path does before it needs a buffer; a message for every frame we sent would be a
/// second interrupt stream alongside the receive one, and at loaded rates it was
/// measured at 5.4 frames per message. So the flag stays set on the transmit queue -
/// masked - while the doorbell still rings, because a buffer the device was not told
/// about is a frame that goes nowhere.
#[test]
fn a_transmit_kicks_the_queue_and_asks_for_no_answer() {
    dma::reset();
    let (dev, _neg, st) = fake::bring_up(1, 1, Some(&[0u32, 1, 2, 3]));
    let mut dev = dev.expect("the fake device should come up");
    assert!(dev.transmit(&[0xAA; 60]), "the first transmit should have found a buffer");
    let tx = queue_at(&st, 1);
    let flags = (dma::read32(tx.avail) & 0xffff) as u16;
    assert_eq!(flags & 1, 1, "a transmit must leave the completion mask set");
    let kicked: Vec<(u32, u32)> = st.lock().unwrap().notify.clone();
    assert!(kicked.iter().any(|(_, q)| *q == 1), "a transmit must still ring the doorbell, saw {kicked:?}");
}

/// The receive queue is masked while a burst is being drained and unmasked once the
/// drain ends with nothing left, which is the whole of interrupt moderation: one
/// message per burst, and no frame left hiding behind the mask.
#[test]
fn the_receive_mask_lags_the_drain_by_exactly_one_pass() {
    dma::reset();
    let (dev, _neg, st) = fake::bring_up(1, 1, Some(&[0u32, 1, 2, 3]));
    let mut dev = dev.expect("the fake device should come up");
    let rx = queue_at(&st, 0);
    let masked = |q: fake::Queue| (dma::read32(q.avail) & 0xffff) as u16 & 1;
    assert_eq!(masked(rx), 0, "a queue that has never been drained must be armed, or the first frame is never announced");
    complete(&rx, 0, 0, RX_BUF - 4);
    complete(&rx, 1, 1, RX_BUF - 4);
    assert!(dev.receive().is_some(), "the first frame of the burst never reached the driver");
    assert_eq!(masked(queue_at(&st, 0)), 1, "taking a frame must mask the queue for the rest of the burst");
    assert!(dev.receive().is_some(), "the second frame of the burst was lost");
    assert_eq!(masked(queue_at(&st, 0)), 1, "mid-pass the ring stays masked");
    dev.poll(0);
    assert_eq!(masked(queue_at(&st, 0)), 0, "an emptied ring must be live again, or the next frame is never announced");
}
