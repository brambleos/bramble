use crate::edid;
use crate::link::{self, Event, Link, Memory, Side, State, msgid};
use crate::peer::{AUDIO_PORT, Mem, Peer};
use crate::vcmsg::{self, DEST_HDMI, DEST_HEADPHONES, Note, Player, Reply};

const SLOTS: u32 = 33;
const TICK_US: u64 = 8_000;

struct Mixer {
    frames: u64,
    busy_frames: u64,
    produced: Vec<u8>,
}

impl Mixer {
    fn new() -> Self {
        Self { frames: 0, busy_frames: 0, produced: Vec::new() }
    }

    fn sound(&mut self, frames: u64) {
        self.busy_frames = self.frames + frames;
    }

    fn busy(&self) -> bool {
        self.frames < self.busy_frames
    }

    fn pull(&mut self, pcm: &mut [i16]) {
        for f in pcm.as_chunks_mut::<2>().0 {
            *f = if self.busy() { [self.frames as i16, !(self.frames as i16)] } else { [0, 0] };
            if self.busy() {
                self.frames += 1;
            }
            self.produced.extend(f[0].to_le_bytes());
            self.produced.extend(f[1].to_le_bytes());
        }
    }
}

struct Rig {
    mem: Mem,
    link: Link,
    peer: Peer,
    player: Player,
    port: u32,
    now: u64,
    mixer: Mixer,
    want: Option<u32>,
    notes: Vec<Note>,
    events: Vec<Event>,
}

fn connected() -> (Mem, Link, Peer, Vec<Event>) {
    let mut mem = Mem::new(SLOTS as usize * 4096 + 8192);
    let mut link = Link::init(&mut mem, SLOTS, [0xC000_0000 + SLOTS * 4096, 64]).unwrap();
    assert!(!link.ready(&mem));
    let mut peer = Peer::take(&mut mem).unwrap();
    assert!(link.ready(&mem));
    assert!(link.connect(&mut mem));
    let mut events = Vec::new();
    for _ in 0..4 {
        peer.step(&mut mem, 1000);
        events.extend(link.poll(&mut mem));
    }
    assert!(peer.connected && link.connected());
    assert_eq!(events, vec![Event::Connected(8)]);
    (mem, link, peer, events)
}

fn open(mem: &mut Mem, link: &mut Link, peer: &mut Peer, fourcc: u32) -> (u32, Vec<Event>) {
    let port = link.open(mem, fourcc, vcmsg::VERSION, vcmsg::VERSION_MIN).unwrap();
    let mut events = Vec::new();
    for _ in 0..4 {
        peer.step(mem, 1000);
        events.extend(link.poll(mem));
    }
    (port, events)
}

impl Rig {
    fn new() -> Rig {
        let (mut mem, mut link, mut peer, _) = connected();
        let (port, events) = open(&mut mem, &mut link, &mut peer, vcmsg::SERVICE);
        assert_eq!(events, vec![Event::Opened { port, fourcc: vcmsg::SERVICE, version: 2 }]);
        assert_eq!(link.state(port), Some(State::Open));
        assert!(link.send(&mut mem, port, &[&vcmsg::open()]));
        peer.step(&mut mem, 1000);
        assert!(peer.audio.opened);
        Rig { mem, link, peer, player: Player::new(), port, now: 1000, mixer: Mixer::new(), want: Some(DEST_HDMI), notes: Vec::new(), events: Vec::new() }
    }

    fn exchange(&mut self) {
        self.peer.step(&mut self.mem, self.now);
        for e in self.link.poll(&mut self.mem) {
            match e {
                Event::Data { port, data } if port == self.port => self.notes.extend(self.player.receive(&data, self.now)),
                other => self.events.push(other),
            }
        }
    }

    fn tick(&mut self) {
        self.exchange();
        let busy = self.want.is_some() && self.mixer.busy();
        let Rig { mem, link, port, mixer, player, now, want, notes, .. } = self;
        let port = *port;
        notes.extend(player.tick(*now, *want, busy, &mut |parts| link.send(mem, port, parts), &mut |pcm| mixer.pull(pcm)));
        self.peer.step(&mut self.mem, self.now);
    }

