use std::fmt::Write;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    String(String),
    Integer(i64),
    Real(f64),
    Bool(bool),
    Date(String),
    Data(Vec<u8>),
    Array(Vec<Value>),
    Dict(Vec<(String, Value)>),
}

impl Value {
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Dict(items) => items.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Value::Integer(n) => Some(*n),
            Value::Real(r) if r.fract() == 0.0 => Some(*r as i64),
            _ => None,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Value::String(_) => "string",
            Value::Integer(_) => "integer",
            Value::Real(_) => "real",
            Value::Bool(_) => "boolean",
            Value::Date(_) => "date",
            Value::Data(_) => "data",
            Value::Array(_) => "array",
            Value::Dict(_) => "dictionary",
        }
    }
}

struct Reader<'a> {
    text: &'a str,
    at: usize,
    depth: usize,
}

impl<'a> Reader<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    fn line(&self) -> usize {
        self.text[..self.at].matches('\n').count() + 1
    }

    fn fail<T>(&self, why: &str) -> Result<T, String> {
        Err(format!("line {}: {why}", self.line()))
    }

    fn skip_space(&mut self) {
        let rest = self.rest();
        self.at += rest.len() - rest.trim_start().len();
    }

    fn skip_misc(&mut self) -> Result<(), String> {
        loop {
            self.skip_space();
            let rest = self.rest();
            let end = if rest.starts_with("<?") {
                rest.find("?>").map(|e| e + 2)
            } else if rest.starts_with("<!--") {
                rest.find("-->").map(|e| e + 3)
            } else if rest.starts_with("<!") {
                rest.find('>').map(|e| e + 1)
            } else {
                return Ok(());
            };
            match end {
                Some(e) => self.at += e,
                None => return self.fail("unterminated markup"),
            }
        }
    }

    fn tag(&mut self) -> Result<(String, bool, bool), String> {
        self.skip_misc()?;
        let rest = self.rest();
        if !rest.starts_with('<') {
            return self.fail("expected a tag");
        }
        let Some(end) = rest.find('>') else { return self.fail("unterminated tag") };
        let inner = &rest[1..end];
        self.at += end + 1;
        let closing = inner.starts_with('/');
        let empty = inner.ends_with('/');
        let body = inner.trim_start_matches('/').trim_end_matches('/');
        let name = body.split_whitespace().next().unwrap_or("").to_string();
        Ok((name, closing, empty))
    }

    fn text_until(&mut self, name: &str) -> Result<String, String> {
        let close = format!("</{name}>");
        let rest = self.rest();
        let Some(end) = rest.find(&close) else { return self.fail(&format!("missing {close}")) };
        let raw = &rest[..end];
        self.at += end + close.len();
        unescape(raw).ok_or_else(|| format!("line {}: bad character reference", self.line()))
    }

    fn value(&mut self) -> Result<Value, String> {
        if self.depth >= 512 {
            return self.fail("nested more than 512 deep");
        }
        self.depth += 1;
        let v = self.element();
        self.depth -= 1;
        v
    }

    fn element(&mut self) -> Result<Value, String> {
        let (name, closing, empty) = self.tag()?;
        if closing {
            return self.fail(&format!("unexpected </{name}>"));
        }
        match name.as_str() {
            "true" | "false" => {
                if !empty {
                    self.expect_close(&name)?;
                }
                Ok(Value::Bool(name == "true"))
            }
            "string" | "key" => Ok(Value::String(if empty { String::new() } else { self.text_until(&name)? })),
            "integer" => {
                let t = self.text_until(&name)?;
                let t = t.trim();
                let n = if let Some(hex) = t.strip_prefix("0x") { i64::from_str_radix(hex, 16).ok() } else { t.parse().ok() };
                n.map(Value::Integer).ok_or_else(|| format!("line {}: '{t}' is not an integer", self.line()))
            }
            "real" => {
                let t = self.text_until(&name)?;
                t.trim().parse().map(Value::Real).map_err(|_| format!("line {}: '{}' is not a number", self.line(), t.trim()))
            }
            "date" => Ok(Value::Date(self.text_until(&name)?.trim().to_string())),
            "data" => {
                let t = if empty { String::new() } else { self.text_until(&name)? };
                decode64(&t).map(Value::Data).ok_or_else(|| format!("line {}: bad base64 data", self.line()))
            }
            "array" => {
                let mut items = Vec::new();
                if !empty {
                    while !self.at_close("array")? {
                        items.push(self.value()?);
                    }
                }
                Ok(Value::Array(items))
            }
            "dict" => {
                let mut items: Vec<(String, Value)> = Vec::new();
                if !empty {
                    while !self.at_close("dict")? {
                        let (k, closing, empty) = self.tag()?;
                        if k != "key" || closing {
                            return self.fail("expected <key> in a dictionary");
                        }
                        let key = if empty { String::new() } else { self.text_until("key")? };
                        let v = self.value()?;
                        items.retain(|(old, _)| old != &key);
                        items.push((key, v));
                    }
                }
                Ok(Value::Dict(items))
            }
            other => self.fail(&format!("unknown element <{other}>")),
        }
    }

    fn expect_close(&mut self, name: &str) -> Result<(), String> {
        let (n, closing, _) = self.tag()?;
        if n != name || !closing {
            return self.fail(&format!("expected </{name}>"));
        }
        Ok(())
    }

    fn at_close(&mut self, name: &str) -> Result<bool, String> {
        self.skip_misc()?;
        let close = format!("</{name}>");
        let rest = self.rest();
        if rest.starts_with(&close) {
            self.at += close.len();
            return Ok(true);
        }
        if rest.is_empty() {
            return self.fail(&format!("missing {close}"));
        }
        Ok(false)
    }
}

