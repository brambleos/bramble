# Intel GPU for the Wyse 5070 — what the public manuals actually say

Research notes for driving the built-in Intel UHD Graphics 605 of the Pentium Silver
J5005 (Gemini Lake, "Gen9 LP" graphics, Broxton-family display engine). Everything
below is from Intel's open-source Graphics Programmer's Reference Manuals (PRM),
listed in Sources. Register cites are volume, section, printed page; offsets are
relative to the GTTMMADR MMIO base unless stated. Where the public documentation
does not answer the question, that is said plainly rather than guessed.

## Bottom line

**Yes — use it as the primary display path, and the plane engine is enough for
a macOS-style desktop without a GPU.** Broxton/Gemini Lake carries the full
Gen9 universal-plane display engine (Vol 7 p.13): four planes per pipe on
pipes A/B, fixed Z-order stacking, per-plane alpha, colour-keying, cursor
planes, two programmable scalers per pipe, and hardware vblank/flip-done
interrupts (Vol 2b p.159-162). A desktop composed from a background plane plus
per-window overlay planes, page-flipped per vblank, is exactly what this
engine is designed for, and the firmware's mode can be inherited with nothing
more than a PLANE_SURF double-buffered write per frame — no mode set, no AUX
transactions, no firmware blobs required for pixels on screen. The display
engine's registers are governed by the display power wells (PG1/PG2), not GT
forcewake, so Phases 1-3 never touch the GT power well at all.
The price of admission is real but finite: a Broxton PRM is the closest public
manual (no Gemini Lake PRM exists — see "Gaps"), watermark and DBUF allocation
becomes mandatory math the moment more than one plane is enabled, and the
firmware's own mode and board wiring must be read back and preserved (the
Wyse 5070 has no panel: everything is the combo PHY, hotplug matters). The
big-ticket items — native mode set including DP link training, DMC firmware
load for deep power states, the blitter engine — are all later phases and
none of them gate first pixels.

## Sources used

Apollo Lake / Broxton PRM (closest public match for Gemini Lake; the GLK
display engine is a cut-down of this):

- `intel-gfx-prm-osrc-bxt-vol07-display.pdf`, IHD-OS-BXT-Vol 7-05.17, May 2017 ("Display")
- `intel-gfx-prm-osrc-bxt-vol02b-commandreference-registers.pdf`, IHD-OS-BXT-Vol 2b-05.17 ("Command Reference: Registers")
- `intel-gfx-prm-osrc-bxt-vol04-memory_views.pdf`, IHD-OS-BXT-Vol 4-05.17 ("Memory Views")

Kaby Lake PRM (Gen9.5 client; used for universal-plane register layouts that
the Broxton register volume omits, and for the blitter, command submission and
interrupt tables). Its display engine is the same generation family: universal
planes, pipe/transcoder split, DBUF, same command-streamer plane numbering
(Vol 12 §Plane Capability, p.160), so the layouts apply but the Gemini Lake
fusing does not:

- `intel-gfx-prm-osrc-kbl-vol12-display.pdf`, IHD-OS-KBL-Vol 12-1.17 ("Display")
- `intel-gfx-prm-osrc-kbl-vol02c-commandreference-registers` part 1, IHD-OS-KBL-Vol 2c-1.17
  (forcewake deprecation, GT_0 interrupt map, CUR_CTL family, DDI_BUF family,
  DBUF, RING_BUFFER/EXECLIST/BLT_MODE registers)
- a Skylake Vol 2c part 2 PDF (footer IHD-OS-SKL-Vol 2c-05.16), the closest
  printed register book for Gen9 LP: TRANS_CONF/TRANS_DDI, the PLANE_* address
  alias list (three planes per pipe, p.562-575), the GT_0-3 interrupt block
  set and MASTER_INT_CTL (p.8-11); Kaby Lake's own part 2 prints the same
  fields with five planes per pipe (0x70180-0x70580, p.704) — Broxton's own
  PLANE_WM alias list (Vol 2b p.1085-1088, planes at +0x240/+0x340/+0x440/
  +0x540 = four blocks) says Gemini Lake will have its own count, and DFSM
  answers that at runtime
- `intel-gfx-prm-osrc-kbl-vol02a-commandreference-instructions.pdf`, IHD-OS-KBL-Vol 2a-1.17
- `intel-gfx-prm-osrc-kbl-vol06-command_stream_programming.pdf`, IHD-OS-KBL-Vol 6-1.17
- `intel-gfx-prm-osrc-kbl-vol11-blitter.pdf`, IHD-OS-KBL-Vol 11-1.17
- `intel-gfx-prm-osrc-kbl-vol05-memory_views.pdf`, IHD-OS-KBL-Vol 5-1.17
- `intel-gfx-prm-osrc-kbl-vol03-gpu_overview.pdf`, IHD-OS-KBL-Vol 3-1.17
- `intel-gfx-prm-osrc-kbl-vol13-mmio.pdf`, IHD-OS-KBL-Vol 13-1.17

**No Gemini Lake-specific PRM is published.** Intel's open-source PRM set stops at
Broxton for the Atom line (the mirror indexes at
`kiwitree.net/~lina/intel-gfx-docs/prm/` and Igalia's GitHub listing carry bxt,
kbl, skl, icl, ehl/aml, tgl, rkl, dg1, acm — no glk, and no APL refresh volume).
The 01.org paths for a GLK volume are not in the Wayback index either
(`web.archive.org/cdx` for `01.org*sites/default/files/documentation*glk*` returns
nothing). Practical consequence: GLK programming is done from the Broxton PRM
with the Kaby Lake volumes filling register gaps, and every conclusion is
re-checked against the device's own fuses (DFSM) and live reads on the real
machine. The Gemini Lake devices are the 18 EU "GT1.5" parts; display engine
configuration is a strict subset of Broxton (two pipes not three, DDIs A and B
only, no MIPI). None of that is confirmable from public docs; it must come from
probing (see "Phase 0").

## 1. Finding and mapping the GPU

PCI device 2 function 0 (`0:2:0`), vendor 8086. Gemini Lake UHD 600/605 appear as
device IDs 3184/3185 (per the task brief; Broxton PRM Vol 2b gives DID2_0_2_0
at config offset 0x2 with the "RO Variant / firmware straps" fields, p.184, so
the ID is strap-dependent and must be read, not assumed). BARs, from Vol 2b:

- **BAR0 (GTTMMADR)** — config offset 0x10, 64-bit, 16 MB (Vol 2b
  "Graphics Translation Table Memory Mapped Range Address", p.457). The lower
  8 MB is MMIO register space; the Global GTT aperture ("GTTADR") is mapped at
  **BAR0 + 8 MB**; the region between BAR0+2 MB and BAR0+8 MB is reserved
  (Vol 4 p.1 lists the same split: "2 MB MMIO + 6 MB reserved + 8 MB GGTT").
  All MMIO offsets quoted below are relative to the MMIO base. Note the MMIO
  window is only 2 MB: the GGTT aperture alias at +8 MB is a separate mapping
  and both must be mapped (a single 16 MB mapping of BAR0 covers both).
- **BAR2 (GMADR)** — config offset 0x18, 64-bit request, aperture size from
  MSAC.APSZ (Vol 2b "Graphics Memory Range Address", p.264). The aperture
  translates through the GGTT for GPU-side views but, unlike older platforms,
  there is **no fence register array on Broxton** (see §7); CPU writes through
  GMADR hit the GGTT aperture window without per-buffer tiling control.
  Bramble does not need it: surfaces are addressed through the GGTT or stolen.
