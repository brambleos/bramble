pub struct Reader<'a> {
    data: &'a [u8],
    at: usize,
    pub bad: bool,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Reader { data, at: 0, bad: false }
    }

    pub fn uint(&mut self) -> u32 {
        if self.at + 4 > self.data.len() {
            self.bad = true;
            return 0;
        }
        let v = u32::from_le_bytes(self.data[self.at..self.at + 4].try_into().unwrap());
        self.at += 4;
        v
    }

    pub fn int(&mut self) -> i32 {
        self.uint() as i32
    }

    pub fn fixed(&mut self) -> f64 {
        self.int() as f64 / 256.0
    }

    pub fn bytes(&mut self) -> &'a [u8] {
        let n = self.uint() as usize;
        let padded = (n + 3) & !3;
        if self.bad || self.at + padded > self.data.len() {
            self.bad = true;
            return &[];
        }
        let b = &self.data[self.at..self.at + n];
        self.at += padded;
        b
    }

    pub fn string(&mut self) -> Option<String> {
        let b = self.bytes();
        if b.is_empty() {
            return None;
        }
        let b = b.strip_suffix(&[0]).unwrap_or(b);
        Some(String::from_utf8_lossy(b).into_owned())
    }
}

pub struct Writer<'a> {
    out: &'a mut Vec<u8>,
    start: usize,
}

impl<'a> Writer<'a> {
    pub fn begin(out: &'a mut Vec<u8>, id: u32, op: u16) -> Self {
        let start = out.len();
        out.extend_from_slice(&id.to_le_bytes());
        out.extend_from_slice(&(op as u32).to_le_bytes());
        Writer { out, start }
    }

    pub fn uint(&mut self, v: u32) -> &mut Self {
        self.out.extend_from_slice(&v.to_le_bytes());
        self
    }

    pub fn int(&mut self, v: i32) -> &mut Self {
        self.uint(v as u32)
    }

    pub fn fixed(&mut self, v: f64) -> &mut Self {
        self.int((v * 256.0).round() as i32)
    }

    pub fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.uint(b.len() as u32);
        self.out.extend_from_slice(b);
        while !self.out.len().is_multiple_of(4) {
            self.out.push(0);
        }
        self
    }

    pub fn string(&mut self, s: &str) -> &mut Self {
        let mut b = s.as_bytes().to_vec();
        b.push(0);
        self.bytes(&b)
    }

    pub fn array(&mut self, v: &[u32]) -> &mut Self {
        let b: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
        self.bytes(&b)
    }
}

impl Drop for Writer<'_> {
    fn drop(&mut self) {
        let size = (self.out.len() - self.start) as u32;
        let op = u32::from_le_bytes(self.out[self.start + 4..self.start + 8].try_into().unwrap());
        self.out[self.start + 4..self.start + 8].copy_from_slice(&((size << 16) | (op & 0xFFFF)).to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut out = Vec::new();
        Writer::begin(&mut out, 7, 3).uint(5).int(-2).string("hello").array(&[1, 2]).fixed(1.5);
        assert_eq!(u32::from_le_bytes(out[4..8].try_into().unwrap()), ((out.len() as u32) << 16) | 3);
        let mut r = Reader::new(&out[8..]);
        assert_eq!(r.uint(), 5);
        assert_eq!(r.int(), -2);
        assert_eq!(r.string().as_deref(), Some("hello"));
        assert_eq!(r.bytes(), &[1, 0, 0, 0, 2, 0, 0, 0]);
        assert_eq!(r.fixed(), 1.5);
        assert!(!r.bad);
        r.uint();
        assert!(r.bad);
    }
}