pub fn parse(bytes: &[u8]) -> Result<Value, String> {
    if bytes.starts_with(b"bplist") {
        return crate::bplist::parse(bytes);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| String::from("not UTF-8 text"))?;
    let text = text.trim_start_matches('\u{feff}');
    let mut r = Reader { text, at: 0, depth: 0 };
    let (name, closing, empty) = r.tag()?;
    if name != "plist" || closing {
        return r.fail("expected <plist>");
    }
    if empty {
        return Ok(Value::Dict(Vec::new()));
    }
    let v = r.value()?;
    r.expect_close("plist")?;
    r.skip_misc()?;
    if !r.rest().is_empty() {
        return r.fail("text after </plist>");
    }
    Ok(v)
}

fn unescape(raw: &str) -> Option<String> {
    if !raw.contains('&') {
        return Some(raw.to_string());
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let end = rest[at..].find(';')? + at;
        let entity = &rest[at + 1..end];
        let c = match entity {
            "lt" => '<',
            "gt" => '>',
            "amp" => '&',
            "quot" => '"',
            "apos" => '\'',
            e if e.starts_with("#x") => char::from_u32(u32::from_str_radix(&e[2..], 16).ok()?)?,
            e if e.starts_with('#') => char::from_u32(e[1..].parse().ok()?)?,
            _ => return None,
        };
        out.push(c);
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn decode64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0;
    for c in text.bytes().filter(|c| !c.is_ascii_whitespace()) {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

pub fn encode64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |acc, (i, &b)| acc | (b as u32) << (16 - 8 * i));
        for k in 0..4 {
            out.push(if k <= chunk.len() { TABLE[(n >> (18 - 6 * k) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

pub fn write_binary(value: &Value) -> Result<Vec<u8>, String> {
    crate::bplist::write(value)
}

pub fn write(value: &Value) -> String {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n");
    emit(&mut out, value, 0);
    out.push_str("</plist>\n");
    out
}

fn emit(out: &mut String, value: &Value, depth: usize) {
    let pad = "\t".repeat(depth);
    match value {
        Value::String(s) => {
            let _ = writeln!(out, "{pad}<string>{}</string>", escape(s));
        }
        Value::Integer(n) => {
            let _ = writeln!(out, "{pad}<integer>{n}</integer>");
        }
        Value::Real(r) => {
            let _ = writeln!(out, "{pad}<real>{r}</real>");
        }
        Value::Bool(b) => {
            let _ = writeln!(out, "{pad}<{}/>", if *b { "true" } else { "false" });
        }
        Value::Date(d) => {
            let _ = writeln!(out, "{pad}<date>{}</date>", escape(d));
        }
        Value::Data(bytes) => {
            let _ = writeln!(out, "{pad}<data>");
            for line in encode64(bytes).as_bytes().chunks(68) {
                let _ = writeln!(out, "{pad}{}", String::from_utf8_lossy(line));
            }
            let _ = writeln!(out, "{pad}</data>");
        }
        Value::Array(items) => {
            let _ = writeln!(out, "{pad}<array>");
            for v in items {
                emit(out, v, depth + 1);
            }
            let _ = writeln!(out, "{pad}</array>");
        }
        Value::Dict(items) => {
            let _ = writeln!(out, "{pad}<dict>");
            for (k, v) in items {
                let _ = writeln!(out, "{pad}\t<key>{}</key>", escape(k));
                emit(out, v, depth + 1);
            }
            let _ = writeln!(out, "{pad}</dict>");
        }
    }
}
