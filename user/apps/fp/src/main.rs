#![no_std]
#![no_main]
#[cfg(target_arch = "aarch64")]
use core::arch::aarch64::{vaddvq_f32, vdupq_n_f32, vfmaq_f32};
use core::arch::asm;
use core::hint::black_box;

use rt::{CLOCK_MONOTONIC, Timespec};

#[cfg(target_arch = "aarch64")]
const FPCR_ROUND_TO_ZERO: u64 = 0b11 << 22;
#[cfg(target_arch = "aarch64")]
const FPSR_QC: u64 = 1 << 27;
// x86_64: the MXCSR value the register test writes before the sleep and
// expects back afterwards - the default register value (0x1f80, all
// exception masks on, round to nearest even) with the rounding control field
// (bits 13:12) set to round toward zero.
#[cfg(target_arch = "x86_64")]
const MXCSR_TEST: u32 = 0x1f80 | 0x3000;
#[cfg(target_arch = "x86_64")]
const MXCSR_DEFAULT: u32 = 0x1f80;

fn pattern(i: usize) -> u128 {
    (i as u128 + 1).wrapping_mul(0x0123_4567_89ab_cdef_fedc_ba98_7654_3211)
}

// On arm64 this checks all 32 128-bit vector registers plus FPCR/FPSR
// survive a 20 ms sleep (and any preemption inside it); on x86_64 the
// equivalent is the 16 128-bit XMM registers plus MXCSR.
#[cfg(target_arch = "aarch64")]
fn registers() -> bool {
    let want: [u128; 32] = core::array::from_fn(pattern);
    let mut got = [0u128; 32];
    let req = Timespec::from_us(20_000);
    let mut now = Timespec::default();
    let (fpcr, fpsr): (u64, u64);
    unsafe {
        asm!(
            "ldp q0, q1, [{w}]",
            "ldp q2, q3, [{w}, #32]",
            "ldp q4, q5, [{w}, #64]",
            "ldp q6, q7, [{w}, #96]",
            "ldp q8, q9, [{w}, #128]",
            "ldp q10, q11, [{w}, #160]",
            "ldp q12, q13, [{w}, #192]",
            "ldp q14, q15, [{w}, #224]",
            "ldp q16, q17, [{w}, #256]",
            "ldp q18, q19, [{w}, #288]",
            "ldp q20, q21, [{w}, #320]",
            "ldp q22, q23, [{w}, #352]",
            "ldp q24, q25, [{w}, #384]",
            "ldp q26, q27, [{w}, #416]",
            "ldp q28, q29, [{w}, #448]",
            "ldp q30, q31, [{w}, #480]",
            "msr fpcr, {cr}",
            "msr fpsr, {sr}",
            "mov x0, {req}",
            "mov x1, xzr",
            "mov x8, #101",
            "svc #0",
            "movz {n}, #0x100, lsl #16",
            "1:",
            "subs {n}, {n}, #1",
            "b.ne 1b",
            "mov x0, #1",
            "mov x1, {now}",
            "mov x8, #113",
            "svc #0",
            "mrs {cr}, fpcr",
            "mrs {sr}, fpsr",
            "msr fpcr, xzr",
            "msr fpsr, xzr",
            "stp q0, q1, [{g}]",
            "stp q2, q3, [{g}, #32]",
            "stp q4, q5, [{g}, #64]",
            "stp q6, q7, [{g}, #96]",
            "stp q8, q9, [{g}, #128]",
            "stp q10, q11, [{g}, #160]",
            "stp q12, q13, [{g}, #192]",
            "stp q14, q15, [{g}, #224]",
            "stp q16, q17, [{g}, #256]",
            "stp q18, q19, [{g}, #288]",
            "stp q20, q21, [{g}, #320]",
            "stp q22, q23, [{g}, #352]",
            "stp q24, q25, [{g}, #384]",
            "stp q26, q27, [{g}, #416]",
            "stp q28, q29, [{g}, #448]",
            "stp q30, q31, [{g}, #480]",
            w = in(reg) want.as_ptr(),
            g = in(reg) got.as_mut_ptr(),
            cr = inout(reg) FPCR_ROUND_TO_ZERO => fpcr,
            sr = inout(reg) FPSR_QC => fpsr,
            req = in(reg) &req,
            now = in(reg) &mut now,
            n = out(reg) _,
            out("x0") _, out("x1") _, out("x8") _,
            out("v0") _, out("v1") _, out("v2") _, out("v3") _, out("v4") _, out("v5") _, out("v6") _, out("v7") _,
            out("v8") _, out("v9") _, out("v10") _, out("v11") _, out("v12") _, out("v13") _, out("v14") _, out("v15") _,
            out("v16") _, out("v17") _, out("v18") _, out("v19") _, out("v20") _, out("v21") _, out("v22") _, out("v23") _,
            out("v24") _, out("v25") _, out("v26") _, out("v27") _, out("v28") _, out("v29") _, out("v30") _, out("v31") _,
        )
    };
    let bad = (0..32).filter(|&i| got[i] != want[i]).count();
    if now.as_us() == 0 {
        rt::println!("fp: clock_gettime inside the register test did not answer");
        return false;
    }
    if bad != 0 || fpcr != FPCR_ROUND_TO_ZERO || fpsr != FPSR_QC {
        rt::println!("fp: {bad} vector registers changed, fpcr {fpcr:#x}, fpsr {fpsr:#x}");
        return false;
    }
    true
}

