use core::ptr::{addr_of, read_volatile};

#[cfg(not(feature = "virt"))]
use crate::{board, cache, mmio::Mmio};
use crate::timer;

#[cfg(not(feature = "virt"))]
const MBOX: Mmio = unsafe { Mmio::new(board::MAILBOX_BASE) };
const READ: usize = 0x00;
const READ_STATUS: usize = 0x18;
const WRITE: usize = 0x20;
const WRITE_STATUS: usize = 0x38;
const FULL: u32 = 1 << 31;
const EMPTY: u32 = 1 << 30;
const PROPERTY_CHANNEL: u32 = 8;
const RESPONSE_OK: u32 = 0x8000_0000;
const TAG_RESPONSE: u32 = 1 << 31;
const TIMEOUT_US: u64 = 1_000_000;
const WORDS: usize = 64;

pub const TAG_BOARD_REVISION: u32 = 0x0001_0002;
const TAG_BOARD_MAC: u32 = 0x0001_0003;
const TAG_BOARD_SERIAL: u32 = 0x0001_0004;
pub const TAG_ARM_MEMORY: u32 = 0x0001_0005;
pub const TAG_GET_CLOCK_RATE: u32 = 0x0003_0002;
pub const TAG_GET_EDID_BLOCK: u32 = 0x0003_0020;
pub const TAG_ALLOCATE_BUFFER: u32 = 0x0004_0001;
pub const TAG_GET_DISPLAY_SIZE: u32 = 0x0004_0003;
pub const TAG_GET_PITCH: u32 = 0x0004_0008;
const TAG_GET_THROTTLED: u32 = 0x0003_0046;
const TAG_GET_MAX_CLOCK_RATE: u32 = 0x0003_0004;
const TAG_SET_CLOCK_RATE: u32 = 0x0003_8002;
const TAG_GET_CLOCK_MEASURED: u32 = 0x0003_0047;
pub const CLOCK_ARM: u32 = 3;
pub const CLOCK_CORE: u32 = 4;
#[cfg(not(feature = "virt"))]
const TAG_GET_TEMPERATURE: u32 = 0x0003_0006;
pub const TAG_SET_PHYSICAL_SIZE: u32 = 0x0004_8003;
pub const TAG_SET_VIRTUAL_SIZE: u32 = 0x0004_8004;
pub const TAG_SET_DEPTH: u32 = 0x0004_8005;
pub const TAG_SET_PIXEL_ORDER: u32 = 0x0004_8006;
pub const TAG_SET_VIRTUAL_OFFSET: u32 = 0x0004_8009;
#[cfg(feature = "pi3")]
pub const TAG_SET_POWER_STATE: u32 = 0x0002_8001;
pub const TAG_NOTIFY_XHCI_RESET: u32 = 0x0003_0058;
#[cfg(not(feature = "virt"))]
const TAG_GET_COMMAND_LINE: u32 = 0x0005_0001;
#[cfg(not(feature = "virt"))]
const COMMAND_LINE_WORDS: usize = 512;
#[cfg(any(feature = "pi3", feature = "pi4"))]
pub const TAG_VCHIQ_INIT: u32 = 0x0004_8010;
#[cfg(feature = "pi3")]
const TAG_ENABLE_QPU: u32 = 0x0003_0012;
#[cfg(not(any(feature = "qemu", feature = "virt")))]
const TAG_GET_REBOOT_FLAGS: u32 = 0x0003_0064;
#[cfg(not(any(feature = "qemu", feature = "virt")))]
const TAG_SET_REBOOT_FLAGS: u32 = 0x0003_8064;

#[cfg(feature = "pi3")]
pub const POWER_USB: u32 = 3;
#[cfg(feature = "pi3")]
const POWER_ON: u32 = 1 << 0;
#[cfg(feature = "pi3")]
const POWER_WAIT: u32 = 1 << 1;
#[cfg(feature = "pi3")]
const POWER_NO_DEVICE: u32 = 1 << 1;

#[derive(Debug)]
pub enum Error {
    Timeout,
    BadAddress,
    Rejected,
    TooLarge,
}

#[repr(C, align(64))]
struct Buffer([u32; WORDS]);

const _: () = assert!(size_of::<Buffer>().is_multiple_of(64));

