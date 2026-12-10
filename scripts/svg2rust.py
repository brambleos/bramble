#!/usr/bin/env python3
"""Convert BrambleOS brand SVGs to a Rust module of constant shape data.

Usage: python3 -I scripts/svg2rust.py assets/brand > src/desktop/brand.rs
Standard library only.
"""

import math
import os
import re
import sys
import xml.etree.ElementTree as ET

SVG_NS = "{http://www.w3.org/2000/svg}"
TOL = 0.25
MIN_PT = 0.05
ARC_STEP = math.radians(20.0)

FILES = [
    ("brambleos-mark.svg", "MARK"),
    ("brambleos-mark-dark.svg", "MARK_DARK"),
    ("brambleos-mark-mono.svg", "MARK_MONO"),
    ("brambleos-logo.svg", "LOGO"),
    ("brambleos-logo-dark.svg", "LOGO_DARK"),
]


def die(msg):
    sys.stderr.write("svg2rust: %s\n" % msg)
    sys.exit(1)


def tag(el):
    t = el.tag
    return t[len(SVG_NS):] if t.startswith(SVG_NS) else t


def parse_color(s, where):
    if s == "currentColor":
        return ("current", None)
    m = re.fullmatch(r"#([0-9a-fA-F]{3}|[0-9a-fA-F]{6})", s)
    if not m:
        die("%s: unsupported colour %r" % (where, s))
    h = m.group(1)
    if len(h) == 3:
        h = "".join(c * 2 for c in h)
    return ("solid", 0xFF000000 | int(h, 16))


def parse_transform(s, where):
    if s is None:
        return (1.0, 1.0, 0.0, 0.0)
    ops = []
    for m in re.finditer(r"(translate|scale)\(\s*([^)]*?)\s*\)", s):
        name = m.group(1)
        args = [float(x) for x in re.findall(r"[-+]?[0-9]*\.?[0-9]+(?:[eE][-+]?\d+)?", m.group(2))]
        if name == "translate":
            if len(args) not in (1, 2):
                die("%s: translate needs 1 or 2 numbers" % where)
            ops.append((1.0, 1.0, args[0], args[1] if len(args) == 2 else 0.0))
        else:
            if len(args) not in (1, 2):
                die("%s: scale needs 1 or 2 numbers" % where)
            ops.append((args[0], args[1] if len(args) == 2 else args[0], 0.0, 0.0))
    rest = re.sub(r"(translate|scale)\(\s*[^)]*?\s*\)", "", s).strip()
    if rest:
        die("%s: unsupported transform %r" % (where, s))
    m = (1.0, 1.0, 0.0, 0.0)
    for op in ops:
        m = (m[0] * op[0], m[1] * op[1], m[0] * op[2] + m[2], m[1] * op[3] + m[3])
    return m


def compose(m1, m2):
    a1, d1, e1, f1 = m1
    a2, d2, e2, f2 = m2
    return (a1 * a2, d1 * d2, a1 * e2 + e1, d1 * f2 + f1)


def apply_mat(m, p):
    return (m[0] * p[0] + m[2], m[1] * p[1] + m[3])


NUM = r"[-+]?(?:\d*\.\d+|\d+\.?)(?:[eE][-+]?\d+)?"
CMD = re.compile(r"([MmLlHhVvCcSsQqTtAaZz])|(" + NUM + r")")


def tokenize_d(d, where):
    toks = []
    pos = 0
    while pos < len(d):
        while pos < len(d) and d[pos] in " \t\n\r,":
            pos += 1
        if pos >= len(d):
            break
        m = CMD.match(d, pos)
        if not m:
            if d[pos:].strip() == "":
                break
            die("%s: cannot parse path data at %r" % (where, d[pos:pos + 20]))
        pos = m.end()
        toks.append(m.group(1) if m.group(1) else float(m.group(2)))
    if not toks or not isinstance(toks[0], str):
        die("%s: path data must start with a command" % where)
    out = []
    i = 0
    while i < len(toks):
        if isinstance(toks[i], str):
            out.append([toks[i]])
            i += 1
            while i < len(toks) and not isinstance(toks[i], str):
                out[-1].append(toks[i])
                i += 1
        else:
            die("%s: unexpected number in path data" % where)
    return out