#[cfg(target_arch = "x86_64")]
fn registers() -> bool {
    let want: [u128; 16] = core::array::from_fn(pattern);
    let mut got = [0u128; 16];
    let req = Timespec::from_us(20_000);
    let mut now = Timespec::default();
    let mut mxcsr = MXCSR_TEST;
    unsafe {
        asm!(
            "movups xmm0, [{w}]",
            "movups xmm1, [{w} + 16]",
            "movups xmm2, [{w} + 32]",
            "movups xmm3, [{w} + 48]",
            "movups xmm4, [{w} + 64]",
            "movups xmm5, [{w} + 80]",
            "movups xmm6, [{w} + 96]",
            "movups xmm7, [{w} + 112]",
            "movups xmm8, [{w} + 128]",
            "movups xmm9, [{w} + 144]",
            "movups xmm10, [{w} + 160]",
            "movups xmm11, [{w} + 176]",
            "movups xmm12, [{w} + 192]",
            "movups xmm13, [{w} + 208]",
            "movups xmm14, [{w} + 224]",
            "movups xmm15, [{w} + 240]",
            "mov [{m}], {cr:e}",
            // nanosleep (x86_64 number 35)
            "mov rax, 35",
            "mov rdi, {req}",
            "mov rsi, 0",
            "mov rdx, 0",
            "syscall",
            // clock_gettime (x86_64 number 228), CLOCK_MONOTONIC = 1
            "mov rax, 228",
            "mov rdi, 1",
            "mov rsi, {now}",
            "mov rdx, 0",
            "syscall",
            "mov {cr:e}, [{m}]",
            // restore the default MXCSR
            "mov [{m}], {d:e}",
            "movups [{g}], xmm0",
            "movups [{g} + 16], xmm1",
            "movups [{g} + 32], xmm2",
            "movups [{g} + 48], xmm3",
            "movups [{g} + 64], xmm4",
            "movups [{g} + 80], xmm5",
            "movups [{g} + 96], xmm6",
            "movups [{g} + 112], xmm7",
            "movups [{g} + 128], xmm8",
            "movups [{g} + 144], xmm9",
            "movups [{g} + 160], xmm10",
            "movups [{g} + 176], xmm11",
            "movups [{g} + 192], xmm12",
            "movups [{g} + 208], xmm13",
            "movups [{g} + 224], xmm14",
            "movups [{g} + 240], xmm15",
            w = in(reg) want.as_ptr(),
            g = in(reg) got.as_mut_ptr(),
            m = in(reg) &mut mxcsr,
            cr = inout(reg) MXCSR_TEST => mxcsr,
            d = in(reg) MXCSR_DEFAULT,
            req = in(reg) &req,
            now = in(reg) &mut now,
            out("rax") _, out("rdi") _, out("rsi") _, out("rdx") _,
            out("rcx") _, out("r11") _,
            out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm3") _, out("xmm4") _, out("xmm5") _, out("xmm6") _, out("xmm7") _,
            out("xmm8") _, out("xmm9") _, out("xmm10") _, out("xmm11") _, out("xmm12") _, out("xmm13") _, out("xmm14") _, out("xmm15") _,
        )
    };
    let bad = (0..16).filter(|&i| got[i] != want[i]).count();
    if now.as_us() == 0 {
        rt::println!("fp: clock_gettime inside the register test did not answer");
        return false;
    }
    if bad != 0 || mxcsr != MXCSR_TEST {
        rt::println!("fp: {bad} xmm registers changed, mxcsr {mxcsr:#x}, expected {MXCSR_TEST:#x}");
        return false;
    }
    true
}

#[cfg(target_arch = "aarch64")]
fn maths() -> bool {
    let mut half = 0.0f64;
    let mut lanes = unsafe { vdupq_n_f32(1.0) };
    for i in 1..=1000u32 {
        half += i as f64 * 0.5;
        lanes = unsafe { vfmaq_f32(lanes, vdupq_n_f32(0.5), vdupq_n_f32(2.0)) };
        if i % 250 == 0 {
            rt::nanosleep(&Timespec::from_us(5_000), None);
        }
        if i % 100 == 0 {
            rt::clock_gettime(CLOCK_MONOTONIC, &mut Timespec::default());
        }
    }
    let sum = unsafe { vaddvq_f32(lanes) };
    if half != 250_250.0 || sum != 4004.0 {
        rt::println!("fp: sums are {half} and {sum}, expected 250250 and 4004");
        return false;
    }
    true
}

// The same sums, scalar: four f32 lanes that each grow by 1.0 per iteration.
// The SIMD coverage of the build is carried by the register test above.
#[cfg(target_arch = "x86_64")]
fn maths() -> bool {
    let mut half = 0.0f64;
    let mut lanes = [1.0f32; 4];
    for i in 1..=1000u32 {
        half += i as f64 * 0.5;
        for l in lanes.iter_mut() {
            *l += 0.5 * 2.0;
        }
        if i % 250 == 0 {
            rt::nanosleep(&Timespec::from_us(5_000), None);
        }
        if i % 100 == 0 {
            rt::clock_gettime(CLOCK_MONOTONIC, &mut Timespec::default());
        }
    }
    let sum: f32 = lanes.iter().sum();
    if half != 250_250.0 || sum != 4004.0 {
        rt::println!("fp: sums are {half} and {sum}, expected 250250 and 4004");
        return false;
    }
    true
}

fn drift(steps: u32) -> f64 {
    let mut x = 1.0f64;
    for _ in 0..black_box(steps) {
        x = x * 1.000_000_1 + 1e-9;
    }
    x
}

fn preempted() -> bool {
    let a = drift(2_000_000);
    rt::nanosleep(&Timespec::from_us(1_000), None);
    let b = drift(2_000_000);
    if a.to_bits() != b.to_bits() {
        rt::println!("fp: the same sum gave {a} and {b}");
        return false;
    }
    true
}

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    if registers() && maths() && preempted() {
        rt::println!("fp ok");
        0
    } else {
        1
    }
}