    fn run(&mut self, ms: u64) {
        for _ in 0..ms * 1000 / TICK_US {
            self.now += TICK_US;
            self.tick();
            assert!(
                self.peer.audio.fifo_max <= vcmsg::TARGET_BYTES as usize + vcmsg::PACKET_BYTES,
                "the firmware was given {} bytes at once",
                self.peer.audio.fifo_max
            );
        }
    }

    fn stall(&mut self, ms: u64) {
        for _ in 0..ms {
            self.now += 1000;
            self.peer.step(&mut self.mem, self.now);
        }
    }

    fn check_order(&self) {
        let played = &self.peer.audio.played;
        assert!(!played.is_empty());
        assert!(played.len() <= self.mixer.produced.len());
        let at = played.iter().zip(&self.mixer.produced).position(|(a, b)| a != b);
        assert_eq!(at, None, "played sound differs from the mixer's at byte {}", at.unwrap_or(0));
        assert!(self.peer.errors.is_empty(), "{:?}", self.peer.errors);
    }
}

#[test]
fn layout_matches_the_bsd_structures() {
    assert_eq!(link::SHARED_SIZE, 372);
    assert_eq!(link::SLOT_ZERO_SIZE, 1288);
    assert_eq!((link::MASTER, link::SLAVE, link::SLOT_INFO), (32, 404, 776));
    assert_eq!((link::TRIGGER, link::TX_POS, link::RECYCLE, link::SLOT_QUEUE_RECYCLE, link::SLOT_QUEUE, link::DEBUG), (16, 28, 32, 44, 72, 328));
    assert_eq!(link::MAGIC, 0x5643_4849);
    assert_eq!(vcmsg::SERVICE, 0x4155_4453);
    assert_eq!(link::fourcc(*b"AUDS"), vcmsg::SERVICE);
}

#[test]
fn message_ids_and_strides() {
    let id = msgid(link::DATA, 3, 7);
    assert_eq!(id, 0x0500_3007);
    assert_eq!((link::kind(id), link::src(id), link::dst(id)), (link::DATA, 3, 7));
    assert_eq!(link::kind(id | 0x4000_0000), link::DATA);
    assert_eq!(msgid(link::OPEN, 0xFFF, 0), 0x02FF_F000);
    assert_eq!(msgid(link::OPEN, 0x1000, 0), 0x0200_0000);
    for (size, stride) in [(0, 8), (1, 16), (8, 16), (9, 24), (12, 24), (20, 32), (1920, 1928), (4088, 4096)] {
        assert_eq!(link::stride(size), stride, "{size}");
    }
}

#[test]
fn slots_split_like_vchiq_init_slots() {
    assert_eq!(link::split(33), Some([Side { sync: 1, first: 2, last: 16 }, Side { sync: 17, first: 18, last: 32 }]));
    assert_eq!(link::split(65), Some([Side { sync: 1, first: 2, last: 32 }, Side { sync: 33, first: 34, last: 64 }]));
    assert_eq!(link::split(5).map(|s| s[1].count()), Some(1));
    assert_eq!(link::split(4), None);
    assert_eq!(link::split(129), None);
}