ARGCOUNT = {"M": 2, "L": 2, "H": 1, "V": 1, "C": 6, "S": 4, "Q": 4, "T": 2, "A": 7, "Z": 0}


def flatten_quadratic(p0, c, p1, out, depth=0):
    dx = p0[0] - 2 * c[0] + p1[0]
    dy = p0[1] - 2 * c[1] + p1[1]
    if depth >= 18 or (dx * dx + dy * dy) <= 4 * TOL * TOL:
        out.append(p1)
        return
    m01 = ((p0[0] + c[0]) / 2, (p0[1] + c[1]) / 2)
    m12 = ((c[0] + p1[0]) / 2, (c[1] + p1[1]) / 2)
    mc = ((m01[0] + m12[0]) / 2, (m01[1] + m12[1]) / 2)
    flatten_quadratic(p0, m01, mc, out, depth + 1)
    flatten_quadratic(mc, m12, p1, out, depth + 1)


def flatten_cubic(p0, c1, c2, p1, out, depth=0):
    d1 = (c1[0] - p0[0], c1[1] - p0[1])
    d2 = (c2[0] - c1[0], c2[1] - c1[1])
    d3 = (p1[0] - c2[0], p1[1] - c2[1])
    flat = max(abs(d1[1] - d2[1]), abs(d1[0] - d2[0]), abs(d2[1] - d3[1]), abs(d2[0] - d3[0]))
    if depth >= 18 or flat <= TOL:
        out.append(p1)
        return
    m0 = ((p0[0] + c1[0]) / 2, (p0[1] + c1[1]) / 2)
    m1 = ((c1[0] + c2[0]) / 2, (c1[1] + c2[1]) / 2)
    m2 = ((c2[0] + p1[0]) / 2, (c2[1] + p1[1]) / 2)
    a = ((p0[0] + m0[0]) / 2, (p0[1] + m0[1]) / 2)
    b = ((m0[0] + m1[0]) / 2, (m0[1] + m1[1]) / 2)
    c = ((m1[0] + m2[0]) / 2, (m1[1] + m2[1]) / 2)
    e = ((m2[0] + p1[0]) / 2, (m2[1] + p1[1]) / 2)
    g = ((b[0] + c[0]) / 2, (b[1] + c[1]) / 2)
    h = ((a[0] + b[0]) / 2, (a[1] + b[1]) / 2)
    i = ((c[0] + e[0]) / 2, (c[1] + e[1]) / 2)
    j = ((g[0] + h[0]) / 2, (g[1] + h[1]) / 2)
    k = ((g[0] + i[0]) / 2, (g[1] + i[1]) / 2)
    flatten_cubic(p0, h, j, g, out, depth + 1)
    flatten_cubic(g, k, i, p1, out, depth + 1)


