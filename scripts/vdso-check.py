#!/usr/bin/env python3
"""Validate a Bramble vDSO image and flatten it for embedding (plan 3.3).

Reads the shared object the linker produced using nothing but the ELF
specification - no binutils, and no source from any operating system - and
writes the one page of bytes the kernel embeds. It refuses the image unless the
result is exactly what a C library is told to look for, because a vDSO that a
library declines is not a failure anyone notices at boot: every clock read simply
keeps trapping, which is what this file existed to fix.

The checks are all consequences of how the file gets read back:

  * A reader finds the image's runtime base as "the address in the auxiliary
    vector, plus p_offset minus p_vaddr" over the load segments, and adds that
    base to the addresses in .dynamic. musl (MIT, and the C library these
    programs link) does exactly that. The emitted page therefore has file offset
    equal to address everywhere, so the base is the mapped address itself and no
    relocation is needed to find anything.
  * Nothing applies relocations to a vDSO, so the image may not want any: no
    DT_RELA, DT_REL, DT_RELR, DT_PLTGOT, DT_NEEDED, and no DT_VERNEED, because
    the version a symbol carries has to be *defined* in this file.
  * The lookup needs DT_STRTAB, DT_SYMTAB and DT_HASH, then compares the first
    version definition against the string this architecture's ABI specifies -
    LINUX_2.6 on x86_64, LINUX_2.6.39 on aarch64 - and requires the symbol's own
    version index to equal that record's. scripts/vdso-build.py folds the table
    to one record at index 1 first; here it is asserted, not assumed.
  * The kernel maps the image into one page and a companion read-only data page
    immediately after it, so the file must fit in one page, everything reachable
    must be inside it, and the code segment must not be writable.

Usage:
    vdso-check.py <in.so> <out.bin> <x86_64|aarch64>

Prints one line saying what it accepted. Any problem is a non-zero exit and a
message naming it.
"""
import struct
import sys

PAGE = 0x1000
# The first bytes of the page are the ELF header and the program header table,
# which live at their own addresses; content therefore cannot start below here.
HDRS = 64 + 2 * 56
PT_LOAD, PT_DYNAMIC = 1, 2
SHT_NULL, SHT_PROGBITS, SHT_SYMTAB, SHT_STRTAB, SHT_HASH = 0, 1, 2, 3, 5
SHT_DYNAMIC, SHT_DYNSYM = 6, 11
SHT_GNU_VERSYM, SHT_GNU_VERDEF, SHT_GNU_HASH = 0x6FFFFFFF, 0x6FFFFFFD, 0x6FFFFFF6
DT_NULL, DT_NEEDED, DT_PLTGOT, DT_HASH, DT_STRTAB = 0, 1, 3, 4, 5
DT_STRSZ, DT_SYMTAB, DT_RELA, DT_RELASZ, DT_REL = 10, 6, 7, 8, 17
DT_VERSYM, DT_VERDEF, DT_VERDEFNUM = 0x6FFFFFF0, 0x6FFFFFFC, 0x6FFFFFFD
DT_VERNEED, DT_VERNEEDNUM = 0x6FFFFFFE, 0x6FFFFFFF
DT_RELR, DT_FLAGS_1 = 0x6FFFFEF5, 0x6FFFFFFB
PF_X, PF_W, PF_R = 1, 2, 4
STT_FUNC = 2
ALLOC = 0x2
EXPECTED = {
    "x86_64": (0x3E, "LINUX_2.6", ("__vdso_clock_gettime", "__kernel_clock_gettime", "__vdso_gettimeofday", "__kernel_gettimeofday", "__vdso_time", "__kernel_time")),
    "aarch64": (0xB7, "LINUX_2.6.39", ("__vdso_clock_gettime", "__kernel_clock_gettime", "__vdso_gettimeofday", "__kernel_gettimeofday", "__vdso_time", "__kernel_time")),
}


def die(msg):
    print(f"vdso-check: {msg}", file=sys.stderr)
    sys.exit(1)


