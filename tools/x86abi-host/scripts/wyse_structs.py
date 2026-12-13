import sys, re

import abi_data as D
Z = D.ZIG_INCLUDE
TYP = {
    "__u8":1,"uint8_t":1,"unsigned char":1,"char":1,"__s8":1,
    "__u16":2,"uint16_t":2,"unsigned short":2,"short":2,"__s16":2,"int16_t":2,
    "__u32":4,"uint32_t":4,"unsigned int":4,"int":4,"int32_t":4,"__s32":4,
    "__kernel_mode_t":4,"__kernel_uid32_t":4,"__kernel_gid32_t":4,
    "__kernel_off_t":4,"__kernel_ino_t":4,"__kernel_dev_t":8,
    "__u64":8,"uint64_t":8,"unsigned long":8,"long":8,"long long":8,
    "int64_t":8,"__s64":8,"__kernel_off64_t":8,"__kernel_ino64_t":8,
    "__kernel_nlink64_t":8,"__kernel_nlink_t":8,"__kernel_loff_t":8,
    "__kernel_uid_t":8,"__kernel_gid_t":8,"__kernel_rlim64_t":8,
    "__kernel_key_t":8,"__kernel_clock_t":4,"__kernel_time_t":4,
    "__kernel_suseconds_t":4,"__kernel_old_time_t":4,"time_t":8,
    "blkcnt_t":8,"blkcnt64_t":8,"blksize_t":4,
    "in_port_t":2,"__be32":4,"__be16":2,"__le32":4,"__le16":2,
}
AL = {1:1,2:2,4:4,8:8}

def tsize(t, sizes):
    t = t.strip()
    if t in TYP: return TYP[t]
    if t == "__u8[32]": return 32
    if t in ("__u32[4]", "unsigned int[4]"): return 16
    m = re.match(r"(?:struct|union)\s+(\w+)", t)
    if m: return sizes.get(m.group(1), 0)
    if re.search(r"\*$", t) or t.startswith("volatile") or "char *" in t: return 8
    return 0

def extract_structs(text):
    out = {}
    for m in re.finditer(r"\b(?:struct|union)\s+(\w+)\s*\{", text):
        name, i = m.group(1), m.end()
        depth, j = 1, i
        while j < len(text) and depth:
            if text[j] == "{": depth += 1
            elif text[j] == "}": depth -= 1
            j += 1
        out[name] = text[i:j-1]
    return out

def split_top(body):
    parts, depth, cur = [], 0, ""
    for ch in body:
        if ch == "{": depth += 1
        if ch == "}": depth -= 1
        if ch == ";" and depth == 0: parts.append(cur)
        cur = cur + ch if ch != ";" or depth else cur
        if not (ch == ";" and depth == 0): cur += ""
    return [p for p in (x if i else x for i, x in enumerate([]))] if False else _split(body)

def _split(body):
    parts, depth, cur = [], 0, ""
    for ch in body:
        if ch == "{": depth += 1; cur += ch
        elif ch == "}": depth -= 1; cur += ch
        elif ch == ";" and depth == 0: parts.append(cur); cur = ""
        else: cur += ch
    if cur.strip(): parts.append(cur)
    return parts

def field_size(f, sizes, anon_cache):
    f = re.sub(r"\s+", " ", f).strip()
    m = re.match(r"(?P<type>ANON\s+(\d+)|.+?)\s+(?P<name>[a-zA-Z_]\w*)\s*(?:\[(?P<arr>\d+)\])?$", f)
    if not m: return None
    t = m.group("type")
    tsz = int(t.split()[-1]) if t.startswith("ANON") else tsize(t, sizes)
    if not tsz: return None
    return (m.group("name"), tsz, int(m.group("arr") or 1))

def parse_one(name, body, sizes, anon_cache):
    fields = []
    for f in _split(body):
        if not f.strip(): continue
        mm = re.search(r"(?:struct|union)\s*\{([^{}]*)\}", f)
        if mm and not re.match(r"(?:struct|union)\s+\w+\s*\{", f):
            inner = mm.group(1)
            best = 0
            for g in _split(inner):
                r = field_size(g, sizes, anon_cache)
                if r: best = max(best, r[1] * r[2])
            f = f.replace(mm.group(0), "ANON " + str(best))
        r = field_size(f, sizes, anon_cache)
        if r: fields.append(r)
    off = 0
    out = []
    for n, s, c in fields:
        if c == 1: off = (off + AL[s]-1)//AL[s]*AL[s]
        out.append((n, s, c, off)); off += s*c
    return (out, (off+7)//8*8)

def load(paths):
    text = ""
    for p in paths:
        with open(Z + "/" + p) as f: text += f.read() + "\n"
    text = re.sub(r"//.*", "", text)
    text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
    structs = extract_structs(text)
    sizes = {}
    for n in structs:
        r = parse_one(n, structs[n], sizes, {})
        if r: sizes[n] = r[1]
    res = {}
    for n in structs:
        r = parse_one(n, structs[n], sizes, {})
        if r: res[n] = r
    return res

def show(arch, name, paths):
    s = load(paths)
    if name not in s:
        print(f"  {name}: NOT FOUND"); return
    (flds, total) = s[name]
    print(f"  {name}: {total}B  " + ", ".join(f"{n}{'x'+str(c) if c>1 else ''}@{o}" for n,s,c,o in flds))

if __name__ == "__main__":
    arch, name, *paths = sys.argv[1:]
    show(arch, name, paths)
