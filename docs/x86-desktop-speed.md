# Desktop drawing on the Wyse 5070

Stage 4 groundwork: where the 1920x1080 frame goes on Goldmont Plus, what was
changed, and what is left. The 5070 has no display engine, so every pixel of
every frame is composited by four SSE4.2 cores (no AVX) and copied into
memory-mapped framebuffer by the processor, unless the Intel BLT engine takes
the job (last section).

## Reproducing this

```
cd ~/Kod/bramble/tools/drawbench-host && ~/.cargo/bin/cargo test          # bit-exactness, aarch64 host
~/.cargo/bin/cargo run --release                                          # Pi reference (this host)
RUSTFLAGS="-C target-cpu=goldmont-plus" ~/.cargo/bin/cargo run --release --bin drawbench --target x86_64-apple-darwin
RUSTFLAGS="-C target-cpu=goldmont-plus -C target-feature=-sse4.1" ~/.cargo/bin/cargo run --release --bin drawbench --target x86_64-apple-darwin
```

The x86 rows run under Rosetta on an Apple Silicon host. Absolute nanoseconds
there are not Goldmont numbers; the ratios inside one run are, which is why the
table carries the pre-change loop as its own control row (`  blit window, pixel
loop` and friends) and why the second command above is worth running: with
`sse4.1` switched off the crate compiles the scalar fallback, so that run *is*
the old code on the same machine in the same state. `-C target-cpu=goldmont-plus`
is what `make BOARD=wyse` passes for the kernel; see the shipping note for why
the flag has to reach the apps too.

## Part 1: the hot loops

The frame path is `Desktop::draw_base` (system/windowserver/src/desktop/planes.rs:327)
which splits the damage rectangles into bands of 24,000 pixels
(`bands`, system/windowserver/src/desktop/mod.rs:5745) over `pool::online()`
cores and runs `Desktop::compose` (mod.rs:1926) per band. Every per-pixel loop
below is reached from there, or from the kernel's flush.

| loop | file:line | what | cores | vectorised |
|---|---|---|---|---|
| `Surface::copy_from` | sdk/crates/bramble-draw/src/lib.rs:513 | wallpaper, base blit | band | `memcpy` per row |
| `Surface::fill` | lib.rs:303 | solid rects | band | `memset` |
| `Surface::blend_fill` | lib.rs:311 | menu bar veil, frosted panels, focus dim | band | was scalar, now `blend_fill_row` |
| `Surface::blit` / `blit_part` | lib.rs:494, 498 | every window, the Dock, drag images | band | was scalar, now `blend_row` |
| `Surface::mask` | lib.rs:526 | all text, all shadows, rounded corners | band | was scalar, now `blend_cover` |
| `Surface::rounded_in` | lib.rs:341 | cards and panels | band | four `blend_fill` strips + corner masks |
| `Corners::blit` | windowserver desktop/mod.rs:191 | window corners | band | through `blend_fill`/`blit` |
| `Shadow::new`, `Mask::shadow`, `Mask::blur` | mod.rs:83, lib.rs:1021, 1053 | shadow mask, once per window size | 1 | scalar, cached |
| `Shadow::draw` | mod.rs:116 | one shadow ring per window per frame | band | was a scalar per-pixel loop, now strips |
| `veil::shrink` | desktop/veil.rs:20 | Launchpad frost, 4:1 down | 1 | scalar |
| `veil::blur` / `box_line` | veil.rs:65, 43 | frost: 3 passes, 4 taps, at quarter scale | 4 (rows and columns) | SSE4.1 planar kernel on x86; scalar chain kept as the oracle and the Pi path |
| `veil::grow_rows` | veil.rs:80 | frost: bilinear back to full size | 4 (rows) | scalar |
| `veil::scaled_into` | veil.rs:208 | Dock magnification, window animations | 1 | scalar |
| `Blit::rows` (kernel flush) | src/winserver/display.rs:45 | shadow surface to framebuffer, optional RB swap | 4 (`smp::parallel` bands) | row `memcpy`; swap is one `pshufb` per four pixels on x86 |

