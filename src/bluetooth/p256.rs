type Fe = [u64; 4];

const P: Fe = [0xFFFF_FFFF_FFFF_FFFF, 0x0000_0000_FFFF_FFFF, 0, 0xFFFF_FFFF_0000_0001];
const N: Fe = [0xF3B9_CAC2_FC63_2551, 0xBCE6_FAAD_A717_9E84, 0xFFFF_FFFF_FFFF_FFFF, 0xFFFF_FFFF_0000_0000];
const B: Fe = [0x3BCE_3C3E_27D2_604B, 0x651D_06B0_CC53_B0F6, 0xB3EB_BD55_7698_86BC, 0x5AC6_35D8_AA3A_93E7];
const GX: Fe = [0xF4A1_3945_D898_C296, 0x7703_7D81_2DEB_33A0, 0xF8BC_E6E5_63A4_40F2, 0x6B17_D1F2_E12C_4247];
const GY: Fe = [0xCBB6_4068_37BF_51F5, 0x2BCE_3357_6B31_5ECE, 0x8EE7_EB4A_7C0F_9E16, 0x4FE3_42E2_FE1A_7F9B];

const fn add_raw(a: &Fe, b: &Fe) -> (Fe, u64) {
    let mut r = [0u64; 4];
    let mut c = 0u128;
    let mut i = 0;
    while i < 4 {
        let s = a[i] as u128 + b[i] as u128 + c;
        r[i] = s as u64;
        c = s >> 64;
        i += 1;
    }
    (r, c as u64)
}

const fn sub_raw(a: &Fe, b: &Fe) -> (Fe, u64) {
    let mut r = [0u64; 4];
    let mut borrow = 0u64;
    let mut i = 0;
    while i < 4 {
        let (d1, b1) = a[i].overflowing_sub(b[i]);
        let (d2, b2) = d1.overflowing_sub(borrow);
        r[i] = d2;
        borrow = (b1 | b2) as u64;
        i += 1;
    }
    (r, borrow)
}

const fn reduce(r: Fe, carry: u64) -> Fe {
    let (s, borrow) = sub_raw(&r, &P);
    if carry != 0 || borrow == 0 { s } else { r }
}

const fn add(a: &Fe, b: &Fe) -> Fe {
    let (r, c) = add_raw(a, b);
    reduce(r, c)
}

fn sub(a: &Fe, b: &Fe) -> Fe {
    let (r, borrow) = sub_raw(a, b);
    if borrow != 0 { add_raw(&r, &P).0 } else { r }
}

const fn r2() -> Fe {
    let mut x: Fe = [1, 0, 0, 0];
    let mut i = 0;
    while i < 512 {
        x = add(&x, &x);
        i += 1;
    }
    x
}

const R2: Fe = r2();

fn mul(a: &Fe, b: &Fe) -> Fe {
    let mut t = [0u64; 6];
    for &bi in b {
        let mut c = 0u128;
        for j in 0..4 {
            let s = t[j] as u128 + a[j] as u128 * bi as u128 + c;
            t[j] = s as u64;
            c = s >> 64;
        }
        let s = t[4] as u128 + c;
        t[4] = s as u64;
        t[5] = (s >> 64) as u64;
        let m = t[0];
        let s = t[0] as u128 + m as u128 * P[0] as u128;
        let mut c = s >> 64;
        for j in 1..4 {
            let s = t[j] as u128 + m as u128 * P[j] as u128 + c;
            t[j - 1] = s as u64;
            c = s >> 64;
        }
        let s = t[4] as u128 + c;
        t[3] = s as u64;
        t[4] = t[5] + (s >> 64) as u64;
        t[5] = 0;
    }
    reduce([t[0], t[1], t[2], t[3]], t[4])
}

fn sqr(a: &Fe) -> Fe {
    mul(a, a)
}

fn to_mont(a: &Fe) -> Fe {
    mul(a, &R2)
}

fn from_mont(a: &Fe) -> Fe {
    mul(a, &[1, 0, 0, 0])
}

fn is_zero(a: &Fe) -> bool {
    a.iter().all(|&x| x == 0)
}

fn less(a: &Fe, m: &Fe) -> bool {
    sub_raw(a, m).1 != 0
}

fn inv(a: &Fe) -> Fe {
    let e = sub_raw(&P, &[2, 0, 0, 0]).0;
    let mut r = to_mont(&[1, 0, 0, 0]);
    for i in (0..256).rev() {
        r = sqr(&r);
        if e[i / 64] >> (i % 64) & 1 != 0 {
            r = mul(&r, a);
        }
    }
    r
}

pub fn fe_from_bytes(b: &[u8; 32]) -> Fe {
    core::array::from_fn(|i| u64::from_be_bytes(b[24 - 8 * i..32 - 8 * i].try_into().unwrap()))
}

pub fn fe_to_bytes(a: &Fe) -> [u8; 32] {
    let mut out = [0u8; 32];
    for i in 0..4 {
        out[24 - 8 * i..32 - 8 * i].copy_from_slice(&a[i].to_be_bytes());
    }
    out
}

