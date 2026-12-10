use alloc::vec;
use alloc::vec::Vec;

use super::crypto::{self, Drbg, Key};
use super::p256;

pub const PAIRING_REQUEST: u8 = 0x01;
pub const PAIRING_RESPONSE: u8 = 0x02;
pub const PAIRING_CONFIRM: u8 = 0x03;
pub const PAIRING_RANDOM: u8 = 0x04;
pub const PAIRING_FAILED: u8 = 0x05;
pub const ENCRYPTION_INFORMATION: u8 = 0x06;
pub const CENTRAL_IDENTIFICATION: u8 = 0x07;
pub const IDENTITY_INFORMATION: u8 = 0x08;
pub const IDENTITY_ADDRESS: u8 = 0x09;
pub const SIGNING_INFORMATION: u8 = 0x0A;
pub const SECURITY_REQUEST: u8 = 0x0B;
pub const PUBLIC_KEY: u8 = 0x0C;
pub const DHKEY_CHECK: u8 = 0x0D;

pub const IO_DISPLAY_ONLY: u8 = 0;
pub const IO_DISPLAY_YES_NO: u8 = 1;
pub const IO_KEYBOARD_ONLY: u8 = 2;
pub const IO_NONE: u8 = 3;
pub const IO_KEYBOARD_DISPLAY: u8 = 4;

pub const AUTH_BOND: u8 = 0x01;
pub const AUTH_MITM: u8 = 0x04;
pub const AUTH_SC: u8 = 0x08;

pub const KEY_ENC: u8 = 0x01;
pub const KEY_ID: u8 = 0x02;
pub const KEY_SIGN: u8 = 0x04;

pub const FAIL_PASSKEY: u8 = 0x01;
pub const FAIL_PAIRING_NOT_SUPPORTED: u8 = 0x05;
pub const FAIL_CONFIRM: u8 = 0x04;
pub const FAIL_KEY_SIZE: u8 = 0x06;
pub const FAIL_COMMAND: u8 = 0x07;
pub const FAIL_UNSPECIFIED: u8 = 0x08;
pub const FAIL_PARAMS: u8 = 0x0A;
pub const FAIL_DHKEY: u8 = 0x0B;
pub const FAIL_NUMERIC: u8 = 0x0C;