Measured here, and on the Pi 5 reference in `docs/performance.md`, the same
order comes out: the blur dominates, then the blending loops per pixel, then the
copies.

### Cost, x86_64 with `-C target-cpu=goldmont-plus` (ns/pixel, one core)

| loop | kernels on | SSE4.1 off (old code) | control: same build, old loop |
|---|---|---|---|
| frost blur | 21.8 | 23.7 | 21.8 |
| frost grow 1t / 4t | 2.98 / 0.81 | 3.33 / 0.86 | - |
| frost shrink | 0.87 | 0.77 | - |
| `mask` text (760x22) | 0.59 | 0.79 | 1.02 |
| `blit` window 1280x720 | 0.20 | 0.75 | 0.35 |
| `blit` half-alpha screen | 0.54 | 0.77 | - |
| `blend_fill` veil 160 | 0.24 | 0.55 | 0.24 |
| `Shadow::draw` ring | 0.25 | 0.26 | 0.88 |
| `Corners::blit` translucent | 0.38 | 0.72 | - |
| frame compose 1t / 2t / 4t | 0.36 / 0.20 / 0.13 | 0.54 / 0.29 / 0.17 | - |
| kernel flush copy / swap | 0.12 / 0.13 | 0.12 / 0.12 | - |
| `copy_from` / `fill` | 0.10 / 0.05 | 0.10 / 0.05 | - |

Modelled single-core frame for one 1280x720 window over a wallpaper, with menu
bar, text and flush (measured rates x real areas): 820 us, of which flush copy
30%, window blit 23%, wallpaper copy 26%, menu text 14%, shadow 5%, menu bar
veil 2%. Four bands took 272 us (`frame compose 4t`), which is 1.6% of a 60 Hz
frame, before the flush and before any animation.

### aarch64 reference (this host, same binary shape, scalar fallback)

blur 12.2, frost grow 1.41/0.41, shrink 0.40, mask 0.60, blit 0.41, blend_fill
0.30, shadow 0.21, compose 1t/4t 0.29/0.10, flush 0.06, copy 0.06, fill 0.03.
The blit row is the point of interest: 0.413 with the kernels against 0.394 for
the loop as it was, i.e. the row abstraction costs nothing measurable on the Pi
and the Pi keeps the old code path.

### Generated code

Before, `Surface::blend_fill` and `Surface::blit_part` came out as a serial
chain of scalar integer multiplies - one pixel per iteration, ~186 instructions
for `blend_fill`, and no vector opcode anywhere in the two functions:

```
  7fb2c:  imull  %edi, %r15d            # (dst & RB) * ia
  7fb30:  leal   0x800080(%r15), %r10d
  7fb37:  shrl   $0x8, %r10d
  7fb3b:  andl   $0xff00ff, %r10d
  7fb42:  addl   %r15d, %r10d
```

Now, in the same window server built with `-C target-cpu=goldmont-plus`, four
pixels per iteration, and `pmulld` appears 92 times in the binary against 0
times before:

```
  d0bba:  movdqa %xmm3, %xmm5           # dst & RB
  d0bc5:  movdqa %xmm4, %xmm0
  d0bcd:  pxor   %xmm8, %xmm4           # 255 - src alpha
  d0bd2:  pmulld %xmm4, %xmm5           # both channel pairs, four pixels
  d0bdc:  pcmpeqd %xmm9, %xmm0          # the opaque group
  d0be1:  pcmpeqd %xmm8, %xmm1          # the clear group
  d0be6:  paddd  %xmm11, %xmm5          # + 0x00800080
  d0bf8:  psrlw  $0x8, %xmm4            # + (t >> 8) & RB
  d0c1c:  blendvps %xmm0, %xmm3, %xmm4  # the two special cases
```

The kernels only exist if the build asks for SSE4.1. The kernel image always
got the flag from the Makefile; the app crates now get it from their own
`.cargo/config.toml`, so a Wyse `windowserver.app` as shipped has the kernels
inlined and 92 `pmulld` (against 0 before). See the shipping note.

## Part 2: what was changed