pub struct Request {
    buf: Buffer,
    len: usize,
    overflow: bool,
}

impl Request {
    pub fn new() -> Self {
        Self { buf: Buffer([0; WORDS]), len: 2, overflow: false }
    }

    pub fn tag(&mut self, id: u32, values: &[u32], response_words: usize) -> usize {
        let words = values.len().max(response_words);
        let at = self.len;
        if at + 3 + words + 1 > WORDS {
            self.overflow = true;
            return at;
        }
        self.buf.0[at] = id;
        self.buf.0[at + 1] = (words * 4) as u32;
        self.buf.0[at + 2] = 0;
        self.buf.0[at + 3..at + 3 + values.len()].copy_from_slice(values);
        self.len = at + 3 + words;
        at
    }

    pub fn send(&mut self) -> Result<(), Error> {
        if self.overflow {
            return Err(Error::TooLarge);
        }
        self.buf.0[self.len] = 0;
        self.buf.0[0] = ((self.len + 1) * 4) as u32;
        self.buf.0[1] = 0;
        call(&mut self.buf)
    }

    #[cfg(feature = "pi3")]
    #[allow(dead_code)]
    pub fn send_uncached(&mut self) -> Result<(), Error> {
        if self.overflow {
            return Err(Error::TooLarge);
        }
        self.buf.0[self.len] = 0;
        self.buf.0[0] = ((self.len + 1) * 4) as u32;
        self.buf.0[1] = 0;
        call_words_via(&mut self.buf.0, 0xC000_0000)
    }

    pub fn value(&self, at: usize, index: usize) -> Option<u32> {
        let code = unsafe { read_volatile(addr_of!(self.buf.0[at + 2])) };
        if code & TAG_RESPONSE == 0 {
            return None;
        }
        Some(unsafe { read_volatile(addr_of!(self.buf.0[at + 3 + index])) })
    }

    #[cfg(any(feature = "pi3", feature = "pi4"))]
    pub fn answered(&self, at: usize) -> Option<u32> {
        let code = unsafe { read_volatile(addr_of!(self.buf.0[at + 2])) };
        (code & TAG_RESPONSE != 0).then_some(code & !TAG_RESPONSE)
    }
}

fn wait_until(mut ready: impl FnMut() -> bool) -> Result<(), Error> {
    let deadline = timer::now() + timer::us_to_ticks(TIMEOUT_US);
    while !ready() {
        if timer::now() > deadline {
            return Err(Error::Timeout);
        }
        core::hint::spin_loop();
    }
    Ok(())
}

#[cfg(feature = "virt")]
fn call(_buf: &mut Buffer) -> Result<(), Error> {
    Err(Error::Rejected)
}

#[cfg(not(feature = "virt"))]
fn call(buf: &mut Buffer) -> Result<(), Error> {
    call_words(&mut buf.0)
}

#[cfg(not(feature = "virt"))]
fn call_words(buf: &mut [u32]) -> Result<(), Error> {
    call_words_via(buf, 0)
}

#[cfg(not(feature = "virt"))]
fn call_words_via(buf: &mut [u32], alias: u32) -> Result<(), Error> {
    let addr = buf.as_mut_ptr() as usize;
    if addr > u32::MAX as usize || !addr.is_multiple_of(64) {
        return Err(Error::BadAddress);
    }
    let len = size_of_val(buf);
    let word = (addr as u32 | alias) | PROPERTY_CHANNEL;
    cache::clean_invalidate(addr, len);
    wait_until(|| MBOX.read(WRITE_STATUS) & FULL == 0)?;
    MBOX.write(WRITE, word);
    loop {
        wait_until(|| MBOX.read(READ_STATUS) & EMPTY == 0)?;
        if MBOX.read(READ) == word {
            break;
        }
    }
    cache::clean_invalidate(addr, len);
    if unsafe { read_volatile(addr_of!(buf[1])) } == RESPONSE_OK { Ok(()) } else { Err(Error::Rejected) }
}

#[cfg(any(feature = "pi3", feature = "pi4"))]
pub fn post(channel: u32, data: u32) -> Result<(), Error> {
    wait_until(|| MBOX.read(WRITE_STATUS) & FULL == 0)?;
    MBOX.write(WRITE, (data & !0xF) | (channel & 0xF));
    Ok(())
}