#[test]
fn init_fills_slot_zero_for_the_firmware() {
    let mut mem = Mem::new(SLOTS as usize * 4096);
    mem.bytes.fill(0xAA);
    let link = Link::init(&mut mem, SLOTS, [0x1234_5000, 64]).unwrap();
    let r = |at| mem.read32(at);
    assert_eq!(r(link::ZERO_MAGIC), link::MAGIC);
    assert_eq!(link.versions(&mem), (8, 3));
    assert_eq!((r(link::ZERO_SIZE), r(link::ZERO_SLOT_SIZE), r(link::ZERO_MAX_SLOTS), r(link::ZERO_PER_SIDE)), (1288, 4096, 128, 64));
    assert_eq!((r(link::ZERO_PLATFORM), r(link::ZERO_PLATFORM + 4)), (0x1234_5000, 64));
    assert_eq!((r(link::MASTER + link::SLOT_SYNC), r(link::MASTER + link::SLOT_FIRST), r(link::MASTER + link::SLOT_LAST)), (1, 2, 16));
    assert_eq!((r(link::SLAVE + link::SLOT_SYNC), r(link::SLAVE + link::SLOT_FIRST), r(link::SLAVE + link::SLOT_LAST)), (17, 18, 32));
    assert_eq!(r(link::SLAVE + link::INITIALISED), 1);
    assert_eq!(r(link::MASTER + link::INITIALISED), 0);
    assert_eq!(r(link::SLAVE + link::SLOT_QUEUE_RECYCLE), 15);
    assert_eq!((0..15).map(|i| r(link::SLAVE + link::SLOT_QUEUE + 4 * i)).collect::<Vec<_>>(), (18..=32).collect::<Vec<_>>());
    assert_eq!(r(link::SLAVE + link::SYNC_RELEASE + link::FIRED), 1);
    assert_eq!(r(link::SLAVE + link::TRIGGER + link::ARMED), 0);
    assert_eq!(r(link::SLAVE + link::DEBUG), 11);
    assert_eq!(r(link::slot_at(17)), 0);
    assert_eq!(link.free_slots(&mem), 15);
}

#[test]
fn handshake_opens_the_audio_service() {
    let rig = Rig::new();
    assert_eq!(rig.peer.opens, vec![(vcmsg::SERVICE, 0, 2, 1)]);
    assert_eq!(rig.link.peer_version(rig.port), Some(2));
    assert_eq!(rig.peer.kinds[..2], [link::CONNECT, link::OPEN]);
    assert_eq!(rig.peer.audio_kinds, vec![vcmsg::OPEN]);
    assert!(rig.peer.errors.is_empty());
}

#[test]
fn unknown_service_is_refused() {
    let (mut mem, mut link, mut peer, _) = connected();
    let fourcc = link::fourcc(*b"XXXX");
    let (port, events) = open(&mut mem, &mut link, &mut peer, fourcc);
    assert_eq!(events, vec![Event::Refused { port, fourcc }]);
    assert_eq!(link.state(port), Some(State::Refused));
    assert!(!link.send(&mut mem, port, &[b"hello"]));
    peer.audio_server = false;
    let (port, events) = open(&mut mem, &mut link, &mut peer, vcmsg::SERVICE);
    assert_eq!(events, vec![Event::Refused { port, fourcc: vcmsg::SERVICE }]);
}

#[test]
fn old_service_version_is_reported() {
    let (mut mem, mut link, mut peer, _) = connected();
    peer.service_version = 1;
    let (port, events) = open(&mut mem, &mut link, &mut peer, vcmsg::SERVICE);
    assert_eq!(events, vec![Event::Opened { port, fourcc: vcmsg::SERVICE, version: 1 }]);
}

#[test]
fn padding_fills_the_ends_of_slots() {
    let (mut mem, mut link, mut peer, _) = connected();
    peer.audio_server = true;
    let (port, _) = open(&mut mem, &mut link, &mut peer, vcmsg::SERVICE);
    let sizes = [1000usize, 3000, 4088, 7, 2000, 0, 4000, 1, 3500, 600];
    let mut sent = Vec::new();
    for round in 0..120 {
        for (i, &n) in sizes.iter().enumerate() {
            let data: Vec<u8> = (0..n).map(|k| (k + i * 31 + round) as u8).collect();
            assert!(link.send(&mut mem, port, &[&data]), "send {round}/{i}");
            sent.push(data);
            peer.step(&mut mem, 1000);
        }
    }
    let audio: Vec<Vec<u8>> = std::mem::take(&mut peer.payloads);
    assert!(audio.is_empty());
    assert!(peer.padding > 500, "{}", peer.padding);
    assert!(link.sent > 1200);
    assert!(peer.errors.iter().all(|e| e.starts_with("audio message")), "{:?}", peer.errors);
    assert_eq!(peer.errors.len(), sent.len());
    assert!(!link.send(&mut mem, port, &[&[0u8; 4089]]));
}