Two loops with the largest share of frame time that did not vectorise and did
not use all cores: the blending row loops in `bramble-draw`, and the shadow ring
in the window server.

Editing (files touched):

- `sdk/crates/bramble-draw/src/lib.rs` - three row kernels and the three
  surface operations that call them.
- `system/windowserver/src/desktop/mod.rs` - `Shadow::draw` only.
- `tools/drawbench-host/` (new) and this document.

### 1. Row kernels in bramble-draw

`blend_row`, `blend_fill_row` and `blend_cover` (lib.rs:828, 835, 843) are the
public entry points; `mod sse` (lib.rs:560) holds the SSE4.1 bodies and
`mod sse` again (lib.rs:793) the scalar definition, selected by
`#[cfg(all(target_arch = "x86_64", target_feature = "sse4.1"))]`, so the Pi
builds and the host tests get the loop that is already there and only a Wyse
build gets intrinsics. `Surface::blend_fill`, `Surface::blit_part` and
`Surface::mask` now slice out a row and call one of the three, which is the same
work the old inner loops did.

The kernels are four pixels at a time, on the two 16-bit channel pairs
`blend` already uses, and they are bit-identical to the scalar loop, not
approximately equal to it:

- One `_mm_mullo_epi32` per pair, with a multiplier that is one byte value per
  lane, which is what lets the scalar version multiply both channels of a pair
  by `255 - a` in a single `u32` multiply: a lane is at most 255x254 = 0xFD22,
  +0x0080 makes it 0xFDA2, its own rounding term at most 0xFD more makes it
  0xFE7F, and a lane that cannot reach 0x10000 cannot carry into its neighbour.
- The rounding is the scalar line verbatim: `t + 0x00800080`, then
  `t + ((t >> 8) & RB)`, then `>> 8` and mask for blue/red, mask with `AG` for
  green/alpha. A lane is at most 0xFF7F at that point so the add cannot carry
  out of it.
- The alpha is read out of the source (`psrld $24`) and 255 minus it used
  directly; the `src + (rb | ag)` of the scalar is one `paddd`.
- Groups whose four source alphas are all 255 store the source and never read
  the destination, and groups that are all 0 do nothing at all: the two early
  returns of `blend`, kept as `pcmpeqd` plus a `pmovmskb` test, which is what
  makes a window body and a rounded corner's margin cheap.
- Where a source is not premultiplied the arithmetic and the early returns
  disagree, and both the opaque and the clear group are forced back to the
  scalar answer with `pblendvb` (`blendvps` above), so the kernel agrees with
  the loop it replaces for every 32-bit input under release semantics.
- `blend_cover` (the mask loop) widens eight pixels per iteration, because
  coverage is one byte per pixel, and skips an all-clear group before touching
  the destination, which is the common case inside a line of text.

Tests (`tools/drawbench-host/src/lib.rs`, `cargo test`, 9 of them, the last two
added in Part 3):

- `every_channel_and_alpha_matches` - all 2^24 combinations of destination
  channel, source channel and alpha, in both byte pairs, with the source kept
  inside the premultiplied contract a `Surface` holds.
- `blend_row_matches_the_scalar_loop` - rows of 1, 2, 3, 4, 5, 7, 8, 9, 15, 16,
  17, 31, 32, 33, 64, 100, 256, 1024 and 1920 pixels, so every tail length and
  every misalignment of the four-wide group.
- `fill_row_matches_the_scalar_loop_over_every_destination` - 1024 random
  destinations against 12 alphas and 5 colours each.
- `cover_row_matches_the_scalar_loop` - text-like coverage ramps plus all-solid,
  all-clear, all-1 and all-128 rows, at 11 lengths, over four colours including
  one that is itself translucent (the case where the mask colour's own alpha has
  to be scaled by the coverage too, which is what the first version of the
  kernel got wrong).
- `surface_operations_draw_what_they_drew`, `bands_at_odd_offsets_match` - the
  kernels through `Surface::blit`, `blend_fill`, `mask`, at offsets 0, 1, 2, 3,
  5, 7, 641.
- `shadow_strips_match_the_pixel_loop` - see 2.

