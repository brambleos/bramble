use crate::ed25519;

const APP_MAX: u64 = 64 << 20;
const FORMAT: &str = "bramble-repo 1";

pub struct Package {
    pub name: String,
    pub version: String,
    pub size: u64,
    pub digest: [u8; 64],
    pub path: String,
    pub summary: String,
}

pub struct Index {
    pub serial: u64,
    pub packages: Vec<Package>,
}

fn good_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 32 && n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') && !n.starts_with('-')
}

fn version_parts(v: &str) -> Option<Vec<u32>> {
    let parts: Option<Vec<u32>> = v.split('.').map(|p| if p.is_empty() || p.len() > 9 { None } else { p.parse().ok() }).collect();
    parts.filter(|p| !p.is_empty() && p.len() <= 4)
}

pub fn parse_index(text: &str) -> Result<Index, String> {
    let mut lines = text.lines();
    if lines.next() != Some(FORMAT) {
        return Err(String::from("the index is not in a format this Bramble understands"));
    }
    let serial = lines.next().and_then(|l| l.strip_prefix("serial ")).and_then(|v| v.parse::<u64>().ok()).ok_or("the index has no serial number")?;
    let mut packages: Vec<Package> = Vec::new();
    for line in lines {
        let Some(rest) = line.strip_prefix("package ") else {
            if line.is_empty() {
                continue;
            }
            return Err(format!("the index has a line it does not understand: {line}"));
        };
        let f: Vec<&str> = rest.split('\t').collect();
        let [name, version, size, digest, path, summary] = f.as_slice() else {
            return Err(format!("the index has a broken package line: {line}"));
        };
        let size = size.parse::<u64>().ok().filter(|&n| n > 0 && n <= APP_MAX).ok_or_else(|| format!("{name}: bad size"))?;
        let digest = ed25519::from_hex::<64>(digest).ok_or_else(|| format!("{name}: bad checksum"))?;
        if !good_name(name) || version_parts(version).is_none() {
            return Err(format!("the index has a bad package name or version: {name} {version}"));
        }
        if *path != format!("pool/{name}-{version}.app") {
            return Err(format!("{name}: the download path {path} is not allowed"));
        }
        if packages.iter().any(|p| p.name == *name) {
            return Err(format!("{name} is listed twice"));
        }
        packages.push(Package { name: name.to_string(), version: version.to_string(), size, digest, path: path.to_string(), summary: summary.chars().take(200).collect() });
    }
    Ok(Index { serial, packages })
}