- **Stolen memory** — read from the host bridge (device 0), not the GPU:
  GGC at dev0 offset 0x50 (Vol 2b p.257): bits 15:8 GMS size codes
  (01h=32 MB … 05h=160 MB default, up to 40h=2048 MB, F0h..=4 MB low-power
  codes), bit 1 IVD. BDSM (base of data stolen) at dev0 0xB0 and BGSM (base of
  GTT stolen) at dev0 0xB4 (Vol 2b p.6, p.7 and mirrors MBDSM=0x1080C0,
  MBGSM=0x108100 at p.525/526); size of GTT stolen from GGC GGMS codes. BIOS
  computes BDSM = TOLUD (dev0 0xBC) − stolen size. Stolen is below TOLUD and
  reserved by the firmware e820/UEFI memory map — Bramble must map it, not
  allocate over it. Data stolen is directly addressable by display and GT
  without GGTT entries (Vol 4 p.2: "This is stolen memory which can be
  accessed … for CPU and directly for GPU/DE"), which makes it the natural
  home for front buffers and the cursor on a machine with LPDDR4 and no GPU
  page-order pressure.
- **Global GTT** — 4 GB of 4 KB pages, 2^20 entries × 8 B (Vol 5 p.75). GGTT
  PTE format (Vol 5 p.75, table): bit 0 **Present**, bits (HAW−1):12 = physical
  address (HAW=39 on client), bits 63:HAW and 11:1 ignored; unlike the
  Gen7-era tables there is **no cache-control field in the GGTT PTE** — Gen9
  cacheability comes from MOCS indices carried in surfaces/commands (Vol 5
  §MOCS p.155), and "The GPU accesses GGTT table entries as uncacheable". To
  add a page: write the 8-byte PTE into the aperture alias — GGTT entries
  "cannot be written directly into the global GTT memory area" (Vol 4 p.1,
  Vol 2b p.457) — i.e. `writel` pairs at BAR0 + 8 MB + 4 KB-page-index × 8
  (or via the IOSF-based MMIO_INDEX indirect at 185004h, Vol 2b p.919, which
  exists because the aperture alias covers only 8 MB = 1 M pages = exactly the
  GGTT, so the alias is the simple path). Vol 5 also documents
  `MI_UPDATE_GTT` (Vol 6 p.24: "MI_UPDATE_GTT … command converted to NOOP"
  note aside, the instruction exists for the ring to patch GGTT entries) and
  the device snoops aperture writes to invalidate on-chip TLB entries
  (Vol 2b p.457: "The device snoops writes to this region in order to
  invalidate any cached translations"), so no explicit GGTT TLB invalidate is
  required for plain aperture writes on this generation.
- **Forcewake.** The Kaby Lake Vol 2c deprecates GTFORCEAWAKE (0x130090):
  "This field is no longer used. The multiple force wake mechanism has
  replaced it. Refer to MULTIFORCEWAKE 0xA188" (p.922), and GTSP1 (0x130044)
  bits 15:0 mirror the same multi-force-wake status (p.941). The Broxton Vol 2b
  register set contains **no forcewake table at all** — grep for forcewake
  across it returns nothing. For the display engine this is not an accident:
  display lives in power wells PG1/PG2 requested through PWR_WELL_CTL
  (0x45400/4, Vol 2b p.1187) and enabled by the Vol 7 §Display Initialization
  sequence, so **display register access is governed by the display power
  wells, not GT forcewake** — every display register table in Vol 2b carries a
  "Power: PG1"/"PG2" tag and the enable sequences (Vol 7 p.17-18) are written
  as power-well requests plus polls. GT (render/blitter/media) registers are
  different: the engines are in the GT power domains and need the force wake
  handshake (or the engines' own C6 exit) before MMIO or execlist writes;
  Vol 6's Ring Buffer Mode note says explicitly "SW must set the Force
  Wakeup bit to prevent GT from entering C6" before engine MMIO programming
  (Vol 2c p.765). **Gap:** the exact MULTIFORCEWAKE/ACK bit layout for Broxton
  is not in the public Broxton register volume; Vol 2c only references 0xA188.
  The Gen6-style pairs (0xA188 request / 0xA18C ack) plus the per-engine
  render/media bits (Vol 2c p.542-543 give "Driver Render/Media Force Wake
  Ack" at 0xD84/0xD88 as the message-channel alternative on Gen9) are the
  documented pieces; Phase 4 must confirm by experiment on the machine before
  trusting it, and the display-only phases do not need it at all.

## 2. Keeping the firmware's mode (GOP handover)

There is no documented "read this register to learn the firmware's mode" block
on Gen9 LP: the BIOS/GOP leaves a fully programmed pipe, and the driver reads
it back out of the pipeline registers. The public PRM does not bless this (the
mode preservation notes are for HDCP/PSR, not boot modes), so the rule below is
assembled from the register tables; every read-back is checked against the
interrupts/scan line behaviour once running, but the register set is complete
enough to reconstruct the mode:

- Which pipes are live: `TRANS_CONF_A/B/C` (0x70008/0x71008/0x72008, Skylake
  Vol 2c Pt2 p.421-423) — bit 31 Transcoder Enable, **bit 30 Transcoder State (RO)** is
  the authoritative "actually running" bit, and the only one that is: the word at
  the pipe base (0x70000, which the Kaby/Skylake tables name PIPECONF) is the pipe's
  display scan line counter on this silicon — the Dell dump (card 0.158.0,
  `dell/igd-probe-0158.log`) reads it at 0x0000023A, line 570 of the 1125, a
  different value on every read while the picture is on the screen and pipe A's
  0x70008 holds the enable and the state. The state bit alone is the test for a
  running pipe; the base word is read only as a line, to keep a copy off the
  line the scanner is on. On GLK expect pipe A only
  (Transcoder EDP has its own TRANS_CONF at 0x7F008 and drives only DDI A —
  Skylake Vol 2c Pt2 p.421 lists it at 0x7F008; Broxton shares the layout. On
  the panelless 5070 the live pipe will be Transcoder A/B/C on DDI B/C, not
  EDP). Also
  `PIPE_SRCSZ`-equivalent timings: `TRANS_HTOTAL/HBLANK/HSYNC` and
  `TRANS_VTOTAL/VBLANK/VSYNC` at transcoder base 0x60000/0x61000/0x62000
  (+0x00/04/08 and +0x0C/10/14; Vol 2c Pt2 names table), which give the full
  active/blank geometry to recompute the refresh rate, and
  `TRANS_DDI_FUNC_CTL` (0x60400/61400/62400; the tables are
  Skylake Vol 2c Pt2 p.616-619 — Broxton's own register volume omits the whole
  TRANS_* family) gives the port, lane
  count and bpc. Port attach: `DDI_BUF_CTL_A/B/C` at
  0x64000/0x64100/0x64200 (+0x300 D) bit 31 port enable (Vol 2c Pt1 p.445-446;
  Broxton maps DDIA→eDP PHY, DDIB/C→dual PHY, Vol 7 p.65-66), and
  `SFUSE_STRAP` (Vol 2b p.159 names it in the DDI_BUF_CTL text as holding the
  "straps indicating port detection"; the Broxton register volume has no
  address for it — the Kaby Vol 2c Pt2 SFUSE_STRAP_0_2_0_GTTMMADR table is at
  0x00400, bit 0 = port-A detected: it gets read live in Phase 0).
- The primary plane: Broxton Vol 2b carries the universal-plane register
  tables *by field only* (PLANE_POS p.1076, PLANE_SIZE p.1077, PLANE_OFFSET
  p.1075, PLANE_STRIDE p.1079, PLANE_SURF p.1082, PLANE_SURFLIVE p.1084 — no
  address alias lists), Skylake/Kaby Vol 2c Pt2 carries the identical-field tables
  *with* addresses (Kaby: PLANE_CTL_1_A 0x70180, _2_A 0x70280, _3_A 0x70380,
  _1_B 0x71180 … p.704-705; offsets within the plane block: STRIDE +0x08, POS
  +0x0C, SIZE +0x10, KEYVAL +0x14, KEYMSK +0x18, KEYMAX +0x20, SURF +0x1C,
  LEFT_SURF +0x30, OFFSET +0x24, p.562-575) — Broxton's own PLANE_WM alias
  list (0x70140/0x70240/0x70340/0x70440/0x70540, Vol 2b p.1085-1088) sits at
  Kaby block offsets, so the same base+0x180/+0x100 layout holds for Broxton
  and extends one plane further per pipe. The firmware's surface address is
  readable **RO** from `PLANE_SURFLIVE` (31:12 live base, "the live value of
  the surface base address as being currently used for the plane", Vol 2b
  p.1084) while `PLANE_CTL` bit 31 says the plane is on; format from
  PLANE_CTL 27:24 (Vol 2c Pt2 p.563-564), colour order bit 26/30, alpha
  mode 5:4.
- **Yes, we can replace just the surface.** `PLANE_SURF` (Vol 2b p.1082) is a
  double-buffered write whose "arm" event is itself: writing it arms the whole
  plane's double-buffered set (POS/SIZE/OFFSET/CTL/STRIDE latch at the same
  update point, "Double Buffer Armed By: Write to PLANE_SURF", Vol 2b
  p.1074-1080), the update point is start-of-vblank, and a write "is
  considered a flip and can cause a flip done interrupt". Restrictions to
  honour when swapping the address: surface base ≥ 256 KB aligned in linear
  or X-tile, 1 MB in Y-tile (Vol 2b p.1082), and the stride rule (PLANE_STRIDE
  9:0 in cache lines for linear, tiles for tiled, p.1079, max 8K px / 32 KB).
  So a double-buffered front buffer at GGTT (or stolen) with a vblank-scheduled
  flip and flip-done interrupt is exactly the documented usage; the alternative
  `MI_DISPLAY_FLIP` through the render ring is for CS-driven flips and not
  needed in Phase 1.
- The one real hazard: a second plane (VGA/text console, or the firmware's
  own splash plane) may share the pipe. Broxton Vol 7 p.68 §"Display Buffer
  Allocation … prior to OS boot" documents the exact minimal configuration a
  boot loader is allowed to leave: one universal plane per pipe, no cursor,
  linear/X tile, ≤32 bpp RGB, ≤12.5% downscale, 160 DBUF blocks and level-0
  watermark 0x800080A0 — which doubles as the safe recipe we adopt, and as a
  checklist of what to reprogram when taking over.

## 3. Universal planes on Broxton/Gemini Lake

Vol 7 §Display Pipes, p.13 (Broxton): the planes are **universal** — Pipe A
and Pipe B have four planes plus a cursor, Pipe C three; "each plane can be
used as a sprite, primary, or overlay"; z-order is **fixed by plane number**
(Plane 1 bottom, higher on top) with no programmable priority; the cursor and
the topmost plane are **mutually exclusive** (so the cursor cannot overlay
plane 4); each of pipes A and B has two pipe scalers, pipe C one, and each
scaler can be attached to a single plane *or* to the blended pipe output.
Broxton plane capabilities table (Vol 7 p.63): plane 1 gets render
decompression and FBC; plane 2 gets render decompression and NV12; on Gemini
Lake expect a reduced set (2 pipes, and Vol 7's command-streamer plane map
assigns only 9 planes across pipes — GLK will report its actual configuration
via `DFSM` at 0x51000, Vol 2b p.184-185, which is read in Phase 0).

Formats (Skylake Vol 2c Pt2 PLANE_CTL 27:24, printed p.564-566; Broxton carries the same
field, register table omitted from its public volume): `0100b` RGB 32-bit
8:8:8:8 with the order bit at 26 (0b=BGRX, 1b=RGBX) — that single selector
covers both "XRGB8888" (BGRX 0x0100|bit26=0) and "ARGB8888" (same format code,
alpha *mode* enabled), `1110b` RGB 16:5:6:5, NV12 `0001b`, YUV 4:2:2 `0000b`
with byte order 17:16, XR_BIAS `1010b`, indexed 8-bit `1100b`, RGB64 float
`0110b`. Alpha (Vol 2c Pt2 p.567): PLANE_CTL 5:4 — 00b disable, 10b per-pixel
with SW pre-multiply, 11b per-pixel with HW pre-multiply; "Per pixel alpha is
supported only with RGB8888 pixel formats" (restriction, same page); constant
plane alpha via PLANE_KEYMSK bit 31 "Plane Alpha Enable" + PLANE_KEYMAX 31:24
value (Vol 2b p.1071, p.1070: colour channels pre-multiplied by the plane
alpha value when enabled). Keying (colour-key transparency) exists on all
planes through KEYVAL/KEYMSK/KEYMAX (Vol 2b p.1070-1073).

Geometry: position `PLANE_POS` Y 27:16 / X 12:0 in lines/pixels relative to
the pipe source image origin, **not** the panel (Vol 2b p.1076; Kaby plane-1 addresses give the block
layout: CTL 0x70180, STRIDE +0x08, POS +0x0C, SIZE +0x10, KEYVAL +0x14,
KEYMSK +0x18, KEYMAX +0x20, SURF +0x1C, LEFT_SURF +0x30, OFFSET +0x24,
Vol 2c Pt2 p.562-570 — plane n at +0x100, pipe B at +0x1000); size
`PLANE_SIZE` H 27:16, W 12:0 both minus-one, height ≥1 (≥8 when scaled),
width ≥1 and even for YUV 4:2:2/4:2:0, max width **4096 px** linear/X-tiled
(1,2,4,8 bpp), 2048 px for Y-tile @8bpp, Yf 4096 @1,2,4 (table under PLANE_SIZE,
Vol 2b p.1077-78); offset/panning `PLANE_OFFSET` Y 28:16 / X 12:0 (p.1075);
stride `PLANE_STRIDE` 9:0, units 64 B cache lines linear / tiles X-tiled /
128 B rows Y-tiled (p.1079). Without scaling the plane must be fully inside
the pipe source (p.1076 restriction); with scaling position must be 0,0.
Rotation 0/90/180/270 is supported with the offset fixups described on p.1075.

**Update/arm sequence (the important bit for a compositor):** every plane
register is double-buffered with update point "start of vertical blank (or
plane/pipe not enabled)" and armed by **the write to PLANE_SURF** (Vol 2b
p.1074, 1076, 1077, 1079, 1082 say exactly this). So the atomic multi-property
update for one plane is: write STRIDE/POS/SIZE/OFFSET/CTL/KEYMSK …, then write
SURF last; all latch together at the next vblank. Two planes on the same pipe
latching on the same frame needs `DOUBLE_BUFFER_CTL` (Vol 7 p.25 explicitly
prescribes it for synchronising two surface writes; Kaby Lake Pt1 register
table at 0x46010? — the Broxton register volume omits it, the Vol 7 text is the
authority, Kaby Lake Vol 12 names it in the flip section), and the same register
is the documented way to make cross-pipe synchronized updates land in-frame.
Disabling a plane: clear CTL bit 31 (fetches cease, output transparent, Vol 2c
Pt2 p.563). Cursor latching is separate: CUR_CTL/CUR_FBC_CTL update on
"vertical blank … after CUR_BASE written" (Vol 7 p.69) — i.e. write CUR_POS,
CUR_SIZE (in CTL) then CUR_BASE to arm, same trick.

Cursor (Kaby Lake Vol 2c Pt1 CUR_CTL p.386-389; Broxton omits any cursor
register table entirely — the Broxton Vol 7 cursor page (p.69) only lists
CUR_SURFLIVE/CUR_CTL names and the update rule; the Kaby layouts below are
therefore assumed for Broxton and get verified in Phase 0 by live cursor
readback:
sizes **64×64, 128×128, 256×256**, modes: 32 bpp ARGB (100111b/100010b/
100011b), 32 bpp AND/INVERT and AND/XOR, plus legacy 2 bpp indexed 3/4-colour;
ARGB is alpha-blended against the plane beneath. CUR_BASE must be 4 KB aligned,
linear memory (Vol 2c Pt1 p.384-385). One cursor per pipe, at
CUR_CTL 0x70080/_B 0x71080/_C 0x72080, CUR_BASE +4, CUR_POS +8,
CUR_SURFLIVE +0x2C (Kaby Pt1 tables p.384/386/394; pipe base
0x70000/0x71000/0x72000 as for the planes — assumed identical on Broxton, to
be confirmed against the live cursor in Phase 0).

Scalers: plane-scaling mode attaches a pipe scaler to one plane (PS_* register
set per scaler: PS_WIN_POS, PS_WIN_SZ, PS_CTRL, PS_VSCALE/PS_HSCALE,
PS_VPHASE/HPHASE — Vol 12 §Pipe Scaler p.159 lists the set; Broxton Vol 7
p.13 confirms the two-scalers-per-pipe-AB count). **Public gap:** the numeric
scale-ratio limits (the "0.25×–16×"-style table that older volumes printed
explicitly per pipe) are not spelled out in either Broxton Vol 7 or Kaby Vol
12 sections I could find; what is explicitly published is (a) the pre-OS mode
is limited to ≤12.5% downscale (Vol 7 p.68), (b) scaled planes need ≥8 lines
height and position 0,0 (Vol 2b p.1076-1077), (c) scaling is not allowed with
indexed/XR_BIAS/float formats (Vol 2c Pt2 p.564). Phase 2 should treat the
plane scaler as 1:1 only, then probe the real limit by measurement or accept
the panel-fitter-style 1/16 steps that the phase-0 scan (see §6) can read off
the PS_* reset defaults. Budget 4 planes × (no scale) first, scale later.

## 4. Watermarks and DBUF

Broxton has a **256 KB display buffer, 512 blocks of 8 cache lines (512 B)**,
4 blocks fixed for bypass, so 507 blocks programmable (Vol 7 §Display Buffer
Programming, p.64). Allocation is per plane via `PLANE_BUF_CFG` (start 9:0,
end 25:16; Kaby Vol 2c Pt2 p.561; Broxton uses the same fields — Vol 7 p.63
names PLANE_BUF_CFG directly; NV12 needs the twin PLANE_NV12_BUF_CFG for Y,
and Y/UV count as two planes for allocation). Rules (Vol 7 p.64): no overlap
between enabled planes, every enabled plane gets a minimum — **8 blocks**
minimum for linear/X-tiled, `ceil[(4·width·bpp)/512]·min_scanlines/4+3` for
Y-tiled with min-scanlines table (8/32 at bpp1 … 4 at bpp8 for 90°/270°);
bigger allocations give better memory-power residency; redistribution
sequence: shrink first-vpipe-wait-vblank, grow second (p.67).

Watermarks are per plane per latency level: `PLANE_WM_*_level` at plane
block +0xC0 +level*4 (8 regular + 1 transition; Kaby Vol 2c Pt2 p.616 lists
0x70240-0x7025F = plane 1 A watermarks; Broxton Vol 2b p.1085-1088 gives the
Broxton set directly — Cursor 0x70140, Plane 1 0x70240, Plane 2 0x70340,
Plane 3 0x70440, Plane 4 0x70540, i.e. four-plane pipes extending the Kaby
layout as expected),
fields enable 31, lines 18:14, blocks 9:0 (p.617-618), plus
`PLANE_WM_TRANS` (plane block +0xE8 per the Kaby Pt2 PLANE_WM table's TRANS
entries) and `WM_LINETIME`
(Vol 12 names it in the watermark algorithm; register offset only printed in
the Kaby south/display WM table set I did not extract) and the
transition watermark (Vol 12 §Transition Watermark p.204). The algorithm
(Vol 12 §Watermark Algorithm p.201-203, identical inputs on Broxton per Vol 7
p.37 pointer) consumes memory latency values which must be **requested from
the GT driver mailbox** (Vol 12 §Memory Values: read via mailbox interface
0x138124/data 0x138128/12C command 06h, two sets, levels 0-7 in microseconds;
the Vol 7 VGA sequence shows the same mailbox dance at 0x138124 on Broxton
too) and `PIPE_PIXEL_RATE`-derived numbers; Broxton adds the level-0
"Maximum Watermark" screen-through test (Vol 7 p.37).

**Minimum safe approach, published verbatim** (Vol 7 p.68): up to 3 pipes,
one universal plane per pipe, no cursor, linear or X-tiled, ≤32 bpp RGB, any
resolution, ≤12.5% downscale → allocate 160 blocks per pipe (A: PLANE_BUF_CFG
= 0x009F0000, B: 0x013F00A0, C: 0x01DF0140), level-0 watermarks
0x800080A0 (decodes cleanly against the PLANE_WM fields above: bit 31
enable, lines 2 at 18:14, blocks 160 at 9:0 — Vol 7's own text says
"160 blocks and 2 lines", so the recipe and the field table agree), all higher levels disabled (bit 31
0), and this configuration deliberately blocks package C-states — fine for
Bramble's boot path. Phase 3 (extra planes) must then move to real watermark
computation with the mailbox latencies, Vol 7 p.64-67 allocation, and a
linear->X-tiled front buffer to get FBC on plane 1 (Vol 7 p.63: FBC only on
plane 1).

## 5. Interrupts

Broxton uses the Gen9 grouped interrupt scheme, and the public Broxton register
volume prints it: each category is a four-dword block **ISR / IMR / IIR / IER**
at +0x0 / +0x4 / +0x8 / +0xC:

- `DE_PIPE_INTERRUPT_A/B/C` at 0x44400 / 0x44410 / 0x44420 (Vol 2b p.159-162;
  the volume states the block mapping verbatim: "0x44400 = ISR, 0x44404 = IMR,
  0x44408 = IIR, 0x4440C = IER", same for B and C). Bit map (Vol 2b p.160-162):
  0 Vblank, 1 Vsync, 2 Scanline, 3/4/5/6 Plane 1/2/3/4 Flip_Done ("active high
  pulse when the flip is done for plane N"), 7/8/9/10 Plane 1-4 GTT_Fault,
  11 Cursor GTT_Fault, 12 DPST_Histogram, 31 Underrun. So **vblank and
  flip-done per pipe come from one block**; enable in the IER word at +0xC,
  unmask in the IMR at +0x4, acknowledge the sticky IIR at +0x8 (write-1-clear).
  Power domain PG1 — the display power well must be up when touching them.
- `DE_PORT_INTERRUPT` at 0x44440 (same +0/+4/+8/+C layout, Vol 2b p.168-169):
  bit 3/4/5 DDI A/B/C Hotplug ("The ISR is an active high pulse on the pin";
  IIR is a short/long pulse), bits 14/15/16/25/26/27 the corresponding AUX
  channel done events, bit 30 MIPI pipe.
- `DE_MISC_INTERRUPT` at 0x44480 (Vol 2b p.167): flip/PSR-aux/display misc.
- GT engines at 0x44300/0x44310/0x44320/0x44330 (GT_0..GT_3, Vol 2c Pt1
  p.923-935; Broxton prints the same names at its p.163-166): bits 31:16
  blitter — 16 BCS_MI_USER_INTERRUPT, 19 BCS Error, 20 BCS flush-DW notify,
  24 **BCS Context Switch done**, 27 semaphore; bits 15:0 the render twin;
  bit 7 in each unit is the **legacy Page_Fault** interrupt ("This interrupt is
  for handling Legacy Page Fault interface for all Command Streamers [BCS,
  RCS, VCS, VECS]", Vol 2c Pt1 p.925).
- The blocks are gated by `MASTER_INT_CTL` at 0x44200 (ISR at 0x44200? — Kaby
  Vol 2c Pt2 p.8-11 prints the full set: 0x44200 pending+global enable RO/RW
  with bit 31 Global Interrupt Enable, 0 Render pending, 1 Blitter, 2/3 VCS,
  4 GTPM, 6 VECS, 16/17/18 DE pipe A/B/C, 20 DE port, 22 DE misc, 23 DE PCH,
  24 audio, 30 PCU, 31 Master Interrupt Enable; Broxton's tables reference the
  same register but its volume omits the table — same layout, confirm live).
  Kaby Vol 12 §Interrupts p.142-143 documents the flow: IMR masks, IIR queues
  (two events can pile up), IER enables, pending bits OR into MASTER, and the
  ISR is read to dispatch.
- Delivery is **one MSI vector, 32-bit message address only**: Broxton Vol 2b
  prints the MSI capability at config space (Message Signalled Address
  around 0xB0, Message Control +2 with bit 0 Enable) with **64 Bit Capable
  hardwired 0** ("incapable of generating a 64-bit memory address") and
  Multiple Message Capable 000b = **1 vector** (Vol 2b printed p.919-921,
  capability listed at p.923). Every category above shares that single
  vector, so Bramble's handler starts with a MASTER_INT_CTL read and
  dispatches on the pending bits. INTx exists (Interrupt Pin table p.482-483,
  PCICMD2 INTx disable p.533) but stays unused.

Practical flip sequence (the whole point of this task): boot as
`MASTER_INT_IER (0x4420C) |= 1<<16 (DE pipe A) | 1<<1 (blitter, Phase 4)`,
`MASTER_INT_IMR (0x44204) = 0` for those bits, and set bit 31 (Master
Interrupt Enable) in `MASTER_INT_CTL (0x44200)`; then at pipe level
`DE_PIPE_IER_A = Vblank|PlaneFlip (0b1011)` and `DE_PIPE_IMR_A =
~(Vblank|PlaneFlip)`. The vector handler reads MASTER_INT_CTL pending bits
first, then the category IIR (write-1-clear), clears it, re-arming is
implicit via IER. For a vblank-scheduled page flip, write the new base to
`PLANE_SURF`, wait for bit 3 (Plane-1 flip done); for a vblank counter use
bit 0. Both pulse on the update event itself, which the register text
describes as event pulses ("active high pulse on … the vblank… flip is done").
## 6. Mode setting from scratch (later phase)

Broxton Vol 7 gives the whole recipe and it is a big but finite job, and the
register set it needs is mostly printed in Broxton Vol 2b after all.
`Display Initialization` (p.16-18): power well 1 via PWR_WELL_CTL1/2
(0x45400/0x45404, PG1/PG2 requests, Vol 2b p.187, power-well sequences Vol 7
p.19-25); CD clock via CDCLK_CTL 0x46000 + DE_PLL_CTL 0x6D000 +
DE_PLL_ENABLE 0x46070 (Vol 2b p.149/163/166) — DE PLL runs at 1152 or
1248 MHz and CD2X dividers give CD 144/288/384/576/624 (337.5 default), with
the change-frequency sequence at Vol 7 p.53; DBUF up (Kaby Vol 2c Pt1 p.430
places DBUF_CTL at 0x45008, request bit 31 / state bit 30, PG2; Broxton Vol 7
p.17 sequences the same handshake — offset confirmed identical family, to be
re-read live in Phase 0).
`DDI PHY Initialization` (Vol 7 p.70-71): the Broxton COMBO PHY register set
*is* published (Vol 2b p.1089-1118): PORT_CL1CM_DW0_A 0x162000 / _BC 0x6C000
with iphypwrgood/iphypwrgack status bits, PORT_CL1CM_DW9/10 iref offsets,
PORT_CL2CM_DW6, PORT_REF_DW3/6/8 (GRC calibration code), PORT_TX_DW2/3/4/5/14
per lane, PORT_PCS_DW10/12, PHY_CTL_FAMILY_EDP 0x64C80 / _DDI 0x64C90,
PORT_PLL_* with the full divider set (DDIA 0x162100ff, DDIB 0x6C100ff,
DDIC 0x6C380ff). The sequence itself — Rcomp from DDIA first (DDIB/C borrow it), GRC
calibration, per-lane PCS bring-up, common-reset release — is on Vol 7
p.70-71. Port PLLs: PORT_PLL_* published per port (DDIA 0x162100ff, DDIB
0x6C100ff, DDIC 0x6C380ff, Vol 2b p.1096-1118); Vol 7 p.42-47 gives link-rate
sets (DP 1.62/2.7/5.4 GHz — HBR2 ceiling, no HBR3; HDMI/DVI TMDS 0.2-3.0 GHz
with a 2.233-2.4 GHz unsupported gap), the VCO 4.8-6.7 GHz divider search and
lane-stagger tables. Lane mapping and topology: Broxton/GLK carry a
dual-port COMBO PHY — Port 0 is DDI B, Port 1 is DDI C, both DP/HDMI dual
mode — plus a separate eDP-capable DDI A (Vol 7 p.50 PHY table). Transcoder
EDP drives DDI A only; Transcoders A/B/C drive DDI B or C; any pipe can drive
any one DDI; twin modes unsupported (Vol 7 p.16 "Pipe to Transcoder to DDI
Mappings"). The Wyse 5070 has no internal panel, so DDI A is unused, both
external sockets sit on the combo PHY, and PSR, PP_* panel power and BLC_*
backlight are dead code here. Board HPD pin remapping is demonstrably real
(Vol 7 p.58-59: A-step boards wired DDI A to the external DP/HDMI and DDI C
to eDP, E-step/Broxton-P swapped to A=eDP, B=DP/HDMI) — one more reason the
5070's active DDIs get read back from TRANS_DDI_FUNC_CTL/DDI_BUF_CTL, never
assumed.
DP enable sequence (Vol 7 p.24-25): power well 2 (everything except pipe A +
DDIA eDP), panel power via the PP_* block if the firmware uses it (PP_CONTROL
0xC7204, PP_ON_DELAYS 0xC7208, Vol 2b p.922), IO power through
P_CR_GT_DISP_PWRON (named by the Vol 7 sequences; **no public address or bit
table in any volume in this set** — Phase 4 must locate it by probing or use
the documented fallback that it stays set by firmware), then DDI_BUF_CTL
(0x64000/0x64100/0x64200, Vol 2b p.159), link training through
DP_TP_CTL/DP_TP_STATUS (0x64040/0x64044 per port, Vol 2c Pt1 p.491-492), AUX
transactions for DPCD/EDID — and here is the one real documentation hole:
**Broxton's DPAUX register block has no public tables** (the DE_Port
interrupt bits 14/18/22/26 "AUX Channel ... Done" confirm the block exists,
Vol 2b p.169; the Vol 7 AUX sequences reference its fields by name only,
e.g. p.44-45). Jasper Lake (same display IP, public PRM since 2021) carries
DPAUX — pull that volume before Phase 4; Broxton-corrected behaviour then
gets probed, not assumed. Then TRANS_DDI_FUNC_CTL (+0x400 per pipe, bpc,
lanes, DP mode), CLK_SEL/DFCTL, timings (TRANS_60000 block), planes,
TRANS_CONF last.
Hotplug: HOTPLUG_CTL0/1 at 0xC4030/0xC4034 with per-port enables and
PULSE/WIDE_FILTER anti-flicker fields (Vol 2b p.189-190), DE_Port IIR as
item 5, DC9 wake path through PCU (Vol 7 p.34-35). Panel power: PP_* block
0xC7200-0xC7214 (Vol 2b). eDP internal panel: backlight BLC_PWM_FREQ2/DUTY2
0xC8254/0xC8258 (Vol 2b p.7-8 lists CPU eDP BLC registers; Vol 7 Backlight
p.58), PSR registers per transcoder (Vol 7 p.55-56: PSRControl, PSR2
hardware-tracking restrictions; PSR and hotplug share mask bit 23 of
DE_PORT_INTERRUPT, p.56).
Size estimate unchanged: this is the largest single chunk of the job (PLL
algorithms, training, AUX/DPCD, EDID, hotplug state machine, several thousand
lines with tests) and it gates nothing — the firmware mode boots and runs
until we want a different resolution or a hotplugged second screen.

## 7. Blitter engine (BCS)

Submission: Vol 6 documents both scheduling modes for the Gen9 client command
streamers — Execution List and Ring Buffer — with per-engine "Logical Context
Support" sections and even a Ring-Buffer-mode preemption command table; the
per-engine MODE registers (BLT_MODE at 0x2229C, Vol 2c Pt1 p.899) carry an
Execlist Enable field, and MI_SET_CONTEXT/MI_ARB_CHECK degrade to NOOP under
execlist scheduling (Vol 6 §Logical Ring Context). No public volume prints an
explicit per-engine mode-support matrix, so Phase 4 treats execlists as the
default (it is the mode the interrupt and context-state machinery is written
around, and it is what Gen9 silicon is exercised with) and legacy ring mode as
the documented fallback if the execlist path misbehaves on the real part.
Engine bases — Vol 6 is explicit that "the BCS unit only claims memory mapped
I/O cycles that are targeted to its range of 0x22000 to 0x224FF" (Vol 6
§Blitter Engine Command Streamer p.29); the Vol 2c alias tables confirm the
rest: RCS 0x02000, VCS0 0x12000, VCS1 0x1C000, VECS 0x1A000. Per engine:
RING_BUFFER_TAIL +0x30, HEAD +0x34, START +0x38 — Vol 2c Pt1 p.786 prints the
five instances (0x020038/0x022038/0x120038/0x1A0038/0x1C0038, base in
GraphicsAddress[31:12], "ring buffer must be located in main memory") with the
note "SW must set the Force Wakeup bit to prevent GT from entering C6"
alongside the programming sequence — RING_BUFFER_CTL +0x3C, EXECLIST0/1
at +0x250/+0x260 (Vol 2c Pt1 p.596-597 prints the instances at 0x02250/
0x12250/0x22250/0x1C250/0x1A250 and the +0x260 mates), EXECLIST_STATUS +0x264?
(the STATUS table itself is not in the public set — liveness via the head
register and the context-switch interrupt instead). Minimum execlist bring-up
for the blitter: one logical context (Vol 6 §Logical Ring Context: PPHWSP 4 KB
+ five-cache-line ring context + engine state, GGTT or PPGTT per the context
descriptor flags), write the descriptor pair to EXECLIST0/1, poll the CS-done
interrupt (GT_0 bit 24, Vol 2c Pt1 p.924).
Commands (Vol 11 / Vol 2a): `XY_COLOR_BLT` DW0 client 02h, target **50h**,
tiling enable bit 11, colour depth 25:24, ROP 23:16 (F0h = straight copy/fill
mask), dst pitch 15:0 in DWords (or in 512 B/128 B tile-row units for tiled,
up to 32 KDWord), BR22/BR23 rectangles as packed i16, 64 B-aligned destination
base with DW24:25 address bits (Vol 2a p.1270-1271); `XY_SRC_COPY_BLT` target
**53h** (same-bit-width copy, ROP, overlapping allowed subject to direction
rules, src/dst tiling enables, Vol 2a p.1325-1326); `XY_FAST_COPY_BLT` target
**42h** (no overlap, no clipping, per-surface tiling fields DW0 21:20 src /
14:13 dst covering linear/TileX/TileY/Tile64, colour depth to 128 bpp,
OWord-aligned pixels, Vol 2a p.1272-1274) — the fast copy is the composition
workhorse. Restrictions (Vol 11 §BLT Restrictions p.26-28): linear pitch is in
16 B OWords and should be cache-line multiples; two sequential fast copies
with overlapping destinations need a Flush between them; a linear→TileY blit
with (height mod 4 == 3) is unsupported (use SRC_COPY); fill and boundary-bit
commands carry their own layout rules.

Cost of a 1920x1080x32 bpp fill/copy: 8.3 MB per surface. The blit TLB has
**32 entries** (Broxton Vol 4 p.4: "BLT: 32 entries"), so surfaces must be
large-mapped or contiguous-physical to avoid thrashing it; fills run "at
maximum memory write bandwidth" (Vol 2a p.1270). Gemini Lake's LPDDR4-2400
dual channel peaks ~38 GB/s and that bandwidth is shared with the CPU and the
display fetch path (display claims up to 60% of it, Vol 7 p.37), so a
full-screen fill costs order **1-3 ms** of engine time and a screen-sized
copy (16.6 MB moved) order **2-5 ms**, at zero core time beyond submission.
CPU `memset`/`memcpy` with AVX through the same LPDDR4 hits the same wall —
the blit wins by spending no cores, not by moving bytes faster, and cores
matter more to Bramble than a millisecond. Measure in Phase 4.

## 8. Power: RC6, DMC, and what fails without them

- **DMC (Display Micro-Controller) firmware is required for the DC5/DC6/DC9
  power states, not for pixels.** Broxton's own Initialize Sequence (Vol 7
  p.17) is: disable PCH reset handshake, power well 1 on (PWR_WELL_CTL,
  with FUSE_STATUS poll, all waits bounded at 5-10 us), CD clock up, DBUF
  up, DDI PHY init — no CSR step. The DMC (called "Display Context Save and
  Restore (CSR) program" in the text) appears only inside Sequences for
  Display C5 and C6 ("Load the correct stepping specific … CSR program",
  Vol 7 p.30) and the DC9 save/restore (p.34, PCU-driven). The firmware
  package format is Vol 7 §DMC Firmware Package p.31-33: CSS header, package
  header, per-stepping payload, `<project>_dmc_ver<major>_<minor>.bin`
  naming (Broxton ships bxt_dmc_ver*.bin; Gemini Lake uses its own
  glk_dmc_ver*.bin file, same format). So: Phase 1 runs legally with
  DC_STATE_EN = 0 and no DMC; Phase 4 loads it to recover package C-states.
  Without DMC the SoC idles shallow — Vol 7 states the pre-OS minimum config
  "will prevent package power saving states from enabling" (p.68) — and on a
  fanless 5070 that is heat and lost burst clocks on the very cores Bramble
  wants; it is a power-priority item, not a display-blocker. DC_STATE_EN
  (0x45504, PG0: DC9 Allow bit 3, Dynamic DC State Enable 1:0, hardware-owned
  handshake bits at 8/9, Vol 2b p.153-155).
- **RC6** (GT render uncore sleep) is a GT-power feature, not a display
  prerequisite: display works with RC6 disabled; forcewake covers engine MMIO.
  What breaks without loading DMC and keeping DCs off: the SoC cannot enter
  deep package C-states (the Vol 7 note "this will prevent package power
  saving states from enabling" for the pre-OS config, p.68, is the same
  consequence). Expect ~0.5-1 W continuous and sustained lower burst clocks.
- Broxton-specific: supports DC5/DC9, **not DC6** (Vol 7 p.29 — "Atom CPUs
  support DC5 and not DC6. They also support DC9…"), and the
  "0x45520 bit 0 = 1" Atom-only twist in the allow sequence (p.30). DC9 keeps
  the HPD wake path alive through the PMC (p.34-35) which is how a thin client
  with the screen blanked still hot-plugs.

## 9. Phased plan for Bramble

Phase 0 — *prove the docs against the silicon* (1-2 days on the machine).
The probe itself is already written: `src/igd/probe.rs`, host-tested in
`tools/x86gpu-host` (tests 12-14 replay a synthetic 1080p snapshot through
it). On the 5070 it is one console command, `igd probe` (root only), which
maps BAR0, writes no register and prints ~170 lines of `name offset value
decoded`, then a summary of at most 20 lines and the writes the first flip
would make (`igd plan` prints only those). The same text is saved as
`bramble/igd-probe.log` on the stick. The summary compares the plane's
address with the kernel's picture: the plane holds a graphics address, which
is the picture's address minus the base of BAR2 (GMADR), and the first and
last four GGTT entries of the picture are printed beside it. The dump covers
DFSM, SFUSE_STRAP, CDCLK,
DE PLL + enable, DBUF state, DC_STATE_EN, stolen-memory mirrors, all three
all three
TRANS_CONF and the scan line counter at the head of each pipe block, every TRANS_* timing, TRANS_DDI_FUNC_CTL (the Kaby
60400h/6F400h aliases as applied to Broxton — the big unknown), DDI_BUF_CTL
A/B/C, every plane's CTL/STRIDE/POS/SIZE/SURF/SURFLIVE/WM0/BUF_CFG, all five
cursor registers per pipe, the master/pipe/port interrupt sets and both
PORT_CL1CM_DW0 PHY status words. The output decides: pipe count (GLK = A+B,
check the DFSM bits), the DDI map (TRANS_DDI sel values — the `0b001→B,
0b010→C` table in §3 is Kaby, not Broxton), whether the inferred Kaby
offsets answer at all (an unclaimed register reads back ~0 or 0), the live
cursor layout (§5), and whether firmware left a transcoder running at all.
`parse_dump` turns the capture back into (offset, value) pairs, so the exact
machine state can be replayed as a fixture in the host test suite — every
later phase's tests run against the real dump, not my guesses.

Phase 1 — *planes on the firmware's mode* (**~600-900 lines + tests; this is
the Pi-parity milestone**): map BAR0 + GGTT alias + stolen; read back the
pipe/timings/plane-1 state (item 2 recipe); allocate front buffer in stolen or
GGTT-mapped pages, 256 KB-aligned linear 32 bpp; add GGTT PTEs; program the
*safe pre-OS* DBUF/watermark constants from Vol 7 p.68 (they already match one
plane); flip: write PLANE_* + SURF, enable DE_PIPE IER vblank+flip-done, route
the single MSI vector; bring Bramble's HVS-style compositor onto one plane
(windows currently go through CPU composition — one plane is what the Pi path
used first too). Add the cursor plane (ARGB 64×64) the same way. Risk: GGTT
aperture write snooping on a no-IOMMU-ish config; mitigated by the documented
device-snoop behaviour (Vol 2b p.457). Failure mode without the machine:
register layouts verified, function unverified.

Phase 2 — *multiple planes, tearing-free window compositing* (**~400 lines**):
use the universal planes the way Bramble uses HVS overlays — primary =
desktop/backbuffer, planes 2-3 per-pipe = video/drag surfaces, DOUBLE_BUFFER_CTL
for same-frame multi-plane updates, per-plane alpha modes for window alpha
(10b/11b + KEYMSK constant alpha), Y-tiled NV12 for video decode later. Each
extra enabled plane forces real watermark+DBUF allocation (Vol 7 p.64-67), so
this phase lands the allocation code and the mailbox-latency read. GLK's
plane-per-pipe ceiling (2-3 usable for windows with cursor on top) is exactly
the Pi's constraint set (HVS had 2 overlay + 1 primary per head too), so the
compositor design does not grow new cases.

Phase 3 — *scaling, formats, FBC* (**~300-600 lines, lower priority**): plane
scalers (PS_*) for full-screen video scaling (limits gap documented above —
measure first), X-tiled front buffers to unlock plane-1 FBC (Vol 7 p.63/
PLANE_CTL bit 31 FBC, Kaby Pt2 p.565-566; FBC needs fence or GGTT-tiled —
Broxton has no fences for GMADR tiling, FBC works on GGTT X-tile directly),
XR_BIAS/RGB16 for wide-gamut/dither paths, rotation for convertible-class
panels (N/A on the 5070 — skip rotation restrictions in our math), render
decompression (only if a future 3D engine uses it — not now).

Phase 4 — *BCS engine and DMC/DC states*: the **pure command path is already
shipped and host-tested** (`src/igd/blt.rs`, `src/igd/ring.rs`). Submission
mode: **legacy ring, not execlists** — GFX_MODE (BCS alias 2229Ch, Kaby Vol
2c Pt1 p.899) resets to 0 and its own text says "When this bit is clear ...
the ring must be loaded via MMIO access", and the full four-Dword ring set is
specified (Vol 2c Pt2 p.761-770: Tail 22030h, Head 22034h, Start 22038h,
Ctl 2203C, addresses GGTT-translated). A single-compositor kernel gains
nothing from contexts, so execlists stay a phase-5 TODO. Encoders:
XY_FAST_COPY_BLT (42h) + XY_COLOR_BLT (50h, DW6 colour, ROP F0) + the
overlap-safe XY_SRC_COPY_BLT (53h, mandatory for self-blits, p.1324-1326);
completion is MI_FLUSH_DW post-sync store to a GGTT fence word (Vol 2a
p.990-991) plus MI_USER_INTERRUPT as the wakeup — never a polled wait, so
core 0 pays ~4 MMIO writes per kick and the ~16-20 ring dwords are the only
per-blit CPU work. Forcewake remains the documented gap: the volumes use the
phrase without a register table (Vol 2c Pt2 p.765), so `ring::forcewake_*`
are deliberate no-ops pending the Phase 0 dump of 222A0h/222A4h; firmware-up
boot makes that safe today. Remaining phase-4 work: the live bring-up, DMC
load + DC5/DC9 enable + RC6/RC6p for package C-states — fanless thermals
make that part a power priority rather than a feature.

Phase 5 — *native mode setting, second display, hotplug* (**the big one,
3000+ lines**): item 6's inventory; only needed when the firmware mode is not
the desktop mode or when the DP/HDMI port is hot-swapped — a thin client will
want it eventually, but it gates nothing for booting the desktop.

**Testing without the machine (QEMU has no Intel GPU):** the display engine is
not emulated by anything, so Bramble's strategy mirrors the x86paging/
x86trap host tests: (a) host-test every pure computation — GGTT PTE encode,
DBUF allocation algorithm, watermark math (the Vol 12 algorithm is testable
against hand-computed vectors from its tables), stride/tile conversions, the
link-rate/bandwidth limit checks, BLT command encoders (DW0/DW1 bit layouts —
exact golden values from Vol 2a tables), the DMC package/CSS header parser
(feed the Broxton dmc `.bin` from the firmware tree in CI and check
project/stepping/version match), and the mode-read-back decoders (golden
register dumps captured once on the real machine, replayed as host fixtures);
(b) on-hardware bring-up via a serial console (the 5070's serial port is the
only way to see early display state), checking each phase's live reads (scan
line counter advancing during expected vblank, flip-done pulses, PLANE_SURF-
LIVE matching) against the same encodings the host tests pin. First-hardware
run order: Phase 0 probe → Phase 1 on the firmware's mode (worst case a
flicker, no black screen lockup, because the pipe was already running and the
disable path is documented) → phases after, each with the previous as the
fallback.

Phase 3.5 — *the live trial (`igd try`)*. Nothing above this line has ever been
written to a running desktop from this kernel: `igd plan` is a dry run, and
`handover::enable` runs once at boot before the window server has anything to
show. `igd try [cursor|flip|all] [SECONDS]` (root only, Wyse only, default
`all`, default 20 s, never at boot) is the step between: it puts a second
picture in frame and a hardware pointer on the firmware's plane, runs for the
seconds asked, and gives every register back. `src/igd/trial.rs` holds the
engine, which knows no allocator, no thread and no console; `src/igd/kern.rs`
is the kernel glue that answers the command and the interrupt, and the
compositor's flush in `src/winserver/display.rs` hands it each damaged frame.

It refuses first, and it refuses the half it cannot run. Before writing anything it
reads the device, DFSM, every pipe's enable and state, plane 1's control/stride/size/
SURF/SURFLIVE, the sprites, the cursor control and the cursor's level-0 watermark, and
returns a *list* of what disagreed with the state this kernel's own boot left behind —
`No::*`, printed verbatim (`Surface(0010_0000, 0A00_0000)` and friends). Two pipes up is
a refusal, because the display buffer and the watermarks are shared; so is an already
enabled cursor, because it belongs to somebody else.

`all` drops the pointer half when only the pointer half is what cannot go, and says so
in the report while the flips run: `trial::is_cursor_only` names the refusals that
concern the cursor plane and nothing else — the level-0 watermark naming no blocks
(`CUR_WM`, Broxton Vol 7 p.74, read only by the trial), a cursor already on, a machine
with no `CLFLUSH`. This matters on the Dell, whose firmware is likely to show no pointer
at all: a watermark of zero blocks is the expected state, and it should cost the pointer
half and not the trial. Asking for `cursor` alone stays a refusal, because then the
refused half is the whole run.

**What is not built, on purpose**: a watermark naming no blocks is not the only way this
machine can refuse the pointer. The cursor's own blocks come from the display buffer
allocation (DFSM), and the way to give the plane some is documented as a dance — shrink
plane 1 to free blocks, wait for a blank with the plane off, give the cursor its
`CUR_BUF_CFG` blocks, blank, restore plane 1 — and its safe level is one of the numbers
the public volumes give only as a reset value (Broxton Vol 7 p.74-76; the watermark
levels themselves are `PLANE_WM0`/`CUR_WM` fields, Kaby Vol 2c Pt2 p.596-600, p.628-630).
Nobody has read this machine's DFSM, its `CUR_WM`, or its `DFSDL`/`DSMBUF_RA/WA` state.
`igd probe` on the real machine is what would say whether the dance is worth designing,
so the dance is written here and not in Rust.

What it changes, and how it gives it back: `MASTER_INT_CTL`, one pipe's
`DE_INT_{IIR,IMR,IER}`, `CUR_CTL`/`CUR_POS`/`CUR_BASE`, `PLANE_SURF`, the two trial
pictures' GGTT entries and the pointer image's, the display bus-master and
MSI-message-control words in config space, this core's timer guard, the pointer plane's
ownership, and the caching type of two pages of memory. Every one of those is read before
it is written (`Trial::schedule` builds the list, `Trial::read_keeps` fills it in and
sorts it once, and `Trial::restore` walks that sorted list without allocating), and one
function gives the registers back in one order, used by the normal end, every error, the
time limit and the timer. `PLANE_SURF` is the only plane register written during a run
(Kaby Vol 2c Pt2 p.607: bits 4:0 and the graphics address, and nothing else is
double-buffered), and the write is *armed*, not posted — it lands at a vertical blank,
which is also why the cursor's registers land at a blank after the end, and why
`CUR_BASE` goes last among the cursor's three (Broxton Vol 7 p.69). Its own GGTT entries
are the one thing `restore` will not touch: it runs in an interrupt handler, where the
plane may still be scanning one of the trial's pictures, so they go back in
`Trial::finish`, after `PLANE_SURFLIVE` has been read and found naming the firmware's
picture, and they go back as the words that were read, not as zeroes. The host checks
walk that restore from every write count in the run and compare the whole register file.

Everything the trial borrows is taken by a table, `trial::ARM_STEPS`, and given back by
one function, `kern::undo`, walking the same table backwards: pages, caching type, GGTT
entries, keep list, mapping, function claim, MSI, timer guard, pointer plane, arming. Each
row says which lock, if any, its step is allowed to hold, and the assertion in
`bring_up` and the host check `trial_setup_table_covers_every_kind_of_thing_and_holds_
nothing` keep the table and the code from drifting apart. Every way out is the same tail,
which is the difference between a refusal that cleans up and a refusal that hands
write-combining pages to the heap allocator or leaves a graphics entry pointing at freed
memory. The caching type goes back before the pages do; the entries come down only on
proof, and without proof the pages are held rather than freed.

No waiting, anywhere on the main path. The state machine moves on a `DE_INT_IIR` vertical
blank, a flip-done, an underrun, or the timer; `Flip`'s `wait_flip` is deliberately not
reused because it polls. The hard deadline is a per-core timer guard
(`timer::guard_arm(at, f)`): one cache-line-sized slot per core, holding a moment and a
`fn()`, read by `on_irq` and by `program` on the way to the deadline MSR. The guard is
the *earlier* of itself and whatever the core armed for itself, and `disarm` — which runs
after every scheduler slice and every idle nap (`src/smp.rs`) — leaves the hardware
pointed at a guard that is still up instead of writing zero: without that, a display
trial's time limit would be gone after the first nap. `decide` is the whole decision, as
a pure function of this core's four words (`t`, `guard`, `deadline`, `period`), because
the ways a guard gets lost are the ways an interrupt can be two things at once, and the
host checks in `tools/x86timer-host` cover them. Every path out of the timer interrupt
ends with `cpu::sevl()`, including the one that was only a guard. Measured on the build
host, in a debug build, the guard's addition to a timer interrupt with nothing armed is
11 ns (upper bound: it includes the loop and the clock read); the load itself is one
relaxed load of a line the reading core owns and no other core writes.

The command thread takes one MSI vector, aimed at the core it runs on (`IRQ_ATTR_FIXED`),
so waking it is not an interprocessor interrupt; the report counts stray and lost
messages, and a stray one is checked against this core's local-APIC request register
before it is believed. The interrupt block is masked while a handler decides anything,
and the unmasking write order is the one section 5 gives (clear stale, IMR, IER, then
`MASTER_INT_CTL | (1<<31)` last).

**Three pictures, and only two of them are ours.** The kernel's picture stays where it
is and keeps taking the compositor's copy every frame, which is what makes going back to
it one register write at any moment. The trial has two of its own, B and C, both fresh
contiguous allocations (the kernel's framebuffer has no room for a back picture, and a
picture cannot be both on screen and being written), both mapped write-combining
(`paging::set_cache`, with the type read back and reported), and the display alternates
between them and nothing else: at every blank the plane is reading the whole truth. Each
of the two carries its own damage list, because each of them missed a different set of
frames, and a list is 16 boxes of `{x, y, w, h, source, source pitch}` or one flag that
says the picture is owed a re-read. A list that overflows, or that holds boxes from two
clients' buffers, becomes a re-read: bounded, and honest, because the kernel's picture is
behind by exactly the same damage and is always there to be read.

**The copy reads cached memory.** The compositor's flush gives the trial its source
buffer and pitch (`b.base`, `b.stride` in `winserver::display::flush`), and the copy reads
that. Reading the framebuffer instead — the first version's mistake — reads a
write-combining mapping, where a load is not cached and costs a memory operation of
roughly 100 ns each (section 3): a picture's worth of loads would be most of a second,
and the trial would be a way of measuring how slowly the kernel can read its own screen.
Only a re-read touches the kernel's picture, and it is a straight row copy.

Nothing is copied while the run lock is held, and nothing is copied in an interrupt
handler. A frame is three steps: ask the engine for a job under the lock, copy it outside
the lock with this core's interrupts on, take the lock again and let the engine write the
one register — which it refuses to do if the trial ended while the copy was going on. The
first fill is the same shape, split into bands of rows (`prime_ask`, `banded`), and the
first fill is one picture and not two: the other is marked as owing a re-read, which is
cheaper than a fill and correct for the same reason.

A band is bounded twice over: by the bytes it would write and by the time it is allowed to
take (`glue::band_rows`, `glue::next_rows`), and the turn after it sleeps for about the
same length again (`glue::fill_pause`, between one and four milliseconds). The pause is not
politeness: a fill that keeps the core writing to write-combining memory for 0.5 ms at a
time leaves the caches and the display's fetches a window to make progress in, and it is
the only thing between a fill and a machine that cannot move the pointer.

A run's own clock starts at the first thing it shows, not at the moment the command was
typed (`Trial::run_started_at`, `Trial::shown_from`): allocating pages, changing their
type and filling a picture are the caller's business, and none of them say the display
engine works. Getting the plan on the machine and showing something is bounded on its own,
and a run that never showed anything is stopped by that bound and says so
(`Ended::Unshown`) rather than reporting three seconds of nothing. A frame that arrives while a flip is
waiting is joined, counted (`tally.joins`), and its boxes ride with the next copy; when
the flip is answered and something is still owed, it is the *command's* thread that asks
for the leftover (`owed_job`) and pays for it, never the handler, because the window
server has no server-side damage queue to flush.

The display is not CPU-coherent (section 3), so the pointer's image is copied into an
aligned buffer and `CLFLUSH`ed region by region before the plane is pointed at it, once
per image change and never on a move; and the image is loaded *before* the cursor plane is
enabled (`Trial::prime_cursor`), because a cursor enabled over the allocator's zeroes is
an invisible pointer until somebody changes its shape. `CLFLUSH` availability is
`CPUID.01H:EDX[19]` (Intel SDM Vol 2A, CPUID, the EDX feature flags), and the line size is
`CPUID.01H:EBX[15:8]` counted in 8-byte units, which reads 0 on a part that does not
report it; a machine with no flag or no line size is refused the cursor half. `WBINVD` is not used anywhere: it writes back this core's caches and the
shared one, not the private caches of the cores the allocator's zeroes may still be sitting
in, and it holds off interrupts on the core that issues it for the duration (Intel SDM Vol
2B, `WBINVD`). The flush is `CLFLUSH` over the range after the remap, in 256 KiB pieces,
with interrupts on, which reaches the other cores' lines too.

What the run is measured in, and what it costs: the report prints the compositor's own
copy time for the frames the trial saw against the trial's own, per frame, plus flips
(ours, and the trips back to the kernel's picture), frames joined, whole re-reads, bytes
copied, the blank-to-blank gap's shortest and longest, the GGTT entries read looking for
room, the messages answered with nothing of ours pending, and the caching types found.
The one-off cost is one fill of the first picture (a re-read later costs the same), and
the per-frame cost is the same boxes the compositor already copied once, read from the
same cached buffer. `rep movsb` is not used: moving 1920 B through it is documented to
land in a slow path, so both copies are row for row through volatile words.

## 10. Known gaps in the public documentation

- Broxton Vol 2b is a 203-table subset. Published there: the universal-plane
  family PLANE_POS/SIZE/STRIDE/SURF/SURFLIVE/KEYVAL/KEYMSK/KEYMAX/LEFT_SURF/
  WM/BUF_CFG/NV12_BUF_CFG (printed p.1069-1088; field-only tables without
  address alias lines — the block addresses follow the Kaby layout, and
  Broxton's own PLANE_WM alias list confirms it), DE_PIPE/PORT/MISC/PCU
  interrupts (p.159-169), GT_0-3 interrupt blocks (p.~90ff: same
  0x44300-0x44330 ISR/IMR/IIR/IER map including bit 0/4 vblank and the BCS
  bits), CDCLK/DE_PLL (p.149/163/166), DFSM (p.184), DDI_BUF/TRANS_DDI_FUNC
  (p.156-162), HOTPLUG_CTL (p.473-475), PP_CONTROL/STATUS/ON_DELAYS/
  OFF_DELAYS, BLC_PWM_*, GMBUS0-7, PWR_WELL_CTL1-7, DC_STATE_EN, and the
  full COMBO PHY/PORT_PLL families (p.1089-1118). Omitted there and taken
  from Kaby Vol 2c parts 1/2 (same offsets, same encodings, both citing
  "Source: BSpec"): PLANE_CTL, the whole cursor family, TRANS_* timing/
  transcoder tables, the pipe-base word (named PIPECONF in those tables; a scan
  line counter on this silicon, above), the MASTER interrupt tables, FUSE/SFUSE
  addresses, the scaler state.
- Gemini Lake has no PRM in the open set at all: programming proceeds from
  Broxton (its direct display-engine predecessor) plus Kaby Lake encodings,
  with every load-bearing assumption verified against the live device —
  DFSM fuses, TRANS_CONF state, HPD pin mapping, plane count — before use.
- MULTIFORCEWAKE (0xA188) bit layout: referenced twice in Kaby Vol 2c
  (p.922, p.941), table not printed in any public volume.
- DPAUX (DP AUX channel) register block for Broxton: named by interrupt bits,
  no table, public gap flagged in item 6.
- Plane-scaler ratio limits for Broxton: not printed (item 3).
- Blitter throughput: no published cycle/bytes tables (item 7) — estimate
  above, measure on hardware.