#[test]
fn messages_arrive_intact_across_many_slot_queue_wraps() {
    let (mut mem, mut link, mut peer, _) = connected();
    let raw = link.open(&mut mem, link::fourcc(*b"TEST"), 1, 1).unwrap();
    peer.step(&mut mem, 1000);
    peer.audio_server = false;
    let events = link.poll(&mut mem);
    assert_eq!(events, vec![Event::Refused { port: raw, fourcc: link::fourcc(*b"TEST") }]);
    let mut big = 0;
    for i in 0..3000u32 {
        let n = (i * 977 % 4089) as usize;
        let payload: Vec<u8> = (0..n).map(|k| (k as u32 ^ i) as u8).collect();
        let id = msgid(link::DATA, 7, 0);
        assert!(peer.send(&mut mem, id, &payload), "peer send {i}");
        let events = link.poll(&mut mem);
        assert_eq!(events, vec![], "data for a port that never opened is dropped");
        big += n;
    }
    assert_eq!(link.dropped, 3000);
    assert!(link.released > 2 * 64 * 15 / 15, "{}", link.released);
    assert!(big > 3000 * 1000);
}

#[test]
fn sending_stops_when_the_firmware_holds_every_slot() {
    let (mut mem, mut link, mut peer, _) = connected();
    let (port, _) = open(&mut mem, &mut link, &mut peer, vcmsg::SERVICE);
    peer.withhold = true;
    let mut n = 0;
    while link.send(&mut mem, port, &[&[1u8; 4000]]) {
        n += 1;
        peer.step(&mut mem, 1000);
        assert!(n < 100);
    }
    assert_eq!(n, 15);
    assert_eq!(link.free_slots(&mem), 0);
    peer.step(&mut mem, 1000);
    peer.release_held(&mut mem);
    assert!(link.free_slots(&mem) >= 14, "{}", link.free_slots(&mem));
    assert!(link.send(&mut mem, port, &[&[2u8; 4000]]));
}

#[test]
fn doorbell_rings_only_when_the_firmware_waits() {
    let (mut mem, mut link, mut peer, _) = connected();
    let (port, _) = open(&mut mem, &mut link, &mut peer, vcmsg::SERVICE);
    let rings = mem.rings;
    assert!(rings >= 2);
    assert!(link.send(&mut mem, port, &[&vcmsg::open()]));
    assert_eq!(mem.rings, rings + 1);
    mem.write32(link::MASTER + link::TRIGGER + link::ARMED, 0);
    mem.write32(link::MASTER + link::TRIGGER + link::FIRED, 0);
    assert!(link.send(&mut mem, port, &[&vcmsg::open()]));
    assert_eq!(mem.rings, rings + 1);
    assert_eq!(mem.read32(link::MASTER + link::TRIGGER + link::FIRED), 1);
    peer.step(&mut mem, 1000);
}

#[test]
fn remote_use_close_and_open_from_the_firmware_are_answered() {
    let (mut mem, mut link, mut peer, _) = connected();
    let (port, _) = open(&mut mem, &mut link, &mut peer, vcmsg::SERVICE);
    peer.kinds.clear();
    assert!(peer.send(&mut mem, msgid(link::REMOTE_USE, 0, 0), &[]));
    let fourcc = link::fourcc(*b"KEEP");
    let mut payload = fourcc.to_le_bytes().to_vec();
    payload.extend([0; 8]);
    assert!(peer.send(&mut mem, msgid(link::OPEN, 9, 0), &payload));
    assert!(peer.send(&mut mem, msgid(link::CLOSE, AUDIO_PORT, port), &[]));
    let events = link.poll(&mut mem);
    assert_eq!(events, vec![Event::Closed { port, fourcc: vcmsg::SERVICE }]);
    peer.step(&mut mem, 1000);
    assert_eq!(peer.kinds, vec![link::REMOTE_USE_ACTIVE, link::CLOSE, link::CLOSE]);
    assert_eq!(link.state(port), Some(State::Closed));
    assert!(!link.send(&mut mem, port, &[&vcmsg::open()]));
}

