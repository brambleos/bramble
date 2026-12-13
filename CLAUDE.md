# Bramble

Performance comes first, at all cost. Speed and low CPU use come before visuals, features and convenience.

- Measure every change on the Pi 5: core 0 load and time in `/proc/bramble/speed`, frame times, and freezes. A change that adds core 0 work or stalls the desktop is not done.
- Never add a kernel path that waits synchronously on core 0: no polled waits for the network, the card or a device while other threads could run. Block only the calling thread.
- Prefer moving work off core 0: calls answered on the calling core, DMA with interrupts, the page cache, batching, and no per-frame or per-event work that can be cached.
- Choose the faster design even when it is harder. Name the cost in CPU time or latency when proposing anything.
- Feature work waits while core 0 is the bottleneck.

Plans and measurements: docs/performance.md, docs/smp-kernel.md.