def flatten_arc(rx, ry, rot, large, sweep, p0, p1, out):
    if rx == 0 or ry == 0:
        out.append(p1)
        return
    rx, ry = abs(rx), abs(ry)
    phi = math.radians(rot)
    cp, sp = math.cos(phi), math.sin(phi)
    dx, dy = (p0[0] - p1[0]) / 2, (p0[1] - p1[1]) / 2
    x1p = cp * dx + sp * dy
    y1p = -sp * dx + cp * dy
    lam = x1p * x1p / (rx * rx) + y1p * y1p / (ry * ry)
    if lam > 1:
        s = math.sqrt(lam)
        rx *= s
        ry *= s
    denom = rx * rx * y1p * y1p + ry * ry * x1p * x1p
    num = rx * rx * ry * ry - denom
    if num < 0:
        num = 0.0
    coef = math.sqrt(num / denom) if denom else 0.0
    if large == sweep:
        coef = -coef
    cxp = coef * rx * y1p / ry
    cyp = -coef * ry * x1p / rx
    cx = cp * cxp - sp * cyp + (p0[0] + p1[0]) / 2
    cy = sp * cxp + cp * cyp + (p0[1] + p1[1]) / 2

    def angle(ux, uy, vx, vy):
        dot = ux * vx + uy * vy
        n = math.sqrt((ux * ux + uy * uy) * (vx * vx + vy * vy))
        a = math.acos(max(-1.0, min(1.0, dot / n))) if n else 0.0
        if ux * vy - uy * vx < 0:
            a = -a
        return a

    theta1 = angle(1, 0, (x1p - cxp) / rx, (y1p - cyp) / ry)
    dtheta = angle((x1p - cxp) / rx, (y1p - cyp) / ry, (-x1p - cxp) / rx, (-y1p - cyp) / ry)
    if not sweep and dtheta > 0:
        dtheta -= 2 * math.pi
    elif sweep and dtheta < 0:
        dtheta += 2 * math.pi
    r_eff = min(rx, ry)
    step = 2 * math.acos(max(-1.0, min(1.0, 1 - TOL / r_eff))) if r_eff > TOL else math.pi / 2
    n = max(1, int(math.ceil(abs(dtheta) / step)))
    for k in range(1, n + 1):
        t = theta1 + dtheta * k / n
        x = cx + rx * math.cos(t) * cp - ry * math.sin(t) * sp
        y = cy + rx * math.cos(t) * sp + ry * math.sin(t) * cp
        out.append((x, y))


def path_to_contours(d, where):
    toks = tokenize_d(d, where)
    contours = []
    cur = None
    start = None
    last_cubic = None
    last_quad = None
    cmd = None
    for c in toks:
        letter = c[0]
        up = letter.upper()
        rel = letter.islower()
        args = c[1:]
        if up == "Z":
            if cur is not None and start is not None:
                if cur[-1] != start:
                    cur.append(start)
                contours.append(cur)
            cur = None
            cmd = None
            continue
        if len(args) < ARGCOUNT[up]:
            die("%s: not enough arguments for %s" % (where, letter))
        if up == "M":
            if cur is not None:
                contours.append(cur)
            pts = []
            for i in range(0, len(args) - 1, 2):
                x, y = args[i], args[i + 1]
                if rel and cur is not None:
                    x += pts[-1][0] if pts else cur[0]
                    y += pts[-1][1] if pts else cur[1]
                pts.append((x, y))
            if not pts:
                die("%s: M without coordinates" % where)
            cur = [pts[0]]
            start = pts[0]
            cur.extend(pts[1:])
            last_cubic = None
            last_quad = None
            cmd = "L"
            continue
        if up == "H":
            x = args[0] + (cur[-1][0] if rel else 0)
            cur.append((x, cur[-1][1]))
        elif up == "V":
            y = args[0] + (cur[-1][1] if rel else 0)
            cur.append((cur[-1][0], y))
        elif up == "L":
            for i in range(0, len(args) - 1, 2):
                x, y = args[i], args[i + 1]
                if rel:
                    x += cur[-1][0]
                    y += cur[-1][1]
                cur.append((x, y))
        elif up in ("Q", "T"):
            if up == "T":
                if last_quad and cmd in ("Q", "T"):
                    cx = 2 * cur[-1][0] - last_quad[0]
                    cy = 2 * cur[-1][1] - last_quad[1]
                else:
                    cx, cy = cur[-1][0], cur[-1][1]
                qx, qy = args[0], args[1]
            else:
                qx, qy = args[0], args[1]
                if rel:
                    qx += cur[-1][0]
                    qy += cur[-1][1]
            ex, ey = args[2], args[3]
            if rel:
                ex += cur[-1][0]
                ey += cur[-1][1]
            pts = []
            flatten_quadratic(cur[-1], (qx, qy), (ex, ey), pts)
            cur.extend(pts)
            last_quad = (qx, qy)
            last_cubic = None
        elif up in ("C", "S"):
            if up == "S":
                if last_cubic and cmd in ("C", "S"):
                    cx1 = 2 * cur[-1][0] - last_cubic[0]
                    cy1 = 2 * cur[-1][1] - last_cubic[1]
                else:
                    cx1, cy1 = cur[-1][0], cur[-1][1]
                c2x, c2y = args[0], args[1]
                ex, ey = args[2], args[3]
            else:
                cx1, cy1 = args[0], args[1]
                c2x, c2y = args[2], args[3]
                ex, ey = args[4], args[5]
            if rel:
                cx1 += cur[-1][0]
                cy1 += cur[-1][1]
                c2x += cur[-1][0]
                c2y += cur[-1][1]
                ex += cur[-1][0]
                ey += cur[-1][1]
            pts = []
            flatten_cubic(cur[-1], (cx1, cy1), (c2x, c2y), (ex, ey), pts)
            cur.extend(pts)
            last_cubic = (c2x, c2y)
            last_quad = None
        elif up == "A":
            rx, ry, rot = args[0], args[1], args[2]
            large, sweep = int(args[3]), int(args[4])
            ex, ey = args[5], args[6]
            if rel:
                ex += cur[-1][0]
                ey += cur[-1][1]
            pts = []
            flatten_arc(rx, ry, rot, large, sweep, cur[-1], (ex, ey), pts)
            cur.extend(pts)
            last_cubic = None
            last_quad = None
        else:
            die("%s: unsupported path command %r" % (where, letter))
        cmd = up
    if cur:
        contours.append(cur)
    return contours