fn single(id: u32, values: &[u32], response_words: usize) -> Option<[u32; 2]> {
    let mut request = Request::new();
    let at = request.tag(id, values, response_words);
    request.send().ok()?;
    Some([request.value(at, 0)?, if response_words > 1 { request.value(at, 1)? } else { 0 }])
}

pub fn board_revision() -> Option<u32> {
    single(TAG_BOARD_REVISION, &[], 1).map(|v| v[0])
}

pub fn board_mac() -> Option<[u8; 6]> {
    single(TAG_BOARD_MAC, &[], 2).map(|v| crate::net::hwaddr::from_words(v[0], v[1])).filter(crate::net::hwaddr::usable)
}

pub fn board_serial() -> Option<u64> {
    single(TAG_BOARD_SERIAL, &[], 2).map(|v| (v[1] as u64) << 32 | v[0] as u64).filter(|&s| s != 0)
}

pub fn arm_memory() -> Option<(u32, u32)> {
    single(TAG_ARM_MEMORY, &[], 2).map(|v| (v[0], v[1]))
}

pub fn edid_block(block: u32) -> Option<[u8; 128]> {
    let mut request = Request::new();
    let at = request.tag(TAG_GET_EDID_BLOCK, &[block], 34);
    request.send().ok()?;
    if request.value(at, 0)? != block || request.value(at, 1)? != 0 {
        return None;
    }
    let mut out = [0u8; 128];
    for (i, chunk) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        *chunk = request.value(at, 2 + i)?.to_le_bytes();
    }
    Some(out)
}

#[cfg(not(feature = "virt"))]
#[repr(C, align(64))]
pub struct LineBuf([u32; COMMAND_LINE_WORDS]);

#[cfg(not(feature = "virt"))]
impl LineBuf {
    pub const fn new() -> Self {
        Self([0; COMMAND_LINE_WORDS])
    }
}

#[cfg(not(feature = "virt"))]
static COMMAND_LINE: crate::sync::SpinLock<LineBuf> = crate::sync::SpinLock::new(LineBuf::new());

#[cfg(not(feature = "virt"))]
pub fn command_line(out: &mut [u8]) -> Option<usize> {
    command_line_in(&mut COMMAND_LINE.lock(), out)
}

#[cfg(not(feature = "virt"))]
pub fn command_line_in(buf: &mut LineBuf, out: &mut [u8]) -> Option<usize> {
    let room = (COMMAND_LINE_WORDS - 6) * 4;
    buf.0.fill(0);
    buf.0[0] = (COMMAND_LINE_WORDS * 4) as u32;
    buf.0[2] = TAG_GET_COMMAND_LINE;
    buf.0[3] = room as u32;
    call_words(&mut buf.0).ok()?;
    let code = unsafe { read_volatile(addr_of!(buf.0[4])) };
    if code & TAG_RESPONSE == 0 {
        return None;
    }
    let n = ((code & !TAG_RESPONSE) as usize).min(room).min(out.len());
    for (i, b) in out[..n].iter_mut().enumerate() {
        *b = (unsafe { read_volatile(addr_of!(buf.0[5 + i / 4])) } >> (8 * (i % 4))) as u8;
    }
    Some(n)
}

pub fn clock_rate(clock: u32) -> Option<u32> {
    single(TAG_GET_CLOCK_RATE, &[clock], 2).map(|v| v[1]).filter(|&hz| hz != 0)
}

pub fn boost_arm() {
    let mhz = |hz: Option<u32>| hz.map_or(0, |h| h / 1_000_000);
    let before = clock_rate(CLOCK_ARM);
    let Some(max) = single(TAG_GET_MAX_CLOCK_RATE, &[CLOCK_ARM], 2).map(|v| v[1]).filter(|&hz| hz != 0) else {
        crate::println!("cpu: the firmware gives no top ARM clock, so it stays at {} MHz", mhz(before));
        return;
    };
    let set = single(TAG_SET_CLOCK_RATE, &[CLOCK_ARM, max, 0], 2).map(|v| v[1]).filter(|&hz| hz != 0);
    let measured = single(TAG_GET_CLOCK_MEASURED, &[CLOCK_ARM], 2).map(|v| v[1]).filter(|&hz| hz != 0);
    crate::println!("cpu: ARM clock {} MHz, raised to {} of {} MHz (measured {} MHz)", mhz(before), mhz(set), mhz(Some(max)), mhz(measured));
}