`blend` itself wraps in its last line if a source is brighter than its alpha
(a non-premultiplied pixel), which a debug build turns into an overflow panic
and a release build into a wrapped sum. The kernels wrap identically. The tests
stay inside the contract, because outside it the expected value is not a colour.

### 2. `Shadow::draw` as strips

The ring of a window shadow is about 0.17 Mpixel of a 1080p frame for a 1280x720
window with the default r12 two-layer shadow, and it was drawn one pixel at a
time, with a `map` closure per pixel and a mask byte load per pixel.

The mask is the border of the frame, held at column `half - 1` through the
middle, so any row of the ring is at most three rectangles: the left margin of
the mask, a run of one repeated coverage, the right margin. `Shadow::draw` now
issues, per row, up to two `Surface::mask` strips (which run the vector coverage
kernel) and one `Surface::blend_fill` for the flat middle, clipped exactly as
before and with the same skip of the window interior. Same pixels, same values,
three vectorised calls instead of N scalar ones.

Before and after, in the same run under the same build:

| | x86_64 goldmont-plus | aarch64 |
|---|---|---|
| shadow ring, old loop | 0.878 ns/px | 0.718 |
| shadow ring, strips + coverage kernel | 0.245 | 0.208 |
| | 3.6x | 3.5x |

and for the surface operations, the same build with the kernels against the
same build with SSE4.1 switched off:

| | SSE4.1 off | kernels | ratio |
|---|---|---|---|
| `blit` window 1280x720 | 0.745 | 0.204 | 3.6x |
| `blend_fill` veil 160, full screen | 0.551 | 0.241 | 2.3x |
| `mask` text | 0.787 | 0.586 | 1.3x |
| `Corners::blit`, translucent | 0.720 | 0.383 | 1.9x |
| frame compose, 4 bands | 0.174 (362 us) | 0.131 (272 us) | 1.3x |
| `copy_from`, `fill`, flush | unchanged | unchanged | 1.0x |

## Shipping note: the flag now reaches the apps

The kernels are compiled in only when `target_feature = "sse4.1"` holds at the
site that uses them. The kernel always had it (`make BOARD=wyse` passes
`-C target-cpu=goldmont-plus`); the apps now get it too: every workspace
`.cargo/config.toml` with a `[target.x86_64-unknown-linux-musl]` block (14 of
them: the three system daemons, the nine SDK apps, launchd's tools, the SDK
decoder and `scripts/wstest`) carries `-C target-cpu=goldmont-plus` in its
rustflags, and `bramble-app build` removes the environment's `RUSTFLAGS` and
lets that config apply. The Wyse is Gemini Lake; QEMU tests run `-cpu max`.
Verified through the shipping path:

```
make BOARD=wyse system-apps
objdump -d system/windowserver/target/x86_64-unknown-linux-musl/release/windowserver | grep -c pmulld   # 92
python3 - <<'EOF'   # the packed .app, whose segments are the same bytes
# count(b"\x66\x0f\x38\x40") -> 51 pmulld, 10 pmullw, 6 pshufb encodings
EOF
```

A packed app shows the encodings rather than a disassembly because the container
keeps load segments without section headers, so `objdump -d` has nothing to walk;
the byte patterns are the same instructions. No runtime CPUID dispatch: the
kernel target spec (`targets/x86_64-bramble.json`) fixes SSE4.2 and forbids AVX,
the apps compile for the same one board, so a compile-time gate is the honest
one. If a second x86 board ever appears, the row kernels, the frost kernel and
the flush swap are the three places to add a feature check.

## What the BLT engine can take

`src/igd/blt.rs` writes three BLT commands, and they map onto exactly the loops
that are already at memory speed:

- `XY_COLOR_BLT` (0x50) - `Surface::fill`, and the flat middle of a shadow once
  the coverage is known.
- `XY_FAST_COPY_BLT` (0x42) - `copy_from`, the wallpaper, and the kernel's
  flush, which is 26% and 30% of the modelled frame respectively.
- `XY_SRC_COPY_BLT` (0x53) - scrolls and window moves, the selection-rect
  self-copy path.