def signed_area(pts):
    a = 0.0
    n = len(pts)
    for i in range(n):
        x1, y1 = pts[i]
        x2, y2 = pts[(i + 1) % n]
        a += x1 * y2 - x2 * y1
    return a / 2


def dedupe(pts):
    out = []
    for p in pts:
        if out and math.hypot(p[0] - out[-1][0], p[1] - out[-1][1]) < MIN_PT:
            continue
        out.append(p)
    return out


def unit_dir(p, q):
    dx, dy = q[0] - p[0], q[1] - p[1]
    ln = math.hypot(dx, dy)
    if ln < 1e-9:
        return (1.0, 0.0)
    return (dx / ln, dy / ln)


def offset_point(p, u, s, r):
    return (p[0] - s * r * u[1], p[1] + s * r * u[0])


def miter_point(p, u, v, s, r):
    bx = -(u[1] + v[1])
    by = u[0] + v[0]
    bl = math.hypot(bx, by)
    if bl < 1e-9:
        return offset_point(p, u, s, r)
    cosh = math.sqrt(max(0.0, (1.0 + u[0] * v[0] + u[1] * v[1]) / 2.0))
    t = min(r / cosh, 4.0 * r) if cosh > 1e-6 else 4.0 * r
    return (p[0] + s * bx / bl * t, p[1] + s * by / bl * t)


def arc_between(c, r, a0, sweep):
    n = max(2, int(math.ceil(abs(sweep) / ARC_STEP)))
    out = []
    for k in range(1, n):
        a = a0 + sweep * k / n
        out.append((c[0] + r * math.cos(a), c[1] + r * math.sin(a)))
    return out


def join_points(p, u, v, s, r):
    cr = u[0] * v[1] - u[1] * v[0]
    dt = u[0] * v[0] + u[1] * v[1]
    if abs(cr) < 1e-9 and dt > 0.0:
        return [offset_point(p, v, s, r)]
    if cr * s < 0.0:
        a0 = math.atan2(s * u[0], -s * u[1])
        sweep = math.atan2(cr, dt)
        return arc_between(p, r, a0, sweep)
    return [miter_point(p, u, v, s, r)]


def cap_pts(c, r, u, end):
    a = math.atan2(u[1], u[0]) + (math.pi / 2.0 if end else -math.pi / 2.0)
    return arc_between(c, r, a, -math.pi)


