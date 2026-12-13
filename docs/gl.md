# OpenGL

Apps draw with OpenGL through Mesa 26.3.1 (MIT), behind an EGL platform for Bramble windows. On a Pi 3B, Mesa's vc4 driver draws on the VideoCore IV GPU through a kernel driver that checks every job before the GPU sees it. On a Pi 4 or Pi 5, Mesa's v3d driver draws on the V3D 4.2 or 7.1 GPU through a kernel driver whose GPU MMU confines every job; this has not run on either board yet. Everywhere else (QEMU and the virt board), and whenever a GPU does not start, a software rasterizer draws on the CPU: llvmpipe, which compiles shaders to AArch64 code with LLVM and shares each frame out over the cores, in apps built with the SDK on the host, and softpipe, which interprets shaders on one core, in apps built with gcc on Bramble or when an app asks for it. The choice is made when an app opens its EGL display. Vulkan comes from Mesa's lavapipe, which draws with llvmpipe.

| What | State | Code |
|---|---|---|
| EGL 1.4: window surfaces, pbuffers, surfaceless and no-config contexts | done; tested under QEMU virt and raspi3b | `sdk/ports/mesa/egl_bramble.c` |
| OpenGL ES 2.0, 3.0 and 3.1 (GLSL ES 3.10) on llvmpipe and softpipe; ES 2.0 on vc4 | done | `libEGL.a` + `libGLESv2.a` |
| Desktop OpenGL 4.6 compatibility profile on llvmpipe, 3.3 on softpipe, 2.1 on vc4 | done | `libEGL.a` + `libGL.a` |
| Pi 3B GPU (VideoCore IV V3D 2.1): kernel driver, validator, `/dev/dri/card0`, Mesa vc4 | done; tested in QEMU against a simulated V3D, untested on hardware | `src/v3d`, `sdk/ports/mesa` |
| Pi 4 and Pi 5 GPUs (V3D 4.2 and 7.1): kernel driver with GPU MMU, `v3d_drm.h` ioctls, sync objects, Mesa v3d | written; tested on the Mac against a register model and in QEMU (which has no V3D, so the driver reports no GPU); never run on a Pi 4 or Pi 5 | `src/v3d/v45`, `sdk/ports/mesa` |
| OpenGL ES 1.x | not built | |
| llvmpipe on LLVM 22.1.8, multi-threaded | done; the default software driver in apps built on the host | `sdk/ports/llvm`, `sdk/ports/mesa/llvm.sh` |
| Vulkan 1.4 (lavapipe), with headless and Bramble window surfaces | done; tested under QEMU virt and raspi3b | `libvulkan.a`, `vulkan/vulkan_bramble.h` |

## Using it

`make gl` (after `make devtools` for the C++ headers, and `make libs` and `make llvm`, which it runs first) builds the port into `build/libs/pkg/mesa.pkg` and `build/libs/root`, so `make gl sysroot` puts it in the sysroot. The package has `libEGL.a` (EGL, Mesa, the GLSL and NIR compilers, softpipe, vc4 and v3d), `libGLESv2.a` and `libGL.a` (the public `gl*` entry points only), the Khronos `EGL`, `GLES2`, `GLES3`, `GL` and `KHR` headers, `EGL/eglbramble.h`, and `egl.pc`, `glesv2.pc` and `gl.pc`.

`build/libs/root`, and so the sysroot, gets a second build of the same Mesa on top: its `libEGL.a` also has llvmpipe and the LLVM libraries it uses, and it adds `libvulkan.a`, the `vulkan` and `vk_video` headers with `vulkan/vulkan_bramble.h`, and `vulkan.pc`. That build is only for the host: its archives come to about 420 MB, more than a package may hold (256 MiB), so `mesa.pkg` keeps softpipe alone and gcc on Bramble builds softpipe programs. Every program is linked statically, so the driver is chosen when it is built; a program from the host build has vc4, v3d, llvmpipe and softpipe, and one from `mesa.pkg` has vc4, v3d and softpipe.

An app opens its window, fills in a `struct bramble_egl_window` and passes its address as the native window:

```c
#include <EGL/egl.h>
#include <EGL/eglbramble.h>
#include <GLES2/gl2.h>

struct bramble_egl_window win = {bw_open("Gears", 640, 480), 640, 480};
EGLDisplay dpy = eglGetDisplay(EGL_DEFAULT_DISPLAY);
eglInitialize(dpy, NULL, NULL);
EGLSurface surf = eglCreateWindowSurface(dpy, cfg, (EGLNativeWindowType)&win, NULL);
```

`eglSwapBuffers` flushes the driver and hands the back buffer to the window with the present system call (1026), so the window surface gets the frame and the compositor shows it. On the GPU the back buffer is a linear RGBA buffer the app has mapped, so presenting waits for the GPU to finish the frame and then makes the one copy into the window. The app keeps `win.width` and `win.height` up to date from `BW_RESIZE` events; the surface takes the new size after the next swap. `eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA, ...)` or `EGL_PLATFORM_DEVICE_EXT` give a display for offscreen work with pbuffers or with no surface at all (`EGL_KHR_surfaceless_context`, `EGL_KHR_no_config_context`). The default display is the Bramble platform. Swap intervals are accepted and ignored: there is no vsync.

