use bramble_gui::image::{self, Image, Spread};
use bramble_gui::sys::{syscall, syscall6};

const DEC_TAKE: u64 = 1040;
const DEC_GIVE: u64 = 1041;
const PICTURE: u32 = 1;
const PROBE: u32 = 2;
const NATURAL: u32 = 3;
const GIVE_PIXELS: u64 = 0;
const GIVE_SIZE: u64 = 1;
const GIVE_ERROR: u64 = 2;
const HEAD: usize = 16;

fn main() {
    let mut buf: Vec<u8> = vec![0; 1 << 20];
    loop {
        let n = syscall(DEC_TAKE, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0);
        if n < 0 {
            eprintln!("only the desktop runs the picture decoder");
            std::process::exit(1);
        }
        let n = n as usize;
        if n > buf.len() {
            if buf.try_reserve_exact(n - buf.len()).is_err() {
                give_error("The picture is too large to open.");
                continue;
            }
            buf.resize(n, 0);
            continue;
        }
        answer(&buf[..n]);
    }
}

fn word(d: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([d[at], d[at + 1], d[at + 2], d[at + 3]])
}

fn answer(req: &[u8]) {
    if req.len() < HEAD {
        return give_error("The request was damaged.");
    }
    let (kind, w, h, fill) = (word(req, 0), word(req, 4), word(req, 8), word(req, 12) != 0);
    let data = &req[HEAD..];
    if kind != PROBE {
        test_trap(data);
    }
    let Some((_, sw, sh)) = image::probe(data) else {
        return give_error("Bramble can open PNG, JPEG, BMP and GIF pictures.");
    };
    let made = match kind {
        PROBE => {
            syscall(DEC_GIVE, GIVE_SIZE, 0, sw as u64, sh as u64);
            return;
        }
        PICTURE => picture(data, sw, sh, w.max(1), h.max(1), fill),
        NATURAL => image::decode(data, 0, 0),
        _ => return give_error("The request was damaged."),
    };
    match made {
        Ok(img) => {
            syscall6(DEC_GIVE, GIVE_PIXELS, img.px.as_ptr() as u64, img.w as u64, img.h as u64, (sw as u64) << 32 | sh as u64, 0);
        }
        Err(e) => give_error(&format!("The picture couldn't be read ({e}).")),
    }
}

fn picture(data: &[u8], sw: u32, sh: u32, w: u32, h: u32, fill: bool) -> Result<Image, &'static str> {
    let (w, h, sw, sh) = (w as u64, h as u64, sw as u64, sh as u64);
    let by_height = (sw * h > sh * w) == fill;
    let (ww, wh) = if by_height { ((sw * h).div_ceil(sh), h) } else { (w, (sh * w).div_ceil(sw)) };
    let (ww, wh) = (ww.clamp(1, sw), wh.clamp(1, sh));
    let img = image::decode(data, ww as u32, wh as u32)?;
    let on = Threads(std::thread::available_parallelism().map_or(1, |n| n.get()).min(8));
    Ok(if fill { image::resize_fill_on(&img, w as u32, h as u32, &on) } else { image::resize_fit_on(&img, w as u32, h as u32, &on) })
}

const BAND_ROWS: usize = 32;

struct Threads(usize);

impl Spread for Threads {
    fn spread(&self, rows: usize, row_len: usize, out: &mut [u32], job: &(dyn Fn(usize, &mut [u32]) -> bool + Sync)) -> bool {
        let n = self.0.min(rows / BAND_ROWS).max(1);
        if n == 1 || row_len == 0 {
            return job(0, out);
        }
        let per = rows.div_ceil(n);
        std::thread::scope(|s| {
            let mut bands = out.chunks_mut(per * row_len).enumerate();
            let Some((_, first)) = bands.next() else { return true };
            let mut workers = Vec::new();
            let mut ok = true;
            for (i, band) in bands {
                match std::thread::Builder::new().stack_size(64 << 10).spawn_scoped(s, move || job(i * per, band)) {
                    Ok(h) => workers.push(h),
                    Err(_) => ok = false,
                }
            }
            ok &= job(0, first);
            workers.into_iter().fold(ok, |all, h| h.join().unwrap_or(false) && all)
        })
    }
}

fn test_trap(data: &[u8]) {
    if data.ends_with(b"bramble-test-crash") {
        #[cfg(target_arch = "aarch64")]
        unsafe { core::arch::asm!("udf #0") };
        #[cfg(target_arch = "x86_64")]
        unsafe { core::arch::asm!("ud2") };
    }
    if data.ends_with(b"bramble-test-hang") {
        loop {
            core::hint::spin_loop();
        }
    }
}

fn give_error(text: &str) {
    syscall(DEC_GIVE, GIVE_ERROR, text.as_ptr() as u64, text.len() as u64, 0);
}