What stays on the CPU: everything with a source alpha - `blit`, `blend_fill`,
`mask` - because the BLT engine does raster ops and colour key, not per-pixel
source-alpha blending, and everything with a filter - the frost blur, the Dock
magnification, rounded corner coverage. Blending is the majority of a composited
frame, so the BLT removes the copies around it, not the compositing. A
`DXE`/render-engine path for blending is a much larger piece of work and the
3D engine (docs/gl.md) is where that would come from.

Two flush details worth taking regardless: the RB swap costs about 9% of the
flush (0.130 against 0.119), so the Wyse scanout should be programmed as BGRA
rather than swapped by hand; and the flush runs on the core that happens to
handle the display call, which is core 0 today, for a whole-screen copy of
2 Mpixel - 246 us here, 129 us on the aarch64 reference. It should be banded
like `draw_base`, or replaced by compositing into the front buffer and a BLT
copy, either of which takes core 0 out of the frame path. Both were taken in
the next round of work - see Part 3.

## Part 3: the frost kernel, the banded flush, and the loader's mode

Editing (files touched this round): the 14 app `[target.x86_64-unknown-linux-musl]`
config blocks (Part A, see the shipping note), `system/windowserver/src/desktop/veil.rs`,
`src/winserver/display.rs`, `uefi/src/main.rs` (fn `screen`), `tools/drawbench-host/`,
and this document.

### 1. Frost, vectorised and on four cores

`veil::blur` is now `blur_on(s, r, passes, threads)`: the x pass is banded by
rows and the y pass by columns over `pool::online()`, and both the scalar
band split and the vector kernel are bit-exact against the serial scalar
chain (`blur_oracle`). The vector kernel (`mod frost` in veil.rs) transposes
the `[[u32; 3]]` buffer into three u16 channel planes, sums the nine clamped
taps per pass with `paddw` - a channel never exceeds 0xFFF (what `shrink`
emits, checked as a fold during the transpose) so a tap sum never exceeds
36855 and cannot carry between lanes - divides by `2r+1` with a `pmulhuw`
magic plus a one-step correction (exact over the whole range; the correction
is `pcmpgtw` on the multiply-back), and runs the edge columns through the
scalar oracle. Anything it cannot prove (r > 4, foreign values, a box narrower
than the window) it refuses. The two plane buffers are cached in a static
between frosted frames, because faulting in 3 MB of zeroed pages sixty times
a second would be most of the animation. The transposes are scalar, one
reason the kernel is 2x rather than 4x on one core; cornering them is open
work.

| frost blur, quarter-res 480x270, three passes | ns/px | us |
|---|---|---|
| scalar one core (old code) | 21.0 / 21.8 | 2725 |
| SSE4.1 kernel, one core | 11.1 | 1441 |
| scalar, four threads | 9.44 | 1223 |
| SSE4.1 kernel, four threads (host) | 7.34 | 952 |

The four-thread row is pessimised by the host bench, which spawns OS threads
per call (~40 us a scope under Rosetta, and the blur issues fifteen of them);
the server's pool is resident and hands a job over in single-digit
microseconds. On the machine the kernel is 1.9x at one core and the band
split multiplies that, so the on-device expectation is the doc's 4-8x from
2.8 ms to roughly 400-700 us, and aarch64 (scalar bands) went from 12.24 to
5.17 ns/px on four threads - the Pi also gains, with the same bit-exactness.
Tests: `frost_blur_matches_the_scalar_chain` (12 shapes including the refuse
cases, tails of eight, r 1..4, threads 1/2/4/7, three configurations: x86 with
kernels, x86 with SSE4.1 switched off, aarch64 host).

### 2. The flush: already banded, now no-swap by choice and cheap by force

`copy_rects` - the path every display flush takes - was already split with
`bands` + `smp::parallel` over `smp::online()`: the doc's "core 0 today" was
the measured single band, not the syscall. What was core-0-only and serial is
`blit()` (the splash and whole-screen path), and it now runs the same band
split; it stays serial while the application cores are not up, because
`smp::parallel` degrades to the calling core at `online() <= 1`. No wait was
added anywhere: the band join is the existing `smp::parallel` barrier the
compositor already uses.