#[derive(Clone, Copy)]
struct Point {
    x: Fe,
    y: Fe,
    z: Fe,
    inf: bool,
}

impl Point {
    fn double(&self) -> Point {
        if self.inf || is_zero(&self.y) {
            return Point { inf: true, ..*self };
        }
        let delta = sqr(&self.z);
        let gamma = sqr(&self.y);
        let beta = mul(&self.x, &gamma);
        let t = mul(&sub(&self.x, &delta), &add(&self.x, &delta));
        let alpha = add(&add(&t, &t), &t);
        let beta4 = add(&add(&beta, &beta), &add(&beta, &beta));
        let x3 = sub(&sqr(&alpha), &add(&beta4, &beta4));
        let yz = add(&self.y, &self.z);
        let z3 = sub(&sub(&sqr(&yz), &gamma), &delta);
        let g2 = sqr(&gamma);
        let g8 = add(&add(&add(&g2, &g2), &add(&g2, &g2)), &add(&add(&g2, &g2), &add(&g2, &g2)));
        let y3 = sub(&mul(&alpha, &sub(&beta4, &x3)), &g8);
        Point { x: x3, y: y3, z: z3, inf: false }
    }

    fn add(&self, o: &Point) -> Point {
        if self.inf {
            return *o;
        }
        if o.inf {
            return *self;
        }
        let z1z1 = sqr(&self.z);
        let z2z2 = sqr(&o.z);
        let u1 = mul(&self.x, &z2z2);
        let u2 = mul(&o.x, &z1z1);
        let s1 = mul(&mul(&self.y, &o.z), &z2z2);
        let s2 = mul(&mul(&o.y, &self.z), &z1z1);
        let h = sub(&u2, &u1);
        let rr = sub(&s2, &s1);
        if is_zero(&h) {
            return if is_zero(&rr) { self.double() } else { Point { inf: true, ..*self } };
        }
        let h2 = add(&h, &h);
        let i = sqr(&h2);
        let j = mul(&h, &i);
        let r = add(&rr, &rr);
        let v = mul(&u1, &i);
        let x3 = sub(&sub(&sqr(&r), &j), &add(&v, &v));
        let s1j = mul(&s1, &j);
        let y3 = sub(&mul(&r, &sub(&v, &x3)), &add(&s1j, &s1j));
        let zz = add(&self.z, &o.z);
        let z3 = mul(&sub(&sub(&sqr(&zz), &z1z1), &z2z2), &h);
        Point { x: x3, y: y3, z: z3, inf: false }
    }

    fn affine(&self) -> Option<(Fe, Fe)> {
        if self.inf {
            return None;
        }
        let zi = inv(&self.z);
        let zi2 = sqr(&zi);
        let x = mul(&self.x, &zi2);
        let y = mul(&self.y, &mul(&zi2, &zi));
        Some((from_mont(&x), from_mont(&y)))
    }
}

fn mul_point(k: &Fe, p: &Point) -> Point {
    let mut r = Point { inf: true, ..*p };
    for i in (0..256).rev() {
        r = r.double();
        if k[i / 64] >> (i % 64) & 1 != 0 {
            r = r.add(p);
        }
    }
    r
}

fn point(x: &Fe, y: &Fe) -> Point {
    Point { x: to_mont(x), y: to_mont(y), z: to_mont(&[1, 0, 0, 0]), inf: false }
}

pub fn valid_scalar(k: &[u8; 32]) -> bool {
    let k = fe_from_bytes(k);
    !is_zero(&k) && less(&k, &N)
}

pub fn on_curve(x: &[u8; 32], y: &[u8; 32]) -> bool {
    let (x, y) = (fe_from_bytes(x), fe_from_bytes(y));
    if !less(&x, &P) || !less(&y, &P) {
        return false;
    }
    let (xm, ym) = (to_mont(&x), to_mont(&y));
    let rhs = sub(&mul(&sqr(&xm), &xm), &add(&add(&xm, &xm), &xm));
    let rhs = add(&rhs, &to_mont(&B));
    from_mont(&sqr(&ym)) == from_mont(&rhs)
}

pub fn public_key(private: &[u8; 32]) -> Option<([u8; 32], [u8; 32])> {
    if !valid_scalar(private) {
        return None;
    }
    let (x, y) = mul_point(&fe_from_bytes(private), &point(&GX, &GY)).affine()?;
    Some((fe_to_bytes(&x), fe_to_bytes(&y)))
}

pub fn shared_secret(private: &[u8; 32], x: &[u8; 32], y: &[u8; 32]) -> Option<[u8; 32]> {
    if !valid_scalar(private) || !on_curve(x, y) {
        return None;
    }
    let (sx, _) = mul_point(&fe_from_bytes(private), &point(&fe_from_bytes(x), &fe_from_bytes(y))).affine()?;
    Some(fe_to_bytes(&sx))
}