/// The SoC temperature in milli-degrees Celsius, as the firmware measures it. Every Raspberry Pi
/// firmware answers this, but only since the Pi 3, so it is None rather than wrong elsewhere.
#[cfg(not(feature = "virt"))]
pub fn temperature() -> Option<u32> {
    single(TAG_GET_TEMPERATURE, &[0], 2).map(|v| v[1]).filter(|&t| t > 0 && t < 150_000)
}

#[cfg(feature = "virt")]
pub fn temperature() -> Option<u32> {
    None
}

pub fn throttled() -> Option<u32> {
    single(TAG_GET_THROTTLED, &[0], 1).map(|v| v[0])
}

#[cfg(not(any(feature = "virt", feature = "pi5")))]
pub fn throttled_and_temperature() -> (Option<u32>, Option<u32>) {
    let mut request = Request::new();
    let flags = request.tag(TAG_GET_THROTTLED, &[0], 1);
    let temp = request.tag(TAG_GET_TEMPERATURE, &[0], 2);
    if request.send().is_err() {
        return (None, None);
    }
    (request.value(flags, 0), request.value(temp, 1).filter(|&t| t > 0 && t < 150_000))
}

pub fn pitch() -> Option<u32> {
    single(TAG_GET_PITCH, &[], 1).map(|v| v[0]).filter(|&p| p > 0)
}

pub fn display_size() -> Option<(u32, u32)> {
    single(TAG_GET_DISPLAY_SIZE, &[], 2).map(|v| (v[0], v[1])).filter(|&(w, h)| w > 0 && h > 0)
}

#[allow(dead_code)]
#[cfg(feature = "pi3")]
pub enum PowerFault {
    Call(Error),
    Unanswered,
    OtherDevice(u32),
    NoDevice,
    Off(u32),
}

#[cfg(feature = "pi3")]
impl core::fmt::Display for PowerFault {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        match self {
            PowerFault::Call(e) => write!(f, "mailbox call failed ({e:?})"),
            PowerFault::Unanswered => f.write_str("the firmware did not answer the request"),
            PowerFault::OtherDevice(d) => write!(f, "the answer was for device {d}"),
            PowerFault::NoDevice => f.write_str("the firmware says there is no such device"),
            PowerFault::Off(state) => write!(f, "the device is still off (state {state:#x})"),
        }
    }
}

#[cfg(feature = "pi3")]
pub fn power_on(device: u32) -> Result<(), PowerFault> {
    let mut request = Request::new();
    let at = request.tag(TAG_SET_POWER_STATE, &[device, POWER_ON | POWER_WAIT], 2);
    request.send().map_err(PowerFault::Call)?;
    let (Some(id), Some(state)) = (request.value(at, 0), request.value(at, 1)) else {
        return Err(PowerFault::Unanswered);
    };
    if id != device {
        Err(PowerFault::OtherDevice(id))
    } else if state & POWER_NO_DEVICE != 0 {
        Err(PowerFault::NoDevice)
    } else if state & POWER_ON == 0 {
        Err(PowerFault::Off(state))
    } else {
        Ok(())
    }
}

#[cfg(feature = "pi3")]
pub fn enable_qpu(on: bool) -> bool {
    single(TAG_ENABLE_QPU, &[on as u32], 1).is_some_and(|v| v[0] == 0)
}

#[allow(dead_code)]
pub fn notify_xhci_reset(pci_address: u32) -> bool {
    single(TAG_NOTIFY_XHCI_RESET, &[pci_address], 1).is_some()
}

#[cfg(not(any(feature = "qemu", feature = "virt")))]
pub fn set_reboot_flags(flags: u32) -> Option<u32> {
    single(TAG_SET_REBOOT_FLAGS, &[flags], 1).map(|v| v[0])
}

#[cfg(not(any(feature = "qemu", feature = "virt")))]
pub fn reboot_flags() -> Option<u32> {
    single(TAG_GET_REBOOT_FLAGS, &[0], 1).map(|v| v[0])
}