The RB swap: the loader keeps a 32-bit current mode instead of switching, so
real panels boot native and unchanged, and when it must pick a mode it takes
the largest RGBX/BGRX one up to 1920x1200, preferring RGBX on equal size -
that is byte order B,G,R in memory, which is what the server surfaces already
are, so the kernel's `swap_rb` stays false and the swap never runs. Where the
firmware only offers the other order (QEMU reports 1280x800 BGRX), the swap
now goes four pixels through one `pshufb` instead of four scalar multiplies:

| flush, full screen, x86 kernels build | ns/px | us |
|---|---|---|
| copy, one core | 0.066 | 138 |
| swap, one core, old scalar loop (previous run) | 0.130 | 246 |
| swap, one core, `pshufb` | 0.068 | 140 |
| swap or copy, four bands | 0.105-0.123 | 217-255 |

The swap is now indistinguishable from the copy (0.068 against 0.066; it used
to cost 9% more than a copy on top of 30% of the frame). The four-band flush
not scaling on the host is bandwidth, not code: one core already saturates
the write path here, and the same rows at four bands on the aarch64 host cost
0.058 against 0.046 for one - on four Goldmonts with a single channel of DDR4
the expectation is flat too, and the win is that the core doing the flush is
no longer fixed. Tests: `flush_swap_row_matches_the_scalar_loop` (every length
0-97 at four byte offsets, vector against the scalar expression, bit-exact).

### 3. Loader screen mode

`screen` (uefi/src/main.rs) now reads the GOP current mode and returns it
untouched when its format is already RGBX or BGRX - on real hardware that is
the panel's native timing from EDID, and a SetMode there is pure flicker -
and only otherwise enumerates: largest RGBX/BGRX fitting 1920x1200, falling
back to the smallest. QEMU before: 2048x2048 (the largest mode, 1.6x the
pixels of a 1080p frame for no reason); QEMU now, and its boot-test line:

```
bramble-uefi: kernel 0x1000000-0x1240000, firmware 2547712 bytes, screen 1280x800 BGRX stride 1280, ACPI RSDP 0x7FB7E014, boot partition GPT #1
```

(The stage-1 boot checks past the loader line are the shared kernel's stage
work, in progress by others in this same tree.)

### Rates, this round, one 1280x720 window over a wallpaper

x86 (Rosetta, kernels build): frame compose 1t/2t/4t 0.295/0.166/0.113; blit
window 0.186; mask text 0.486; blend_fill veil 0.204; shadow band 0.209;
modelled one-core frame total 654 us, of which flush 21%, blit 26%, wallpaper
29%, text 15%. Against the same build with SSE4.1 off: compose 4t 0.113
against 0.156 (27.5% faster), frame total 654 against 1128 us (the whole gap
is the vector kernels plus the cheap flush). aarch64 host: compose 1t/4t
0.269/0.093, blur 12.2 unchanged (the oracle), flush 0.046/0.050.

## Next, in order

1. **`veil::grow_rows` and `scaled_into`** (frost grow-back and Dock
   magnification): 2.98 ns/px at one thread, a bilinear of four taps, scalar,
   and `scaled_into` runs one pixel at a time on one core during every window
   animation and Dock hover. Same shape of fix as the row kernels, and the
   frost planar transposes are the same trick for `grow`'s four taps.
2. **The promoted planes.** Check that the promoted-plane path
   (`draw_base_plane`) actually avoids the copy for a full-screen opaque
   window, and fold the flush into the front-buffer swap or the BLT engine.
   The band-over-cores and BGRA parts are done (Part 3).
3. **Frost polish.** The frost kernel's plane transposes are still scalar, and
   the y pass splits columns into bands per thread; a transposed-plane
   residency between passes would trade the y transpose for strided stores.

Then the smaller ones: `Shadow::new`/`Mask::shadow` are scalar but cached per
window size, and `Mask::blur` is scalar and runs during shadow regeneration only.