const OUR_IO: u8 = IO_KEYBOARD_DISPLAY;
const OUR_AUTH: u8 = AUTH_BOND | AUTH_MITM | AUTH_SC;
const MAX_KEY: u8 = 16;
const MIN_KEY: u8 = 7;
const PASSKEY_ROUNDS: u8 = 20;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Method {
    JustWorks,
    Compare,
    Display,
    Enter,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Ask {
    Show(u32),
    Enter,
    Compare(u32),
}

#[derive(Clone, Default, PartialEq, Debug)]
pub struct Keys {
    pub ltk: Key,
    pub ediv: u16,
    pub rand: u64,
    pub irk: Option<Key>,
    pub identity: Option<[u8; 7]>,
    pub authenticated: bool,
    pub secure: bool,
    pub size: u8,
}

#[derive(Debug, PartialEq)]
pub enum Out {
    Send(Vec<u8>),
    Encrypt(Key, u16, u64),
    Ask(Ask),
    Done(Keys),
    Failed(u8),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum State {
    Response,
    PublicKey,
    UserPasskey,
    Confirm,
    Random,
    UserConfirm,
    DhCheck,
    Encrypting,
    Keys,
    Finished,
}

pub fn reversed<const N: usize>(b: &[u8; N]) -> [u8; N] {
    core::array::from_fn(|i| b[N - 1 - i])
}

fn wire(b: &[u8]) -> Vec<u8> {
    b.iter().rev().copied().collect()
}

fn value<const N: usize>(pdu: &[u8], at: usize) -> Option<[u8; N]> {
    let b: [u8; N] = pdu.get(at..at + N)?.try_into().ok()?;
    Some(reversed(&b))
}

pub fn mask(key: &Key, size: u8) -> Key {
    let drop = 16 - size.clamp(MIN_KEY, MAX_KEY) as usize;
    core::array::from_fn(|i| if i < drop { 0 } else { key[i] })
}

pub fn method(sc: bool, mitm: bool, i: u8, r: u8) -> Method {
    if !mitm || i == IO_NONE || r == IO_NONE {
        return Method::JustWorks;
    }
    let compare = |or: Method| if sc { Method::Compare } else { or };
    match (i, r) {
        (IO_DISPLAY_YES_NO, IO_DISPLAY_YES_NO) => compare(Method::JustWorks),
        (IO_KEYBOARD_ONLY, IO_DISPLAY_ONLY | IO_DISPLAY_YES_NO | IO_KEYBOARD_ONLY | IO_KEYBOARD_DISPLAY) => Method::Enter,
        (IO_DISPLAY_ONLY | IO_DISPLAY_YES_NO | IO_KEYBOARD_DISPLAY, IO_KEYBOARD_ONLY) => Method::Display,
        (IO_KEYBOARD_DISPLAY, IO_DISPLAY_ONLY) => Method::Enter,
        (IO_KEYBOARD_DISPLAY, IO_DISPLAY_YES_NO) => compare(Method::Enter),
        (IO_DISPLAY_ONLY, IO_KEYBOARD_DISPLAY) => Method::Display,
        (IO_DISPLAY_YES_NO | IO_KEYBOARD_DISPLAY, IO_KEYBOARD_DISPLAY) => compare(Method::Display),
        _ => Method::JustWorks,
    }
}

pub fn request() -> [u8; 7] {
    [PAIRING_REQUEST, OUR_IO, 0, OUR_AUTH, MAX_KEY, 0, KEY_ENC | KEY_ID]
}

pub struct Pairing {
    a: [u8; 7],
    b: [u8; 7],
    preq: [u8; 7],
    pres: [u8; 7],
    state: State,
    sc: bool,
    method: Method,
    sk: [u8; 32],
    pkx: [u8; 32],
    pky: [u8; 32],
    peer_x: [u8; 32],
    dhkey: [u8; 32],
    na: Key,
    nb: Key,
    r: Key,
    round: u8,
    peer_confirm: Key,
    mackey: Key,
    ltk: Key,
    keys: Keys,
    want: u8,
    got: u8,
}

fn fail(reason: u8) -> Vec<Out> {
    vec![Out::Send(vec![PAIRING_FAILED, reason]), Out::Failed(reason)]
}

impl Pairing {
    pub fn start(a: [u8; 7], b: [u8; 7], rng: &mut Drbg) -> (Pairing, Vec<u8>) {
        let mut sk = [0u8; 32];
        let (pkx, pky) = loop {
            rng.fill(&mut sk);
            if let Some(pk) = p256::public_key(&sk) {
                break pk;
            }
        };
        let preq = request();
        let p = Pairing {
            a,
            b,
            preq,
            pres: [0; 7],
            state: State::Response,
            sc: false,
            method: Method::JustWorks,
            sk,
            pkx,
            pky,
            peer_x: [0; 32],
            dhkey: [0; 32],
            na: [0; 16],
            nb: [0; 16],
            r: [0; 16],
            round: 0,
            peer_confirm: [0; 16],
            mackey: [0; 16],
            ltk: [0; 16],
            keys: Keys::default(),
            want: 0,
            got: 0,
        };
        (p, preq.to_vec())
    }

    pub fn finished(&self) -> bool {
        self.state == State::Finished
    }

    #[allow(dead_code)]
    pub fn method(&self) -> Method {
        self.method
    }

    #[allow(dead_code)]
    pub fn secure(&self) -> bool {
        self.sc
    }

    fn io_a(&self) -> [u8; 3] {
        [self.preq[3], self.preq[2], self.preq[1]]
    }

    fn io_b(&self) -> [u8; 3] {
        [self.pres[3], self.pres[2], self.pres[1]]
    }

    fn abort(&mut self, reason: u8) -> Vec<Out> {
        self.state = State::Finished;
        fail(reason)
    }

    fn set_passkey(&mut self, passkey: u32) {
        self.r = [0; 16];
        self.r[12..].copy_from_slice(&passkey.to_be_bytes());
    }

    fn passkey_bit(&self) -> u8 {
        (u32::from_be_bytes([self.r[12], self.r[13], self.r[14], self.r[15]]) >> self.round & 1) as u8
    }

    fn legacy_confirm(&self, rand: &Key) -> Key {
        crypto::c1(&self.r, rand, &self.preq, &self.pres, &self.a, &self.b)
    }

    fn send_confirm(&mut self, rng: &mut Drbg) -> Vec<Out> {
        self.na = rng.block();
        let c = if !self.sc {
            self.legacy_confirm(&self.na)
        } else {
            crypto::f4(&self.pkx, &self.peer_x, &self.na, 0x80 | self.passkey_bit())
        };
        self.state = State::Confirm;
        let mut pdu = vec![PAIRING_CONFIRM];
        pdu.extend(wire(&c));
        vec![Out::Send(pdu)]
    }

    fn send_random(&mut self) -> Vec<Out> {
        self.state = State::Random;
        let mut pdu = vec![PAIRING_RANDOM];
        pdu.extend(wire(&self.na));
        vec![Out::Send(pdu)]
    }

    fn stage2(&mut self) -> Vec<Out> {
        let (mackey, ltk) = crypto::f5(&self.dhkey, &self.na, &self.nb, &self.a, &self.b);
        self.mackey = mackey;
        self.ltk = ltk;
        let ea = crypto::f6(&self.mackey, &self.na, &self.nb, &self.r, &self.io_a(), &self.a, &self.b);
        self.state = State::DhCheck;
        let mut pdu = vec![DHKEY_CHECK];
        pdu.extend(wire(&ea));
        vec![Out::Send(pdu)]
    }

    fn begin_auth(&mut self, rng: &mut Drbg) -> Vec<Out> {
        match self.method {
            Method::JustWorks | Method::Compare if self.sc => {
                self.na = rng.block();
                self.state = State::Confirm;
                Vec::new()
            }
            Method::JustWorks | Method::Compare => self.send_confirm(rng),
            Method::Display => {
                let passkey = rng.below(1_000_000);
                self.set_passkey(passkey);
                let mut out = vec![Out::Ask(Ask::Show(passkey))];
                out.extend(self.send_confirm(rng));
                out
            }
            Method::Enter => {
                self.state = State::UserPasskey;
                vec![Out::Ask(Ask::Enter)]
            }
        }
    }

    pub fn passkey(&mut self, passkey: Option<u32>, rng: &mut Drbg) -> Vec<Out> {
        if self.state != State::UserPasskey {
            return Vec::new();
        }
        match passkey.filter(|&p| p < 1_000_000) {
            Some(p) => {
                self.set_passkey(p);
                self.send_confirm(rng)
            }
            None => self.abort(FAIL_PASSKEY),
        }
    }

    pub fn compare(&mut self, yes: bool) -> Vec<Out> {
        if self.state != State::UserConfirm {
            return Vec::new();
        }
        if yes { self.stage2() } else { self.abort(FAIL_NUMERIC) }
    }

    pub fn encrypted(&mut self) -> Vec<Out> {
        if self.state != State::Encrypting {
            return Vec::new();
        }
        self.state = State::Keys;
        self.finish_keys()
    }

    fn finish_keys(&mut self) -> Vec<Out> {
        if self.got & self.want != self.want {
            return Vec::new();
        }
        self.state = State::Finished;
        if self.sc {
            self.keys.ltk = mask(&self.ltk, self.keys.size);
        }
        vec![Out::Done(self.keys.clone())]
    }

    pub fn on_pdu(&mut self, pdu: &[u8], rng: &mut Drbg) -> Vec<Out> {
        let Some(&code) = pdu.first() else { return Vec::new() };
        if self.state == State::Finished {
            return Vec::new();
        }
        if code == PAIRING_FAILED {
            self.state = State::Finished;
            return vec![Out::Failed(pdu.get(1).copied().unwrap_or(FAIL_UNSPECIFIED))];
        }
        match (self.state, code) {
            (State::Response, PAIRING_RESPONSE) => {
                let Some(pres) = pdu.get(..7).and_then(|p| <[u8; 7]>::try_from(p).ok()) else { return self.abort(FAIL_PARAMS) };
                self.pres = pres;
                let size = self.preq[4].min(pres[4]);
                if size < MIN_KEY {
                    return self.abort(FAIL_KEY_SIZE);
                }
                self.sc = self.preq[3] & pres[3] & AUTH_SC != 0;
                self.method = method(self.sc, (self.preq[3] | pres[3]) & AUTH_MITM != 0, self.preq[1], pres[1]);
                self.keys.size = size;
                self.keys.secure = self.sc;
                self.keys.authenticated = self.method != Method::JustWorks;
                let dist = self.preq[6] & pres[6];
                self.want = if self.sc { dist & !KEY_ENC } else { dist } & (KEY_ENC | KEY_ID | KEY_SIGN);
                if self.sc {
                    self.state = State::PublicKey;
                    let mut pdu = vec![PUBLIC_KEY];
                    pdu.extend(wire(&self.pkx));
                    pdu.extend(wire(&self.pky));
                    vec![Out::Send(pdu)]
                } else {
                    if self.preq[3] & pres[3] & AUTH_BOND == 0 {
                        self.want = 0;
                    }
                    self.r = [0; 16];
                    self.begin_auth(rng)
                }
            }
            (State::PublicKey, PUBLIC_KEY) => {
                let (Some(x), Some(y)) = (value::<32>(pdu, 1), value::<32>(pdu, 33)) else { return self.abort(FAIL_PARAMS) };
                if x == self.pkx {
                    return self.abort(FAIL_PARAMS);
                }
                let Some(dh) = p256::shared_secret(&self.sk, &x, &y) else { return self.abort(FAIL_DHKEY) };
                self.peer_x = x;
                self.dhkey = dh;
                self.r = [0; 16];
                self.begin_auth(rng)
            }
            (State::Confirm, PAIRING_CONFIRM) => {
                let Some(c) = value::<16>(pdu, 1) else { return self.abort(FAIL_PARAMS) };
                self.peer_confirm = c;
                self.send_random()
            }
            (State::Random, PAIRING_RANDOM) => {
                let Some(nb) = value::<16>(pdu, 1) else { return self.abort(FAIL_PARAMS) };
                self.nb = nb;
                if !self.sc {
                    if self.legacy_confirm(&nb) != self.peer_confirm {
                        return self.abort(FAIL_CONFIRM);
                    }
                    let stk = mask(&crypto::s1(&self.r, &nb, &self.na), self.keys.size);
                    self.state = State::Encrypting;
                    return vec![Out::Encrypt(stk, 0, 0)];
                }
                match self.method {
                    Method::Display | Method::Enter => {
                        if crypto::f4(&self.peer_x, &self.pkx, &nb, 0x80 | self.passkey_bit()) != self.peer_confirm {
                            return self.abort(FAIL_CONFIRM);
                        }
                        self.round += 1;
                        if self.round < PASSKEY_ROUNDS { self.send_confirm(rng) } else { self.stage2() }
                    }
                    Method::JustWorks | Method::Compare => {
                        if crypto::f4(&self.peer_x, &self.pkx, &nb, 0) != self.peer_confirm {
                            return self.abort(FAIL_CONFIRM);
                        }
                        if self.method == Method::Compare {
                            self.state = State::UserConfirm;
                            let v = crypto::g2(&self.pkx, &self.peer_x, &self.na, &self.nb) % 1_000_000;
                            return vec![Out::Ask(Ask::Compare(v))];
                        }
                        self.stage2()
                    }
                }
            }
            (State::DhCheck, DHKEY_CHECK) => {
                let Some(eb) = value::<16>(pdu, 1) else { return self.abort(FAIL_PARAMS) };
                let want = crypto::f6(&self.mackey, &self.nb, &self.na, &self.r, &self.io_b(), &self.b, &self.a);
                if eb != want {
                    return self.abort(FAIL_DHKEY);
                }
                self.state = State::Encrypting;
                vec![Out::Encrypt(mask(&self.ltk, self.keys.size), 0, 0)]
            }
            (State::Keys, ENCRYPTION_INFORMATION) => {
                let Some(ltk) = value::<16>(pdu, 1) else { return self.abort(FAIL_PARAMS) };
                self.keys.ltk = ltk;
                Vec::new()
            }
            (State::Keys, CENTRAL_IDENTIFICATION) => {
                let (Some(ediv), Some(rand)) = (pdu.get(1..3), pdu.get(3..11)) else { return self.abort(FAIL_PARAMS) };
                self.keys.ediv = u16::from_le_bytes([ediv[0], ediv[1]]);
                self.keys.rand = u64::from_le_bytes(rand.try_into().unwrap_or([0; 8]));
                self.got |= KEY_ENC;
                self.finish_keys()
            }
            (State::Keys, IDENTITY_INFORMATION) => {
                let Some(irk) = value::<16>(pdu, 1) else { return self.abort(FAIL_PARAMS) };
                self.keys.irk = Some(irk);
                Vec::new()
            }
            (State::Keys, IDENTITY_ADDRESS) => {
                let (Some(&kind), Some(addr)) = (pdu.get(1), value::<6>(pdu, 2)) else { return self.abort(FAIL_PARAMS) };
                let mut id = [0u8; 7];
                id[0] = kind;
                id[1..].copy_from_slice(&addr);
                self.keys.identity = Some(id);
                self.got |= KEY_ID;
                self.finish_keys()
            }
            (State::Keys, SIGNING_INFORMATION) => {
                self.got |= KEY_SIGN;
                self.finish_keys()
            }
            (_, SECURITY_REQUEST) => Vec::new(),
            _ => self.abort(FAIL_COMMAND),
        }
    }
}
