#!/usr/bin/env python3
"""Dump the musl syscall tables for both arches (diagnostic).

Run:  python3 tools/x86abi-host/scripts/wyse_syscall.py
"""
import abi_data as D

x = D.parse_header(D.X86_HEADER)
a = D.parse_header(D.ARM_HEADER)
print(f"counts: x86_64={len(x)} arm64={len(a)}")
common = sorted(set(x) & set(a))
print(f"common={len(common)}")
for n in common:
    flag = "" if x[n] == a[n] else f"  (x86 {x[n]} -> arm {a[n]})"
    print(f"C {n} {x[n]} {a[n]}{flag}")
only = sorted(set(x) - set(a))
print(f"x86_only={len(only)}")
for n in only:
    print(f"X {n} {x[n]}")
onlya = sorted(set(a) - set(x))
print(f"arm64_only={len(onlya)}")
for n in onlya:
    print(f"A {n} {a[n]}")