def elf_hash(name):
    """The hash of a version string, the way the version records store it."""
    h = 0
    for c in name.encode():
        h = (h << 4) + c
        g = h & 0xF0000000
        if g:
            h ^= g >> 24
        h &= ~g & 0xFFFFFFFF
    return h & 0xFFFFFFFF


class File:
    """An ELF64 image: headers, program headers, sections, and the read helpers."""

    def __init__(self, data, origin):
        self.data = data
        d = data
        if d[:4] != b"\x7fELF":
            die(f"{origin} is not an ELF file")
        if d[4] != 2 or d[5] != 1:
            die(f"{origin} is not little-endian ELF64")
        self.etype, self.machine = struct.unpack_from("<HH", d, 16)
        self.phoff, self.shoff = struct.unpack_from("<QQ", d, 32)
        self.phentsize, self.phnum = struct.unpack_from("<HH", d, 54)[:2]
        shentsize, shnum, shstrndx = struct.unpack_from("<HHH", d, 58)
        if self.etype != 3:
            die(f"{origin} is ELF type {self.etype}, not a shared object")
        self.segments = [
            dict(zip("type flags off va pa fsz msz align".split(),
                     struct.unpack_from("<IIQQQQQQ", d, self.phoff + i * self.phentsize)))
            for i in range(self.phnum)
        ]
        self.sections = []
        if self.shoff and shnum:
            stroff = struct.unpack_from("<Q", d, self.shoff + shstrndx * shentsize + 0x18)[0]
            for i in range(shnum):
                name, typ, flags, addr, off, size = struct.unpack_from("<IIQQQQ", d, self.shoff + i * shentsize)
                end = d.index(b"\0", stroff + name)
                self.sections.append(dict(name=d[stroff + name:end].decode(), type=typ, flags=flags,
                                         addr=addr, off=off, size=size))

    def load(self):
        return [p for p in self.segments if p["type"] == PT_LOAD]

    def bias(self):
        """The offset-from-address a reader computes, from the first load segment."""
        return min((p["off"] - p["va"]) for p in self.load())

    def tags(self, origin):
        seg = next((p for p in self.segments if p["type"] == PT_DYNAMIC), None)
        if seg is None:
            die(f"{origin} has no PT_DYNAMIC, so a C library will not search it for symbols")
        out, done = {}, False
        for off in range(seg["off"], min(seg["off"] + seg["fsz"] + 16, len(self.data)), 16):
            tag, val = struct.unpack_from("<QQ", self.data, off)
            if tag == DT_NULL:
                done = True
                break
            out.setdefault(tag, val)
        if not done:
            die(f"the dynamic section of {origin} has no DT_NULL inside its segment")
        return out

    def cstr(self, va, bias):
        off = va + bias
        end = self.data.find(b"\0", off)
        if off < 0 or end < 0:
            die(f"{va:#x} is not an address inside {self.data!r:.20}")
        return self.data[off:end].decode("ascii", "replace")

    def u16(self, off):
        return struct.unpack_from("<H", self.data, off)[0]

    def u32(self, off):
        return struct.unpack_from("<I", self.data, off)[0]

    def section(self, name):
        return next((s for s in self.sections if s["name"] == name), None)


def versions(f, tags, bias, strtab):
    """{index: name} from the version definition chain, of which there is one."""
    out = {}
    d = tags.get(DT_VERDEF)
    if d is None:
        return out
    ver, flag, ndx, cnt, vhash, aux, nxt = struct.unpack_from("<HHHHIII", f.data, d + bias)
    if nxt:
        die("the image chains a second version definition; the reader only looks at the first")
    if cnt != 1:
        die(f"the version definition carries {cnt} names; the reader compares the first and only the first")
    del ver, flag
    name_at = struct.unpack_from("<I", f.data, d + aux + bias)[0]
    out[ndx] = f.cstr(strtab + name_at, bias)
    if vhash != elf_hash(out[ndx]):
        die(f"the version record for {out[ndx]!r} stores hash {vhash:#x}, but the ELF hash of that name is {elf_hash(out[ndx]):#x}")
    return out