The default display and the surfaceless platform use the GPU when `/dev/dri/card0` opens; when it does not, llvmpipe, or softpipe in a program without llvmpipe or if llvmpipe cannot start. `BRAMBLE_GL_DRIVER` or Mesa's own `GALLIUM_DRIVER` set to `softpipe` forces softpipe, and set to `llvmpipe` skips the GPU; `BRAMBLE_GL_DRIVER` wins when both are set. Mesa's `LIBGL_ALWAYS_SOFTWARE=1` also skips the GPU, for example for an app that needs OpenGL ES 3 or desktop GL 3, which vc4 does not offer. The driver is picked by the name the device gives (DRM VERSION): `v3d` gets Mesa's v3d driver, anything else that opens (the Pi 3B's device) vc4. `EGL_PLATFORM_DEVICE_EXT` displays always use llvmpipe or softpipe. `LP_NUM_THREADS=N` sets how many threads llvmpipe draws with (by default one for each core the system reports online, 3 under QEMU virt; 0 draws on the app's own thread). `glGetString(GL_RENDERER)` names the driver: `VC4 V3D 2.1`, `V3D 4.2...` or `V3D 7.1...`, `llvmpipe (LLVM 22.1.8, 128 bits)` or `softpipe`. `cat /proc/bramble/gpu3d` shows which one Bramble has and, for the GPU, how much of its buffer memory is free, how many jobs were submitted, finished and rejected, and how many times the GPU was reset. `gpu3d=off` in `cmdline.txt` turns the GPU off on every Pi (see the Pi 4 and Pi 5 section).

A window surface renders straight into the window's shared surface (see `docs/desktop-out-of-kernel.md`): its two buffers are llvmpipe or softpipe display targets, imported with `resource_from_handle` (`WINSYS_HANDLE_TYPE_SHMID`), and `eglSwapBuffers` flushes the driver, waits for llvmpipe's threads to finish the frame, and hands the back buffer to the desktop with `WIN_SWAP` (1048), then draws the next frame into the other buffer. Nothing copies the frame. llvmpipe reads and writes whole blocks of four rows, so on llvmpipe a window whose height is not a multiple of four presents with the copying call until it is resized to one that is. With `EGL_SWAP_BEHAVIOR` set to `EGL_BUFFER_PRESERVED` the frame is copied into the next buffer after the swap, so the back buffer keeps its contents. A kernel without shared surfaces, or a failed swap, falls back to the old present call (1026), which copies; so does drawing to the front buffer. The app keeps `win.width` and `win.height` up to date from `BW_RESIZE` events; the surface takes the new size after the next swap. `eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA, ...)` or `EGL_PLATFORM_DEVICE_EXT` give a display for offscreen work with pbuffers or with no surface at all (`EGL_KHR_surfaceless_context`, `EGL_KHR_no_config_context`). The default display is the Bramble platform. Swap intervals are accepted and ignored: there is no vsync.

Link flags:

| build | flags |
|---|---|
| gcc on Bramble | `-lEGL -lGLESv2 -lstdc++ -lm -pthread` (`-lGL` for desktop GL) |
| the SDK's `$CC` on the host | `-I$S/usr/include -L$S/usr/lib -lEGL -lGLESv2 build/gcc/out/usr/lib64/libstdc++.a build/gcc/out/usr/lib/gcc/aarch64-linux-musl/16.2.0/libgcc.a -lm -pthread` |
| Vulkan, the SDK's `$CC` on the host | `-I$S/usr/include -L$S/usr/lib -lvulkan` and the same `libstdc++.a`, `libgcc.a`, `-lm -pthread` |

Mesa is partly C++, compiled against Bramble's own libstdc++ like the other C++ ports (`cxx.sh`), so a program links `libstdc++` even when it is plain C. On the host the archive is named by path, because zig takes `-lstdc++` to mean its own libc++. Stripped, Gears from the host build is 49 MB, most of it LLVM, and vkcube is 45 MB; an app image may be at most 64 MiB.

`sdk/apps/gears` is the demo: three lit gears turning in a 640x480 window, with the frame rate and frame count drawn in GL in the corner. `make gears` builds `build/gl/apps/gears.app` with `bramble-app port`; `gears --bench W H FRAMES` renders into a pbuffer and prints the frame rate instead, and `gears --compare W H [PREFIX]` renders one frame with the default driver and one with softpipe, prints how many pixels differ by more than 8 in any channel, writes both frames as `PREFIX-gpu.ppm` and `PREFIX-softpipe.ppm` when given a prefix, and fails if more than 1% of the pixels differ.

### Presenting from another driver

`egl_bramble.c` keeps the window side in two functions, so a hardware driver can present without knowing the system calls:

- `bramble_shm_back(surface, width, height, &stride)` returns the buffer to draw the next frame into, opening or resizing the shared surface as needed, with its row stride in bytes. It returns NULL when the window has no shared surface, and the driver then presents with the copying call.
- `bramble_shm_present(surface)` hands that buffer to the desktop and makes the other one the next back buffer. It returns false after falling back to a copy.

softpipe wraps both buffers as textures once per size (`bramble_shared_texture`) and swaps which one is the back attachment. A GPU driver can do the same with its own buffers if its memory model allows, or render to its own buffer and copy or detile into `bramble_shm_back` before calling `bramble_shm_present`. The mappings are reference-counted (`struct bramble_map`), so a texture still bound in a context keeps its buffer mapped after a resize. The same calls are in `sdk/include/bramble.h` for C apps that draw without GL: `bw_surface_open`, `bw_surface_pixels`, `bw_surface_present` and `bw_surface_close`.

## Vulkan

lavapipe is linked straight into the app: `libvulkan.a` exports the Vulkan 1.4 core entry points and those of `VK_KHR_surface`, `VK_KHR_swapchain` and `VK_EXT_headless_surface`, each a jump into lavapipe's own dispatch tables, so there is no loader, no ICD manifest and no `dlopen`. `vkGetInstanceProcAddr` gives the rest, and `vk_icdGetInstanceProcAddr` is there too for programs that load Vulkan themselves (vkcube does). The one device is the CPU, `llvmpipe (LLVM 22.1.8, 128 bits)`, with graphics, compute and transfer on one queue. `libvulkan.a` and `libEGL.a` come from two Mesa builds whose llvmpipe structures differ (the GL one has vc4, v3d and the libdrm stand-in), so a program uses one or the other: one that links both links without complaint but may mix the two.

A window surface is a headless surface with a Bramble structure chained to it, which `vulkan/vulkan_bramble.h` wraps:

```c
#include <vulkan/vulkan.h>
#include <vulkan/vulkan_bramble.h>

struct bramble_vk_window win = {bw_open("Cube", 500, 500), 500, 500};
VkSurfaceKHR surface;
bramble_vk_create_surface(instance, &win, NULL, &surface);
```

Enable `VK_KHR_surface` and `VK_EXT_headless_surface` on the instance and `VK_KHR_swapchain` on the device. The surface's current extent is the window's size, its format `VK_FORMAT_B8G8R8A8_UNORM` or `_SRGB`, and it wants at least two images, and FIFO and mailbox both present at once, since there is no vsync. `vkQueuePresentKHR` hands the image to the window with the copying present call (1026); the swapchain does not use shared surfaces yet. As with EGL, the app keeps `win.width` and `win.height` up to date from `BW_RESIZE`; once they differ from the swapchain, present returns `VK_SUBOPTIMAL_KHR` and the app makes a new swapchain. If the window is gone or is not the app's, present returns `VK_ERROR_SURFACE_LOST_KHR`. A headless surface without the Bramble structure works as Mesa made it, for drawing with no window.

`make vkcube` builds `build/vk/apps/vkcube.app`, the spinning textured cube from Khronos' Vulkan-Tools (Apache-2.0), with a Bramble window system added by `sdk/ports/vkcube/bramble.patch`. Its shaders are SPIR-V built into the program, and it takes vkcube's usual options (`--c N` to stop after N frames, `--present_mode`, `--width`, `--height`). Shaders for other programs are compiled on the host with `build/libs/glslang-host/bin/glslangValidator -V`, which `make gl` builds.

Why static rather than the Khronos loader and an ICD: the loader finds drivers by reading JSON manifests and calling `dlopen`, which would mean building lavapipe and all of LLVM as a position-independent shared library against Bramble's libstdc++, and shipping and finding the manifest, for a system with one Vulkan driver. Linking lavapipe in has none of those parts, matches how GL is built, and makes each app carry what it needs. A loader can come later, with the Wayland work, if apps need layers or a second driver.

## How the port is built

Mesa is configured with meson for `-Dgallium-drivers=softpipe,vc4,v3d -Degl=disabled -Dglx=disabled -Dplatforms=` and no LLVM, zlib, zstd, expat or shader cache, so nothing needs X11, Wayland or `dlopen`, and only its static internal libraries are built. vc4 needs libdrm, so `sdk/ports/mesa/drm` is a small stand-in built beside Mesa and never installed: Mesa's own `drm.h` and `drm_mode.h`, and a `drmIoctl` that is a plain `ioctl` on the device file, retried on EINTR and EAGAIN. Mesa's own EGL wants libdrm for devices, so the port compiles Mesa's EGL core itself without it, with `egl_bramble.c` as its driver: configs (BGRA8888 and BGRX8888, with no depth buffer, Z16, Z24 or Z24S8, each only where the driver can render it), contexts made with gallium's frontend API (`st_api_create_context`), a v3d screen made with `v3d_screen_create` (with the driver's default driconf options) or a vc4 one made with `vc4_screen_create` on `/dev/dri/card0`, or else a softpipe one, drawables that allocate their colour and depth textures from it, and a software winsys whose display call is the window present. The public GL entry points are generated with Mesa's own scripts. All of Mesa's archives are merged into `libEGL.a`.

`bramble.patch` is the only change to Mesa's source. It adds a Bramble platform to EGL's platform list (EGL refuses window surfaces on the surfaceless and device platforms), and makes softpipe create its texture caches when a texture is first bound instead of all at once: softpipe makes one 256 KB cache for each of 128 sampler slots in each of 6 shader stages, 192 MB that Linux never touches but Bramble backs with memory at once, which is more than a process may have.

The host needs GNU bison 3 (macOS has 2.3) and Python's mako, PyYAML and packaging; `hosttools/bison.sh` and `hosttools/mako.sh` fetch them, pinned by SHA-256, into the work folder.

### llvmpipe, LLVM and lavapipe

`make llvm` (`sdk/ports/llvm`) cross-builds LLVM 22.1.8 (Apache-2.0 with LLVM Exceptions) as static libraries for aarch64-linux-musl, in a pinned Alpine container with Bramble's own gcc 16.2, as the gcc port does: only the AArch64 target, no tools, tests, zlib, zstd or libxml2, and only the libraries behind the components Mesa asks for (`bitwriter engine mcdisassembler core executionengine scalaropts transformutils instcombine native mcjit coroutines lto`). It is built for size (`MinSizeRel`), since every app carries the parts it uses: that makes LLVM's code 30 to 45% smaller than a `Release` build, and the build took 466 s on a Mac with Docker (the `Release` build took 883 s). It gives 69 archives of 170 MB (much of it symbol tables) and 39 MB of headers, in `build/libs/llvm`. LLVM's own `llvm-config` is an aarch64 program, so `llvm-config` in the port stands in for it on the host and answers from what the real one printed inside the container. `static.patch` is the one change to LLVM, for static programs: MCJIT opens the program itself with `dlopen(NULL)` before it makes an engine, which musl refuses in a static program, so that falls back to `RTLD_DEFAULT`; and as `dlsym` finds nothing there either, the libc routines that compiled code may call (`memcpy`, `memmove`, `memset` and the `fmod`, `pow`, `sin`, `cos`, `exp`, `exp2`, `log`, `log2`, `log10` and `ldexp` families) are looked up in a table. Mesa hands its own helpers to the JIT by address, so nothing else is looked up by name.

`mesa/llvm.sh` runs at the end of the Mesa recipe. It configures a second meson build with the same options as the first plus `llvmpipe` in `-Dgallium-drivers`, `-Dllvm=enabled` and `-Dshared-llvm=disabled`, compiles `egl_bramble.c` again with `HAVE_LLVMPIPE`, and merges the LLVM archives into its `libEGL.a`. A third build has only llvmpipe and `-Dvulkan-drivers=swrast`, without the libdrm stand-in, so Mesa's Vulkan code builds without the DRM device and display paths. llvmpipe uses MCJIT, not ORC. For Vulkan it links lavapipe's frontend with `ld -r` into one object, adds `vulkan_entry.c`, which `vk_bramble_gen.py` generates from the registry, and merges both with Mesa's and LLVM's archives into `libvulkan.a`. lavapipe's built-in compute shaders are GLSL, so `hosttools/glslang.sh` builds glslang 16.7.0's `glslangValidator` for the host first.

`vulkan.patch` is the change to Mesa for Vulkan: libdrm is needed only for DRI and GBM (it was needed for any Vulkan driver), the display WSI is built only when libdrm is found, lavapipe takes `DRM_FORMAT_MOD_LINEAR` from Mesa's bundled `drm_fourcc.h`, the shared `libvulkan_lvp.so` and its ICD manifest are not built, lavapipe offers the surface and swapchain extensions without an X11 or Wayland platform, and the headless WSI learns the Bramble surface (`wsi_common_headless.c`).

The kernel lets a JIT run: memory an app maps itself may be made executable with `mprotect` (never writable and executable at once), the kernel cleans the data cache and invalidates the instruction cache when a page becomes executable, and `SCTLR_EL1.UCI` lets apps clean the caches for code they rewrite (`__builtin___clear_cache`, `dc cvau` and `ic ivau`) from EL0; a cache-maintenance fault is taken as a read, so it never triggers copy-on-write. `cipc` in `make test-apps` checks all four.

## Speed

softpipe interprets shaders on one core; llvmpipe compiles them and draws each frame in tiles on as many threads as there are cores. The gears scene at 640x480, in frames per second:

| where | softpipe | llvmpipe | llvmpipe, `LP_NUM_THREADS=1` |
|---|---|---|---|
| QEMU virt (Cortex-A72, TCG), offscreen | 19.3 | 20.7 | 14.9 |
| QEMU raspi3b (Cortex-A53, TCG), `GPU=sim`, in a window | 9 to 13 | 18 to 21 | not measured |

llvmpipe's first frame takes a few seconds under QEMU while LLVM compiles its shaders, and the GL test takes 10.9 s on llvmpipe against 4.2 s on softpipe for the same reason. The QEMU figures are from a Mac running other QEMU guests at the same time. A real Pi has not been measured, with llvmpipe, softpipe or the GPU. Under `make test-gl-v3d` gears reports about 200 frames per second at 320x240, which only measures Mesa's vc4 driver building command lists: the simulated V3D finishes every job at once and draws nothing.

## Tests

- `make test-gl BOARD=virt` renders known scenes offscreen and compares pixels: clears, depth testing, blending, scissoring, colour interpolation, a 2x2 texture, uniforms and framebuffer objects in OpenGL ES 2, an ES 3 draw with a vertex array object and integer uniforms, a desktop GL `glBegin` quad found with `eglGetProcAddress`, drawing into a texture with no surface and no config, and initialising a display again after `eglTerminate`, including terminating while a context is still current. It runs all of that on llvmpipe and again with `GALLIUM_DRIVER=softpipe`, checking the renderer string each time, then runs `gears --bench` on llvmpipe, on llvmpipe with `LP_NUM_THREADS=1` and on softpipe. It takes under two minutes, most of it booting and LLVM compiling shaders under QEMU.
- `make test-vk BOARD=virt` builds `scripts/vk/vktest.c` against `libvulkan.a`, with its GLSL shaders compiled to SPIR-V on the host, and runs it: the instance and its extensions, the CPU device, a device with `VK_KHR_swapchain` and dynamic rendering, a triangle drawn into a 64x64 image and checked by pixel (a pushed colour, then interpolated vertex colours), a compute dispatch checked value by value, frames through a headless swapchain, and a Bramble window surface (its size and formats, and `VK_ERROR_SURFACE_LOST_KHR` for a window that is not the app's). The test kernel has no window system, so presenting to a real window and `VK_SUBOPTIMAL_KHR` after a resize are checked only when the test runs under the desktop; `make shot-vkcube` covers presenting.
- `make test-gl-native BOARD=virt` (after `make devtools`) builds the same test on Bramble with gcc against `mesa.pkg` (vc4, v3d and softpipe) and `-lEGL -lGLESv2 -lstdc++ -lm -pthread` and runs it. The link alone takes about three minutes under QEMU, longer than the test kernel's 90-second session, so it boots the ordinary QEMU kernel.
- `make shot-gears BOARD=pi3 GPU=sim` boots the desktop, starts Gears from Terminal and saves two screenshots in `build/gl/shots`, checking that the window shows red, green and blue gears. It then quits Gears and checks with `desktop stats` that no window presented by copying, so Gears drew into its shared surface. Gears runs on llvmpipe there.
- `make shot-vkcube BOARD=pi3 GPU=sim` does the same with vkcube and saves `build/vk/shots`, checking for the grey background, the shaded and textured cube faces, and that the cube has turned between the two shots.
- `make test-v3d-host` runs the kernel's validator (`src/v3d/validate.rs`) on the Mac: 27 tests of QPU programs (writes, signals, branches, texturing, clamped direct lookups, threaded shaders), binning lists, shader records, primitives, texture setup and the rendering list the kernel writes, including fuzzers that mutate valid jobs (60,000 rounds), shaders and random binning lists. Every job the validator accepts is checked again: every address in what goes to the GPU must fall inside a buffer the job was given or one the kernel allocated for it.
- `make test-v3d45-host` runs the Pi 4 and Pi 5 driver (`src/v3d/v45/drm.rs` and `hw.rs`) on the Mac, 57 tests. A model of the hub, core, power manager, bridge and state manager registers (`tools/v3d45-host/src/bus.rs`) flags any GPU access made before power, clock, reset and bridge are confirmed, and any power manager or bridge write without its password. The tests cover the start on each board and every way it can be refused (island off, no bridge, clock refused, bridge or state manager stuck, the wrong GPU), polls that end with the clock frozen, the MMU set-up and flush, page table entries, the register order of bin, render, TFU and compute jobs on each version, cache invalidation and cleaning, interrupt and MMU fault decoding, binner memory, the watchdog and its progress check, resets through the power steps and resets that fail, the kill switch, and the device itself: buffers mapped, zeroed and unmapped (also from scattered pages), per-client handles, the job lifecycle with sync objects and waits, a full queue, the binner running out of memory, memory freed only once the GPU is idle, faults, dead GPUs, zero-sized dispatches, addresses outside a job, a damaged page table and bad ioctls.
- `make test-gl-v3d BOARD=pi3` boots the raspi3b machine with the `v3d-sim` kernel feature, which replaces the V3D's registers with a simulated set that finishes every job at once. `v3d-test` (`scripts/gl/v3dtest.c`) checks the device itself: parameters, buffer creation and limits, zeroed shared mappings, refused private, executable, out-of-range and made-up mappings, shaders that are refused, accepted and never mappable, per-client handles that another client can neither use, map nor close, refused jobs (unknown handles or flags, a 1 GiB or malformed binning list, nothing written), a clear job that is accepted and finishes, waits, and buffers kept alive by a mapping after their handle is closed. Then `gl-test` runs on vc4 without its pixel checks, again with `BRAMBLE_GL_DRIVER=softpipe` and with `LIBGL_ALWAYS_SOFTWARE=1` (llvmpipe) with them, and `gears --bench` runs on vc4. It passes when all of that does, `/proc/bramble/gpu3d` shows every job finished, only the four bad jobs `v3d-test` sends were rejected, and all but the binner's 2 MiB of buffer memory is free again: every job Mesa's real vc4 driver sent passed the validator.

## The Pi 3B GPU

`src/v3d/mod.rs` is the kernel driver and `src/v3d/validate.rs` its validator. At boot on a Pi 3B the firmware's QPU-enable mailbox tag (0x00030012) powers the V3D, and IDENT0 at 0x3FC00000 must then read "V3D" with version 2, or the block is powered down again and llvmpipe or softpipe draws. The top 64 MiB of the ARM's RAM (all of it below 1 GiB, as the V3D's 32-bit bus addresses need) is set aside for GPU buffers, mapped uncached in the kernel and in apps, after checking that the device tree's reserved ranges and the initrd are not in it. Buffers come from it first fit and are zeroed before anyone sees them; 2 MiB is kept for the binner.

`/dev/dri/card0` takes the ioctls of Mesa's `vc4_drm.h` with its structures unchanged: CREATE_BO, MMAP_BO (then `mmap` with MAP_SHARED; never executable), CREATE_SHADER_BO (the code is copied in and checked, and can never be mapped), SUBMIT_CL, WAIT_SEQNO, WAIT_BO, GET_PARAM, GET_TILING and SET_TILING, LABEL_BO and GEM_CLOSE. GET_CAP is refused, so vc4 waits on sequence numbers instead of sync objects; hang state, madvise, performance counters and buffer sharing between processes are not there. Each open file is a client with its own handle numbers, so one app can neither use, map nor close another's buffers. A buffer lives while a handle, a mapping or a queued job holds it.

The V3D can read and write all of RAM, so the validator is the security boundary. It is a Rust port of Mesa's MIT-licensed vc4 kernel validation code: it reads copies of the binning list, shader records and uniforms, turns every buffer index into a bus address only after checking the access fits in that buffer, checks every QPU program when it is created (including direct texture lookups, which must be clamped to their uniform buffer), and writes the rendering list itself from the job's surfaces. Rejected jobs fail with EINVAL; the first eight reasons are logged as `v3d: rejected a command list: REASON` and all of them are counted in `/proc/bramble/gpu3d`.

Jobs wait in a queue of up to 16 (a full queue blocks the submitting thread) and run one at a time: control list thread 0 bins and thread 1 renders. GPU interrupt 10 (`interrupts = <1 10>` in the firmware's device tree) reports a finished frame and a binner out of memory, which gets up to eight more 2 MiB blocks; the state is also checked at every ioctl. A job that runs for 3 seconds or stops with an error is logged as `v3d: job N timed out (ct0cs ..., errstat ...), reset N of the GPU`, the V3D is powered off and on through the mailbox and set up again, and the next job starts.

### Testing on a Pi 3B

1. Make the card as in the README (`make sdcard`). Run `make gears` and copy `build/gl/apps/gears.app` to a FAT USB stick.
2. Boot. `dmesg | grep v3d` should show one line like `v3d: VideoCore IV V3D 2.1, 3 slices, 12 QPUs at N MHz, 64 MiB for GPU buffers at 0x..., /dev/dri/card0`. If it shows `v3d: no GPU (REASON), OpenGL draws with softpipe`, the reason names the step that failed: the firmware did not power up the 3D block, no VideoCore IV 3D block answered, not enough memory below 1 GiB, or the initrd or device tree sits where GPU buffers would go.
3. `cat /proc/bramble/gpu3d` should show `driver: vc4`, `buffers: 63488 KiB free of 65536 KiB` and no jobs.
4. Plug in the stick. `/Volumes/NAME/gears.app --bench 640 480 300` must print `gears: VC4 V3D 2.1, 640x480 offscreen` and a frame rate; `BRAMBLE_GL_DRIVER=softpipe /Volumes/NAME/gears.app --bench 640 480 30` gives softpipe's for comparison.
5. `/Volumes/NAME/gears.app --compare 640 480 /root/cmp` renders the same frame on both and prints `gears: VC4 V3D 2.1 against softpipe at 640x480: N of 307200 pixels differ by more than 8, largest difference D` and `gears: the frames match`. Copy `/root/cmp-gpu.ppm` and `/root/cmp-softpipe.ppm` to a Mac to look at them side by side.
6. On the desktop, run `/Volumes/NAME/gears.app` from Terminal. The gears should turn as they do under softpipe (`make shot-gears` has screenshots), with the frame rate in the corner.
7. Quit Gears. `cat /proc/bramble/gpu3d` should show as many jobs finished as submitted, `rejected: 0`, `resets: 0` and 63488 KiB free again, and `dmesg | grep v3d` no `rejected` or `job` lines.
8. For a closer look, build `gl-test` and `v3d-test` with the SDK's `$CC` the way `scripts/gl-test.py` does and copy them over: `gl-test VC4` must print `gl test: all ok` with every pixel check, and `v3d-test` (without `--no-pixels`) also checks that the GPU really cleared a buffer and wrote nothing past it.

If something fails, the `v3d` lines from `dmesg` and `/proc/bramble/gpu3d` say what happened.

### What is untested

Everything that touches the real V3D has only run against the simulated register set, which finishes each job the moment it starts and draws nothing:

- the mailbox power-up, the IDENT read, the power cycle used for resets and the clock reported at boot;
- interrupt 10 through the BCM2836 local controller (in QEMU the job's end is found by polling);
- the start sequence (cache clears, the frame counters, the control list addresses), the finished test (the render frame counter), the error bits and the 3-second timeout;
- the binner out-of-memory path and whether eight more 2 MiB blocks are enough for large frames;
- whether the GPU's writes reach the uncached buffers as the CPU expects, and the pixels themselves: the 1% threshold of `gears --compare` is a first guess, since vc4 and softpipe round differently;
- every frame rate, and the cost of the present copy, which reads uncached memory;
- Mesa vc4 features beyond what `gl-test` and `gears` use (tiled textures, MSAA, shader branches, ETC1, threaded fragment shaders): the host tests check that the validator handles them, but no GPU has run them.

## Pi 4 and Pi 5: V3D 4.2 and 7.1

`src/v3d/v45` is the driver. It was written from a facts-only specification of the hardware: another engineer read the public sources and wrote down the registers, bits and sequences, and no driver code was read. `hw.rs` holds every register access, `drm.rs` the buffers, ioctls and job queue, and `mod.rs` the board glue (addresses, the firmware mailbox, the interrupt). The first two never touch hardware themselves, which is what lets `make test-v3d45-host` run them on the Mac. On the Pi 3B and the virt board, `v45/none.rs` stands in and the Pi 3B driver is unchanged.

**Starting.** At boot, before memory is laid out:

1. `gpu3d=off` (or `gpu3d=0` or `gpu3d=no`; the last `gpu3d=` word counts) in `cmdline.txt` on the card's FAT partition stops here. The kernel reads it with the firmware's command-line mailbox tag (0x00050001). The Pi 3B driver honours it too.
2. The firmware must report the lowest and highest rate of the V3D clock (clock 5).
3. The GRAFX power island belongs to the firmware. Its register (PM_GRAFX) must read powered, power good, and electrical and functional isolation off. The driver only reads it and never powers the island on either board.
4. Pi 4: the GPU's bridge must answer "brdg". The clock runs for 2 µs while the reset is held, stops, the reset is released (bit 6 of PM_GRAFX, written back with the power bits as read and the 0x5A password), the clock starts again, and the bridge's master and slave sides must each open within 100 µs. Pi 5: the clock starts, the reset is released in PM_GRAFX_2712 after 2 µs, and the state manager must power the GPU up within 100 ms, then reset it.
5. Only now is the GPU read. The hub must say 4.2 (Pi 4) or 7.1 (Pi 5), with a core and an MMU, and core 0 must say "V3D" with QPUs.
6. 128 MiB at the top of the RAM the GPU can reach is set aside and mapped uncached. It holds a 4 MiB page table (one 32-bit entry per 4 KiB page of a 4 GiB GPU address space), a zeroed scratch page where stray reads land, and the buffers.

If any step fails, the reset is put back, the clock stops, and the boot line says why, with the register value read. Every register access checks first that power, clock, reset and bridge are confirmed. Every poll ends after its time limit (100 µs for the bridge, 100 ms for the rest) or after 4 million reads, whichever comes first.

**The device.** `/dev/dri/card0` takes the ioctls of Mesa's `v3d_drm.h` with its structures unchanged:

- GET_PARAM, CREATE_BO, MMAP_BO (then `mmap` with MAP_SHARED), GET_BO_OFFSET, WAIT_BO, SUBMIT_CL, SUBMIT_TFU and SUBMIT_CSD;
- DRM VERSION (`v3d`) and GEM_CLOSE;
- the sync object calls Mesa uses: create, destroy, wait, reset, signal and transfer.

Mesa also exports and imports sync objects as sync files. The libdrm stand-in emulates those with a small memfd that holds the fence number, which it reads and sets with a private ioctl (`DRM_COMMAND_BASE + 0x3f`). Jobs run in order, so a fence is just a job number.

Not offered (GET_PARAM says 0, or the call fails):

- performance counters;
- the multi-sync extension and the CPU queue;
- super pages;
- buffer sharing between processes;
- TFU constant-colour fills, whose register offsets are unknown (parameter 17 is refused).

Mesa's GL driver works without them. Its Vulkan driver would need the multi-sync extension and the CPU queue.

**Buffers.** Buffers are zeroed and made of 4 KiB pages, from one piece if one is free and otherwise from several. Each is mapped read-write into the GPU MMU when it is created, at a fixed, non-zero address. When a buffer goes, its table entries are cleared and the MMU's cache and TLB flushed before its pages are reused, and never while a job runs.

**Jobs.** All clients share one queue of up to 16 jobs (a full queue blocks the submitting thread), and jobs run one at a time:

- a CL job bins, renders, and cleans the caches if it asks for it;
- a TFU job converts one texture;
- a compute job dispatches, then cleans the caches.

The L2T and slice caches are invalidated before every bin, render and compute step. Before a job is queued, its control lists, tile memory, tile state, compute shader and uniforms must lie in the buffers it lists, or the job fails with EINVAL (the first eight are logged as `v3d: rejected a job: REASON`). A dispatch with a workgroup count of 0, which the hardware would read as 65536, finishes at once without running. Before a job starts, the page table entries of every buffer it lists are checked.

A binner that runs out of memory gets up to 32 more 256 KiB blocks per job. The interrupt is GIC 106 on the Pi 4 and GIC 282 (hub) and 281 (core) on the Pi 5. MMU faults are logged (the first eight) with the address and the unit that faulted, and the job goes on, as the scratch page absorbs reads.

**Hangs and resets.** A step gets 500 ms. The time is renewed while its control list address (or, for compute, its count of batches still to run) keeps moving, up to 10 seconds per step; a TFU job gets 500 ms. A step that stops moving is logged as `v3d: job N timed out in its Render step (CT0CA ..., ERR_STAT ...), reset N of the GPU`. The reset then:

1. masks the GPU's interrupts and resets the state manager (Pi 5);
2. closes the bridge (Pi 4), stops the clock and holds the reset;
3. runs the start sequence again and sets up the MMU again.

The job fails: its waiters are released and the reset counters that Mesa reads go up. The next job then runs. A reset uses the firmware mailbox, so one found in an interrupt waits for the next ioctl. If a reset, an MMU flush or the page-table check fails, the GPU is switched off until the next boot. The log says `v3d: the GPU is off: WHAT (WHY); apps that open OpenGL now draw with softpipe`, the GPU's interrupts are masked and its interrupt line disabled, and new apps get softpipe.

**Left off on purpose.** The specification marks these as unknown or optional, so they are left off:

- TFU constant colour;
- page table bits 27 to 24, which are written as 0;
- big and super pages;
- performance counters;
- powering the GPU down when idle: it stays on while Bramble runs;
- the GMP memory protection: the driver never sets its stop request and clears it if it finds it set;
- queueing a second job in the hardware.

### Testing on a Pi 4 or Pi 5

1. Make the card as in the README for `BOARD=pi4` or `BOARD=pi5` (`make sdcard`). Run `make gears` and copy `build/gl/apps/gears.app` to a FAT USB stick.
2. Boot. `dmesg | grep v3d` should show one line like `v3d: VideoCore VI V3D 4.2.N, 2 slices, 8 QPUs at N MHz, 128 MiB for GPU buffers at 0x..., /dev/dri/card0`. On a Pi 5 it starts `v3d: VideoCore VII V3D 7.1.N, 4 slices, 16 QPUs`.
   If it shows `v3d: no GPU (REASON, register 0x...), OpenGL draws with softpipe`, the reason names the step that failed:
   - the firmware has not powered the GRAFX island;
   - the firmware did not report or start the V3D clock;
   - the V3D bridge did not answer, or its master or slave side did not open;
   - the V3D stayed in reset;
   - the V3D state manager did not power it up;
   - the GPU is not the V3D this board should have;
   - core 0 did not answer;
   - not enough memory the GPU can reach;
   - the initrd or device tree sits where GPU buffers would go.
3. `cat /proc/bramble/gpu3d` should show `driver: v3d`, `state: on`, `power: on`, `buffers: 126972 KiB free of 126972 KiB, 0 in use` and no jobs.
4. Plug in the stick. `/Volumes/NAME/gears.app --bench 640 480 300` must print a renderer starting `V3D 4.2` (Pi 5: `V3D 7.1`), `640x480 offscreen` and a frame rate. `BRAMBLE_GL_DRIVER=softpipe /Volumes/NAME/gears.app --bench 640 480 30` gives softpipe's for comparison.
5. `/Volumes/NAME/gears.app --compare 640 480 /root/cmp` renders the same frame on both and must end with `gears: the frames match`. Copy `/root/cmp-gpu.ppm` and `/root/cmp-softpipe.ppm` to a Mac to look at them side by side.
6. On the desktop, run `/Volumes/NAME/gears.app` from Terminal. The gears should turn as they do under softpipe, with the frame rate in the corner.
7. Quit Gears. `cat /proc/bramble/gpu3d` should show as many jobs finished as submitted, with `jobs failed: 0`, `rejected: 0`, `resets: 0` and all the buffer memory free again. `dmesg | grep v3d` should show no `rejected`, `job`, `fault` or `GPU is off` lines.
8. The kill switch. Make a file `cmdline.txt` on the card's FAT partition with the one word `gpu3d=off` (or add it to the line if the file is there) and boot:
   - `dmesg | grep v3d` must show `v3d: no GPU (turned off by gpu3d=off in cmdline.txt), OpenGL draws with softpipe`;
   - `/proc/bramble/gpu3d` must show `driver: softpipe`;
   - `gears --bench` must name llvmpipe.

   Take the word out to turn the GPU on again. If the board hangs while booting with the GPU on, this is the way back: edit `cmdline.txt` on a Mac.

If something fails, the `v3d` lines from `dmesg` and `/proc/bramble/gpu3d` say what happened.

### What is untested

Nothing here has run on a Pi 4 or a Pi 5. QEMU's raspi4b machine has no V3D: there the driver reads PM_GRAFX, finds the island off and reports no GPU. QEMU has no Pi 5 machine. The register sequences have run only against the model in `tools/v3d45-host`, which follows the specification, so all of the following is unchecked on hardware:

- the firmware clock tags, the power manager, bridge and state manager steps, and whether the island checks match what the firmware leaves set (if the Pi 4 firmware reports the island differently, the GPU will simply not start);
- the identity values, the MMU set-up, page table entries, flushes and fault reports;
- cache invalidation and cleaning;
- the job start sequences, interrupts 106, 281 and 282, the watchdog and its progress registers, the binner's extra memory, TFU and compute jobs, and resets;
- Mesa's v3d driver against this kernel. It is built and linked into `libEGL.a`, but the virt and raspi3b tests never reach it, so neither it, the sync-file emulation nor any frame rate has been seen working;
- whether 128 MiB is enough for large frames.

## Sources and licences

- Broadcom, *VideoCore IV 3D Architecture Reference Guide* (VideoCoreIV-AG100-R, 2013), docs.broadcom.com/doc/12358545: the V3D 2.1 registers, control lists, QPU instruction set and texture layouts.
- The Raspberry Pi firmware: its device tree blobs (`boot/` in github.com/raspberrypi/firmware) for the V3D's address, interrupt, clock and power domain, and its mailbox property interface (the QPU-enable tag 0x00030012, the clock rate tag and clock id 5).
- A facts-only specification of the V3D 4.2 and 7.1 hardware (`SPEC.md`), written for this work by an engineer who read the public sources; `src/v3d/v45` was written from it and from Mesa's MIT `v3d_drm.h`, and contains no code from any other driver. Where the specification marks something unknown, the driver leaves it off.
- Mesa 26.3.1 (MIT): the vc4 and v3d gallium drivers, `src/broadcom`, `include/drm-uapi/vc4_drm.h` and `v3d_drm.h`, and `src/gallium/drivers/vc4/kernel`. `src/v3d/validate.rs` is a port of that folder's `vc4_validate.c`, `vc4_validate_shaders.c`, `vc4_render_cl.c`, `vc4_gem.c` and `vc4_packet.h` and of `vc4_qpu_defines.h`, copyright Broadcom, and keeps their MIT notice; `tools/v3d-host` builds the same file. The Mesa package ships `LICENSE.vc4` (from `vc4_validate.c`), `LICENSE.vc4_drm` (from `vc4_drm.h`) and `LICENSE.v3d_drm` (from `v3d_drm.h`, copyright Broadcom, MIT) beside Mesa's own licence files, and the libdrm stand-in uses Mesa's MIT `drm.h` and `drm_mode.h`.
- No Linux kernel source (the GPL vc4 and v3d DRM drivers) or Circle code was read or used.
