# Preview and PDFs

Preview (`sdk/apps/preview`) draws PDF pages with hayro, a pure-Rust PDF renderer, and its vello_cpu rasteriser.

| Part | State | Code |
|---|---|---|
| Pages drawn on background threads, so the window never waits for a page | done; tested on QEMU raspi3b | `src/pages.rs` |
| One font, glyph and object cache per document instead of one per page | done | `work` in `src/pages.rs` |
| Pages drawn at the size shown (fit to the window, times the display scale), sharper only when zoomed in | done | `ask` in `src/main.rs` |
| The next and previous pages drawn ahead; recent pages kept, up to 40 MiB | done | `Store` in `src/pages.rs` |
| Zoom past about 4 megapixels keeps the fitted page, scaled up, and draws only the visible part sharp | done; tested on QEMU raspi3b | `ask` in `src/main.rs` |
| Rasterising spread over the other cores (vello_cpu's `multithreading`) | done; tested on QEMU raspi3b | `helpers` in `src/pages.rs` |
| On the Pi 3B, 4 and 5 | untested on hardware | |

## How it works

The window opens as soon as the file is read and its page tree is parsed. Until a page is drawn, Preview shows it as a white page, or as its sidebar thumbnail scaled up. Page keys, rotate, zoom, the sidebar and the inspector work the whole time.

Each window keeps a list of the pages it wants, in order: the page on screen, the visible part of it when zoomed in far, the next page, the previous page, then sidebar thumbnails. Two worker threads take from the list. A worker takes the page on screen at once; anything else waits until no other page is being drawn, so drawing ahead never slows the page you are looking at. If you flip past a slow page, the second worker draws the page you stopped on while the first finishes. A page nobody wants any more is dropped from the list. If it is already being drawn, hayro cannot stop part-way through reading the page, but the rasterising step is skipped. After a zoom or a window resize, Preview waits 200 ms for the size to settle and shows the page it has, scaled, until the sharp one is ready. Up to about 4 megapixels the whole page is drawn at the zoomed size. Past that, the page stays drawn at its fitted size and only the visible part, with a quarter of the window around it, is drawn sharp; panning past that edge draws a new part. A worker that has nothing to do frees its rasteriser buffers.

Each worker keeps one hayro `RenderCache` for the document, so fonts, glyphs and colour spaces are read once, not on every page. A fresh cache is made after 32 pages, and after a page that crashed hayro. A crash in hayro is caught and shown as "page N: the page could not be drawn", as before. One case is not: a crash inside vello_cpu's rasteriser threads (rayon) ends Preview, because rayon aborts on a panic in its own threads. Reading the PDF and building the page, where bad files have crashed hayro before, still run on the worker thread and are caught. A page that cannot be drawn is tried once: turning to it shows its error over a white page, and the other pages carry on. Before, Preview stayed on the previous page and showed the error.

The release build uses `opt-level = 3`, fat LTO and one codegen unit. hayro already uses NEON through fearless_simd and zune-jpeg on aarch64, which the Cortex-A53 has; there is no newer hayro than 0.10. vello_cpu's `multithreading` feature adds rayon, crossbeam, thread_local, either and ordered-channel, all MIT OR Apache-2.0. Pages with less than 256x256 pixels, such as thumbnails, are rasterised on one thread.

## Measured

Time to draw one page, per page after the first, in ms. "Before" is Preview 0.32.0: the page drawn on the UI thread at twice its size in points (about 1.9 megapixels for A4), with a fresh hayro cache every page. "After" is the page drawn at the size shown in an 802x600 window (380x492, about 0.19 megapixels), with one cache per document and the rasteriser on three threads. The QEMU figures come from one boot of QEMU raspi3b (four emulated Cortex-A53 cores, on an M-series Mac), so the ratio matters more than the figure. The sample files are a 12-page text document with embedded Times fonts, a 6-page scan with a 2550x3300 JPEG on every page, and a 6-page drawing with 12,000 filled and stroked curves and a grid on every page.

| File | Host before | Host after | QEMU before | QEMU after | QEMU first open, before / after |
|---|---|---|---|---|---|
| text | 3.4 to 4.2 | 1.5 | 134 | 66 | 194 / 164 |
| image | 21 to 25 | 17 | 406 | 335 | 478 / 342 |
| vector | 84 to 105 | 32 | 3595 | 905 | 4976 / 979 |

In the app itself (`make test-preview`, QEMU raspi3b), the window shows page 1 of a light PDF in 210 to 270 ms from start, and the next page is ready before Next is pressed (drawn ahead in 30 to 50 ms), so it shows at once. A page with 50,000 curves takes about 5 s under QEMU; the window keeps taking keys while it is drawn, and turning away from it shows the other page in under 1 s.

The gains, largest first: drawing at the size shown instead of at twice the page size; drawing ahead, so a page is usually ready when you turn to it; the rasteriser on three cores, which counts on vector pages; one hayro cache per document, which counts on text pages because fonts are read once; and `opt-level = 3` with fat LTO, worth about 5 to 10%. JPEG decoding is the floor for scanned pages and stays on one core. dlmalloc in place of musl's allocator gave about 20% on text pages under QEMU and nothing elsewhere, so it is not used.

Memory, as VmRSS: 15 to 17 MB with light pages open, against 12 to 14 MB before. While two workers draw heavy pages at once it rose to 72 MB, and fell back to about 30 MB once they were done. Kept pages are capped at 40 MiB, and one full page at about 4.2 megapixels (17 MB).

## Debug lines

Preview prints these to its terminal (or the system log when started from the desktop):

```
preview: page 1 of 6
preview: page 1 drawn in 104 ms at 380x492, 14752 kB in use
preview: opened pages.pdf (6 pages) and showed page 1 in 243 ms
preview: page 2 drawn in 34 ms at 380x492 ahead, 16252 kB in use
preview: page 2 of 6 (ready)
preview: page 6 detail drawn in 2802 ms at 978x792, 32440 kB in use
```

"(ready)" means the page was drawn ahead and showed at once. "ahead" means a page drawn before you turned to it. A page that fails prints `preview: page N could not be drawn: reason`.

## Tests

`make test-preview` boots the desktop on QEMU raspi3b with the GPU simulation, opens a six-page PDF whose last page has 50,000 curves, and checks with screenshots that page 1 shows, that Next shows page 2 at once because it was drawn ahead, that a key turns to page 5 while page 6 is still being drawn and page 5 shows before page 6 is done, that page 6 then shows at once, that zooming in draws the visible part sharper (a large word on page 6 must show at 296%), that turning the zoomed page keeps the sharp part in place, and that page 4, whose page box is too large to draw, is tried once and shows its error. It prints the times from the debug lines.

## On hardware

1. Copy a few PDFs to the card, for example a text document, a scanned one and a drawing or map.
2. Open Terminal and run `/Applications/preview.app ~/Documents/name.pdf`.
3. Expect `preview: page 1 of N` at once, and the window with a white page, then `preview: page 1 drawn in ... ms` and the page.
4. Wait for `preview: page 2 drawn in ... ms ... ahead`, press the Right arrow, and expect `preview: page 2 of N (ready)` and the page at once.
5. Hold the Right arrow: the page number in the title and the sidebar should keep up, with white pages until each is drawn.
6. Press Cmd+= five times: the page grows at once and sharpens a moment later (`detail drawn` past about 4 megapixels).
7. Watch the `kB in use` figures; they should stay under about 100 MB.