def stroke_open(pts, r):
    n = len(pts)
    us = [unit_dir(pts[i], pts[i + 1]) for i in range(n - 1)]
    sides = {}
    for s in (1.0, -1.0):
        path = [offset_point(pts[0], us[0], s, r)]
        for i in range(1, n - 1):
            path.extend(join_points(pts[i], us[i - 1], us[i], s, r))
        path.append(offset_point(pts[-1], us[-1], s, r))
        sides[s] = path
    end_cap = cap_pts(pts[-1], r, us[-1], True)
    start_cap = cap_pts(pts[0], r, us[0], False)
    contour = sides[1.0] + end_cap + sides[-1.0][::-1] + start_cap
    if signed_area(contour) < 0:
        contour.reverse()
    return [contour]


def stroke_closed(pts, r):
    if signed_area(pts) < 0:
        pts = pts[::-1]
    n = len(pts)
    us = [unit_dir(pts[i], pts[(i + 1) % n]) for i in range(n)]
    outer = []
    inner = []
    for i in range(n):
        u = us[(i - 1) % n]
        v = us[i]
        outer.extend(join_points(pts[i], u, v, -1.0, r))
        inner.extend(join_points(pts[i], u, v, 1.0, r))
    if signed_area(outer) < 0:
        outer.reverse()
    if signed_area(inner) > 0:
        inner.reverse()
    return [outer, inner]


def parse_gradient(el, where):
    units = el.get("gradientUnits", "objectBoundingBox")
    if units != "userSpaceOnUse":
        die("%s: gradientUnits %r not supported" % (where, units))
    try:
        x1 = float(el.get("x1", 0))
        y1 = float(el.get("y1", 0))
        x2 = float(el.get("x2", 0))
        y2 = float(el.get("y2", 0))
    except ValueError:
        die("%s: bad gradient coordinates" % where)
    stops = []
    for child in el:
        if tag(child) != "stop":
            continue
        off = child.get("offset", "0").strip()
        off = float(off[:-1]) / 100.0 if off.endswith("%") else float(off)
        col = child.get("stop-color")
        if col is None:
            die("%s: stop without stop-color" % where)
        if child.get("stop-opacity") is not None:
            die("%s: stop-opacity not supported" % where)
        kind, val = parse_color(col, where)
        if kind != "solid":
            die("%s: gradient stop cannot use currentColor" % where)
        stops.append((off, val))
    if len(stops) < 2:
        die("%s: gradient needs at least two stops" % where)
    stops.sort(key=lambda s: s[0])
    return (x1, y1, x2, y2, stops)


def resolve_paint(spec, gradients, where):
    if spec is None:
        return None
    m = re.fullmatch(r"url\(#([^)]+)\)", spec.strip())
    if m:
        gid = m.group(1)
        if gid not in gradients:
            die("%s: unknown gradient #%s" % (where, gid))
        return ("grad", gid)
    kind, val = parse_color(spec, where)
    if kind == "current":
        return ("current", None)
    return ("solid", val)


def fmt_num(v):
    v = round(v, 2)
    if v == 0:
        v = 0.0
    return "%.2f" % v


def fmt_point(p):
    return "(%s, %s)" % (fmt_num(p[0]), fmt_num(p[1]))


def emit_paint(paint, gradients, mat):
    if paint[0] == "solid":
        return "Paint::Solid(0x%08X)" % paint[1]
    if paint[0] == "current":
        return "Paint::Current"
    x1, y1, x2, y2, stops = gradients[paint[1]]
    f = apply_mat(mat, (x1, y1))
    t = apply_mat(mat, (x2, y2))
    stop_str = ", ".join("(%.4f, 0x%08X)" % (o, c) for o, c in stops)
    return "Paint::Linear { from: (%s, %s), to: (%s, %s), stops: &[%s] }" % (
        fmt_num(f[0]), fmt_num(f[1]), fmt_num(t[0]), fmt_num(t[1]), stop_str)