def symbols(f, tags, bias, count):
    """{name: (address, version index)} for the functions .dynsym defines."""
    strtab, symtab = tags[DT_STRTAB] + bias, tags[DT_SYMTAB] + bias
    versym = tags.get(DT_VERSYM)
    out = {}
    for i in range(count):
        off = symtab + 24 * i
        if off + 24 > len(f.data):
            die(".dynsym runs past the end of the image")
        name, info, _other, shndx = struct.unpack_from("<IBBH", f.data, off)
        value = struct.unpack_from("<Q", f.data, off + 8)[0]
        if shndx == 0 or (info & 0xF) != STT_FUNC:
            continue
        out[f.cstr(strtab + name, bias)] = (value, f.u16(versym + 2 * i) if versym else 0)
    return out


def check_dynamic(f, origin, want_ver, want_syms, limit):
    """The facts a symbol lookup depends on, checked against one image."""
    tags = f.tags(origin)
    for tag, why in ((DT_RELA, "DT_RELA"), (DT_REL, "DT_REL"), (DT_RELR, "DT_RELR"),
                     (DT_PLTGOT, "DT_PLTGOT"), (DT_NEEDED, "DT_NEEDED"), (DT_VERNEED, "DT_VERNEED")):
        if tag in tags:
            die(f"{why} is present: a vDSO is not relocated, has no dependencies, and cannot need a version from elsewhere")
    for tag, what in ((DT_STRTAB, "DT_STRTAB"), (DT_SYMTAB, "DT_SYMTAB"), (DT_HASH, "DT_HASH"),
                      (DT_VERSYM, "DT_VERSYM"), (DT_VERDEF, "DT_VERDEF")):
        if tag not in tags:
            die(f"{what} is missing; without it a C library will not search the image at all")
        if tags[tag] >= limit:
            die(f"{what} points at {tags[tag]:#x}, outside the {limit:#x} bytes that are mapped")
    bias = f.bias()
    if DT_VERDEFNUM not in tags or tags[DT_VERDEFNUM] != 1:
        die(f"the image defines {tags.get(DT_VERDEFNUM, 0)} version records; exactly one, at index 1, or the lookup does not match")
    nbucket, nchain = f.u32(tags[DT_HASH] + bias), f.u32(tags[DT_HASH] + bias + 4)
    if not nchain or nchain > 32:
        die(f"the hash table claims {nchain} symbols, which is not a vDSO")
    vers = versions(f, tags, bias, tags[DT_STRTAB])
    if vers != {1: want_ver}:
        die(f"the image's version definitions are {vers}; the ABI wants exactly {{1: {want_ver!r}}} or the lookup will not match")
    defined = symbols(f, tags, bias, nchain)
    for want in want_syms:
        if want not in defined:
            die(f"{want} is not exported (the image exports {', '.join(sorted(defined)) or 'nothing'})")
        value, index = defined[want]
        if value >= limit:
            die(f"{want} is at {value:#x}, outside the {limit:#x} bytes that are mapped")
        if index != 1:
            die(f"{want} carries version index {index}; the lookup asks for index 1")
    for name in defined:
        if name not in want_syms:
            die(f"{name} is exported; only {', '.join(want_syms)} belong in this image")
    return tags