#[test]
fn a_bad_slot_from_the_firmware_stops_the_link() {
    let (mut mem, mut link, mut peer, _) = connected();
    let (port, _) = open(&mut mem, &mut link, &mut peer, vcmsg::SERVICE);
    let pos = mem.read32(link::MASTER + link::TX_POS);
    let q = (pos / 4096 + 1) % 64;
    mem.write32(link::MASTER + link::SLOT_QUEUE + 4 * q as usize, 25);
    mem.write32(link::MASTER + link::TX_POS, (pos / 4096 + 1) * 4096 + 8);
    let at = link::slot_at(25);
    mem.write32(at, msgid(link::DATA, AUDIO_PORT, port));
    let events = link.poll(&mut mem);
    assert_eq!(events.last(), Some(&Event::Fault("the firmware queued a slot that is not its own")));
    assert!(link.fault().is_some());
    assert!(!link.send(&mut mem, port, &[&vcmsg::open()]));
    assert_eq!(link.poll(&mut mem), vec![]);

    let (mut mem, mut link, mut peer, _) = connected();
    open(&mut mem, &mut link, &mut peer, vcmsg::SERVICE);
    let pos = mem.read32(link::MASTER + link::TX_POS);
    let slot = mem.read32(link::MASTER + link::SLOT_QUEUE + 4 * (pos / 4096 % 64) as usize);
    let at = link::slot_at(slot) + (pos % 4096) as usize;
    mem.write32(at, msgid(link::DATA, 1, 0));
    mem.write32(at + 4, 4000);
    mem.write32(link::MASTER + link::TX_POS, pos + 8);
    let events = link.poll(&mut mem);
    assert_eq!(events, vec![Event::Fault("a message from the firmware runs past its write position")]);

    let (mut mem, mut link, mut peer, _) = connected();
    open(&mut mem, &mut link, &mut peer, vcmsg::SERVICE);
    let pos = mem.read32(link::MASTER + link::TX_POS);
    let slot = mem.read32(link::MASTER + link::SLOT_QUEUE + 4 * (pos / 4096 % 64) as usize);
    let at = link::slot_at(slot) + (pos % 4096) as usize;
    mem.write32(at, msgid(link::DATA, 1, 0));
    mem.write32(at + 4, 4080);
    mem.write32(link::MASTER + link::TX_POS, (pos / 4096 + 1) * 4096);
    let events = link.poll(&mut mem);
    assert_eq!(events, vec![Event::Fault("a message from the firmware runs past the end of its slot")]);
}