def convert(fpath):
    where = os.path.basename(fpath)
    root = ET.parse(fpath).getroot()
    vb = root.get("viewBox")
    if not vb:
        die("%s: missing viewBox" % where)
    parts = [float(x) for x in vb.replace(",", " ").split()]
    if len(parts) != 4:
        die("%s: bad viewBox %r" % (where, vb))
    gradients = {}
    shapes = []

    def path_el(el, mat):
        d = el.get("d")
        if not d:
            return
        fill = el.get("fill")
        stroke = el.get("stroke")
        has_fill = fill is not None and fill.strip() != "none"
        has_stroke = stroke is not None and stroke.strip() != "none"
        if has_fill and has_stroke:
            die("%s: path with both fill and stroke is not supported" % where)
        if not has_fill and not has_stroke:
            return
        contours = path_to_contours(d, "%s: path" % where)
        contours = [[apply_mat(mat, p) for p in c] for c in contours]
        if has_fill:
            paint = resolve_paint(fill, gradients, where)
            out = [c for c in contours if len(c) >= 3]
        else:
            paint = resolve_paint(stroke, gradients, where)
            if paint[0] == "grad":
                die("%s: stroke gradients are not supported" % where)
            try:
                sw = float(el.get("stroke-width", "1"))
            except ValueError:
                die("%s: bad stroke-width" % where)
            out = []
            for c in contours:
                closed = len(c) > 2 and c[0] == c[-1]
                if closed:
                    c = c[:-1]
                c = dedupe(c)
                if closed and len(c) >= 3:
                    out.extend(stroke_closed(c, sw / 2.0))
                elif len(c) >= 2:
                    out.extend(stroke_open(c, sw / 2.0))
        out = [dedupe(c) for c in out if len(c) >= 3]
        if out:
            shapes.append((paint, mat, out))

    def walk(el, mat):
        for child in el:
            t = tag(child)
            if t == "defs" or t == "linearGradient":
                continue
            if t == "g":
                walk(child, compose(mat, parse_transform(child.get("transform"), where)))
            elif t == "path":
                path_el(child, mat)
            elif t in ("title", "desc", "metadata"):
                continue
            else:
                die("%s: unsupported element <%s>" % (where, t))

    for child in root:
        if tag(child) == "defs":
            for g in child:
                if tag(g) == "linearGradient":
                    gradients[g.get("id")] = parse_gradient(g, where)
    walk(root, (1.0, 1.0, 0.0, 0.0))
    return parts[2], parts[3], gradients, shapes


def main():
    if len(sys.argv) != 2:
        die("usage: svg2rust.py <brand-dir>")
    src_dir = sys.argv[1]
    sys.stdout.write(
        "pub struct Shape { pub paint: Paint, pub contours: &'static [&'static [(f32, f32)]] }\n"
        "pub enum Paint { Solid(u32), Current, Linear { from: (f32, f32), to: (f32, f32), stops: &'static [(f32, u32)] } }\n"
        "pub struct Art { pub width: f32, pub height: f32, pub shapes: &'static [Shape] }\n"
    )
    total = 0
    for fname, rust_name in FILES:
        fpath = os.path.join(src_dir, fname)
        if not os.path.exists(fpath):
            die("missing %s" % fpath)
        width, height, gradients, shapes = convert(fpath)
        count = sum(len(c) for _, _, cs in shapes for c in cs)
        total += count
        sys.stderr.write("svg2rust: %s: %d points\n" % (rust_name, count))
        sys.stdout.write("pub const %s: Art = Art {\n" % rust_name)
        sys.stdout.write("    width: %s,\n" % fmt_num(width))
        sys.stdout.write("    height: %s,\n" % fmt_num(height))
        sys.stdout.write("    shapes: &[\n")
        for paint, mat, contours in shapes:
            sys.stdout.write("        Shape {\n")
            sys.stdout.write("            paint: %s,\n" % emit_paint(paint, gradients, mat))
            sys.stdout.write("            contours: &[\n")
            for c in contours:
                sys.stdout.write("        &[%s],\n" % ", ".join(fmt_point(p) for p in c))
            sys.stdout.write("            ],\n")
            sys.stdout.write("        },\n")
        sys.stdout.write("    ],\n")
        sys.stdout.write("};\n")
    sys.stderr.write("svg2rust: total: %d points\n" % total)


if __name__ == "__main__":
    main()