def flatten(src, arch):
    """The page the kernel copies: offset equal to address, two segments, done."""
    want_machine, want_ver, want_syms = EXPECTED[arch]
    f = File(open(src, "rb").read(), src)
    if f.machine != want_machine:
        die(f"{src} is machine {f.machine:#x}, not {want_machine:#x} as {arch} requires")
    # The linker's own segments are not what gets mapped; the emitted page is,
    # and its flags are asserted below. What matters here is that the image asked
    # for nothing that would need writing at run time.
    if any(p["flags"] & PF_W for p in f.load()) and f.section(".data"):
        die("the image has writable content; a program must not be able to write its own clock")
    for s in f.sections:
        if s["name"].startswith((".rela", ".rel")) and s["size"]:
            die(f"section {s['name']} holds {s['size']} bytes of relocations that would never be applied")
        if s["name"] in (".got", ".got.plt", ".data", ".data.rel.ro", ".bss") and s["size"]:
            die(f"section {s['name']} is not empty, so the image is not purely position-independent")
        if not s["flags"] & ALLOC:
            continue
        if s["type"] == SHT_NULL:
            continue
        if s["addr"] < HDRS:
            die(f"section {s['name']} is at {s['addr']:#x}, over the headers the kernel copies first")
        if s["addr"] + s["size"] > PAGE:
            die(f"section {s['name']} runs to {s['addr'] + s['size']:#x}, past the one page the kernel copies")
    content = [s for s in f.sections if s["flags"] & ALLOC and s["type"] in (SHT_PROGBITS, SHT_HASH, SHT_STRTAB, SHT_DYNAMIC, SHT_DYNSYM, SHT_GNU_VERSYM, SHT_GNU_VERDEF, SHT_GNU_HASH, SHT_SYMTAB)]
    content.sort(key=lambda s: s["addr"])
    for a, b in zip(content, content[1:]):
        if a["addr"] + a["size"] > b["addr"]:
            die(f"{a['name']} and {b['name']} overlap in the page")
    hi = max(s["addr"] + s["size"] for s in content)
    page = bytearray(PAGE)
    for s in content:
        page[s["addr"]:s["addr"] + s["size"]] = f.data[s["off"]:s["off"] + s["size"]]
    dyn = next(s for s in content if s["type"] == SHT_DYNAMIC)
    lo = min(s["addr"] for s in content)
    if lo > PAGE:
        die("no allocated content below one page")
    ph = struct.pack("<IIQQQQQQ", PT_LOAD, PF_R | PF_X, 0, 0, 0, hi, hi, PAGE)
    ph += struct.pack("<IIQQQQQQ", PT_DYNAMIC, PF_R, dyn["addr"], dyn["addr"], 0, dyn["size"], dyn["size"], 8)
    ident = b"\x7fELF\x02\x01\x01\x00" + bytes(8)
    page[0:64] = struct.pack("<16sHHIQQQIHHHHHH", ident, 3, want_machine, 1, 0, 64, 0, 0,
                             64, 56, 2, 0, 0, 0)
    page[64:64 + len(ph)] = ph
    return bytes(page), hi, want_ver, want_syms


def main():
    if len(sys.argv) != 4:
        die("usage: vdso-check.py <in.so> <out.bin> <x86_64|aarch64>")
    src, out, arch = sys.argv[1:4]
    if arch not in EXPECTED:
        die(f"unknown architecture {arch!r}")
    page, hi, want_ver, want_syms = flatten(src, arch)
    # Re-read the emitted page the way a program would, so what is asserted is
    # what gets mapped rather than what the linker meant.
    img = File(page, f"{out} (the flattened page)")
    loads = img.load()
    if len(loads) != 1:
        die(f"the flattened page has {len(loads)} load segments; the kernel maps one page of file")
    code = loads[0]
    if code["off"] != code["va"]:
        die("the flattened page's segment has p_offset different from p_vaddr")
    if code["flags"] != PF_R | PF_X:
        die(f"the flattened page's segment is {code['flags']:#x}, not read and execute only")
    if code["fsz"] != code["msz"] or code["msz"] > PAGE:
        die("the flattened page's segment is not a single block of file and memory")
    check_dynamic(img, "the flattened page", want_ver, want_syms, hi)
    open(out, "wb").write(page[:hi])
    print(f"vdso-check: {src}: {hi} bytes of image in one page, version {want_ver}, "
          f"exported {', '.join(want_syms)} -> {out}")


if __name__ == "__main__":
    main()