#[test]
fn audio_messages_have_the_service_layout() {
    assert_eq!(vcmsg::config(2, 48_000, 16), [2, 0, 0, 0, 2, 0, 0, 0, 0x80, 0xBB, 0, 0, 16, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(vcmsg::control(0, DEST_HDMI)[..12], [3, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0]);
    let w = vcmsg::write(3840, 1920);
    assert_eq!(w[..8], [8, 0, 0, 0, 0x00, 0x0F, 0, 0]);
    assert_eq!(w[8..16], *b"AMCBATAD");
    assert_eq!(w[16..20], [0, 0, 0x80, 0x07]);
    assert_eq!(vcmsg::stop(false)[..8], [7, 0, 0, 0, 0, 0, 0, 0]);
    let c = vcmsg::message(vcmsg::COMPLETE, &[3840 | vcmsg::UNDERRUN, vcmsg::COOKIE[0], vcmsg::COOKIE[1]]);
    assert_eq!(vcmsg::decode(&c), Some(Reply::Complete { bytes: 3840, underrun: true, ours: true }));
    let c = vcmsg::message(vcmsg::COMPLETE, &[100, 1, 2]);
    assert_eq!(vcmsg::decode(&c), Some(Reply::Complete { bytes: 100, underrun: false, ours: false }));
    assert_eq!(vcmsg::decode(&vcmsg::message(vcmsg::RESULT, &[u32::MAX])), Some(Reply::Result(-1)));
    assert_eq!(vcmsg::decode(&[1, 0]), None);
}

#[test]
fn hdmi_is_the_default_only_when_the_screen_takes_audio() {
    assert_eq!(vcmsg::order(true, true), [DEST_HDMI, DEST_HEADPHONES]);
    assert_eq!(vcmsg::order(true, false), [DEST_HEADPHONES, DEST_HDMI]);
    assert_eq!(vcmsg::order(false, true), [DEST_HEADPHONES, DEST_HDMI]);
    let tv = edid_with(&[0x23, 0x09, 0x07, 0x07], true);
    let dvi = edid_with(&[], false);
    let mono = edid_with(&[0x23, 0x08, 0x07, 0x07], false);
    let parse = |b: &Vec<Vec<u8>>| edid::parse(&b.iter().map(|x| x.as_slice()).collect::<Vec<_>>()).unwrap();
    assert!(edid::has_audio(&parse(&tv)));
    assert!(!edid::has_audio(&parse(&dvi)));
    assert!(!edid::has_audio(&parse(&mono)));
    assert!(edid::has_audio(&parse(&edid_with(&[], true))));
}

fn edid_with(audio_block: &[u8], basic: bool) -> Vec<Vec<u8>> {
    let mut base = vec![0u8; 128];
    base[..8].copy_from_slice(&[0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0]);
    base[126] = 1;
    let sum = base.iter().fold(0u8, |a, &b| a.wrapping_add(b));
    base[127] = 0u8.wrapping_sub(sum);
    let mut ext = vec![0u8; 128];
    ext[0] = 2;
    ext[1] = 3;
    ext[3] = if basic { 0x40 } else { 0 };
    ext[4..4 + audio_block.len()].copy_from_slice(audio_block);
    ext[2] = (4 + audio_block.len()) as u8;
    let sum = ext.iter().fold(0u8, |a, &b| a.wrapping_add(b));
    ext[127] = 0u8.wrapping_sub(sum);
    vec![base, ext]
}

#[test]
fn audio_plays_the_mixer_output_in_order_then_stops() {
    let mut rig = Rig::new();
    rig.run(100);
    assert_eq!(rig.peer.audio.config, None, "nothing starts while the mixer is quiet");
    rig.mixer.sound(48_000);
    rig.run(1500);
    assert_eq!(rig.notes.first(), Some(&Note::Started(DEST_HDMI)));
    assert_eq!(rig.peer.audio.config, Some((2, 48_000, 16)));
    assert_eq!(rig.peer.audio.control, vec![(0, DEST_HDMI)]);
    assert_eq!(rig.peer.audio.prefill, vec![2 * vcmsg::PACKET_BYTES]);
    assert_eq!(rig.peer.audio.max_packet, vcmsg::CHUNK as u32);
    assert_eq!(rig.peer.audio.underruns, 0);
    assert!(rig.player.playing());
    rig.run(2500);
    assert_eq!(rig.peer.audio.stops, 1);
    assert!(!rig.player.playing());
    assert!(matches!(rig.notes.last(), Some(Note::Stopped { underruns: 0, .. })));
    assert!(rig.peer.audio.frames >= 48_000);
    assert!(rig.peer.audio.played.len() >= 48_000 * 4);
    rig.check_order();
    assert_eq!(rig.player.underruns, 0);
    assert_eq!(rig.player.stalls, 0);
    assert!(rig.events.is_empty(), "{:?}", rig.events);
    assert!(rig.link.released > 0);
}

#[test]
fn completions_keep_the_firmware_fed_without_overfilling() {
    let mut rig = Rig::new();
    rig.mixer.sound(48_000 * 30);
    rig.run(30_000);
    assert_eq!(rig.peer.audio.underruns, 0);
    assert!(rig.player.inflight() <= vcmsg::TARGET_BYTES);
    assert!(rig.peer.audio.frames > 48_000 * 29);
    assert!(rig.link.released >= 10, "{}", rig.link.released);
    assert!(rig.mem.read32(link::SLAVE + link::SLOT_QUEUE_RECYCLE) > 2 * 64, "our slot queue wrapped");
    rig.check_order();
}

#[test]
fn underrun_is_counted_and_refilled_without_losing_samples() {
    let mut rig = Rig::new();
    rig.mixer.sound(48_000 * 3);
    rig.run(500);
    rig.stall(400);
    assert!(rig.peer.audio.underruns >= 1);
    rig.run(500);
    assert!(rig.player.underruns >= 1, "{:?}", rig.notes);
    assert!(rig.notes.contains(&Note::Underrun));
    let frames = rig.peer.audio.frames;
    rig.run(500);
    assert!(rig.peer.audio.frames > frames + 20_000, "playback carries on");
    rig.run(4000);
    assert_eq!(rig.peer.audio.stops, 1);
    assert!(rig.peer.audio.played.len() >= 48_000 * 3 * 4);
    rig.check_order();
}

#[test]
fn switching_outputs_stops_and_restarts_on_the_new_destination() {
    let mut rig = Rig::new();
    rig.mixer.sound(48_000 * 2);
    rig.run(400);
    rig.want = Some(DEST_HEADPHONES);
    rig.run(400);
    assert_eq!(rig.peer.audio.control, vec![(0, DEST_HDMI), (0, DEST_HEADPHONES)]);
    assert_eq!((rig.peer.audio.starts, rig.peer.audio.stops), (2, 1));
    assert_eq!(rig.player.dest(), Some(DEST_HEADPHONES));
    rig.want = None;
    rig.run(100);
    assert_eq!(rig.peer.audio.stops, 2);
    assert!(!rig.player.playing());
    let kinds: Vec<u32> = rig.peer.audio_kinds.iter().copied().filter(|&k| k != vcmsg::WRITE).collect();
    assert_eq!(kinds, vec![vcmsg::OPEN, vcmsg::CONFIG, vcmsg::CONTROL, vcmsg::START, vcmsg::STOP, vcmsg::CONFIG, vcmsg::CONTROL, vcmsg::START, vcmsg::STOP]);
    assert!(rig.peer.errors.is_empty(), "{:?}", rig.peer.errors);
}

#[test]
fn refused_requests_are_reported() {
    let mut rig = Rig::new();
    rig.peer.result = -1;
    rig.mixer.sound(4800);
    rig.run(100);
    assert_eq!(rig.player.refused, 2);
    assert_eq!(rig.notes.iter().filter(|n| **n == Note::Refused(-1)).count(), 2);
}

#[test]
fn silence_from_the_firmware_trips_the_stall_watchdog() {
    let mut rig = Rig::new();
    rig.mixer.sound(48_000 * 6);
    rig.run(300);
    rig.peer.silent = true;
    rig.run(1500);
    assert!(rig.notes.contains(&Note::Stalled), "{:?}", rig.notes);
    assert_eq!(rig.player.stalls, 1);
    rig.peer.silent = false;
    let frames = rig.peer.audio.frames;
    rig.run(2000);
    assert!(rig.peer.audio.frames > frames + 48_000, "playback carries on after the firmware speaks again");
    rig.check_order();
}

#[test]
fn a_lost_link_reports_why() {
    let mut rig = Rig::new();
    rig.mixer.sound(48_000);
    rig.run(200);
    rig.mem.write32(link::MASTER + link::TX_POS, rig.mem.read32(link::MASTER + link::TX_POS).wrapping_sub(16));
    let events = rig.link.poll(&mut rig.mem);
    assert_eq!(events, vec![Event::Fault("the firmware's write position is not ahead of ours")]);
    assert!(rig.link.fault().is_some());
    assert!(!rig.link.send(&mut rig.mem, rig.port, &[&vcmsg::start()]));
}

#[test]
fn start_is_retried_once_the_queue_is_full() {
    let mut p = Player::new();
    let mut kinds: Vec<u32> = Vec::new();
    let mut refusals = 7;
    for t in 0..20u64 {
        p.tick(
            1000 + t * TICK_US,
            Some(DEST_HDMI),
            true,
            &mut |parts| {
                let kind = u32::from_le_bytes(parts[0][..4].try_into().unwrap());
                if kind == vcmsg::START && refusals > 0 {
                    refusals -= 1;
                    return false;
                }
                kinds.push(kind);
                true
            },
            &mut |pcm| pcm.fill(1),
        );
    }
    assert_eq!(refusals, 0);
    assert_eq!(kinds.iter().filter(|&&k| k == vcmsg::START).count(), 1);
    assert_eq!(kinds.iter().filter(|&&k| k == vcmsg::WRITE).count(), 8);
    assert_eq!(p.inflight(), vcmsg::TARGET_BYTES);
}
