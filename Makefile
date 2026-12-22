BOARD ?= pi3
BOARDS := pi3 pi4 pi5
# A bare `make` builds the board image, whichever rule happens to come first.
.DEFAULT_GOAL := all

CARGO := $(HOME)/.cargo/bin/cargo
export CARGO
RUSTC := $(HOME)/.cargo/bin/rustc
SYSROOT := $(shell $(RUSTC) --print sysroot)
OBJCOPY := $(wildcard $(SYSROOT)/lib/rustlib/*/bin/llvm-objcopy)

CPU_pi3 := cortex-a53
CPU_pi4 := cortex-a72
CPU_pi5 := cortex-a76
CPU_virt := cortex-a72
CPU_wyse := goldmont

TRIPLE_pi3 := aarch64-unknown-none
TRIPLE_pi4 := aarch64-unknown-none
TRIPLE_pi5 := aarch64-unknown-none
TRIPLE_virt := aarch64-unknown-none
# The Intel kernel is built for a custom target spec (targets/x86_64-bramble.json):
# the built-in x86_64-unknown-none is soft-float with SSE switched off, which
# turns every f32 or f64 into a library call and blocks the SSE4.2 CRC32C and the
# SSE2 ChaCha core. Hard float needs core and alloc built for that spec, so the
# wyse recipe below runs cargo with RUSTC_BOOTSTRAP=1 and the -Z flags here, and
# uses the spec's file stem as the output directory. The Pi lines are unchanged.
TRIPLE_wyse := targets/x86_64-bramble.json
WYSE_STEM := x86_64-bramble
WYSE_ZFLAGS := -Z build-std=core,alloc,compiler_builtins -Z build-std-features=compiler-builtins-mem -Z json-target-spec
# User-space target per board: the zig-compiled C programs and the Rust
# one-shot programs build for the board's user-space triple, a Linux/musl
# triple, separate from the kernel's bare-metal TRIPLE_$(BOARD) above.
USER_TRIPLE_pi3  := aarch64-unknown-linux-musl
USER_TRIPLE_pi4  := aarch64-unknown-linux-musl
USER_TRIPLE_pi5  := aarch64-unknown-linux-musl
USER_TRIPLE_virt := aarch64-unknown-linux-musl
USER_TRIPLE_wyse := x86_64-unknown-linux-musl
ZIG_TRIPLE_pi3  := aarch64-linux-musl
ZIG_TRIPLE_pi4  := aarch64-linux-musl
ZIG_TRIPLE_pi5  := aarch64-linux-musl
ZIG_TRIPLE_virt := aarch64-linux-musl
ZIG_TRIPLE_wyse := x86_64-linux-musl
# The bare-metal user apps (the no_std workspace under user/) follow the
# kernel's architecture, not the Linux/musl one: the kernel's own ELF loader
# runs them, so the ELF machine must match the kernel's. USER_TRIPLE_$(BOARD)
# above is for the std crates and zig cc; this one is for `cargo build` in user/.
NONE_TRIPLE_pi3  := aarch64-unknown-none
NONE_TRIPLE_pi4  := aarch64-unknown-none
NONE_TRIPLE_pi5  := aarch64-unknown-none
NONE_TRIPLE_virt := aarch64-unknown-none
NONE_TRIPLE_wyse := x86_64-unknown-none
PACK_ARCH_pi3  := aarch64
PACK_ARCH_pi4  := aarch64
PACK_ARCH_pi5  := aarch64
PACK_ARCH_virt := aarch64
PACK_ARCH_wyse := x86_64
export PACK_ARCH := $(PACK_ARCH_$(BOARD))
# The ports are built for the same machine as the packages, so PORT_ARCH follows PACK_ARCH and
# sdk/ports/lib.sh takes the triple, the tuning and the checks from it. An x86_64 port builds under
# build/<arch>/ and never touches an aarch64 tree: the ports work in build/<arch>/ports, their
# libraries in build/<arch>/libs and their apps beside them.
PORT_ARCH := $(PACK_ARCH)
export PORT_ARCH
ifeq ($(BOARD),wyse)
APP_BUILD := build --release --target $(USER_TRIPLE_$(BOARD))
else
APP_BUILD := build --release
endif
# The UEFI loader copies the image segment for segment at p_paddr and jumps
# to the entry point: no relocations, no ASLR, ET_EXEC (docs/uefi-boot.md).
EXTRA_RUSTFLAGS_wyse := -C relocation-model=static

OVMF_CODE := /opt/homebrew/share/qemu/edk2-x86_64-code.fd
OVMF_VARS := /opt/homebrew/share/qemu/edk2-i386-vars.fd

QEMU_pi3 := -M raspi3b
QEMU_pi4 := -M raspi4b
QEMU_virt := -M virt,gic-version=2,highmem=off -cpu cortex-a72 -smp 4 -m 512M -device qemu-xhci -netdev user,id=n0 -device virtio-net-device,netdev=n0 -device virtio-rng-device

USB_pi3 := -device usb-kbd,id=kbd -device usb-mouse
USB_virt := -device usb-hub,bus=usb-bus.0,port=1 -device usb-kbd,bus=usb-bus.0,port=1.1,id=kbd -device usb-mouse,bus=usb-bus.0,port=2
HOTPLUG_pi3 := usb-kbd,id=kbd2
HOTPLUG_virt := usb-kbd,id=kbd2,bus=usb-bus.0,port=1.3

TARGET_DIR := target/$(BOARD)
# plan 3.3: the vDSO image, built for the architecture of the board and embedded
# by src/vdso/mod.rs. The kernel cannot link without it, so every kernel build
# depends on it; `make vdso` builds just the image and its checks.
VDSO_ARCH := $(if $(filter wyse,$(BOARD)),x86_64,aarch64)
VDSO := build/$(VDSO_ARCH)/vdso.bin
VDSO_SRC := user/vdso/src/lib.rs src/vdso/page.rs user/vdso/vdso.ld scripts/vdso-build.py scripts/vdso-check.py

vdso: $(VDSO)

# Forced, not timestamped: a build that only writes the image when its sources
# moved can keep an artifact that the checker has since learned to reject, and the
# tree then builds fine while quietly shipping no fast path. The pipeline takes a
# few seconds, and a rejection degrades to an empty image with a warning.
$(VDSO): $(VDSO_SRC) FORCE
	@mkdir -p $(dir $@)
	@python3 -I scripts/vdso-build.py $(VDSO_ARCH)

# Where cargo put the ELF. A custom target spec is named by path, and cargo
# directories by the file stem, so strip the directory and the .json.
ELF = $(1)/$(notdir $(patsubst %.json,%,$(TRIPLE_$(BOARD))))/release/bramble
IMG := build/$(BOARD)/kernel8.img
WYSE_IMG := build/wyse/bramble-wyse.img
# The x86 counterpart of $(TEST_IMG): the same kernel with `qemu-exit`, so the
# Pi's serial test scripts get their `input test:` line and exit code on this
# machine too (shell/wyse.rs). Built by scripts/wyse-run.py through this rule.
WYSE_TEST_IMG := build/wyse/bramble-wyse-test.img
WYSE_TEST_TARGET_DIR := target/wyse-test
USBSTICK := build/wyse/stick.img
# The stick starts quietly and ends at the desktop. The tests that type at the
# text login use a copy with the word `console` in cmdline.txt: $(call text_stick,STICK)
# makes STICK-text.img next to it (a clone, so it takes no space on APFS).
text_stick = cp -c $(1) $(1:.img=-text.img) 2>/dev/null || cp $(1) $(1:.img=-text.img); printf 'console\n' > $(1:.img=-cmdline.txt); python3 -I scripts/fatput.py $(1:.img=-text.img) 2048 $(1:.img=-cmdline.txt) cmdline.txt
TEXTSTICK := $(USBSTICK:.img=-text.img)
TEST_IMG := build/$(BOARD)/kernel8-test.img
RUN_IMG := build/$(BOARD)/kernel8-qemu.img
GUI := gui$(if $(filter sim,$(GPU)),-gpusim)
GUI_IMG := build/$(BOARD)/kernel8-$(GUI).img
SIM_IMG := build/pi3/kernel8-sim.img
V3D_IMG := build/pi3/kernel8-v3dsim.img
BOOT = $(if $(filter virt,$(BOARD)),$(call ELF,$(TARGET_DIR)-$(1)),build/$(BOARD)/kernel8-$(1).img)

QEMU = qemu-system-aarch64 $(QEMU_$(BOARD)) -display none -serial stdio
HAS_QEMU = $(QEMU_$(BOARD))
NO_QEMU = { echo "QEMU has no $(BOARD) machine; test on hardware"; exit 1; }

FIRMWARE_URL := https://github.com/raspberrypi/firmware/raw/master/boot
FIRMWARE := bootcode.bin start.elf fixup.dat start4.elf fixup4.dat LICENCE.broadcom

APPS := hello exitcode null kread kread-virt kexec kexec-virt udf spin sleeper fp badptr stack big bench sys abi mem echo-lines
LINUX := rhello chello rpanic rfiles cfiles
APPS_DIR := build/apps
# The ports' apps and their /usr tree live under build/<arch>/ so a second architecture can be
# built on the same tree. aarch64 keeps the paths it always had; x86_64 gets build/x86_64/.
ifneq ($(PORT_ARCH),aarch64)
APPS_DIR := build/$(PORT_ARCH)/apps
endif
PIE_RUSTFLAGS := -C relocation-model=pie -C linker=rust-lld -C link-self-contained=yes -C link-arg=-pie -C link-arg=--no-dynamic-linker -C link-arg=-z -C link-arg=max-page-size=4096
APPS_CPIO := build/apps.cpio
ARCHIVE_CPIO := build/archive-test.cpio
ARCHIVE_GUI_CPIO := build/archive-gui.cpio
PORTS_CPIO := build/ports-test.cpio
DEVTOOLS := build/bramble-devtools.cpio
LDSO := build/gcc/out/lib/ld-musl-aarch64.so.1
BASE_LIB = $(if $(wildcard $(LDSO)),lib/ld-musl-aarch64.so.1=$(LDSO))
# The x86_64 counterpart: musl 1.2.5 (the version zig 0.17 links against) built from the
# official source by zig cc; the Wyse stick's /lib/ld-musl-x86_64.so.1 and the dynamic
# linker for every dynamic program on that machine.
LDSO_X86 := build/muslx86/lib/ld-musl-x86_64.so.1
LDSO_X86_LICENSE := build/muslx86/usr/share/licenses/musl/COPYRIGHT
CARD_APPS := calculator textedit preview sketch mines notes console characters grapher clock diskmap player
# The large ones of these: on the Wyse they come as packages, not in the archive read at every start.
CARD_LARGE := preview player
TEXT_PORTS := awk toybox less bc bzip2 xz mandoc
MAN_PAGES := docs/man
CARD_APPS_DIR := build/card-apps
ifneq ($(PORT_ARCH),aarch64)
CARD_APPS_DIR := build/$(PORT_ARCH)/card-apps
endif
SYSTEM_DIR := build/system
DAEMONS_DIR := build/daemons
LAUNCHD_TOOLS := launchd launchctl log logger sshd vncd mdnsd plutil
LAUNCHD_BIN := system/launchd/target/$(USER_TRIPLE_$(BOARD))/release
PERMS_launchd := home,drives,network,accounts,shell
PERMS_sshd := home,network,accounts,shell
PERMS_vncd := home,network,shell
# The daemon writes its status in the scratch, reads the hostname and the service files in
# the home, and talks to the group on the network: it needs none of the shell for those.
PERMS_mdnsd := home,network
PERMS_plutil := home,drives
SYSAPPS_DIR := build/sysapps
# The installer is only for the machine whose disk it erases: the Wyse build packs it, the Pi
# build does not, and nothing about the Pi tree changes because of it.
# The hang test app is not on the everyday stick: it is built only for the test
# (`hang-apps`) and brought in over the emulated link, like the procwait app.
SYSAPPS_BOARD = $(if $(filter wyse,$(BOARD)),installer,)
INITRD_pi3 := 0x20000000
INITRD_virt := 0x58000000
PACK = target/pack/$(HOST)/release/pack
PACK_APP = target/pack/$(HOST)/release/bramble-app

.PHONY: test-idle-policy test-shown test-hat-host launchd test-launchd libs sysroot test-libs gl test-gl test-gl-native gears shot-gears tools test-tools vlc test-vlc test-vlc-display test-calls test-dynlink test-dynlink-wyse musl-x86 test-fileio test-pcache test-ext4 test-admin sim sim-build sim-run system-apps test-decoders test-gifplay test-eth test-tcp test-dtb test-bt-host dropbear nano textports test-ports test-man man-index $(TEXT_PORTS) devports vim lua sqlite jq gnumake tmux git test-ports2 devtools test-cc test-devtools-sd test-ssh all all-boards run test test-input test-net test-netfs test-gui test-files-netfs test-files-copy test-storage test-commands test-commands2 test-top test-links test-sd test-persist test-repo test-archrepo test-archrepo-wyse test-repo-wyse archrepo-apps test-archive test-archive-gui test-users test-apps test-apps-sd test-pkg test-gui-apps card-apps test-all test-image test-fs apps pack clippy adduser sdcard clean FORCE archivers publish-ports test-audio test-audio-host test-ipv6 test-store preinstall test-preinstall test-preinst test-usroverlay test-kgaps zsh test-zsh test-zsh-gui test-hdmi test-gl-v3d test-v3d-host test-surf test-launchd-gui test-launchd3 test-update system-release test-fw test-wg test-tun test-oss test-v3d45-host wayland-libs wayland-clients test-wayland test-swap test-sshpane test-appfix test-pkgapp nettools gitpkg test-nettools browser browserpkg test-browser test-browser-display test-browser-scale test-smpthreads test-smpstress test-winserver test-winserver-calls test-winserver-restart test-sigchld test-sigchld-gui test-flicker test-webkern webkern-run node test-node nginxpkg test-nginx test-bootsplash test-bootsplash-run test-kiosk test-kiosk-run opensshpkg test-openssh debian-sdk debian-base debian-gtk debian-firefox debian-gui debian-pkgs debian-sources test-glibc-firefox glibc-tests test-glibc glibc-run test-glibc-gui test-glibc-pkg test-browser-speed test-dock test-dock-run test-preview test-pi5fix test-pi5fix-ssh test-pi5fix-desktop test-storegrow test-testfix testfix-run test-cardpkg test-launchpad test-launchpad-run test-swap-pressure debian-firefox-pkgs debian-thunderbird debian-thunderbird-pkgs debian-repo test-firefox-desktop test-wyse-firefox-app test-wyse-thunderbird test-wyse-thunderbird-stick test-wyse-utf8 debian-caches usbstick test-boot test-wyse-boot test-wyse-procchild procchild test-wyse-smpstress test-stage2 test-stage2-persist test-wyse-screen test-wyse-reboot test-wyse-likedell test-wyse-launchd test-wyse-splash test-wyse-wget usbstick test-vnc test-vnc-planes

all: $(if $(filter wyse,$(BOARD)),$(WYSE_IMG),$(IMG))

all-boards:
	@for b in $(BOARDS); do $(MAKE) --no-print-directory BOARD=$$b || exit 1; done

define build
	RUSTFLAGS="-C target-cpu=$(CPU_$(BOARD)) $(EXTRA_RUSTFLAGS_$(BOARD))" $(CARGO) build --release --no-default-features --features $(BOARD)$(2) --target $(TRIPLE_$(BOARD)) --target-dir $(1)
	@mkdir -p $(dir $@)
	$(if $(filter wyse,$(BOARD)),cp $(call ELF,$(1)) $@,$(OBJCOPY) -O binary $(call ELF,$(1)) $@)
endef

$(WYSE_IMG): FORCE $(VDSO)
	RUSTC_BOOTSTRAP=1 RUSTFLAGS="-C target-cpu=$(CPU_wyse) $(EXTRA_RUSTFLAGS_wyse)" $(CARGO) build --release --no-default-features --features wyse$(EXTRA_FEATURES) $(WYSE_ZFLAGS) --target $(TRIPLE_wyse) --target-dir $(TARGET_DIR)
	@mkdir -p $(dir $@)
	cp $(TARGET_DIR)/$(WYSE_STEM)/release/bramble $@

usbstick: $(USBSTICK)

$(WYSE_TEST_IMG): FORCE $(VDSO)
	RUSTC_BOOTSTRAP=1 RUSTFLAGS="-C target-cpu=$(CPU_wyse) $(EXTRA_RUSTFLAGS_wyse)" $(CARGO) build --release --no-default-features --features wyse,qemu-exit $(WYSE_ZFLAGS) --target $(TRIPLE_wyse) --target-dir $(WYSE_TEST_TARGET_DIR)
	@mkdir -p $(dir $@)
	cp $(WYSE_TEST_TARGET_DIR)/$(WYSE_STEM)/release/bramble $@

$(USBSTICK): FORCE
	@$(MAKE) --no-print-directory BOARD=wyse $(WYSE_IMG)
	@$(MAKE) --no-print-directory BOARD=wyse apps
	@$(MAKE) --no-print-directory BOARD=wyse card-apps
	@$(MAKE) --no-print-directory musl-x86
	@cd uefi && $(CARGO) build --release --target x86_64-unknown-uefi --target-dir target/uefi
	@mkdir -p $(dir $(USBSTICK))
	@rm -rf $(dir $(USBSTICK))usr-root $(dir $(USBSTICK))usr-bundle && mkdir -p $(dir $(USBSTICK))usr-root $(dir $(USBSTICK))usr-bundle/preinstall
	@cp -R $(PORTS_USR) $(dir $(USBSTICK))usr-root/usr
	@mkdir -p $(dir $(USBSTICK))usr-root/usr/share/licenses && cp docs/third-party-crates.txt $(dir $(USBSTICK))usr-root/usr/share/licenses/crates.txt
	@rm -rf $(dir $(USBSTICK))usr-root/usr/libexec/git-core $(dir $(USBSTICK))usr-root/usr/share/git-core $(dir $(USBSTICK))usr-root/usr/share/man/man[157]/git*.[157].gz $(dir $(USBSTICK))usr-root/usr/share/man/man1/scalar.1.gz
	@for l in $$(find $(dir $(USBSTICK))usr-root -type l); do t=$$(readlink $$l); case $$t in /*) echo "usbstick: $$l -> $$t escapes the usr tree"; exit 1;; esac; done
	python3 -I scripts/wyse-card.py $(CARD_APPS_DIR) $(dir $(USBSTICK)) --apps "$(filter-out $(CARD_LARGE),$(CARD_APPS)) dropbear dropbearkey dbclient" --packages "$(CARD_LARGE)"
	@for a in $(CARD_EXTRA); do cp $$a $(dir $(USBSTICK))apps/ && echo "usbstick: with $$a"; done
	python3 -I scripts/mkcpio.py $(dir $(USBSTICK))bramble-firmware.cpio apps=$(APPS_DIR) apps=$(dir $(USBSTICK))apps system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR) lib/ld-musl-x86_64.so.1=$(LDSO_X86) usr=@build/muslx86/usr
	$(PACK) --kind files $(dir $(USBSTICK))usr-root $(dir $(USBSTICK))usr-bundle/preinstall/wyse-usr-1.0.0.app --name wyse-usr --version 1.0.0 > /dev/null
	@printf 'wyse-usr\t1.0.0\t%s\n' $$(shasum -a 512 $(dir $(USBSTICK))usr-bundle/preinstall/wyse-usr-1.0.0.app | cut -d' ' -f1) >> $(dir $(USBSTICK))usr-bundle/preinstall/installed
	python3 -I scripts/mkcpio.py $(dir $(USBSTICK))bramble-packages.cpio preinstall=$(dir $(USBSTICK))usr-bundle/preinstall
	python3 -I scripts/mkstick.py $(USBSTICK) EFI/BOOT/BOOTX64.EFI=uefi/target/uefi/x86_64-unknown-uefi/release/bramble-uefi.efi bramble-wyse.img=$(WYSE_IMG) bramble-firmware.cpio=$(dir $(USBSTICK))bramble-firmware.cpio bramble-packages.cpio=$(dir $(USBSTICK))bramble-packages.cpio

# The same stick laid out for a 32 GB or larger card: one 29000 MiB partition, so
# packages have the whole card. stick-card.img is its first 512 MiB (all the data),
# stick-card.tail its last MiB (the backup GPT), to be written at MiB 28999.
CARD_MIB := 29000
cardstick: usbstick
	python3 -I scripts/mkstick.py $(dir $(USBSTICK))stick-full.img --size-mib $(CARD_MIB) EFI/BOOT/BOOTX64.EFI=uefi/target/uefi/x86_64-unknown-uefi/release/bramble-uefi.efi bramble-wyse.img=$(WYSE_IMG) bramble-firmware.cpio=$(dir $(USBSTICK))bramble-firmware.cpio bramble-packages.cpio=$(dir $(USBSTICK))bramble-packages.cpio
	python3 -I scripts/cardparts.py $(dir $(USBSTICK))stick-full.img $(dir $(USBSTICK))stick-card
	@rm -f $(dir $(USBSTICK))stick-full.img

.PHONY: cardstick
$(IMG): FORCE $(VDSO)
	$(call build,$(TARGET_DIR),)

$(TEST_IMG): FORCE $(VDSO)
	$(call build,$(TARGET_DIR)-test,$(comma)qemu-exit)

$(RUN_IMG): FORCE $(VDSO)
	$(call build,$(TARGET_DIR)-qemu,$(comma)qemu)

$(SIM_IMG): FORCE $(VDSO)
	$(call build,$(TARGET_DIR)-sim,$(comma)sim)

$(V3D_IMG): FORCE $(VDSO)
	$(call build,$(TARGET_DIR)-v3dsim,$(comma)qemu-exit$(comma)v3d-sim)

$(GUI_IMG): FORCE $(VDSO)
	$(call build,$(TARGET_DIR)-$(GUI),$(comma)qemu$(comma)wifi-sim$(if $(filter sim,$(GPU)),$(comma)gpu-sim))

comma := ,

# The one wyse boot test: agent 15's goal-line checker, exit 0 only on PASS.
test-boot: FORCE
	@$(MAKE) --no-print-directory usbstick
	@python3 -I scripts/wyse-boot-test.py $(USBSTICK) --timeout 180 --smp $(SMP) --keep-log $(CURDIR)/build/wyse/boot.log

# The wyse counterpart of test-smpstress, kernel-side (stage 1 has no
# userspace): the boot stress run behind --features smpstress. PASS needs
# the six checks and a lost-0 smpstress line.
test-wyse-smpstress: FORCE
	@$(MAKE) --no-print-directory BOARD=wyse usbstick EXTRA_FEATURES=,smpstress WYSE_IMG=build/wyse/bramble-wyse-smpstress.img
	@python3 -I scripts/wyse-boot-test.py $(USBSTICK) --timeout 180 --smp $(SMP) --keep-log $(CURDIR)/build/wyse/smpstress-boot.log
	@grep -q "smpstress:.*spurious 0" $(CURDIR)/build/wyse/smpstress-boot.log || { echo "smpstress line missing"; exit 1; }
	@$(MAKE) --no-print-directory BOARD=wyse usbstick

test-wyse-boot: test-boot

# Stage 2 (the Wyse 5070 driver set): the automated devices/keyboard/persistence
# checker. Builds the stick, then runs wyse-stage2-test.py over a throwaway temp
# image set (the stick is snapshotted read-only; emmc/sata are fresh). --persist
# is always on: on the everyday stick the persistence phase is INCONCLUSIVE by
# the stick's marker (no extra boots); on a savetest stick it runs for real.
# Exit 0 only when every boot goal -- the device list and the keyboard echo --
# is satisfied; FAILs with the missing-goal list otherwise.
test-stage2: FORCE
	@$(MAKE) --no-print-directory usbstick
	@$(call text_stick,$(USBSTICK))
	@python3 -I scripts/wyse-stage2-test.py $(TEXTSTICK) --persist --timeout 180 --smp $(SMP) --keep-log $(CURDIR)/build/wyse/stage2.log

# Stage 1 step 5: the boot messages are drawn on the firmware's screen, proved
# from screendumps of the GOP framebuffer (early `boot:` marks plus the boot
# log at the login prompt); a PNG crop of the text is the evidence.
test-wyse-screen: FORCE
	@$(MAKE) --no-print-directory usbstick
	@$(call text_stick,$(USBSTICK))
	@python3 -I scripts/wyse-screen-test.py $(TEXTSTICK) --timeout 180 --smp $(SMP) --keep-log $(CURDIR)/build/wyse/screen.log --outdir $(CURDIR)/build/wyse/screen

# The quiet start: logo, bar, fade, and what a start that stops shows, judged from
# pictures of the screen at two sizes (docs/shutdown.md, "Starting up").
test-wyse-splash: FORCE
	@$(MAKE) --no-print-directory BOARD=wyse usbstick
	@$(MAKE) --no-print-directory BOARD=wyse EXTRA_FEATURES=,wyse-savetest TARGET_DIR=target/wyse-savetest WYSE_IMG=build/wyse/bramble-wyse-savetest.img build/wyse/bramble-wyse-savetest.img
	@python3 -I scripts/wyse-splash-test.py .
	@python3 -I scripts/wyse-splash-test.py . --size 1280x800 --only quiet

# The kernel on an emulator made to look like the real 5070: x2APIC from the
# start, a package sensor, one plain USB interrupt. Every core online, the
# sensor's handler run, keys and mouse moves arriving. Its stick is never a card.
test-wyse-likedell: FORCE
	@$(MAKE) --no-print-directory BOARD=wyse EXTRA_FEATURES=,wyse-likedell TARGET_DIR=target/wyse-likedell WYSE_IMG=build/wyse/bramble-wyse-likedell.img USBSTICK=build/wyse/likedell/stick.img usbstick
	python3 -I scripts/wyse-likedell-test.py build/wyse/likedell/stick.img

# Stage 3: launchd on the Wyse. The stick's firmware cpio carries the system
# daemons (apps/, system/, sysapps/, daemons/); this boots it, logs in and asks
# `ps ax`. One line per service; exit 0 only when launchd and every daemon not
# marked Disabled in its plist are running. Fails until the x86_64 system-call
# dispatch runs launchd's first exec - it must report that honestly.
test-wyse-launchd: FORCE
	@$(MAKE) --no-print-directory BOARD=wyse usbstick
	@$(call text_stick,$(USBSTICK))
	python3 -I scripts/wyse-launchd-test.py $(TEXTSTICK) --timeout 180 --smp $(SMP) --daemons $(CURDIR)/$(DAEMONS_DIR) --keep-log $(CURDIR)/build/wyse/launchd-boot.log

# Login items on the x86 board: the item commands, launchd's view of the job, an
# app opened at a desktop login and not opened twice, the item taken away again,
# an item whose app is not in the machine, and the System Settings pane that
# reads the same answer. Needs the stage 3 stick, because that is the image with
# `clogin.app` in it: make BOARD=wyse test-stage3 STAGE3_ONLY=cpidfd,clogin first.
test-wyse-loginitems: FORCE
	@test -f build/wyse/stage3-stick.img || { echo "build the stage 3 stick first: make BOARD=wyse test-stage3 STAGE3_ONLY=cpidfd,clogin"; exit 1; }
	@$(call text_stick,build/wyse/stage3-stick.img)
	python3 -I scripts/wyse-loginitem-test.py build/wyse/stage3-stick-text.img --work $(CURDIR)/build/wyse/loginitem

# A program opened *from the desktop* has to give its core back while it waits. `procwait.app` asks
# for `window`, so the window server runs it as a Proc rather than the shell running it as a child,
# and its cases sit in epoll_wait, ppoll and pselect with nothing ready. The driver asks the console
# for `echo` and compares the menu-bar clock in two pictures while one of those waits is open:
# a Proc that waits inside the call stops the desktop, and that is what this shows.
procwait: FORCE
	@mkdir -p build/linux build/procwait-apps
	zig cc -target $(ZIG_TRIPLE_wyse) -fPIE -pie -O2 user/linux/cprocwait/main.c -o build/linux/cprocwait
	@$(PACK) build/linux/cprocwait build/procwait-apps/procwait.app --name procwait --version 1.0 --title Procwait --permissions home,network,window,shell --launchpad no --arch x86_64

test-wyse-procwait: procwait FORCE
	@test -f $(USBSTICK) || { echo "build the stick first: make BOARD=wyse usbstick"; exit 1; }
	python3 -I scripts/wyse-procwait-test.py --stick $(USBSTICK) --kernel $(WYSE_IMG) \
	  --cpio $(dir $(WYSE_IMG))bramble-firmware.cpio --packages $(dir $(WYSE_IMG))bramble-packages.cpio \
	  --appdir build/procwait-apps --out $(CURDIR)/build/wyse/procwait

# A child of a program opened *from the desktop* has to be a process of its own: a file table of
# its own for its own threads, a number of its own, and an end that takes all of its threads.
# `procchild.app` asks for `window`, so the window server runs it as a Proc, and its cases fork a
# child that starts threads, crashes, exits, execs and is spawned. See the header of
# user/linux/cprocchild/main.c for what each case asks.
procchild: FORCE
	@mkdir -p build/linux build/procchild-apps
	zig cc -target $(ZIG_TRIPLE_wyse) -fPIE -pie -O2 -Wall -Wextra user/linux/cprocchild/main.c -o build/linux/cprocchild
	@$(PACK) build/linux/cprocchild build/procchild-apps/procchild.app --name procchild --version 1.0 --title Procchild --permissions home,network,window,shell --launchpad no --arch x86_64

# The tool the `exec` and `spawn` cases run when the image's own `ls` cannot be execd. Packed
# without `window`, so the kernel lets a process exec it, and static, so that what the case
# measures is the execve and the child around it and nothing else.
procchild-tool: FORCE
	@mkdir -p build/linux build/procchild-apps
	zig cc -target $(ZIG_TRIPLE_wyse) -fPIE -pie -O2 -Wall -Wextra user/linux/cprocchild/tool.c -o build/linux/cprocchild-tool
	@$(PACK) build/linux/cprocchild-tool build/procchild-apps/procchild-tool.app --name procchild-tool --version 1.0 --title ProcchildTool --permissions home --launchpad no --arch x86_64

test-wyse-procchild: procchild procchild-tool FORCE
	@test -f $(USBSTICK) || { echo "build the stick first: make BOARD=wyse usbstick"; exit 1; }
	python3 -I scripts/wyse-procchild-test.py --stick $(USBSTICK) --kernel $(WYSE_IMG) \
	  --cpio $(dir $(WYSE_IMG))bramble-firmware.cpio --packages $(dir $(WYSE_IMG))bramble-packages.cpio \
	  --appdir build/procchild-apps --out $(CURDIR)/build/wyse/procchild

# Do the forked children of a program opened from the desktop get the execve the kernel gives the
# shell's own children? `appexec.app` asks for `window`, so the window server runs it as a `Proc`,
# and its cases fork children that exec scripts, shebangs, env, and each other; `appexec-tool.app`
# is packed without `window`, so a process may exec it, and the same source run as a child of the
# built-in shell is the column the windowed one's answers are compared against. See the header of
# user/linux/appexec/main.c for what each case asks.
appexec: FORCE
	@mkdir -p build/linux build/appexec-apps
	zig cc -target $(ZIG_TRIPLE_wyse) -fPIE -pie -O2 -Wall -Wextra user/linux/appexec/main.c -o build/linux/appexec
	@$(PACK) build/linux/appexec build/appexec-apps/appexec.app --name appexec --version 1.0 --title Appexec --permissions home,network,window --launchpad no --arch x86_64

# The same source, packed the way the two columns of the test run it: as a windowed program (the
# desktop runs it) and as an ordinary child of the console shell (packed without the window bit,
# so the shell runs it in place). The tool is the little helper the cases run.
appexec-child: FORCE
	@mkdir -p build/linux build/appexec-apps
	zig cc -target $(ZIG_TRIPLE_wyse) -fPIE -pie -O2 -Wall -Wextra user/linux/appexec/main.c -o build/linux/appexec-child
	@$(PACK) build/linux/appexec-child build/appexec-apps/appexec-child.app --name appexec-child --version 1.0 --title AppexecChild --permissions home,network --launchpad no --arch x86_64

# The windowed no-op the windowed-target case points at: packed with the window bit, so a
# windowed child's ask for it must be refused, and so it stays out of the child's own way when
# the console hands it over.
appexec-empty: FORCE
	@mkdir -p build/linux build/appexec-apps
	zig cc -target $(ZIG_TRIPLE_wyse) -fPIE -pie -O2 -Wall -Wextra user/linux/appexec/tool.c -o build/linux/appexec-empty
	@$(PACK) build/linux/appexec-empty build/appexec-apps/appexec-empty.app --name appexec-empty --version 1.0 --title AppexecEmpty --permissions home,window --launchpad no --arch x86_64

appexec-tool: FORCE
	@mkdir -p build/linux build/appexec-apps
	zig cc -target $(ZIG_TRIPLE_wyse) -fPIE -pie -O2 -Wall -Wextra user/linux/appexec/tool.c -o build/linux/appexec-tool
	@$(PACK) build/linux/appexec-tool build/appexec-apps/appexec-tool.app --name appexec-tool --version 1.0 --title AppexecTool --permissions home --launchpad no --arch x86_64

test-wyse-appexec: appexec appexec-child appexec-tool appexec-empty FORCE
	@test -f $(USBSTICK) || { echo "build the stick first: make BOARD=wyse usbstick"; exit 1; }
	python3 -I scripts/wyse-appexec-test.py --stick $(USBSTICK) --kernel $(WYSE_IMG) \
	  --cpio $(dir $(WYSE_IMG))bramble-firmware.cpio --packages $(dir $(WYSE_IMG))bramble-packages.cpio \
	  --appdir build/appexec-apps --out $(CURDIR)/build/wyse/appexec

# The hang test app, built for the wyse user-space triple only (never on the everyday stick):
# the same pack step the stick uses, into a folder of its own for the test to serve.
HANG_APPS := build/hang-apps
hang-apps: FORCE
	@mkdir -p $(HANG_APPS)
	@(cd sdk/apps/hang && $(CURDIR)/$(PACK_APP) $(APP_BUILD) > /dev/null) || exit 1
	cp sdk/apps/hang/hang.app $(HANG_APPS)/

# n-keys3: the keyboard mends, proven on the serial console: the desktop-icon rename (Return
# keeps, Escape gives up, empty and "/" and an existing name are refused, a foreign owner keeps
# its owner), a click into a Terminal while renaming, lock/unlock, and Force Quit on the hang
# app (brought in over the emulated link like procwait). Needs the everyday stick.
test-wyse-keys3: hang-apps FORCE
	@test -f $(USBSTICK) || { echo "build the stick first: make BOARD=wyse usbstick"; exit 1; }
	python3 -I scripts/wyse-keys3-test.py --stick $(USBSTICK) --kernel $(WYSE_IMG) \
	  --cpio $(dir $(WYSE_IMG))bramble-firmware.cpio --packages $(dir $(WYSE_IMG))bramble-packages.cpio \
	  --appdir $(HANG_APPS) --out $(CURDIR)/build/wyse/keys3

# A large download and a large copy on the start-up stick: right before and after a restart, and
# core 0 not held up while the stick writes. Needs the everyday stick.
test-wyse-bigwrite: FORCE
	@test -f $(USBSTICK) || { echo "build the stick first: make BOARD=wyse usbstick"; exit 1; }
	python3 -I scripts/wyse-bigwrite-test.py $(USBSTICK)

# ps, pgrep, pkill, killall and stat as root and as an ordinary user. Needs the everyday stick.
test-wyse-proccmds: FORCE
	@test -f $(USBSTICK) || { echo "build the stick first: make BOARD=wyse usbstick"; exit 1; }
	python3 -I scripts/wyse-proccmds-test.py $(USBSTICK)

# n-cmdtab2: the echo test app (a test scaffold, never on the stick): it draws every key it
# receives on its own window, the background red while Cmd was held for the key and plain
# otherwise, so a screendump records both what the switcher delivered and whether the release
# had already gone out. Built and packed like hang, served from cmdtab-apps.
CMDTAB_APPS := build/cmdtab-apps
# The cmdtab test runs on the Wyse (x86_64) stick: force the wyse triple and the
# x86_64 pack label in the recipe, so a bare `make cmdtab-apps` (no BOARD) never
# hands the guest an arm64 app it cannot run - the guest rejects a mispacked
# binary with "packed for arm64, and this Bramble runs x86_64" and the switcher
# then sees one app, not the test's row.
cmdtab-apps: FORCE
	@mkdir -p $(CMDTAB_APPS)
	@(cd sdk/apps/hang && PACK_ARCH=x86_64 $(CURDIR)/$(PACK_APP) build --release --target $(USER_TRIPLE_wyse) > /dev/null) || exit 1
	@(cd scripts/echo-app && PACK_ARCH=x86_64 $(CURDIR)/$(PACK_APP) build --release --target $(USER_TRIPLE_wyse) > /dev/null) || exit 1
	cp sdk/apps/hang/hang.app $(CMDTAB_APPS)/
	cp scripts/echo-app/echo.app $(CMDTAB_APPS)/

# n-cmdtab2: the Cmd+Tab switcher, second round: the panel opens on the hold's own clock (never
# on an arrow), arrows steer only inside a running session, a key that arrives ends the session
# the way a lost release would and goes on to the app, a minute of thinking is not a bug but a
# minute with no release ends the hold on its own, and a cut connection or a pulled keyboard
# sends the release on the viewer's or the board's behalf. One QEMU boot of the stick, the USB
# keyboard and the serial console as the input, a VNC viewer as the hand; the proof is the
# serial log and the screendumps in $(CURDIR)/build/wyse/cmdtab.
test-wyse-cmdtab: cmdtab-apps FORCE
	@test -f $(USBSTICK) || { echo "build the stick first: make BOARD=wyse usbstick"; exit 1; }
	python3 -I scripts/wyse-cmdtab-test.py --stick $(USBSTICK) \
	  --appdir $(CMDTAB_APPS) --out $(CURDIR)/build/wyse/cmdtab --mode behavior

# The same panel in the four looks: each one opens it at two, five and twelve
# apps, screendumped; the look descriptions come out on the serial console
# for the report.
test-wyse-cmdtab-looks: cmdtab-apps FORCE
	@test -f $(USBSTICK) || { echo "build the stick first: make BOARD=wyse usbstick"; exit 1; }
	python3 -I scripts/wyse-cmdtab-test.py --stick $(USBSTICK) \
	  --appdir $(CMDTAB_APPS) --out $(CURDIR)/build/wyse/cmdtab-looks --mode looks

# A window opened while every core that runs programs is busy must draw at once.
test-wyse-starve: FORCE
	@test -f $(USBSTICK) || { echo "build the stick first: make BOARD=wyse usbstick"; exit 1; }
	python3 -I scripts/wyse-starve-test.py --stick $(USBSTICK) --kernel $(WYSE_IMG) \
	  --cpio $(dir $(WYSE_IMG))bramble-firmware.cpio --out $(CURDIR)/build/wyse/starve

# The keyboard in a Files window: renaming in both views, Cmd-A, Cmd-C and Cmd-V in the name, the
# shortcuts that end a rename, typing to jump. Needs the everyday stick.
test-wyse-fileskeys: FORCE
	@test -f $(USBSTICK) || { echo "build the stick first: make BOARD=wyse usbstick"; exit 1; }
	python3 -I scripts/wyse-fileskeys-test.py --stick $(USBSTICK) --kernel $(WYSE_IMG) \
	  --cpio $(dir $(WYSE_IMG))bramble-firmware.cpio --packages $(dir $(WYSE_IMG))bramble-packages.cpio \
	  --out $(CURDIR)/build/wyse/fileskeys

# What wget and curl leave behind when a download works, breaks off, is stopped or may not
# write. Needs the everyday stick: make BOARD=wyse usbstick.
test-wyse-wget: FORCE
	@test -f $(USBSTICK) || { echo "build the stick first: make BOARD=wyse usbstick"; exit 1; }
	python3 -I scripts/wyse-wget-test.py $(USBSTICK)

# Letters outside ASCII through the serial console, read as the bytes the line carried.
test-wyse-utf8: FORCE
	@test -f $(USBSTICK) || { echo "build the stick first: make BOARD=wyse usbstick"; exit 1; }
	python3 -I scripts/wyse-utf8-console-test.py $(USBSTICK)

# The browser as a desktop app, told the way the machine tells it: opened from the Launchpad tile
# rather than typed at a console, and then asked to browse. The driver serves a page with text, a
# picture, a form field and a link on one port of the host, walks an emulated USB mouse onto the
# link and clicks it, types into the field, scrolls, opens and closes a tab, closes the window with
# the desktop's own red button and starts the app a second time. Every claim is a picture in the
# output folder or a line of the console.
#
# The card has `usbstick`'s layout at `cardstick`'s size: Firefox and GTK do not fit the factory
# card's 510 MiB packages partition, and a half-installed browser opens no window. The browser's
# packages arrive over the emulated link from this tree's repository (its x86_64 folder).
#
# Needs the amd64 Debian tree: make BOARD=wyse DEBIAN_ARCH=amd64 test-wyse-firefox-app
FIREFOX_CARD_MIB := 3072
FIREFOX_APP_DIR := build/wyse/ffapp
test-wyse-firefox-app: debian-firefox-pkgs debian-repo system-apps usbstick FORCE
	@test "$(BOARD)" = wyse || { echo "the browser desktop test runs on BOARD=wyse"; exit 1; }
	@test "$(DEBIAN_ARCH)" = amd64 || { echo "and with DEBIAN_ARCH=amd64, the browser of this board"; exit 1; }
	@rm -rf $(FIREFOX_APP_DIR)
	@mkdir -p $(FIREFOX_APP_DIR)
	python3 -I scripts/mkstick.py $(FIREFOX_APP_DIR)/stick.img --size-mib $(FIREFOX_CARD_MIB) \
	  EFI/BOOT/BOOTX64.EFI=uefi/target/uefi/x86_64-unknown-uefi/release/bramble-uefi.efi \
	  bramble-wyse.img=$(WYSE_IMG) bramble-firmware.cpio=$(dir $(USBSTICK))bramble-firmware.cpio \
	  bramble-packages.cpio=$(dir $(USBSTICK))bramble-packages.cpio
	python3 -I scripts/wyse-firefox-app-test.py --stick $(FIREFOX_APP_DIR)/stick.img \
	  --kernel $(WYSE_IMG) --cpio $(dir $(WYSE_IMG))bramble-firmware.cpio \
	  --app $(DEBIAN_DIR)/pkg/firefox.app \
	  --deb "$(DEBIAN_DIR)/pkg/debian-*.pkg" --repo $(DEBIAN_REPO_LOCAL)/index \
	  --out $(FIREFOX_APP_DIR)/shots

# Mail on the desktop: `pkg install thunderbird` from this tree's signed repository, an account set
# up in its own form against a provider the script plays, mail read, sent and pushed, a second
# start, and Firefox next to it.
#
# Needs the amd64 Debian tree: make BOARD=wyse DEBIAN_ARCH=amd64 test-wyse-thunderbird
# test-wyse-thunderbird-stick does all of the building, so that a turn at the emulator holds the
# boot alone.
THUNDERBIRD_APP_DIR := build/wyse/tbapp
test-wyse-thunderbird-stick: debian-firefox-pkgs debian-thunderbird-pkgs system-apps usbstick FORCE
	@test "$(BOARD)" = wyse || { echo "the mail desktop test runs on BOARD=wyse"; exit 1; }
	@test "$(DEBIAN_ARCH)" = amd64 || { echo "and with DEBIAN_ARCH=amd64, the programs of this board"; exit 1; }
	$(MAKE) --no-print-directory debian-repo
	@rm -rf $(THUNDERBIRD_APP_DIR)
	@mkdir -p $(THUNDERBIRD_APP_DIR)
	python3 -I scripts/mkstick.py $(THUNDERBIRD_APP_DIR)/stick.img --size-mib $(FIREFOX_CARD_MIB) \
	  EFI/BOOT/BOOTX64.EFI=uefi/target/uefi/x86_64-unknown-uefi/release/bramble-uefi.efi \
	  bramble-wyse.img=$(WYSE_IMG) bramble-firmware.cpio=$(dir $(USBSTICK))bramble-firmware.cpio \
	  bramble-packages.cpio=$(dir $(USBSTICK))bramble-packages.cpio

test-wyse-thunderbird: test-wyse-thunderbird-stick FORCE
	python3 -I scripts/wyse-thunderbird-app-test.py --stick $(THUNDERBIRD_APP_DIR)/stick.img \
	  --kernel $(WYSE_IMG) --cpio $(dir $(WYSE_IMG))bramble-firmware.cpio \
	  --repo $(DEBIAN_REPO) --out $(THUNDERBIRD_APP_DIR)/shots

# Multicast on the wire (mcast2): one boot of the Wyse with this script's Python program as the
# only other machine on the link, `cmulticast.app` running in the guest, and every frame the guest
# puts on the link read back as it is. Needs the stage 3 stick, which is the image that carries the
# program: make BOARD=wyse test-stage3 STAGE3_ONLY=cmulticast first.
test-wyse-multicast: FORCE
	@test -f build/wyse/stage3-stick.img || { echo "build the stage 3 stick first: make BOARD=wyse test-stage3 STAGE3_ONLY=cmulticast"; exit 1; }
	@$(call text_stick,build/wyse/stage3-stick.img)
	python3 -I scripts/wyse-multicast-test.py --stick build/wyse/stage3-stick-text.img --smp $(SMP) --keep-log $(CURDIR)/build/wyse/multicast.log

# Stage 1 step 10: `reboot` restarts the machine; QEMU runs without -no-reboot
# and a second `bramble-uefi: starting` after the reset is the proof.
test-wyse-reboot: FORCE
	@$(MAKE) --no-print-directory usbstick && python3 -I scripts/wyse-reboot-test.py $(USBSTICK) --timeout 240 --smp $(SMP) --keep-log $(CURDIR)/build/wyse/reboot.log

# Stage 2 persistence (s2-storage.md): a stick of its own carrying a
# wyse-savetest kernel, so the everyday stick never has the test hook. The
# checker's --persist phase proves the two-boot round trip: boot 1 reads the
# stored dock_size and writes 0.8, boot 2 must read 0.8 back.
SAVETEST_STICK := build/wyse/stick-savetest.img
test-stage2-persist: FORCE
	@$(MAKE) --no-print-directory BOARD=wyse EXTRA_FEATURES=,wyse-savetest TARGET_DIR=target/wyse-savetest WYSE_IMG=build/wyse/bramble-wyse-savetest.img USBSTICK=$(SAVETEST_STICK) usbstick
	# Stamp the savetest marker into the stick's FAT32 root (LBA 2048): the
	# hook is compile-time, so the checker tells the two stick kernels apart
	# by this file, and --persist on an unmarked stick stays INCONCLUSIVE.
	@printf 'wyse-savetest hook stick\n' > $(SAVETEST_STICK).marker
	@python3 -I scripts/fatput.py $(SAVETEST_STICK) 2048 $(SAVETEST_STICK).marker wyse-savetest.txt
	@rm -f $(SAVETEST_STICK).marker
	@$(call text_stick,$(SAVETEST_STICK))
	@python3 -I scripts/wyse-stage2-test.py $(SAVETEST_STICK:.img=-text.img) --persist --timeout 900 --smp $(SMP) --keep-log $(CURDIR)/build/wyse/stage2-persist.log

SMP ?= 4

run: $(if $(filter wyse,$(BOARD)),$(USBSTICK),$(RUN_IMG))
ifeq ($(BOARD),wyse)
	@V=$$(mktemp); cp $(OVMF_VARS) $$V; \
	scripts/qemu-test.sh 90 qemu-system-x86_64 -M q35 -m 2G -smp 4 -display none -serial stdio -no-reboot \
		-drive if=pflash,format=raw,readonly=on,file=$(OVMF_CODE) \
		-drive if=pflash,format=raw,file=$$V \
		-device qemu-xhci -drive if=none,id=stick,format=raw,file=$(USBSTICK),snapshot=on -device usb-storage,drive=stick,bootindex=0 \
		-device isa-debug-exit,iobase=0xf4,iosize=0x04; \
	rc=$$?; rm -f $$V; exit $$rc
else
	@test -n "$(HAS_QEMU)" || $(NO_QEMU)
	$(QEMU) -kernel $(call BOOT,qemu) $(USB_$(BOARD))
endif

test: $(TEST_IMG)
	@test -n "$(HAS_QEMU)" || $(NO_QEMU)
	scripts/qemu-test.sh 30 $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) < /dev/null

test-input: $(TEST_IMG)
	@test -n "$(USB_$(BOARD))" || { echo "no QEMU USB set-up for $(BOARD)"; exit 1; }
	python3 -I scripts/input-test.py $(HOTPLUG_$(BOARD)) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

test-net: $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the network test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/net-test.py $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

test-mdns: FORCE
	@test "$(BOARD)" = wyse || { echo "the name service test runs on BOARD=wyse"; exit 1; }
	@test -f $(USBSTICK) || { echo "build the stick first: make BOARD=wyse usbstick"; exit 1; }
	@$(call text_stick,$(USBSTICK))
	python3 -I scripts/mdns-test.py --stick $(USBSTICK:.img=-text.img) --smp $(SMP) --keep-log $(CURDIR)/build/wyse/mdns-test.log

test-netfs: $(if $(filter wyse,$(BOARD)),$(WYSE_TEST_IMG),$(TEST_IMG))
ifeq ($(BOARD),wyse)
	python3 -I scripts/wyse-run.py --label netfs --size-mib 64 --lazy -- \
	  python3 -I scripts/netfs-test.py @QEMU@
else
	@test "$(BOARD)" = virt || { echo "the network share test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/netfs-test.py $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))
endif

test-ipv6: pack $(if $(filter wyse,$(BOARD)),$(WYSE_TEST_IMG),$(TEST_IMG))
	@mkdir -p build/linux build/ipv6-apps
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/cnet6/main.c -o build/linux/cnet6
	@$(PACK) build/linux/cnet6 build/ipv6-apps/cnet6.app --name cnet6 --version 1.0 --permissions network
	python3 -I scripts/mkcpio.py build/ipv6.cpio apps=build/ipv6-apps
ifeq ($(BOARD),wyse)
	python3 -I scripts/wyse-run.py --label ipv6 --cpio $(CURDIR)/build/ipv6.cpio --size-mib 64 -- \
	  python3 -I scripts/ipv6-test.py @QEMU@
else
	@test "$(BOARD)" = virt || { echo "the IPv6 test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/ipv6-test.py $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/ipv6.cpio,addr=$(INITRD_$(BOARD)),force-raw=on
endif

# A /dev/net/tun interface answered by a program inside the tunnel: addresses,
# routes, MTU, ping, HTTP, pf on the tunnel by name, root-only open, and the
# interface dying with the descriptor that owned it.
test-tun: pack launchd $(if $(filter wyse,$(BOARD)),$(WYSE_TEST_IMG),$(TEST_IMG))
	@mkdir -p build/linux build/tun-apps
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 -Wall user/linux/ctun/main.c -o build/linux/ctun
	@$(PACK) build/linux/ctun build/tun-apps/ctun.app --name ctun --version 1.0 --permissions network,accounts
	@$(PACK) build/linux/ctun build/tun-apps/ctun0.app --name ctun0 --version 1.0
	python3 -I scripts/mkcpio.py build/tun.cpio apps=build/tun-apps system=$(SYSTEM_DIR)
ifeq ($(BOARD),wyse)
	python3 -I scripts/wyse-run.py --label tun --cpio $(CURDIR)/build/tun.cpio --size-mib 64 -- \
	  python3 -I scripts/tun-test.py @QEMU@
else
	@test "$(BOARD)" = virt || { echo "the tunnel test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/tun-test.py $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/tun.cpio,addr=$(INITRD_$(BOARD)),force-raw=on
endif

WG_CRATE := user/linux/wireguardd
WG_BIN := $(WG_CRATE)/target/$(USER_TRIPLE_$(BOARD))/release
# ring's bundled cc-rs is older than zig's musl target names and older than the host
# ar's ELF patience: the shim in front of zig fixes the triples and zig's archiver
# takes the objects. SHIM_TARGET is the default the shim adds for probe calls.
test-wg: pack launchd $(if $(filter wyse,$(BOARD)),$(WYSE_TEST_IMG),$(TEST_IMG))
	@mkdir -p build/linux build/wg-apps
	@cd $(WG_CRATE) && SHIM_TARGET=$(ZIG_TRIPLE_$(BOARD)) PATH="$(CURDIR)/$(WG_CRATE)/build-tool/shim:$$PATH" CARGO_NET_OFFLINE=true $(CARGO) $(APP_BUILD) -q || exit 1
	@cd scripts/wgpeer && SHIM_TARGET=$(ZIG_TRIPLE_$(BOARD)) CC_$(subst -,_,$(USER_TRIPLE_$(BOARD)))="zig cc" PATH="$(CURDIR)/$(WG_CRATE)/build-tool/shim:$$PATH" CARGO_NET_OFFLINE=true $(CARGO) $(APP_BUILD) -q || exit 1
	@for t in wireguardd wg wg-quick wireguardctl wgpeer; do case $$t in wg-quick|wireguardctl) p="network,shell";; *) p="network";; esac; b=$(WG_BIN)/$$t; [ $$t = wgpeer ] && b=scripts/wgpeer/target/$(USER_TRIPLE_$(BOARD))/release/wgpeer; $(PACK) $$b build/wg-apps/$$t.app --name $$t --version 1.0 --launchpad no --stack 1M --permissions $$p > /dev/null || exit 1; done
	@cd scripts/wgpush && SHIM_TARGET=$(ZIG_TRIPLE_$(BOARD)) PATH="$(CURDIR)/$(WG_CRATE)/build-tool/shim:$$PATH" CARGO_NET_OFFLINE=true $(CARGO) $(APP_BUILD) -q || exit 1
	@$(PACK) scripts/wgpush/target/$(USER_TRIPLE_$(BOARD))/release/wgpush build/wg-apps/wgpush.app --name wgpush --version 1.0 --launchpad no --stack 1M --permissions network > /dev/null || exit 1
	@cd sdk/apps/wireguard && $(CURDIR)/$(PACK_APP) $(APP_BUILD) > /dev/null || exit 1
	@cp sdk/apps/wireguard/wireguard.app build/wg-apps/wireguard.app
	@$(MAKE) wireguard-pkg BOARD=$(BOARD) > /dev/null
	@$(PACK) $(LAUNCHD_BIN)/launchd $(SYSTEM_DIR)/launchd.app --name launchd --version 1.0.0 --launchpad no --stack 1M --permissions $(PERMS_launchd) > /dev/null
	python3 -I scripts/mkcpio.py build/wg.cpio apps=build/wg-apps system=$(SYSTEM_DIR) usr=@build/wg-img/usr daemons=build/wg-img-daemons

ifeq ($(BOARD),wyse)
	@python3 -I scripts/wyse-run.py --label wg --cpio $(CURDIR)/build/wg.cpio --size-mib 64 -- \
	  python3 -I scripts/wg-test.py @QEMU@
else
	@test "$(BOARD)" = virt || { echo "the wireguard test runs on BOARD=virt or wyse"; exit 1; }
	@env python3 -I scripts/wg-test.py $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/wg.cpio,addr=$(INITRD_$(BOARD)),force-raw=on
endif

# The package: the app, the four programs, the manual pages, the licence texts of
# the crates inside it, the boot job (off), and a configuration kept from anyone
# but root. Install it, drop a real peer into /etc/wireguard/wg0.conf, and the
# tunnel is up with the next boot. The window is a package of its own, `wireguard-app`,
# because the repository can only put an application where the Launchpad looks by
# installing a `.app`, and the tools package names it as a dependency, so one
# `pkg install wireguard` brings both. The same folder is what the catalogue is
# packed from, so `wireguard-pkg` lays both down where the repository build looks
# for them, with the version beside each.
.PHONY: wireguard-pkg
WG_VERSION := 1.0
WG_MAN := wg.8 wg-quick.8 wireguardd.8 wireguardctl.8
wireguard-pkg: pack
	@rm -rf build/wg-pkg build/wireguard-app-$(BOARD).app && mkdir -p build/linux build/wg-pkg/usr/bin build/wg-pkg/usr/etc/wireguard build/wg-pkg/usr/Library/LaunchDaemons build/wg-pkg/usr/share/man/man8
	@cd $(WG_CRATE) && SHIM_TARGET=$(ZIG_TRIPLE_$(BOARD)) PATH="$(CURDIR)/$(WG_CRATE)/build-tool/shim:$$PATH" CARGO_NET_OFFLINE=true $(CARGO) $(APP_BUILD) -q || exit 1
	@for t in wireguardd wg wg-quick wireguardctl; do case $$t in wg-quick|wireguardctl) p="network,shell";; *) p="network";; esac; $(PACK) $(WG_BIN)/$$t build/wg-pkg/usr/bin/$$t --name $$t --version $(WG_VERSION) --stack 1M --permissions $$p > /dev/null || exit 1; chmod 755 build/wg-pkg/usr/bin/$$t; done
	@cd sdk/apps/wireguard && $(CURDIR)/$(PACK_APP) $(APP_BUILD) > /dev/null || exit 1
	@$(PACK) sdk/apps/wireguard/target/$(USER_TRIPLE_$(BOARD))/release/wireguard build/wireguard-app-$(BOARD).app --name wireguard-app --version $(WG_VERSION) --title WireGuard --group Utilities --icon sdk/apps/wireguard/icon.png --stack 1M --permissions window,shell,home,drives > /dev/null || exit 1
	@install -m 644 system/wireguard/wg0.conf build/wg-pkg/usr/etc/wireguard/wg0.conf
	@install -m 644 system/wireguard/com.wireguard.wg0.plist build/wg-pkg/usr/Library/LaunchDaemons/com.wireguard.wg0.plist
	@for p in $(WG_MAN); do install -m 644 docs/man/man8/$$p build/wg-pkg/usr/share/man/man8/$$p || exit 1; done
	@rm -rf build/wg-pkg/usr/share/licenses/wireguard
	@python3 -I scripts/crate-notices.py --pkg-out build/wg-pkg/usr/share/licenses/wireguard --program wireguard > /dev/null || exit 1
	@install -m 644 LICENSE build/wg-pkg/usr/share/licenses/wireguard/bramble-mit.txt
	@$(PACK) --kind files build/wg-pkg build/wireguard-$(BOARD).pkg --name wireguard --version $(WG_VERSION) --depends wireguard-app --arch $(if $(filter wyse,$(BOARD)),x86_64,aarch64)
	@mkdir -p $(REPO_PORTS_DIR) && rm -f $(REPO_PORTS_DIR)/wireguard.pkg $(REPO_PORTS_DIR)/wireguard-app.app
	@cp build/wireguard-$(BOARD).pkg $(REPO_PORTS_DIR)/wireguard.pkg && echo $(WG_VERSION) > $(REPO_PORTS_DIR)/wireguard.version
	@cp build/wireguard-app-$(BOARD).app $(REPO_PORTS_DIR)/wireguard-app.app && echo $(WG_VERSION) > $(REPO_PORTS_DIR)/wireguard-app.version
	@rm -rf build/wg-img build/wg-img-daemons && mkdir -p build/wg-img/usr/share/wireguard build/wg-img-daemons
	@cp build/wireguard-$(BOARD).pkg build/wg-img/usr/share/wireguard/wireguard.pkg
	@cp build/wireguard-app-$(BOARD).app build/wg-img/usr/share/wireguard/wireguard-app.app
	@for t in wireguardd wg wg-quick; do case $$t in wg-quick) p="network,shell";; *) p="network";; esac; $(PACK) $(WG_BIN)/$$t $(SYSTEM_DIR)/$$t.app --name $$t --version $(WG_VERSION) --launchpad no --stack 1M --permissions $$p > /dev/null || exit 1; done
	@sed 's#/usr/bin/wg-quick#/System/Library/CoreServices/wg-quick.app#' system/wireguard/com.wireguard.wg0.plist > build/wg-img-daemons/com.wireguard.wg0.plist

# The install test: the package out of a repository on this Mac, signed with a key
# made for the run. The machine is given `launchd` and its tools, the manual page
# readers, and the test peer, and nothing else of WireGuard, so every program the
# test finds afterwards is one `pkg install` put there. The peer lives in the initrd
# because the tunnel needs a second end, not because the package does.
.PHONY: test-wg-pkg
test-wg-pkg: wireguard-pkg launchd mandoc less $(if $(filter wyse,$(BOARD)),$(WYSE_TEST_IMG),$(TEST_IMG))
	@rm -rf build/wg-test-apps build/wg-test-system && mkdir -p build/linux build/wg-test-apps build/wg-test-system
	@cd scripts/wgpeer && SHIM_TARGET=$(ZIG_TRIPLE_$(BOARD)) CC_$(subst -,_,$(USER_TRIPLE_$(BOARD)))="zig cc" PATH="$(CURDIR)/$(WG_CRATE)/build-tool/shim:$$PATH" CARGO_NET_OFFLINE=true $(CARGO) $(APP_BUILD) -q || exit 1
	@$(PACK) scripts/wgpeer/target/$(USER_TRIPLE_$(BOARD))/release/wgpeer build/wg-test-apps/wgpeer.app --name wgpeer --version 1.0 --launchpad no --stack 1M --permissions network > /dev/null || exit 1
	@for a in man makewhatis mandoc less; do cp $(APPS_DIR)/$$a.app build/wg-test-apps/ || exit 1; done
	@# The system half of a machine: the supervisor and the commands it comes with,
	@# minus the WireGuard programs, which are what the install is supposed to bring.
	@cp -R $(SYSTEM_DIR)/* build/wg-test-system/
	@rm -f build/wg-test-system/wireguardd.app build/wg-test-system/wg.app build/wg-test-system/wg-quick.app
	@python3 -I scripts/mkcpio.py build/wg-pkg-test.cpio apps=build/wg-test-apps system=build/wg-test-system
ifeq ($(BOARD),wyse)
	@python3 -I scripts/wyse-run.py --label wgpkg --cpio $(CURDIR)/build/wg-pkg-test.cpio --size-mib 64 --lazy -- \
	  python3 -I scripts/wg-pkg-install-test.py build/wireguard-wyse.pkg --arch x86_64 --app build/wireguard-app-wyse.app --peer build/wg-test-apps/wgpeer.app --pre-sleep 60 @QEMU@
else
	@test "$(BOARD)" = virt || { echo "the package install test runs on BOARD=virt or wyse"; exit 1; }
	@python3 -I scripts/wg-pkg-install-test.py build/wireguard-$(BOARD).pkg --arch aarch64 --app build/wireguard-app-$(BOARD).app --peer build/wg-test-apps/wgpeer.app $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/wg-pkg-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on
endif

test-kgaps: pack $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the kernel gaps test runs on BOARD=virt"; exit 1; }
	@mkdir -p build/linux build/kgaps-apps
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/ckgaps/main.c -o build/linux/ckgaps
	@$(PACK) build/linux/ckgaps build/kgaps-apps/ckgaps.app --name ckgaps --version 1.0 --permissions home,network,shell
	@$(PACK) build/linux/ckgaps build/kgaps-apps/ckhome.app --name ckhome --version 1.0 --permissions home
	@$(PACK) build/linux/ckgaps build/kgaps-apps/ckids.app --name ckids --version 1.0 --permissions home,shell,accounts
	python3 -I scripts/mkcpio.py build/kgaps.cpio apps=build/kgaps-apps
	python3 -I scripts/kgaps-test.py $(subst -m 512M,-m 2G,$(QEMU)) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/kgaps.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-smpstress: pack $(TEST_IMG)
	@test "$(BOARD)" = virt || test "$(BOARD)" = pi3 || { echo "the stress test runs on BOARD=virt and BOARD=pi3"; exit 1; }
	@mkdir -p build/linux build/smpstress-apps
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/smpstress/main.c -o build/linux/smpstress
	@$(PACK) build/linux/smpstress build/smpstress-apps/smpstress.app --name smpstress --version 1.0 --permissions home,network
	python3 -I scripts/mkcpio.py build/smpstress.cpio apps=build/smpstress-apps
	python3 -I scripts/smpstress-test.py $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/smpstress.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-smpthreads: pack $(TEST_IMG)
	@test "$(BOARD)" = virt || test "$(BOARD)" = pi3 || { echo "the threads test runs on BOARD=virt and BOARD=pi3"; exit 1; }
	@mkdir -p build/linux build/smpthreads-apps
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/smpthreads/main.c -o build/linux/smpthreads
	@$(PACK) build/linux/smpthreads build/smpthreads-apps/smpthreads.app --name smpthreads --version 1.0
	python3 -I scripts/mkcpio.py build/smpthreads.cpio apps=build/smpthreads-apps
	python3 -I scripts/smpthreads-test.py $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/smpthreads.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

# plan 3.3: what a clock read costs with and without the mapped image. The
# aarch64 boards boot the test kernel through this script; the Wyse goes through
# its own harness and the same script only parses the transcript, so one set of
# thresholds judges both.
.PHONY: vdso test-vdso test-vdso-host
test-vdso: vdso apps $(TEST_IMG)
	@test "$(BOARD)" != wyse || { echo "on the Wyse the same measurement runs through the stick: make BOARD=wyse test-vdso-wyse"; exit 1; }
	$(if $(HAS_QEMU),:,$(NO_QEMU))
	@python3 -I scripts/mkcpio.py $(APPS_CPIO) apps=$(APPS_DIR) apps=build/vdso-apps
	python3 -I scripts/vdso-test.py --calls 200000 $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=$(APPS_CPIO),addr=$(INITRD_$(BOARD)),force-raw=on

test-vdso-wyse: usbstick
	@mkdir -p build/vdso
	python3 -I scripts/wyse-boot-test.py $(USBSTICK) --login --send "cvdso 200000" --keep-log build/vdso/wyse.log
	@python3 -I scripts/vdso-test.py --log build/vdso/wyse.log

test-vdso-host:
	cd tools/vdso-host && $(CARGO) test --release --target $(HOST)

.PHONY: test-seccomp test-seccomp-firefox

test-seccomp: pack $(TEST_IMG)
	@test "$(BOARD)" = virt || test "$(BOARD)" = pi3 || { echo "the seccomp test runs on BOARD=virt and BOARD=pi3"; exit 1; }
	@mkdir -p build/linux build/seccomp-apps
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/cseccomp/main.c -o build/linux/cseccomp
	@$(PACK) build/linux/cseccomp build/seccomp-apps/cseccomp.app --name cseccomp --version 1.0 --permissions home,accounts
	python3 -I scripts/mkcpio.py build/seccomp.cpio apps=build/seccomp-apps
	python3 -I scripts/seccomp-test.py $(BOARD) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/seccomp.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

SIGCHLD_APP = zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/csigchld/main.c -o build/linux/csigchld && $(PACK) build/linux/csigchld build/sigchld-apps/csigchld.app --name csigchld --version 1.0 --permissions home,shell

test-sigchld: zsh pack $(TEST_IMG)
	@test "$(BOARD)" = virt || test "$(BOARD)" = pi3 || { echo "the SIGCHLD test runs on BOARD=virt and BOARD=pi3"; exit 1; }
	@mkdir -p build/linux build/sigchld-apps
	$(SIGCHLD_APP)
	python3 -I scripts/mkcpio.py build/sigchld.cpio apps=build/sigchld-apps usr=@$(PORTS_USR)
	python3 -I scripts/sigchld-test.py $(BOARD) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/sigchld.cpio,addr=$(INITRD_$(BOARD)),force-raw=on
	@if [ "$(BOARD)" = pi3 ]; then $(MAKE) --no-print-directory test-sigchld-gui BOARD=pi3 GPU=sim; fi

test-sigchld-gui: zsh pack system-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the SIGCHLD Terminal test runs on BOARD=pi3"; exit 1; }
	@mkdir -p build/linux build/sigchld-apps
	$(SIGCHLD_APP)
	python3 -I scripts/mkcpio.py build/sigchld-gui.cpio apps=build/sigchld-apps system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) usr=@$(PORTS_USR)
	python3 -I scripts/sigchld-test.py terminal $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/sigchld-gui.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

WEBKERN_DIR := build/webkern
WEBKERN_SRC := $(wildcard user/linux/webkern/*.c)

test-webkern:
	@$(MAKE) --no-print-directory webkern-run BOARD=virt
	@$(MAKE) --no-print-directory webkern-run BOARD=pi3

webkern-run: $(TEST_IMG)
	@test "$(BOARD)" = virt || test "$(BOARD)" = pi3 || { echo "the WebKit kernel test runs on BOARD=virt and BOARD=pi3"; exit 1; }
	@test -f $(LDSO) || { echo "run make devtools first"; exit 1; }
	@mkdir -p $(WEBKERN_DIR)/usr/bin $(WEBKERN_DIR)/usr/lib
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIC -shared -O2 user/linux/webkern/lib/wkbig.c -o $(WEBKERN_DIR)/usr/lib/libwkbig.so
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -dynamic -O2 $(WEBKERN_SRC) user/linux/webkern/jitnote.S -o $(WEBKERN_DIR)/usr/bin/webkern
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -dynamic -O2 $(WEBKERN_SRC) -o $(WEBKERN_DIR)/usr/bin/webkern-nojit
	python3 -I scripts/mkcpio.py build/webkern.cpio lib/ld-musl-aarch64.so.1=$(LDSO) usr=@$(WEBKERN_DIR)/usr
	python3 -I scripts/webkern-test.py $(BOARD) $(subst -m 512M,-m 1G,$(QEMU)) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/webkern.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

NODE_WORK := build/node

node: pack
	@mkdir -p $(NODE_WORK)/pkg
	@sh sdk/ports/node/build.sh $(abspath $(NODE_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(NODE_WORK)/pkg)

test-node: node $(TEST_IMG)
	@test "$(BOARD)" = virt || test "$(BOARD)" = pi3 || { echo "the Node test runs on BOARD=virt and BOARD=pi3"; exit 1; }
	python3 -I scripts/mkcpio.py build/node-test.cpio usr=@$(NODE_WORK)/stage/node/usr usr/lib/nodetest=@user/linux/nodetest
	python3 -I scripts/node-test.py $(BOARD) $(subst -m 512M,-m $(if $(filter virt,$(BOARD)),2G,1G),$(QEMU)) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/node-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

.PHONY: test-bigpkg

test-bigpkg: pack system-apps $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the large package test runs on BOARD=virt"; exit 1; }
	cd tools/bigpkg-host && $(CARGO) test --release --target $(HOST)
	@$(MAKE) --no-print-directory BOARD=pi3 build/pi3/kernel8-test.img
	@$(MAKE) --no-print-directory BOARD=pi3 GPU=sim build/pi3/kernel8-gui-gpusim.img
	python3 -I scripts/mkcpio.py build/bigpkg-app.cpio system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR)
	python3 -I scripts/bigpkg-test.py $(PACK) $(NODE_WORK)/pkg $(subst -m 512M,-m 2G,$(QEMU)) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) \
	    -- qemu-system-aarch64 $(QEMU_pi3) -display none -serial stdio -semihosting-config enable=on,target=native -kernel build/pi3/kernel8-test.img $(USB_pi3) \
	    -- qemu-system-aarch64 $(QEMU_pi3) -display none -serial stdio -kernel build/pi3/kernel8-gui-gpusim.img $(USB_pi3) -device loader,file=build/bigpkg-app.cpio,addr=$(INITRD_pi3),force-raw=on

# The Debian architecture the trees are built for: arm64 (the default, the Pi
# path) or amd64 (the Wyse). The amd64 trees land in build/debian-amd64 so the
# two never mix; the cache and the docker steps follow the arch. The amd64
# configure/run steps need docker with an amd64 platform; without it, build
# still works and configure is skipped (see debian-configure-if).
DEBIAN_ARCH ?= arm64
# The Debian multiarch folder name, for the few files we put into the tree
# ourselves and which name a library directory.
MULTIARCH_arm64 := aarch64-linux-gnu
MULTIARCH_amd64 := x86_64-linux-gnu
MULTIARCH_armhf := arm-linux-gnueabihf
# The glibc target of the Debian architecture in force, for the host-side zig
# builds of the sound probes below.
DEBIAN_GNU_amd64 := x86_64-linux-gnu.2.41
DEBIAN_GNU_arm64 := aarch64-linux-gnu.2.41
# The OSS and ALSA probes, with the plain OSS tone program they exercise. zig
# carries the Linux sound headers itself, so all of this runs on the host for
# either Debian architecture; alsaossplay links against the Firefox tree's own
# libasound, so it needs that tree (make debian-firefox first) and is skipped
# without it. osstone is built once, static, as before.
define sound_probes
	cd $(DEBIAN_DIR)/gt && zig cc -target $(DEBIAN_GNU_$(DEBIAN_ARCH)) -O2 -fPIE -pie -o out/ossmix $(CURDIR)/user/linux/glibctest/ossmix.c
	cd $(DEBIAN_DIR)/gt && zig cc -target $(DEBIAN_GNU_$(DEBIAN_ARCH)) -O2 -fPIE -pie -o out/dspprobe $(CURDIR)/user/linux/glibctest/dspprobe.c
	@test -e $(DEBIAN_DIR)/firefox/usr/lib/$(MULTIARCH_$(DEBIAN_ARCH))/libasound.so.2 || echo "alsaossplay: no libasound in the Firefox tree; make debian-firefox first" >&2
	-if [ -e $(DEBIAN_DIR)/firefox/usr/lib/$(MULTIARCH_$(DEBIAN_ARCH))/libasound.so.2 ]; then cd $(DEBIAN_DIR)/gt && zig cc -target $(DEBIAN_GNU_$(DEBIAN_ARCH)) -O2 -fPIE -pie -o out/alsaossplay $(CURDIR)/user/linux/glibctest/alsaossplay.c $(CURDIR)/$(DEBIAN_DIR)/firefox/usr/lib/$(MULTIARCH_$(DEBIAN_ARCH))/libasound.so.2; fi
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/osstone/main.c -o $(GLIBC_TEST_DIR)/usr/lib/glibctest/osstone
endef
ifeq ($(DEBIAN_ARCH),arm64)
DEBIAN_DIR := build/debian
else
DEBIAN_DIR := build/debian-$(DEBIAN_ARCH)
endif
DEBROOT := python3 -I scripts/debroot.py
DEBIAN_CACHE := $(DEBIAN_DIR)/cache
DEBIAN_LOCALES := C.UTF-8 en_US.UTF-8 en_GB.UTF-8 pl_PL.UTF-8
DEBIAN_VERSION := 13.8
GLIBC_TEST_DIR := build/glibctest
GLIBC_TEST_SRC := $(wildcard user/linux/glibctest/*)
GLIBC_NET_pi3 := -device usb-net,netdev=n0 -netdev user,id=n0

debian-sdk: $(DEBIAN_DIR)/sdk.built

# Configure needs docker to chroot into the tree. Probe the daemon with a
# bounded socket connect (docker version hangs when the socket is dead). When
# docker is missing (this sandbox refuses it), skip the chroot instead of
# failing the build: the tree then has no generated locales or cache
# refreshes, which the report states.
DOCKER_SOCK := $(patsubst unix://%,%,$(shell docker context inspect --format '{{.Endpoints.docker.Host}}' 2>/dev/null))
DEBIAN_DOCKER := $(if $(shell python3 -c "import socket,os,sys; s=socket.socket(socket.AF_UNIX); s.settimeout(1); sys.exit(0 if s.connect_ex(os.path.expanduser('$(DOCKER_SOCK)'))==0 else 1)" 2>/dev/null),1,0)
# The amd64 trees are never configured in Docker (no amd64 chroot without
# emulation, and the Wyse port is built without Docker): the locale and cache
# steps are left to the guest, see docs/glibc.md.
ifeq ($(DEBIAN_ARCH),amd64)
DEBIAN_DOCKER := 0
endif

$(DEBIAN_DIR)/sdk.built: sdk/debian/sdk.list scripts/debroot.py scripts/debroot-configure.sh
	$(DEBROOT) build --arch $(DEBIAN_ARCH) --cache $(DEBIAN_CACHE) --out $(DEBIAN_DIR)/sdk sdk/debian/sdk.list
	$(if $(filter 1,$(DEBIAN_DOCKER)),$(DEBROOT) configure $(DEBIAN_DIR)/sdk,@echo "debroot: docker not found, configure skipped (no locales, no caches)")
	touch $@

ifeq ($(DEBIAN_ARCH),arm64)

$(DEBIAN_DIR)/python3.13: $(DEBIAN_DIR)/sdk.built sdk/debian/python3-launcher.c
	@rm -rf $(DEBIAN_DIR)/work && mkdir -p $(DEBIAN_DIR)/work
	cp sdk/debian/python3-launcher.c $(DEBIAN_DIR)/work/
	$(DEBROOT) run $(DEBIAN_DIR)/sdk $(DEBIAN_DIR)/work "gcc -O2 -fPIE -pie -I/usr/include/python3.13 -I/usr/include/aarch64-linux-gnu/python3.13 python3-launcher.c -o python3.13 -lpython3.13"
	cp $(DEBIAN_DIR)/work/python3.13 $@

else

# amd64: no Docker, so the launcher is built with zig against glibc 2.41 (the
# symbol versions of trixie's libc6) and a stub libpython with the real soname.
$(DEBIAN_DIR)/python3.13: sdk/debian/python3-launcher-amd64.c sdk/debian/libpython-stub.c
	@mkdir -p $(DEBIAN_DIR)/work
	zig cc -target x86_64-linux-gnu.2.41 -shared -Wl,-soname,libpython3.13.so.1.0 -o $(DEBIAN_DIR)/work/libpython3.13.so.1.0 sdk/debian/libpython-stub.c
	zig cc -target x86_64-linux-gnu.2.41 -s -O2 -fPIE -pie -o $@ sdk/debian/python3-launcher-amd64.c $(DEBIAN_DIR)/work/libpython3.13.so.1.0

endif

DEBIAN_LISTS_base := sdk/debian/base.list
DEBIAN_LISTS_gtk := sdk/debian/base.list sdk/debian/gtk.list
DEBIAN_LISTS_firefox := sdk/debian/base.list sdk/debian/gtk.list sdk/debian/firefox.list
DEBIAN_LISTS_thunderbird := sdk/debian/base.list sdk/debian/gtk.list sdk/debian/thunderbird.list
DEBIAN_LISTS_gui := sdk/debian/gtk.list

define DEBIAN_TREE
$(DEBIAN_DIR)/$(1).built: $(DEBIAN_DIR)/python3.13 scripts/debroot.py scripts/debroot-configure.sh $(DEBIAN_LISTS_$(1))
	$(DEBROOT) build --arch $(DEBIAN_ARCH) --cache $(DEBIAN_CACHE) --out $(DEBIAN_DIR)/$(1) $(DEBIAN_LISTS_$(1))
	if [ -e $(DEBIAN_DIR)/python3.13 ] && [ -e $(DEBIAN_DIR)/$(1)/usr/bin/python3.13 ]; then cp $(DEBIAN_DIR)/python3.13 $(DEBIAN_DIR)/$(1)/usr/bin/python3.13; fi
	$(if $(filter 1,$(DEBIAN_DOCKER)),$(DEBROOT) configure $(DEBIAN_DIR)/$(1) $(DEBIAN_LOCALES),@echo "debroot: docker not found, configure skipped (no locales, no caches)")
	$(if $(filter firefox,$(1)),sed -e 's/@MULTIARCH@/$(MULTIARCH_$(DEBIAN_ARCH))/' sdk/debian/asound.conf > $(DEBIAN_DIR)/$(1)/etc/asound.conf)
	touch $$@
endef
$(foreach t,base gtk firefox thunderbird gui,$(eval $(call DEBIAN_TREE,$(t))))

debian-base: $(DEBIAN_DIR)/base.built
debian-gtk: $(DEBIAN_DIR)/gtk.built
debian-firefox: $(DEBIAN_DIR)/firefox.built
debian-thunderbird: $(DEBIAN_DIR)/thunderbird.built
debian-gui: $(DEBIAN_DIR)/gui.built

# H.264 and AAC for Firefox: an FFmpeg of our own, decoders only, shared, in the
# directory Firefox searches without being told. The distro package cannot be
# used - its DT_NEEDED closure is 84 MiB of codecs and encoders a browser has no
# way to leave out - so the recipe below builds the same pinned source the other
# way round. firefox.list keeps its !libavcodec61 lines: the two must not meet.
FFMPEG_TUNE_amd64 := -O3 -march=goldmont
FFMPEG_TUNE_arm64 := -O3
$(DEBIAN_DIR)/firefox.ffmpeg.built: $(DEBIAN_DIR)/firefox.built sdk/debian/ffmpeg-firefox.sh sdk/ports/ffmpeg/build.sh
	FFMPEG_FIREFOX_WORK=$(DEBIAN_DIR)/ffmpeg-work sh sdk/debian/ffmpeg-firefox.sh $(DEBIAN_DIR)/ffmpeg-out $(DEBIAN_GNU_$(DEBIAN_ARCH)) "$(FFMPEG_TUNE_$(DEBIAN_ARCH))"
	@mkdir -p $(DEBIAN_DIR)/firefox/usr/lib/$(MULTIARCH_$(DEBIAN_ARCH)) $(DEBIAN_DIR)/firefox/usr/share/doc $(DEBIAN_DIR)/firefox/usr/share/common-licenses
	cp -a $(DEBIAN_DIR)/ffmpeg-out/usr/lib/lib*.so* $(DEBIAN_DIR)/firefox/usr/lib/$(MULTIARCH_$(DEBIAN_ARCH))/
	@test -e $(DEBIAN_DIR)/firefox/usr/share/common-licenses/LGPL-2.1 || cp $(DEBIAN_DIR)/ffmpeg-out/usr/share/common-licenses/LGPL-2.1 $(DEBIAN_DIR)/firefox/usr/share/common-licenses/
	cp -aR $(DEBIAN_DIR)/ffmpeg-out/usr/share/doc/lib* $(DEBIAN_DIR)/firefox/usr/share/doc/
	rm -rf $(DEBIAN_DIR)/ffmpeg-out
	touch $@
debian-firefox: $(DEBIAN_DIR)/firefox.ffmpeg.built

# Without Docker nobody ran the postinst scripts, so an amd64 tree has no ld.so.cache, no
# compiled glib schemas, no pixbuf loader list, no MIME database and no icon or font caches, and
# GTK does not draw a window while loaders.cache is missing. debroot-caches.py boots the tree in
# the guest and runs its own tools once, then puts the result in every tree that ships it, so the
# packs below see it. It does nothing when the caches are already there.
DEBIAN_CACHES := $(if $(filter amd64,$(DEBIAN_ARCH)),debian-caches)
debian-caches: scripts/debroot-caches.py scripts/debroot.py scripts/debroot-configure.sh
	@test "$(DEBIAN_ARCH)" = amd64 || { echo "debroot-caches.py is the amd64 stand-in for debroot configure"; exit 1; }
	@test -f $(WYSE_IMG) || { echo "run make BOARD=wyse usbstick first, the caches are made in that kernel"; exit 1; }
	@test -d build/x86_64/ports/usr || { echo "run make BOARD=wyse test-ports first, the guest needs zsh"; exit 1; }
	@test -e uefi/target/uefi/x86_64-unknown-uefi/release/bramble-uefi.efi || $(MAKE) --no-print-directory uefi-build
	python3 -I scripts/debroot-caches.py $(DEBIAN_DIR)/base $(DEBIAN_DIR)/gtk $(DEBIAN_DIR)/firefox

debian-pkgs: pack debian-base debian-gtk $(DEBIAN_CACHES)
	@rm -rf $(DEBIAN_DIR)/pkg
	$(DEBROOT) pack --pack $(PACK) --out $(DEBIAN_DIR)/pkg --name debian-base --version $(DEBIAN_VERSION) --summary "Debian 13 C library, shells, Python, Perl, Git and curl for glibc programs" $(DEBIAN_DIR)/base
	$(DEBROOT) pack --pack $(PACK) --out $(DEBIAN_DIR)/pkg --name debian-gtk --version $(DEBIAN_VERSION) --depends debian-base --lower $(DEBIAN_DIR)/base --summary "Debian 13 GTK 3 with its demo programs, icons and fonts" $(DEBIAN_DIR)/gtk
	cat $(DEBIAN_DIR)/pkg/debian-base.recipes $(DEBIAN_DIR)/pkg/debian-gtk.recipes > $(DEBIAN_DIR)/pkg/recipes

FIREFOX_VERSION := 153.5.1
# Parts changed since 153.5.1 was published: part 1 holds defaults/pref/bramble.js, which gained
# the title-bar and video settings on 20 Dec. Only that part goes up, so an upgrade is 35 MB.
FIREFOX_PART_VERSIONS := debian-firefox-1=153.5.1.1
# The repo record and the .app both name the CPU, and which one it is comes from the Debian
# architecture in force: the Wyse runs the amd64 browser, a Pi the arm64 one.
DEBIAN_REPO_ARCH_amd64 := x86_64
DEBIAN_REPO_ARCH_arm64 := aarch64
# A repository is for one machine, and `pkgrepo.py build --arch x86_64` puts its index and pool in
# an x86_64 subfolder of the folder it is given, while the aarch64 one stays at the top. Anything
# installing from it is pointed at the machine's own folder.
DEBIAN_REPO_LOCAL = $(if $(filter x86_64,$(DEBIAN_REPO_ARCH_$(DEBIAN_ARCH))),$(DEBIAN_REPO)/x86_64,$(DEBIAN_REPO))
FIREFOX_ARCH := $(if $(filter x86_64-%,$(ZIG_TRIPLE_$(BOARD))),x86_64,aarch64)
DEBIAN_REPO := $(DEBIAN_DIR)/repo
DEBIAN_REPO_KEY := $(DEBIAN_DIR)/repo.key
FIREFOX_ICON := $(DEBIAN_DIR)/firefox/usr/share/icons/hicolor/128x128/apps/firefox-esr.png

debian-firefox-pkgs: pack debian-firefox $(DEBIAN_CACHES)
	@mkdir -p $(DEBIAN_DIR)/pkg build/linux
	install -m 644 sdk/debian/firefox-prefs.js $(DEBIAN_DIR)/firefox/usr/lib/firefox-esr/defaults/pref/bramble.js
	$(DEBROOT) pack --pack $(PACK) --out $(DEBIAN_DIR)/pkg --name debian-firefox --version $(FIREFOX_VERSION) $(addprefix --part-version ,$(FIREFOX_PART_VERSIONS)) --depends debian-gtk --lower $(DEBIAN_DIR)/base --lower $(DEBIAN_DIR)/gtk --summary "Firefox ESR 153 from Debian 13" $(DEBIAN_DIR)/firefox
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 sdk/debian/firefox-launcher.c -o build/linux/firefox-launcher
	$(PACK) build/linux/firefox-launcher $(DEBIAN_DIR)/pkg/firefox.app --name firefox --version $(FIREFOX_VERSION) --title Firefox --permissions network,home --launchpad yes --icon $(FIREFOX_ICON) --stack 8M --arch $(FIREFOX_ARCH) > /dev/null
	echo "firefox $(FIREFOX_VERSION) firefox.app Firefox ESR, opened from the Launchpad on the desktop" >> $(DEBIAN_DIR)/pkg/debian-firefox.recipes

THUNDERBIRD_VERSION := 140.12.0
THUNDERBIRD_ICON := $(DEBIAN_DIR)/thunderbird/usr/share/icons/hicolor/128x128/apps/thunderbird.png

# `apart` moves the libraries Firefox also ships into Thunderbird's own folder: a file has one
# owner in pkg, and either program must install, update and go without the other.
debian-thunderbird-pkgs: pack debian-thunderbird debian-firefox $(DEBIAN_CACHES)
	@mkdir -p $(DEBIAN_DIR)/pkg build/linux
	install -m 644 sdk/debian/thunderbird-prefs.js $(DEBIAN_DIR)/thunderbird/usr/share/thunderbird/defaults/pref/bramble.js
	@mkdir -p $(DEBIAN_DIR)/thunderbird/usr/share/thunderbird/xdg/applications
	install -m 644 sdk/debian/thunderbird-firefox.desktop $(DEBIAN_DIR)/thunderbird/usr/share/thunderbird/xdg/applications/thunderbird-firefox.desktop
	install -m 644 sdk/debian/thunderbird-mimeapps.list $(DEBIAN_DIR)/thunderbird/usr/share/thunderbird/xdg/applications/mimeapps.list
	$(DEBROOT) apart --lower $(DEBIAN_DIR)/base --lower $(DEBIAN_DIR)/gtk --beside $(DEBIAN_DIR)/firefox --dir usr/lib/thunderbird $(DEBIAN_DIR)/thunderbird
	$(DEBROOT) pack --pack $(PACK) --out $(DEBIAN_DIR)/pkg --name debian-thunderbird --version $(THUNDERBIRD_VERSION) --depends debian-gtk --lower $(DEBIAN_DIR)/base --lower $(DEBIAN_DIR)/gtk --summary "Thunderbird ESR 140 from Debian 13" $(DEBIAN_DIR)/thunderbird
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 sdk/debian/thunderbird-launcher.c -o build/linux/thunderbird-launcher
	$(PACK) build/linux/thunderbird-launcher $(DEBIAN_DIR)/pkg/thunderbird.app --name thunderbird --version $(THUNDERBIRD_VERSION) --title Thunderbird --permissions network,home --launchpad yes --icon $(THUNDERBIRD_ICON) --stack 8M --arch $(FIREFOX_ARCH) > /dev/null
	echo "thunderbird $(THUNDERBIRD_VERSION) thunderbird.app Thunderbird mail, calendar and address book" >> $(DEBIAN_DIR)/pkg/debian-thunderbird.recipes

debian-repo:
	@test -f $(DEBIAN_DIR)/pkg/debian-base.recipes && test -f $(DEBIAN_DIR)/pkg/debian-gtk.recipes && test -f $(DEBIAN_DIR)/pkg/debian-firefox.recipes || { echo "run make debian-pkgs debian-firefox-pkgs first"; exit 1; }
	@test -f $(DEBIAN_REPO_KEY) || python3 -I scripts/pkgrepo.py keygen $(DEBIAN_REPO_KEY) > /dev/null
	@rm -rf $(DEBIAN_REPO)
	cat $(DEBIAN_DIR)/pkg/debian-base.recipes $(DEBIAN_DIR)/pkg/debian-gtk.recipes $(DEBIAN_DIR)/pkg/debian-firefox.recipes $(wildcard $(DEBIAN_DIR)/pkg/debian-thunderbird.recipes) > $(DEBIAN_DIR)/pkg/local.recipes
	python3 -I scripts/pkgrepo.py build $(DEBIAN_DIR)/pkg/local.recipes $(DEBIAN_REPO) $(DEBIAN_REPO_KEY) --info sdk/debian/package-info.txt --arch $(DEBIAN_REPO_ARCH_$(DEBIAN_ARCH))

debian-sources: debian-base debian-gtk debian-firefox debian-thunderbird
	$(DEBROOT) sources --cache $(DEBIAN_CACHE) --out $(DEBIAN_DIR)/sources $(DEBIAN_DIR)/base $(DEBIAN_DIR)/gtk $(DEBIAN_DIR)/firefox $(DEBIAN_DIR)/thunderbird

# The glibc test programs: compiled inside the Debian sdk tree with gcc when
# docker is available (the arm64 path), otherwise on the host with zig's
# bundled glibc 2.41 (the amd64 path, same symbol versions as trixie's libc6).
ifeq ($(DEBIAN_ARCH),arm64)
glibc-tests: $(DEBIAN_DIR)/sdk.built $(GLIBC_TEST_SRC)
	@rm -rf $(DEBIAN_DIR)/gt && mkdir -p $(DEBIAN_DIR)/gt/out $(GLIBC_TEST_DIR)/usr/lib/glibctest
	cp user/linux/glibctest/* $(DEBIAN_DIR)/gt/
	$(sound_probes)
	-cp $(DEBIAN_DIR)/gt/out/* $(GLIBC_TEST_DIR)/usr/lib/glibctest/
	$(DEBROOT) run $(DEBIAN_DIR)/sdk $(DEBIAN_DIR)/gt "sh build.sh"
	cp $(DEBIAN_DIR)/gt/out/* $(GLIBC_TEST_DIR)/usr/lib/glibctest/
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -dynamic -O2 user/linux/glibctest/mrelay.c -o $(GLIBC_TEST_DIR)/usr/lib/glibctest/mrelay
else
ZGNU := x86_64-linux-gnu.2.41
glibc-tests: $(GLIBC_TEST_SRC)
	@rm -rf $(DEBIAN_DIR)/gt && mkdir -p $(DEBIAN_DIR)/gt/out $(GLIBC_TEST_DIR)/usr/lib/glibctest
	cp user/linux/glibctest/* $(DEBIAN_DIR)/gt/
	cd $(DEBIAN_DIR)/gt && zig cc -target $(ZGNU) -O2 -fPIC -shared -o out/libgtls.so gtls.c
	cd $(DEBIAN_DIR)/gt && zig cc -target $(ZGNU) -O2 -fPIC -shared -o out/libgdyn.so gdyn.c
	cd $(DEBIAN_DIR)/gt && zig c++ -target $(ZGNU) -O2 -fPIC -shared -o out/libgexc.so gexc.cc
	cd $(DEBIAN_DIR)/gt && zig cc -target $(ZGNU) -O2 -fPIE -pie -pthread -o out/gtest gtest.c -Lout -lgtls -ldl -Wl,-rpath,/usr/lib/glibctest
	cd $(DEBIAN_DIR)/gt && zig c++ -target $(ZGNU) -O2 -fPIE -pie -pthread -o out/gexcept gexcept.cc -Lout -lgexc -Wl,-rpath,/usr/lib/glibctest
	cd $(DEBIAN_DIR)/gt && zig cc -target $(ZGNU) -O2 -fPIE -pie -o out/nsl nsl.c
	cd $(DEBIAN_DIR)/gt && zig cc -target $(ZGNU) -O2 -fPIE -pie -o out/gwr gwr.c
	cd $(DEBIAN_DIR)/gt && zig cc -target $(ZGNU) -O2 -fPIE -pie -pthread -o out/gwait gwait.c
	cd $(DEBIAN_DIR)/gt && zig cc -target $(ZGNU) -O2 -fPIE -pie -pthread -o out/gpi gpi.c
	$(sound_probes)
	cp $(DEBIAN_DIR)/gt/out/* $(GLIBC_TEST_DIR)/usr/lib/glibctest/
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/glibctest/mrelay.c -o $(GLIBC_TEST_DIR)/usr/lib/glibctest/mrelay
endif

test-glibc:
	@$(MAKE) --no-print-directory glibc-run BOARD=virt
	@$(MAKE) --no-print-directory glibc-run BOARD=pi3

glibc-run: debian-base glibc-tests zsh $(TEST_IMG)
	@test "$(BOARD)" = virt || test "$(BOARD)" = pi3 || { echo "the glibc test runs on BOARD=virt and BOARD=pi3"; exit 1; }
	@test -f $(LDSO) || { echo "run make devtools first"; exit 1; }
	python3 -I scripts/glibc-test.py cpio $(BOARD) build/glibc-test.cpio $(DEBIAN_DIR)/base $(GLIBC_TEST_DIR) $(PORTS_USR) $(LDSO)
	python3 -I scripts/glibc-test.py run $(BOARD) $(subst -m 512M,-m $(if $(filter virt,$(BOARD)),2G,1G),$(QEMU)) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) $(GLIBC_NET_$(BOARD)) -device loader,file=build/glibc-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-glibc-pkg: debian-pkgs zsh $(TEST_IMG)
	@test "$(BOARD)" = pi3 || { echo "the glibc package test runs on BOARD=pi3"; exit 1; }
	python3 -I scripts/mkcpio.py build/glibc-pkg.cpio usr=@$(PORTS_USR)
	python3 -I scripts/glibc-test.py pkg $(BOARD) $(DEBIAN_DIR)/pkg $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) $(GLIBC_NET_$(BOARD)) -device loader,file=build/glibc-pkg.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

# The glibc test on the Wyse: the same checks as glibc-run, but the cpio rides
# a stage-3-style stick (q35 + OVMF + usb-storage), since the x86 boot has no
# -kernel/-device loader path. The Debian tree is the amd64 one, built by a
# sub-make with DEBIAN_ARCH=amd64 on the command line, so every DEBIAN_DIR
# expansion inside sees the amd64 tree (a target-specific override could not
# retarget the rule names, which are parsed with the global value).
GLIBC_WYSE_DIR := build/wyse-glibc
GLIBC_WYSE_DEBIAN := build/debian-amd64
WYSE_VARS_FD := /opt/homebrew/share/qemu/edk2-i386-vars.fd

test-glibc-wyse: FORCE
	@mkdir -p $(GLIBC_WYSE_DIR)
	@$(MAKE) --no-print-directory debian-base glibc-tests DEBIAN_ARCH=amd64 BOARD=wyse
	@$(MAKE) --no-print-directory BOARD=wyse $(WYSE_IMG)
	@test -e uefi/target/uefi/x86_64-unknown-uefi/release/bramble-uefi.efi || $(MAKE) --no-print-directory uefi-build
	python3 -I scripts/glibc-test.py cpio wyse $(GLIBC_WYSE_DIR)/glibc.cpio $(GLIBC_WYSE_DEBIAN)/base $(GLIBC_TEST_DIR) build/x86_64/ports/usr none
	python3 -I scripts/mkstick.py $(GLIBC_WYSE_DIR)/glibc-stick.img --size-mib 1024 EFI/BOOT/BOOTX64.EFI=uefi/target/uefi/x86_64-unknown-uefi/release/bramble-uefi.efi bramble-wyse.img=$(WYSE_IMG) bramble-firmware.cpio=$(GLIBC_WYSE_DIR)/glibc.cpio
	cp $(WYSE_VARS_FD) $(GLIBC_WYSE_DIR)/vars.fd
	python3 -I scripts/glibc-test.py run wyse qemu-system-x86_64 -machine q35 -cpu max -m 2G -smp 4 -display none -serial stdio -no-reboot -drive if=pflash,format=raw,readonly=on,file=/opt/homebrew/share/qemu/edk2-x86_64-code.fd -drive if=pflash,format=raw,file=$(GLIBC_WYSE_DIR)/vars.fd -device qemu-xhci -drive if=none,id=stick,format=raw,snapshot=on,file=$(GLIBC_WYSE_DIR)/glibc-stick.img -device usb-storage,drive=stick,bootindex=0 -netdev user,id=n0 -device virtio-net-pci,netdev=n0

uefi-build:
	cd uefi && $(CARGO) build --release --target x86_64-unknown-uefi --target-dir target/uefi

# Firefox on the Wyse: the arm64 firefox flow (version, headless screenshot,
# base64 the shot back) driven over the serial line of a stick-booted machine.
# GT_BOARD=wyse makes the cpio use the lean trim; the tree is the amd64 one.
test-firefox-wyse: FORCE
	@$(MAKE) --no-print-directory debian-firefox DEBIAN_ARCH=amd64 BOARD=wyse
	@$(MAKE) --no-print-directory BOARD=wyse $(WYSE_IMG)
	@test -e uefi/target/uefi/x86_64-unknown-uefi/release/bramble-uefi.efi || $(MAKE) --no-print-directory uefi-build
	@mkdir -p $(GLIBC_WYSE_DIR)
	cp $(WYSE_VARS_FD) $(GLIBC_WYSE_DIR)/vars.fd
	GT_BOARD=wyse GT_STICK=build/wyse-glibc/ff-stick.img python3 -I scripts/glibc-test.py firefox build/wyse-glibc/ff.cpio $(GLIBC_WYSE_DEBIAN)/firefox build/x86_64/ports/usr none qemu-system-x86_64 -machine q35 -cpu max -m 3G -smp 4 -display none -serial stdio -no-reboot -drive if=pflash,format=raw,readonly=on,file=/opt/homebrew/share/qemu/edk2-x86_64-code.fd -drive if=pflash,format=raw,file=$(GLIBC_WYSE_DIR)/vars.fd -device qemu-xhci -drive if=none,id=stick,format=raw,snapshot=on,file=$(GLIBC_WYSE_DIR)/ff-stick.img -device usb-storage,drive=stick,bootindex=0 -netdev user,id=n0 -device virtio-net-pci,netdev=n0

test-glibc-firefox: debian-firefox zsh $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the Firefox test runs on BOARD=virt"; exit 1; }
	@test -f $(LDSO) || { echo "run make devtools first"; exit 1; }
	python3 -I scripts/glibc-test.py firefox build/glibc-firefox.cpio $(DEBIAN_DIR)/firefox $(PORTS_USR) $(LDSO) $(subst -m 512M,-m 3G,$(QEMU)) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/glibc-firefox.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-seccomp-firefox: debian-firefox zsh $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the Firefox sandbox test runs on BOARD=virt"; exit 1; }
	@test -f $(LDSO) || { echo "run make devtools first"; exit 1; }
	python3 -I scripts/glibc-test.py firefox-sandbox build/seccomp-firefox.cpio $(DEBIAN_DIR)/firefox $(PORTS_USR) $(LDSO) $(subst -m 512M,-m 3G,$(QEMU)) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/seccomp-firefox.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

FIREFOX_TEST_DIR := build/firefox-desktop

test-firefox-desktop: debian-firefox-pkgs system-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 && test "$(GPU)" = sim || { echo "the Firefox desktop test runs on BOARD=pi3 GPU=sim"; exit 1; }
	@$(MAKE) --no-print-directory debian-repo
	@$(MAKE) --no-print-directory preinstall PREINSTALL=none PREINSTALL_LOCAL=$(DEBIAN_REPO) PREINSTALL_DIR=$(FIREFOX_TEST_DIR)
	python3 -I scripts/firefox-desktop-test.py $(FIREFOX_TEST_DIR)/bramble-packages.cpio build/firefox-desktop.cpio system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR) usr=@$(PORTS_USR) $(BASE_LIB) -- $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/firefox-desktop.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-glibc-gui: debian-gui system-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the glibc GTK test runs on BOARD=pi3 GPU=sim"; exit 1; }
	python3 -I scripts/mkcpio.py build/glibc-gui.cpio system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR) usr/compat/debian=@$(DEBIAN_DIR)/gui
	python3 -I scripts/glibc-gui-test.py $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/glibc-gui.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-fw: pack system-apps $(if $(filter wyse,$(BOARD)),$(WYSE_TEST_IMG),$(TEST_IMG))
ifeq ($(BOARD),wyse)
	cd tools/fw-host && $(CARGO) test --release --target $(HOST)
	@mkdir -p build/linux build/fw-apps
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/fwtest/main.c -o build/linux/fwtest
	@$(PACK) build/linux/fwtest build/fw-apps/fwtest.app --name fwtest --version 1.0 --permissions network
	python3 -I scripts/mkcpio.py build/fw.cpio apps=build/fw-apps
	python3 -I scripts/wyse-run.py --label fw --cpio $(CURDIR)/build/fw.cpio --env FW_SESSIONS=settings,pfctl,raw -- \
	  python3 -I scripts/fw-test.py @QEMU@ -- @QEMU@
else
	@test "$(BOARD)" = virt || { echo "the firewall test runs on BOARD=virt"; exit 1; }
	cd tools/fw-host && $(CARGO) test --release --target $(HOST)
	@mkdir -p build/linux build/fw-apps
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/fwtest/main.c -o build/linux/fwtest
	@$(PACK) build/linux/fwtest build/fw-apps/fwtest.app --name fwtest --version 1.0 --permissions network
	python3 -I scripts/mkcpio.py build/fw.cpio apps=build/fw-apps
	python3 -I scripts/mkcpio.py build/fw-gui.cpio apps=build/fw-apps system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR)
	@$(MAKE) --no-print-directory BOARD=pi3 GPU=sim build/pi3/kernel8-gui-gpusim.img
	python3 -I scripts/fw-test.py qemu-system-aarch64 $(QEMU_pi3) -display none -serial stdio -kernel build/pi3/kernel8-gui-gpusim.img $(USB_pi3) -device loader,file=build/fw-gui.cpio,addr=$(INITRD_pi3),force-raw=on -- $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/fw.cpio,addr=$(INITRD_$(BOARD)),force-raw=on
endif

test-storage: $(TEST_IMG)
	@test "$(BOARD)" = pi3 || test "$(BOARD)" = virt || { echo "the storage test runs on BOARD=pi3 and BOARD=virt"; exit 1; }
	python3 -I scripts/storage-test.py $(BOARD) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test)

test-commands: $(if $(filter wyse,$(BOARD)),$(WYSE_TEST_IMG),$(TEST_IMG))
ifeq ($(BOARD),wyse)
	python3 -I scripts/wyse-run.py --label commands --size-mib 64 -- \
	  python3 -I scripts/commands-test.py @QEMU@
else
	@test "$(BOARD)" = virt || { echo "the commands test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/commands-test.py $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))
endif

test-commands2: $(if $(filter wyse,$(BOARD)),$(WYSE_TEST_IMG),$(TEST_IMG))
ifeq ($(BOARD),wyse)
	python3 -I scripts/wyse-run.py --label commands2 --size-mib 64 -- \
	  python3 -I scripts/commands2-test.py @QEMU@
else
	@test "$(BOARD)" = virt || { echo "the commands2 test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/commands2-test.py $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))
endif

FILEIO_DIR := build/fileio
SWAP_DIR := build/swap-apps
SWAP_CPIO := build/swap.cpio
SWAPPRESS_CPIO := build/swappress-test.cpio

test-fileio: pack $(TEST_IMG)
	@test "$(BOARD)" = virt || test "$(BOARD)" = pi3 || { echo "the file I/O test runs on BOARD=virt and BOARD=pi3"; exit 1; }
	@mkdir -p $(FILEIO_DIR)
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/fileio/main.c -o $(FILEIO_DIR)/fileio
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/fwatch/main.c -o $(FILEIO_DIR)/fwatch
	@$(PACK) $(FILEIO_DIR)/fileio $(FILEIO_DIR)/fileio.app --name fileio --version 1.0 --permissions home,drives,network,shell
	@$(PACK) $(FILEIO_DIR)/fwatch $(FILEIO_DIR)/fwatch.app --name fwatch --version 1.0 --permissions home,drives
	python3 -I scripts/fileio-test.py $(BOARD) $(FILEIO_DIR) $(INITRD_$(BOARD)) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

PCACHE_DIR := build/pcache

test-pcache: pack $(TEST_IMG)
	@test "$(BOARD)" = pi3 || { echo "the page cache test runs on BOARD=pi3"; exit 1; }
	@mkdir -p $(PCACHE_DIR)
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/pcache/main.c -o $(PCACHE_DIR)/pcachetest
	@$(PACK) $(PCACHE_DIR)/pcachetest $(PCACHE_DIR)/pcachetest.app --name pcachetest --version 1.0 --permissions home,shell
	python3 -I scripts/pcache-test.py $(PCACHE_DIR) $(INITRD_$(BOARD)) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

STORE_DIR := build/store

test-store: sqlite $(TEST_IMG)
	@test "$(BOARD)" = pi3 || { echo "the store test runs on BOARD=pi3"; exit 1; }
	@mkdir -p $(STORE_DIR)
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/cstore/main.c -o $(STORE_DIR)/cstore
	@$(PACK) $(STORE_DIR)/cstore $(STORE_DIR)/cstore.app --name cstore --version 1.0 --permissions home,drives
	python3 -I scripts/store-test.py $(STORE_DIR) $(APPS_DIR)/sqlite3.app $(INITRD_$(BOARD)) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test)

STOREGROW_DIR := build/storegrow

test-storegrow: pack $(if $(filter wyse,$(BOARD)),$(WYSE_TEST_IMG),$(TEST_IMG))
	@mkdir -p $(STOREGROW_DIR)
	cd tools/fs-host && $(CARGO) run --release --target $(HOST) -- $(CURDIR)/build/fs-test storegrow
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/cgrow/main.c -o $(STOREGROW_DIR)/cgrow
	@$(PACK) $(STOREGROW_DIR)/cgrow $(STOREGROW_DIR)/cgrow.app --name cgrow --version 1.0 --permissions home
	python3 -I scripts/mkcpio.py $(STOREGROW_DIR)/storegrow.cpio apps/cgrow.app=$(abspath $(STOREGROW_DIR)/cgrow.app)
ifeq ($(BOARD),wyse)
	@# The Pi's SD slot is q35's sdhci-pci here (--sd); the cpio rides the
	@# stick and the cut point rides cmdline.txt (--lazy lifts -append).
	FS_HOST=$(CURDIR)/tools/fs-host/target/$(HOST)/release/fs-host BRAMBLE_CUT=31 BRAMBLE_SDHCI=1 python3 -I scripts/wyse-run.py --label storegrow --cpio $(abspath $(STOREGROW_DIR)/storegrow.cpio) --size-mib 64 --lazy -- \
	  python3 -I scripts/storegrow-test.py $(abspath $(STOREGROW_DIR)/storegrow.cpio) stick @QEMU@
else
	@test "$(BOARD)" = pi3 || { echo "the store growing test runs on BOARD=pi3"; exit 1; }
	FS_HOST=$(CURDIR)/tools/fs-host/target/$(HOST)/release/fs-host python3 -I scripts/storegrow-test.py $(abspath $(STOREGROW_DIR)/storegrow.cpio) $(INITRD_$(BOARD)) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test)
endif

test-top: $(if $(filter wyse,$(BOARD)),$(WYSE_TEST_IMG),$(TEST_IMG))
ifeq ($(BOARD),wyse)
	python3 -I scripts/wyse-run.py --label top --size-mib 64 -- \
	  python3 -I scripts/top-test.py @QEMU@
else
	@test "$(BOARD)" = virt || { echo "the top test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/top-test.py $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))
endif

test-swap: pack $(if $(filter wyse,$(BOARD)),$(WYSE_TEST_IMG),$(TEST_IMG))
ifeq ($(BOARD),wyse)
	@echo "the swap card phase is the Pi's SD slot; the USB-stick phase runs on the Wyse"
	@mkdir -p $(SWAP_DIR)
	zig cc -target $(ZIG_TRIPLE_wyse) -fPIE -pie -O2 user/linux/swaptest/main.c -o $(SWAP_DIR)/swaptest
	@$(PACK) $(SWAP_DIR)/swaptest $(SWAP_DIR)/swaptest.app --name swaptest --version 1.0 --permissions shell
	cd tools/fs-host && $(CARGO) run --release --target $(HOST) -- $(CURDIR)/build/fs-test swap
	python3 -I scripts/mkcpio.py $(SWAP_CPIO) apps/swaptest.app=$(abspath $(SWAP_DIR)/swaptest.app)
	@# The Pi runs this script on a raspi3b of 1 GB (QEMU_pi3 takes no -m); the
	@# script sizes what it touches from the RAM it finds, so the Dell gets the
	@# same room to work in: 640M (the Pi board with the same 575 MiB of
	@# swap areas leaves the same fractions free).
	python3 -I scripts/wyse-run.py --label swap --cpio $(abspath $(SWAP_CPIO)) --size-mib 64 --mem 640M -- \
	  python3 -I scripts/swap-test.py virt $(abspath $(SWAP_CPIO)) 0 @QEMU@
else
	@test "$(BOARD)" = virt || test "$(BOARD)" = pi3 || { echo "the swap test runs on BOARD=virt and BOARD=pi3"; exit 1; }
	@mkdir -p $(SWAP_DIR)
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/swaptest/main.c -o $(SWAP_DIR)/swaptest
	@$(PACK) $(SWAP_DIR)/swaptest $(SWAP_DIR)/swaptest.app --name swaptest --version 1.0 --permissions shell
	cd tools/fs-host && $(CARGO) run --release --target $(HOST) -- $(CURDIR)/build/fs-test swap
	python3 -I scripts/mkcpio.py $(SWAP_CPIO) apps/swaptest.app=$(abspath $(SWAP_DIR)/swaptest.app)
	python3 -I scripts/swap-test.py $(BOARD) $(abspath $(SWAP_CPIO)) $(INITRD_$(BOARD)) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))
endif

test-swap-pressure: card-apps preinstall $(RUN_IMG)
	@test "$(BOARD)" = pi3 || { echo "the swap pressure test runs on BOARD=pi3"; exit 1; }
	@test -f $(PACKS_CPIO) || { echo "the swap pressure test needs python3 and node from PREINSTALL"; exit 1; }
	@mkdir -p $(SWAP_DIR) build/card-docs
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/swappress/main.c -o $(SWAP_DIR)/swappress
	@$(PACK) $(SWAP_DIR)/swappress $(SWAP_DIR)/swappress.app --name swappress --version 1.0 --permissions shell,jit --stack 8M
	python3 -I scripts/mkcpio.py $(SWAPPRESS_CPIO) $(CARD_CPIO) apps/swappress.app=$(abspath $(SWAP_DIR)/swappress.app)
	python3 -I scripts/swap-pressure-test.py $(SWAPPRESS_CPIO) boot/config.txt $(PACKS_CPIO) $(QEMU) -kernel $(call BOOT,qemu) $(USB_$(BOARD)) -device loader,file=$(SWAPPRESS_CPIO),addr=$(INITRD_$(BOARD)),force-raw=on

test-sd: $(TEST_IMG)
	@test "$(BOARD)" = pi3 || test "$(BOARD)" = pi4 || test "$(BOARD)" = virt || { echo "the SD card test runs on BOARD=pi3, pi4 and virt"; exit 1; }
	python3 -I scripts/sd-test.py $(BOARD) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test)

test-apps: apps $(TEST_IMG)
	@test -n "$(INITRD_$(BOARD))" || { echo "the apps test runs on BOARD=pi3 and BOARD=virt"; exit 1; }
	python3 -I scripts/sdk-apps.py $(PACK_APP) $(APPS_DIR)
	python3 -I scripts/apps-test.py $(APPS_DIR) $(APPS_CPIO) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=$(APPS_CPIO),addr=$(INITRD_$(BOARD)),force-raw=on

test-ssh: apps dropbear launchd zsh $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the ssh test runs on BOARD=virt"; exit 1; }
	SYSTEM_DIR=$(SYSTEM_DIR) DAEMONS_DIR=$(DAEMONS_DIR) python3 -I scripts/ssh-test.py $(APPS_DIR) $(APPS_CPIO) $(PORTS_USR) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=$(APPS_CPIO),addr=$(INITRD_$(BOARD)),force-raw=on

test-sshpane: card-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the Remote Login test runs on BOARD=pi3 GPU=sim"; exit 1; }
	python3 -I scripts/mkcpio.py build/sshpane.cpio apps=$(CARD_APPS_DIR) system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR) usr=@$(PORTS_USR) $(BASE_LIB)
	python3 -I scripts/sshpane-test.py $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/sshpane.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-launchd: apps dropbear launchd $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the launchd test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/launchd-test.py $(SYSTEM_DIR) $(DAEMONS_DIR) build/launchd-test.cpio $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/launchd-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on
	SYSTEM_DIR=$(SYSTEM_DIR) DAEMONS_DIR=$(DAEMONS_DIR) python3 -I scripts/launchd-ssh-test.py $(APPS_DIR) build/launchd-ssh.cpio $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/launchd-ssh.cpio,addr=$(INITRD_$(BOARD)),force-raw=on
	$(MAKE) --no-print-directory test-launchd-gui BOARD=pi3 GPU=sim

LAUNCHD_GUI_DIR := build/launchd-gui

test-launchd-gui: system-apps tmux $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the launchd desktop test runs on BOARD=pi3"; exit 1; }
	cd tools/fs-host && $(CARGO) build --release --target $(HOST)
	@rm -rf $(LAUNCHD_GUI_DIR) && mkdir -p $(LAUNCHD_GUI_DIR) build/linux
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/termfile/main.c -o build/linux/termfile
	@$(PACK) build/linux/termfile $(LAUNCHD_GUI_DIR)/termfile.app --name termfile --version 1.0 --permissions home > /dev/null
	@cp $(APPS_DIR)/tmux.app $(LAUNCHD_GUI_DIR)/
	FS_HOST=$(CURDIR)/tools/fs-host/target/$(HOST)/release/fs-host python3 -I scripts/launchd-gui-test.py items build/launchd-gui.cpio $(SYSTEM_DIR) $(SYSAPPS_DIR) $(DAEMONS_DIR) $(LAUNCHD_GUI_DIR) $(PORTS_USR) $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/launchd-gui.cpio,addr=$(INITRD_$(BOARD)),force-raw=on
	FS_HOST=$(CURDIR)/tools/fs-host/target/$(HOST)/release/fs-host python3 -I scripts/launchd-gui-test.py card build/launchd-gui.cpio $(SYSTEM_DIR) $(SYSAPPS_DIR) $(DAEMONS_DIR) $(LAUNCHD_GUI_DIR) $(PORTS_USR) $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/launchd-gui.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-launchd3:
	$(MAKE) --no-print-directory test-launchd BOARD=virt

test-cc: $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the compiler test runs on BOARD=virt"; exit 1; }
	@test -x build/gcc/out/usr/bin/gcc || { echo "run make devtools first"; exit 1; }
	python3 -I scripts/cc-test.py build/gcc/out/usr build/cc.cpio $(subst -m 512M,-m 2G,$(QEMU)) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/cc.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-devtools-sd: $(TEST_IMG)
	@test "$(BOARD)" = pi3 || { echo "the developer tools SD test runs on BOARD=pi3"; exit 1; }
	@test -f $(DEVTOOLS) || { echo "run make devtools first"; exit 1; }
	python3 -I scripts/devtools-sd-test.py $(DEVTOOLS) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

WS_TEST_DIR := build/winserver-test
WS_TEST_ELF := scripts/wstest/target/$(USER_TRIPLE_$(BOARD))/release/wstest

test-winserver:
	$(MAKE) --no-print-directory test-winserver-calls BOARD=virt
	$(MAKE) --no-print-directory test-winserver-restart BOARD=pi3 GPU=sim

test-winserver-restart: system-apps dropbear $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the window server restart test runs on BOARD=pi3"; exit 1; }
	python3 -I scripts/winserver-restart-test.py build/winserver-restart.cpio $(APPS_DIR) $(SYSTEM_DIR) $(SYSAPPS_DIR) $(DAEMONS_DIR) $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/winserver-restart.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-vnc-planes: system-apps launchd $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the VNC planes test runs on BOARD=pi3"; exit 1; }
	python3 -I scripts/vnc-planes-test.py build/vnc-planes.cpio $(APPS_DIR) $(SYSTEM_DIR) $(SYSAPPS_DIR) $(DAEMONS_DIR) $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/vnc-planes.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-vnc:
	$(MAKE) --no-print-directory test-vnc-planes BOARD=pi3 GPU=sim

test-pi5fix:
	cd tools/pi5fix-host && $(CARGO) test --release --target $(HOST)
	$(MAKE) --no-print-directory test-pi5fix-ssh BOARD=virt
	$(MAKE) --no-print-directory test-pi5fix-desktop BOARD=pi3 GPU=sim

test-pi5fix-ssh: apps dropbear launchd zsh $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the pi5fix ssh test runs on BOARD=virt"; exit 1; }
	SYSTEM_DIR=$(SYSTEM_DIR) DAEMONS_DIR=$(DAEMONS_DIR) python3 -I scripts/pi5fix-test.py ssh $(APPS_DIR) build/pi5fix.cpio $(PORTS_USR) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/pi5fix.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-pi5fix-desktop: system-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the pi5fix desktop test runs on BOARD=pi3 GPU=sim"; exit 1; }
	python3 -I scripts/pi5fix-test.py desktop build/pi5fix-gui.cpio $(SYSTEM_DIR) $(SYSAPPS_DIR) $(DAEMONS_DIR) $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/pi5fix-gui.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-winserver-calls: launchd $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the window server calls test runs on BOARD=virt"; exit 1; }
	cd tools/winserver-host && $(CARGO) test --release --target $(HOST)
	@(cd scripts/wstest && $(CURDIR)/$(PACK_APP) $(APP_BUILD) > /dev/null) || exit 1
	python3 -I scripts/winserver-test.py $(PACK) $(WS_TEST_ELF) $(SYSTEM_DIR) $(DAEMONS_DIR) $(WS_TEST_DIR) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=$(WS_TEST_DIR).cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-bootsplash:
	$(MAKE) --no-print-directory test-bootsplash-run BOARD=pi3 GPU=sim
	$(MAKE) --no-print-directory test-bootsplash-run BOARD=pi3

test-bootsplash-run: system-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the boot screen test runs on BOARD=pi3"; exit 1; }
	python3 -I scripts/bootsplash-test.py $(GUI) $(SYSTEM_DIR) $(SYSAPPS_DIR) $(DAEMONS_DIR) $(INITRD_$(BOARD)) $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD))

test-gui: system-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the desktop test runs on BOARD=pi3"; exit 1; }
	python3 -I scripts/mkcpio.py build/system.cpio system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR)
	python3 -I scripts/gui-test.py $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/system.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-files-copy: system-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the Files copy test runs on BOARD=pi3"; exit 1; }
	python3 -I scripts/mkcpio.py build/system.cpio system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR)
	python3 -I scripts/files-copy-test.py $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/system.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-files-netfs: system-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the Files network test runs on BOARD=pi3"; exit 1; }
	python3 -I scripts/mkcpio.py build/system.cpio system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR)
	python3 -I scripts/files-netfs-test.py $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/system.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

SURF_DIR := build/surf

test-surf: system-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the shared surface test runs on BOARD=pi3"; exit 1; }
	@rm -rf $(SURF_DIR) && mkdir -p $(SURF_DIR)/apps
	@(cd scripts/surf && $(CURDIR)/$(PACK_APP) build --release > /dev/null) || exit 1
	@mv scripts/surf/surftest.app $(SURF_DIR)/apps/
	python3 -I scripts/mkcpio.py build/surf.cpio apps=$(SURF_DIR)/apps system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR)
	python3 -I scripts/surf-test.py $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/surf.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

FLICKER_DIR := build/flicker

test-flicker: pack system-apps
	@test "$(BOARD)" = pi3 || { echo "the flicker test runs on BOARD=pi3 with GPU=sim"; exit 1; }
	@$(MAKE) --no-print-directory BOARD=pi3 GPU=sim build/pi3/kernel8-gui-gpusim.img
	@rm -rf $(FLICKER_DIR) && mkdir -p $(FLICKER_DIR)/apps build/linux
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/clatency/main.c -o build/linux/clatency
	@$(PACK) build/linux/clatency $(FLICKER_DIR)/apps/clatency.app --name clatency --version 1.0
	python3 -I scripts/mkcpio.py build/flicker.cpio apps=$(FLICKER_DIR)/apps system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR)
	python3 -I scripts/flicker-test.py $(QEMU) -kernel build/pi3/kernel8-gui-gpusim.img $(USB_pi3) -device loader,file=build/flicker.cpio,addr=$(INITRD_pi3),force-raw=on

PREVIEW_DIR := build/preview

test-preview: pack system-apps
	@$(MAKE) --no-print-directory BOARD=pi3 GPU=sim build/pi3/kernel8-gui-gpusim.img
	@rm -rf $(PREVIEW_DIR) && mkdir -p $(PREVIEW_DIR)/apps $(PREVIEW_DIR)/docs
	@(cd sdk/apps/preview && $(CURDIR)/$(PACK_APP) build --release > /dev/null) || exit 1
	@cp sdk/apps/preview/preview.app $(PREVIEW_DIR)/apps/
	python3 -I scripts/preview-test.py --make $(PREVIEW_DIR)/docs/pages.pdf
	python3 -I scripts/mkcpio.py build/preview.cpio apps=$(PREVIEW_DIR)/apps docs=$(PREVIEW_DIR)/docs system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR)
	python3 -I scripts/preview-test.py qemu-system-aarch64 $(QEMU_pi3) -display none -serial stdio -kernel build/pi3/kernel8-gui-gpusim.img $(USB_pi3) -device loader,file=build/preview.cpio,addr=$(INITRD_pi3),force-raw=on

PLAYER_PORTS := zlib/lib dav1d/build ffmpeg/build
PLAYER_DIR := build/player

.PHONY: player-libs test-player

player-libs: pack
	@mkdir -p $(LIBS_DIR)
	@for port in $(PLAYER_PORTS); do sh sdk/ports/$$port.sh $(abspath $(LIBS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(LIBS_DIR)) > /dev/null || exit 1; done

test-player: pack system-apps player-libs
	@$(MAKE) --no-print-directory BOARD=pi3 GPU=sim build/pi3/kernel8-gui-gpusim.img
	@rm -rf $(PLAYER_DIR) && mkdir -p $(PLAYER_DIR)/apps $(PLAYER_DIR)/docs
	@(cd sdk/apps/player && $(CURDIR)/$(PACK_APP) build --release > /dev/null) || exit 1
	@cp sdk/apps/player/player.app $(PLAYER_DIR)/apps/
	python3 -I scripts/player-test.py --make $(PLAYER_DIR)/docs
	python3 -I scripts/mkcpio.py build/player.cpio apps=$(PLAYER_DIR)/apps docs=$(PLAYER_DIR)/docs system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR)
	python3 -I scripts/player-test.py $(PLAYER_DIR)/shots qemu-system-aarch64 $(QEMU_pi3) -display none -serial stdio -kernel build/pi3/kernel8-gui-gpusim.img $(USB_pi3) -device loader,file=build/player.cpio,addr=$(INITRD_pi3),force-raw=on

KIOSK_DIR := build/kiosk

test-kiosk:
	$(MAKE) --no-print-directory test-kiosk-run BOARD=pi3 GPU=sim
	$(MAKE) --no-print-directory test-kiosk-run BOARD=pi3

test-dock:
	$(MAKE) --no-print-directory test-dock-run BOARD=pi3 GPU=sim
	$(MAKE) --no-print-directory test-dock-run BOARD=pi3

test-dock-run: card-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the Dock test runs on BOARD=pi3"; exit 1; }
	python3 -I scripts/mkcpio.py build/dock.cpio apps=$(CARD_APPS_DIR) system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR)
	python3 -I scripts/dock-test.py $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/dock.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-launchpad:
	$(MAKE) --no-print-directory test-launchpad-run BOARD=pi3 GPU=sim
	$(MAKE) --no-print-directory test-launchpad-run BOARD=pi3

test-launchpad-run: apps card-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the Launchpad test runs on BOARD=pi3"; exit 1; }
	@test -f $(PACKS_CPIO) || echo "no $(PACKS_CPIO), so the Launchpad test runs without the preinstalled packages (make preinstall fetches them)"
	python3 -I scripts/mkcpio.py build/launchpad.cpio $(BASE_LIB) apps=$(CARD_APPS_DIR) system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR) usr=@$(PORTS_USR)
	python3 -I scripts/launchpad-test.py $(PREINSTALL_DIR) $(PACK) build/linux/chello sdk/apps/clock/icon.png $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/launchpad.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-testfix:
	$(MAKE) --no-print-directory testfix-run BOARD=virt
	$(MAKE) --no-print-directory test-gui-apps BOARD=pi3 GPU=sim
	$(MAKE) --no-print-directory test-usroverlay BOARD=pi3

testfix-run: $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the console line test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/testfix-test.py $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

test-kiosk-run: card-apps wayland-libs $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the kiosk test runs on BOARD=pi3"; exit 1; }
	@rm -rf $(KIOSK_DIR) && mkdir -p $(KIOSK_DIR)/apps
	@(cd scripts/kiosk && $(CURDIR)/$(PACK_APP) build --release > /dev/null) || exit 1
	@mv scripts/kiosk/kiosktest.app $(KIOSK_DIR)/apps/
	@sh scripts/kiosk/wlkiosk.sh $(abspath $(LIBS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(KIOSK_DIR)/apps)
	@cp $(CARD_APPS_DIR)/kill.app $(KIOSK_DIR)/apps/
	python3 -I scripts/mkcpio.py build/kiosk.cpio apps=$(KIOSK_DIR)/apps system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR) $(BASE_LIB)
	python3 -I scripts/kiosk-test.py $(if $(filter sim,$(GPU)),gpu,cpu) $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/kiosk.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-decoders:
	cd sdk/crates/bramble-gui && $(CARGO) test --release --target $(HOST) --test decoders
	cd sdk/crates/bramble-gui && $(CARGO) test --release --target $(HOST) --test gifplay

# Animated GIFs in Preview on the Dell: six looks at one picture to show that it
# moves and comes round again, and the process's own CPU while it plays, while it is
# minimised and after its loop count runs out, against an empty window and a still of
# the same size. VM is the slot gate a machine with several agents running needs; on
# its own the rule runs the emulator directly.
GIF_DIR := build/gif
VM ?= env

test-gifplay: card-apps
	@python3 -I scripts/preview-gif-assets.py --out $(GIF_DIR)/pictures
	@rm -rf $(GIF_DIR)/apps && mkdir -p $(GIF_DIR)/apps $(GIF_DIR)/shots
	@cp $(CARD_APPS_DIR)/preview.app $(GIF_DIR)/apps/
	@python3 -I scripts/mkcpio.py $(GIF_DIR).cpio apps=$(GIF_DIR)/apps docs=@$(GIF_DIR)/pictures system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR)
	@$(VM) python3 -I scripts/wyse-run.py --label gif --prod-kernel \
		--cpio-cmd 'python3 -I scripts/mkcpio.py $(GIF_DIR).cpio apps=$(GIF_DIR)/apps docs=@$(GIF_DIR)/pictures system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR)' \
		--cpio $(GIF_DIR).cpio -- python3 -I scripts/preview-gif-test.py --shots $(GIF_DIR)/shots -- @QEMU@

# EV_SHOWN on the Dell: the same GIF in Preview in front, behind another window,
# minimised and then restored, and the apps that draw on a timer shown and minimised,
# every number read from /proc/<pid>/schedstat. Run it once with the apps as they were to
# have both sides. `SHOWN_ARGS=--alarm` adds a Clock alarm rung with the window out of
# sight, which cannot be read back over this console and so is off by default. The cpio is
# made here as well as by --cpio-cmd because the runner wants to know its size first,
# which a rule that had never run could not answer. VM is the slot gate, as above.
SHOWN_DIR := build/shown
SHOWN_ARGS ?=

test-shown: card-apps system-apps
	@python3 -I scripts/preview-gif-assets.py --out $(GIF_DIR)/pictures
	@rm -rf $(SHOWN_DIR)/apps && mkdir -p $(SHOWN_DIR)/apps $(SHOWN_DIR)/shots
	@cp $(CARD_APPS_DIR)/preview.app $(CARD_APPS_DIR)/clock.app $(SHOWN_DIR)/apps/
	@python3 -I scripts/mkcpio.py $(SHOWN_DIR).cpio apps=$(SHOWN_DIR)/apps docs=@$(GIF_DIR)/pictures system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR)
	@$(VM) python3 -I scripts/wyse-run.py --label shown --prod-kernel \
		--cpio-cmd 'python3 -I scripts/mkcpio.py $(SHOWN_DIR).cpio apps=$(SHOWN_DIR)/apps docs=@$(GIF_DIR)/pictures system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR)' \
		--cpio $(SHOWN_DIR).cpio -- python3 -I scripts/window-shown-test.py --shots $(SHOWN_DIR)/shots $(SHOWN_ARGS) -- @QEMU@

test-eth:
	cd tools/eth-host && $(CARGO) test --release --target $(HOST)

test-tcp:
	cd tools/tcp-host && $(CARGO) test --release --target $(HOST)

test-dtb:
	cd tools/dtb-host && $(CARGO) test --release --target $(HOST)

test-random:
	cd tools/random-host && $(CARGO) test --release --target $(HOST) -- --nocapture --test-threads 1

test-bt-host:
	cd tools/bt-host && $(CARGO) test --release --target $(HOST)

test-audio-host:
	cd tools/audio-host && $(CARGO) test --release --target $(HOST)

test-hdmi:
	cd tools/hdmi-host && $(CARGO) test --release --target $(HOST)

test-v3d-host:
	cd tools/v3d-host && $(CARGO) test --release --target $(HOST)

test-hat-host:
	cd tools/hat-host && $(CARGO) test --release --target $(HOST)

test-v3d45-host:
	cd tools/v3d45-host && $(CARGO) test --release --target $(HOST)

# The deep-idle picker, run on the host against the kernel's own file. The
# state machine is pure microsecond arithmetic, so the checks are exact:
# the four machine sequences the brief names (typing, a 60 fps stream, an
# unattended desktop, a busy build), the learning and the cost of the pick
# path.
test-idle-policy:
	cd tools/idle-policy-host && $(CARGO) test --release --target $(HOST)

test-audio: pack test-audio-host $(TEST_IMG)
	@test -n "$(INITRD_$(BOARD))" || { echo "the audio test runs on BOARD=virt and BOARD=pi3"; exit 1; }
	@(cd sdk/apps/tone && $(CURDIR)/$(PACK_APP) build --release > /dev/null) || exit 1
	python3 -I scripts/audio-test.py sdk/apps/tone/tone.app build/audio-test $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

.PHONY: test-sound-pane
test-sound-pane: pack system-apps
	@$(MAKE) --no-print-directory BOARD=pi3 GPU=sim build/pi3/kernel8-gui-gpusim.img
	python3 -I scripts/mkcpio.py build/sound-pane.cpio system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR)
	python3 -I scripts/sound-pane-test.py build/sound-pane qemu-system-aarch64 $(QEMU_pi3) -display none -serial stdio -kernel build/pi3/kernel8-gui-gpusim.img $(USB_pi3) -device loader,file=build/sound-pane.cpio,addr=$(INITRD_pi3),force-raw=on

test-oss: pack test-audio-host $(TEST_IMG)
	@test -n "$(INITRD_$(BOARD))" || { echo "the OSS test runs on BOARD=virt and BOARD=pi3"; exit 1; }
	@mkdir -p build/linux
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/osstone/main.c -o build/linux/osstone
	@$(PACK) build/linux/osstone build/linux/osstone.app --name osstone --version 1.0 > /dev/null
	@sh sdk/ports/mpg123/build.sh $(abspath $(LIBS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(LIBS_DIR)) > /dev/null
	python3 -I scripts/oss-test.py build/linux/osstone.app $(LIBS_DIR)/mpg123.app $(LIBS_DIR)/ffmpeg.app build/oss-test $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

launchd: pack
	@mkdir -p $(SYSTEM_DIR)
	@(cd system/launchd && $(CARGO) $(APP_BUILD) -q) || exit 1
	@for t in $(LAUNCHD_TOOLS); do case $$t in launchd) p="--permissions $(PERMS_launchd)";; sshd) p="--permissions $(PERMS_sshd)";; vncd) p="--permissions $(PERMS_vncd)";; mdnsd) p="--permissions $(PERMS_mdnsd)";; plutil) p="--permissions $(PERMS_plutil)";; *) p="";; esac; $(PACK) $(LAUNCHD_BIN)/$$t $(SYSTEM_DIR)/$$t.app --name $$t --version 1.0.0 --launchpad no --stack 1M $$p > /dev/null || exit 1; done
	@mkdir -p $(DAEMONS_DIR) && cp system/launchd/LaunchDaemons/*.plist $(DAEMONS_DIR)/

system-apps: pack
	@rm -rf $(SYSTEM_DIR) && mkdir -p $(SYSTEM_DIR)
	@(cd system/decode && $(CURDIR)/$(PACK_APP) $(APP_BUILD) > /dev/null) || exit 1
	@cp system/decode/decode.app $(SYSTEM_DIR)/
	@(cd system/wayland && $(CURDIR)/$(PACK_APP) $(APP_BUILD) > /dev/null) || exit 1
	@cp system/wayland/wayland.app $(SYSTEM_DIR)/
	@(cd system/windowserver && $(CURDIR)/$(PACK_APP) $(APP_BUILD) > /dev/null) || exit 1
	@cp system/windowserver/windowserver.app $(SYSTEM_DIR)/
	@$(MAKE) --no-print-directory launchd
	@rm -rf $(SYSAPPS_DIR) && mkdir -p $(SYSAPPS_DIR)
	@for a in activity terminal calendar settings files sysinfo about packages glance diskutil $(SYSAPPS_BOARD); do (cd sdk/apps/$$a && $(CURDIR)/$(PACK_APP) $(APP_BUILD) > /dev/null) || exit 1; cp sdk/apps/$$a/$$a.app $(SYSAPPS_DIR)/; done
	@$(PACK) sdk/apps/glance/target/$(USER_TRIPLE_$(BOARD))/release/glance $(SYSTEM_DIR)/glancehat.app --name glancehat --version 1.0.0 --launchpad no --permissions network,home > /dev/null

card-apps: pack system-apps player-libs
	@rm -rf $(CARD_APPS_DIR) && mkdir -p $(CARD_APPS_DIR)
	@for a in $(CARD_APPS); do (cd sdk/apps/$$a && $(CURDIR)/$(PACK_APP) $(APP_BUILD) > /dev/null) || exit 1; cp sdk/apps/$$a/$$a.app $(CARD_APPS_DIR)/; done
	@sh sdk/ports/dropbear/build.sh $(abspath build/dropbear) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(CARD_APPS_DIR)) $(abspath $(PORTS_USR)) > /dev/null
	@sh sdk/ports/nano/build.sh $(abspath $(PORTS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(CARD_APPS_DIR)) > /dev/null
	@sh sdk/ports/zsh/build.sh $(abspath $(PORTS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(CARD_APPS_DIR)) > /dev/null
	@for p in $(TEXT_PORTS) $(CARD_PORTS); do sh sdk/ports/$$p/build.sh $(abspath $(PORTS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(CARD_APPS_DIR)) > /dev/null || exit 1; done
	@rm -rf $(PORTS_USR)/libexec/git-core $(PORTS_USR)/share/git-core $(PORTS_USR)/share/man/man[157]/git*.[157].gz $(PORTS_USR)/share/man/man1/scalar.1.gz
	@sh sdk/ports/tzdata/build.sh $(abspath $(PORTS_WORK)) > /dev/null
	@sh sdk/ports/mandoc/index.sh $(PORTS_WORK) $(MAN_PAGES)
	@rm -f $(CARD_APPS_DIR)/*.version
	@echo "built $(CARD_APPS), dropbear, nano, $(TEXT_PORTS) and $(CARD_PORTS) into $(CARD_APPS_DIR), and zsh into $(PORTS_USR)"

sim-build: card-apps $(SIM_IMG)
	@test "$(BOARD)" = pi3 || { echo "the simulator runs on BOARD=pi3"; exit 1; }
	$(if $(PREINSTALL_ANY),@test -f $(PACKS_CPIO) || $(MAKE) --no-print-directory preinstall)
	@mkdir -p build/card-docs
	python3 -I scripts/mkpdf.py build/card-docs/sample.pdf --pages 3
	python3 -I scripts/mkcpio.py build/card-apps.cpio apps=$(CARD_APPS_DIR) docs=build/card-docs system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR) usr=@$(PORTS_USR) $(BASE_LIB) $(PREINSTALL_FILES)

sim-run:
	python3 -I scripts/sim.py $(if $(PREINSTALL_ANY),--packages $(PACKS_CPIO)) build/sim-sd.img qemu-system-aarch64 $(QEMU_pi3) -display cocoa,zoom-to-fit=on,full-grab=on -serial stdio -semihosting-config enable=on,target=native -global bcm2835-fb.xres=1920 -global bcm2835-fb.yres=1080 -kernel $(SIM_IMG) $(USB_pi3) -device usb-net,netdev=net0 -netdev user,id=net0 -device loader,file=build/card-apps.cpio,addr=$(INITRD_pi3),force-raw=on

sim: sim-build
	@$(MAKE) --no-print-directory sim-run BOARD=pi3

test-gui-apps: card-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the GUI apps test runs on BOARD=pi3"; exit 1; }
	@mkdir -p build/card-docs
	python3 -I scripts/mkpdf.py build/card-docs/sample.pdf --pages 3
	python3 -I scripts/mkcpio.py build/card-apps.cpio apps=$(CARD_APPS_DIR) docs=build/card-docs system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR) usr=@$(PORTS_USR) $(BASE_LIB)
	python3 -I scripts/gui-apps-test.py $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/card-apps.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-pkgapp: apps system-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the Packages app test runs on BOARD=pi3"; exit 1; }
	python3 -I scripts/mkcpio.py build/system.cpio system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR)
	python3 -I scripts/pkgapp-test.py $(APPS_DIR) $(PACK) $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/system.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

# The archive apps are built after `apps`, which clears the directory, and pkg-test.py round-trips
# them through the package manager when it finds them there.
test-pkg: apps archivers $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the package test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/sdk-apps.py $(PACK_APP) $(APPS_DIR)
	python3 -I scripts/pkg-test.py $(APPS_DIR) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

test-update: $(TEST_IMG)
	@test "$(BOARD)" = pi3 || { echo "the update test runs on BOARD=pi3"; exit 1; }
	cd tools/update-host && $(CARGO) test --release --target $(HOST)
	cd tools/fs-host && $(CARGO) run --release --target $(HOST) -- $(CURDIR)/build/fs-test replace
	python3 -I scripts/update-test.py $(TEST_IMG) $(QEMU) -semihosting-config enable=on,target=native $(USB_$(BOARD)) -device usb-net,netdev=n0 -netdev user,id=n0

# Nothing else here touches the real repository: the package tests sign and serve their own. This
# boots with the key built into the kernel and installs what the repository host serves today.
test-repo: apps archivers $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the repository check runs on BOARD=virt"; exit 1; }
	python3 -I scripts/repo-check.py $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

# One folder holding both machines' repositories, signed with a throwaway key and served from
# the build machine: the aarch64 one at the root, the x86_64 one in its x86_64/ folder, so the
# split is checked without a published index. The x86_64 half is the user programs packed for
# it: that is all the check needs, so no Wyse image and no stick.
ARCHREPO_APPS := build/x86_64/repo
archrepo-apps: pack
	cd user && $(CARGO) build --release --target x86_64-unknown-none
	@mkdir -p $(ARCHREPO_APPS)
	@for a in hello bench abi; do PACK_ARCH=x86_64 $(PACK) user/target/x86_64-unknown-none/release/$$a $(ARCHREPO_APPS)/$$a.app --name $$a --version 1.0 > /dev/null || exit 1; done

test-archrepo: apps archrepo-apps $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the two-machine repository check runs on BOARD=virt"; exit 1; }
	python3 -I scripts/archrepo-test.py $(abspath $(PACK)) $(abspath $(APPS_DIR)) $(abspath $(ARCHREPO_APPS)) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

# The x86_64 half of that check, seen from a Wyse: the same served folder read over a user-mode
# NIC at 10.0.2.2, and the aarch64 index and signature swapped onto the x86_64/index address
# must be refused by the line that starts it. The stick must reach the serial login (the stage3
# stick does), so build it from this tree first: make BOARD=wyse test-stage3 STAGE3_ONLY=shell.
test-archrepo-wyse: archrepo-apps
	@test -f build/wyse/stage3-stick.img || { echo "build the stick first: make BOARD=wyse test-stage3 STAGE3_ONLY=shell"; exit 1; }
	@test -f build/apps/bench.app || { echo "build the aarch64 apps first: make BOARD=virt apps"; exit 1; }
	python3 -I scripts/wyse-archrepo-test.py $(abspath $(PACK)) $(abspath build/apps) $(abspath $(ARCHREPO_APPS)) 4 build/wyse/stage3-stick.img

# The x86_64 repository this tree built, used the way a person uses it: git, zip and python3
# installed and run on one start of the machine, and a damaged download refused.
test-repo-wyse:
	@test -f build/wyse/stage3-stick.img || { echo "build the stick first: make BOARD=wyse test-stage3 STAGE3_ONLY=shell"; exit 1; }
	@test -f build/x86_64/catalog/x86_64/index || { echo "build the repository first: python3 -I scripts/x86-catalog.py build/x86_64"; exit 1; }
	python3 -I scripts/wyse-repo-test.py build/wyse/stage3-stick.img

# The Archive Utility: the app beside the published tools it drives, with archives built
# on the host and injected the same way the other app tests inject their files.
test-archive: archivers $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the archive test runs on BOARD=virt"; exit 1; }
	cd sdk/apps/archive && PATH="$(HOME)/.cargo/bin:$$PATH" $(abspath $(PACK_APP)) build --release
	python3 -I scripts/archive-test.py $(abspath sdk/apps/archive/archive.app) $(APPS_DIR) $(ARCHIVE_CPIO) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=$(ARCHIVE_CPIO),addr=$(INITRD_$(BOARD)),force-raw=on

# The same app on the desktop, driven through the QEMU monitor the way the other GUI tests
# drive the desktop: a window opens, the archive is extracted, the window closes.
test-archive-gui: archivers system-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the archive desktop test runs on BOARD=pi3"; exit 1; }
	cd sdk/apps/archive && PATH="$(HOME)/.cargo/bin:$$PATH" $(abspath $(PACK_APP)) build --release
	python3 -I scripts/archive-gui-test.py $(abspath sdk/apps/archive/archive.app) $(APPS_DIR) $(ARCHIVE_GUI_CPIO) $(SYSAPPS_DIR) $(SYSTEM_DIR) $(DAEMONS_DIR) $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=$(ARCHIVE_GUI_CPIO),addr=$(INITRD_$(BOARD)),force-raw=on

test-apps-sd: apps dropbear launchd $(TEST_IMG)
	@test "$(BOARD)" = pi3 || { echo "the SD card apps test runs on BOARD=pi3"; exit 1; }
	python3 -I scripts/mkcpio.py $(APPS_CPIO) apps=$(APPS_DIR) system=$(SYSTEM_DIR) daemons=$(DAEMONS_DIR)
	python3 -I scripts/apps-sd-test.py $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) -device loader,file=$(APPS_CPIO),addr=$(INITRD_$(BOARD)),force-raw=on

test-persist: system-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the settings test runs on BOARD=pi3"; exit 1; }
	cd tools/fs-host && $(CARGO) build --release --target $(HOST)
	python3 -I scripts/mkcpio.py build/system.cpio system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR)
	FS_HOST=$(CURDIR)/tools/fs-host/target/$(HOST)/release/fs-host python3 -I scripts/persist-test.py $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/system.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-links: system-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the links test runs on BOARD=pi3"; exit 1; }
	cd tools/fs-host && $(CARGO) build --release --target $(HOST)
	python3 -I scripts/mkcpio.py build/system.cpio system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR)
	FS_HOST=$(CURDIR)/tools/fs-host/target/$(HOST)/release/fs-host python3 -I scripts/links-test.py $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/system.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-users: system-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the users test runs on BOARD=pi3"; exit 1; }
	cd tools/fs-host && $(CARGO) build --release --target $(HOST)
	python3 -I scripts/mkcpio.py build/system.cpio system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR)
	FS_HOST=$(CURDIR)/tools/fs-host/target/$(HOST)/release/fs-host python3 -I scripts/users-test.py $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/system.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-all:
	$(MAKE) test-decoders
	$(MAKE) test-eth
	$(MAKE) test-tcp
	$(MAKE) test-dtb
	$(MAKE) test-bt-host
	$(MAKE) test-audio BOARD=virt
	$(MAKE) test BOARD=pi3
	$(MAKE) test-input BOARD=pi3
	$(MAKE) test-storage BOARD=pi3
	$(MAKE) test-sd BOARD=pi3
	$(MAKE) test-gui BOARD=pi3
	$(MAKE) test-persist BOARD=pi3
	$(MAKE) test-users BOARD=pi3
	$(MAKE) test-apps-sd BOARD=pi3
	$(MAKE) test BOARD=pi4
	$(MAKE) test-sd BOARD=pi4
	$(MAKE) test BOARD=virt
	$(MAKE) test-input BOARD=virt
	$(MAKE) test-storage BOARD=virt
	$(MAKE) test-net BOARD=virt
	$(MAKE) test-pkg BOARD=virt
	$(MAKE) test-archive BOARD=virt
	$(MAKE) test-archive-gui BOARD=pi3
	$(MAKE) test-apps BOARD=virt
	$(MAKE) test-apps BOARD=pi3
	$(MAKE) BOARD=pi5

HOST := $(shell $(RUSTC) -vV | sed -n 's/^host: //p')
IMAGE_HOST = $(CARGO) run -q --manifest-path tools/image-host/Cargo.toml --target $(HOST) --target-dir target/image-host
FUZZ ?= 200000

test-image:
	python3 -I tools/image-host/gen.py build/image-test
	$(IMAGE_HOST) --release -- check build/image-test
	$(IMAGE_HOST) --profile fuzz -- fuzz build/image-test $(FUZZ) 1
	$(IMAGE_HOST) --release -- time build/image-test

test-fs:
	cd tools/fs-host && $(CARGO) run --release --target $(HOST) -- $(CURDIR)/build/fs-test $(or $(SUITE),all)

test-ext4: $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the ext4 test runs on BOARD=virt"; exit 1; }
	cd tools/fs-host && $(CARGO) run --release --target $(HOST) -- $(CURDIR)/build/fs-test ext4
	python3 -I scripts/ext4-test.py $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

pack:
	$(CARGO) build --release --manifest-path tools/pack/Cargo.toml --target $(HOST) --target-dir target/pack

# These are test programs. The Wyse stick carries them in /Applications, so there they are
# packed out of the Launchpad; they still run by name.
TEST_APP_wyse := $() --launchpad no
apps: pack
	cd user && $(CARGO) build --release --target $(NONE_TRIPLE_$(BOARD))
	@rm -rf $(APPS_DIR) && mkdir -p $(APPS_DIR)
	@for a in $(APPS); do PACK_ARCH=$(PACK_ARCH_$(BOARD)) $(PACK) user/target/$(NONE_TRIPLE_$(BOARD))/release/$$a $(APPS_DIR)/$$a.app --name $$a --version 1.0$(TEST_APP_$(BOARD)) || exit 1; done
	@mkdir -p build/linux
	$(RUSTC) --target $(USER_TRIPLE_$(BOARD)) -O $(PIE_RUSTFLAGS) -o build/linux/rhello-$(arch) user/linux/rhello/src/main.rs
	$(RUSTC) --target $(USER_TRIPLE_$(BOARD)) -O $(PIE_RUSTFLAGS) -o build/linux/rpanic user/linux/rpanic/src/main.rs
	$(RUSTC) --target $(USER_TRIPLE_$(BOARD)) -O $(PIE_RUSTFLAGS) -o build/linux/rfiles-$(arch) user/linux/rfiles/src/main.rs
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/chello/main.c -o build/linux/chello
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/cfiles/main.c -o build/linux/cfiles
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/cread/main.c -o build/linux/cread
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/cposix/main.c -o build/linux/cposix
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/cipc/main.c -o build/linux/cipc
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/csock/main.c -o build/linux/csock
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/cvdso/main.c -o build/linux/cvdso
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/cvdso/probe.c -o build/linux/probe
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/cpty/main.c -o build/linux/cpty
	@PACK_ARCH=$(PACK_ARCH_$(BOARD)) $(PACK) build/linux/cvdso $(APPS_DIR)/cvdso.app --name cvdso --version 1.0$(TEST_APP_$(BOARD))
	@mkdir -p build/vdso-apps
	@PACK_ARCH=$(PACK_ARCH_$(BOARD)) $(PACK) build/linux/probe build/vdso-apps/probe.app --name probe --version 1.0$(TEST_APP_$(BOARD))
	@PACK_ARCH=$(PACK_ARCH_$(BOARD)) $(PACK) build/linux/cpty $(APPS_DIR)/cpty.app --name cpty --version 1.0$(TEST_APP_$(BOARD)) --permissions accounts,shell
	@PACK_ARCH=$(PACK_ARCH_$(BOARD)) $(PACK) build/linux/csock $(APPS_DIR)/csock.app --name csock --version 1.0$(TEST_APP_$(BOARD)) --permissions network
	@for a in chello rpanic cread; do PACK_ARCH=$(PACK_ARCH_$(BOARD)) $(PACK) build/linux/$$a $(APPS_DIR)/$$a.app --name $$a --version 1.0$(TEST_APP_$(BOARD)) || exit 1; done
	@for a in cfiles cposix cipc; do PACK_ARCH=$(PACK_ARCH_$(BOARD)) $(PACK) build/linux/$$a $(APPS_DIR)/$$a.app --name $$a --version 1.0$(TEST_APP_$(BOARD)) --permissions home || exit 1; done
	@PACK_ARCH=$(PACK_ARCH_$(BOARD)) $(PACK) build/linux/rhello-$(arch) $(APPS_DIR)/rhello.app --name rhello --version 1.0$(TEST_APP_$(BOARD))
	@PACK_ARCH=$(PACK_ARCH_$(BOARD)) $(PACK) build/linux/rfiles-$(arch) $(APPS_DIR)/rfiles.app --name rfiles --version 1.0$(TEST_APP_$(BOARD)) --permissions home
	@PACK_ARCH=$(PACK_ARCH_$(BOARD)) $(PACK) build/linux/rfiles-$(arch) $(APPS_DIR)/rfiles-nohome.app --name rfiles-nohome --version 1.0$(TEST_APP_$(BOARD))


clibffi: pack
	sh sdk/ports/libffi/build.sh $(abspath $(LIBS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(LIBS_DIR))
	@mkdir -p build/linux
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/clibffi/main.c -I$(LIBS_WORK)/root/usr/include -L$(LIBS_WORK)/root/usr/lib -lffi -o build/linux/clibffi
	@PACK_ARCH=$(PACK_ARCH_$(BOARD)) $(PACK) build/linux/clibffi build/linux/clibffi.app --name clibffi --version 1.0$(TEST_APP_$(BOARD))

.PHONY: clibffi

dropbear: pack
	sh sdk/ports/dropbear/build.sh $(abspath build/dropbear) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(APPS_DIR)) $(abspath $(PORTS_USR))

nano: pack
	sh sdk/ports/nano/build.sh $(abspath $(PORTS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(APPS_DIR))

zsh: pack
	sh sdk/ports/zsh/build.sh $(abspath $(PORTS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(APPS_DIR))

test-zsh: zsh $(if $(filter wyse,$(BOARD)),$(WYSE_TEST_IMG),$(TEST_IMG))
	@mkdir -p build/linux build/zsh-test
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/czsh/main.c -o build/linux/czsh
	$(PACK) build/linux/czsh build/zsh-test/czsh.app --name czsh --version 1.0 --permissions home,shell
ifeq ($(BOARD),wyse)
	python3 -I scripts/wyse-run.py --label zsh --cpio $(CURDIR)/build/zsh-test.cpio --size-mib 64 --lazy -- \
	  python3 -I scripts/zsh-test.py build/zsh-test $(PORTS_USR) build/zsh-test.cpio @QEMU@
else
	@test "$(BOARD)" = virt || { echo "the zsh test runs on BOARD=virt and then starts the desktop part on BOARD=pi3 GPU=sim"; exit 1; }
	python3 -I scripts/zsh-test.py build/zsh-test $(PORTS_USR) build/zsh-test.cpio $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/zsh-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on
	@$(MAKE) --no-print-directory test-zsh-gui BOARD=pi3 GPU=sim
endif

test-zsh-gui: zsh system-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the zsh desktop test runs on BOARD=pi3"; exit 1; }
	python3 -I scripts/mkcpio.py build/zsh-gui.cpio system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR) usr=@$(PORTS_USR)
	python3 -I scripts/zsh-gui-test.py build/zsh-shots $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/zsh-gui.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

DEV_PORTS = vim lua sqlite jq make tmux git
DEV_APPS = vim lua luac sqlite3 jq make tmux git
CARD_PORTS = vim lua sqlite jq make
PORTS_WORK := build/ports
PORTS_USR := $(PORTS_WORK)/usr
ifneq ($(PORT_ARCH),aarch64)
PORTS_WORK := build/$(PORT_ARCH)/ports
PORTS_USR := $(PORTS_WORK)/usr
endif

devports: pack
	@mkdir -p $(APPS_DIR)
	@for port in $(DEV_PORTS); do \
	    sh sdk/ports/$$port/build.sh $(abspath $(PORTS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(APPS_DIR)) || exit 1; \
	done
	@ls $(addprefix $(APPS_DIR)/,$(addsuffix .app,$(DEV_APPS))) $(PORTS_USR)

vim lua sqlite jq tmux git: pack
	sh sdk/ports/$@/build.sh $(abspath $(PORTS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(APPS_DIR))

gnumake: pack
	sh sdk/ports/make/build.sh $(abspath $(PORTS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(APPS_DIR))

$(TEXT_PORTS): pack
	sh sdk/ports/$@/build.sh $(abspath $(PORTS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(APPS_DIR))

textports: $(TEXT_PORTS)

DEBUG_PORTS = strace gdb
DEBUG_CPIO := build/debug-test.cpio

.PHONY: $(DEBUG_PORTS) test-debug

$(DEBUG_PORTS): pack
	sh sdk/ports/$@/build.sh $(abspath $(PORTS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(APPS_DIR))

test-debug: $(DEBUG_PORTS) $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the debugging test runs on BOARD=virt"; exit 1; }
	@test -f $(LDSO) || { echo "run make devtools first"; exit 1; }
	python3 -I scripts/debug-test.py $(PACK) $(LDSO) $(APPS_DIR) $(PORTS_USR) user/linux/cdebug $(DEBUG_CPIO) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=$(DEBUG_CPIO),addr=$(INITRD_$(BOARD)),force-raw=on

test-ports2: devports $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the ports2 test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/ports2-test.py $(APPS_DIR) $(PORTS_USR) build/gcc/out/usr build/ports2.cpio $(subst -m 512M,-m 2G,$(QEMU)) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/ports2.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

CONC_CPIO := build/conc-test.cpio

.PHONY: test-conc
test-conc: pack dropbear launchd awk toybox tmux $(if $(filter wyse,$(BOARD)),$(WYSE_TEST_IMG),$(TEST_IMG))
	@mkdir -p build/linux
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/cconc/main.c -o build/linux/cconc
	@$(PACK) build/linux/cconc $(APPS_DIR)/cconc.app --name cconc --version 1.0 --permissions shell > /dev/null
ifeq ($(BOARD),wyse)
	@# The script builds its own cpio after the runner would have baked the
	@# stick, so the stick is baked at the emulator's start (--lazy).
	SYSTEM_DIR=$(SYSTEM_DIR) DAEMONS_DIR=$(DAEMONS_DIR) python3 -I scripts/wyse-run.py --label conc --cpio $(CURDIR)/$(CONC_CPIO) --size-mib 64 --mem 2G --lazy -- \
	  python3 -I scripts/conc-test.py $(APPS_DIR) $(PORTS_USR) $(CONC_CPIO) @QEMU@
else
	@test "$(BOARD)" = virt || { echo "the concurrency test runs on BOARD=virt"; exit 1; }
	SYSTEM_DIR=$(SYSTEM_DIR) DAEMONS_DIR=$(DAEMONS_DIR) python3 -I scripts/conc-test.py $(APPS_DIR) $(PORTS_USR) $(CONC_CPIO) $(subst -m 512M,-m 2G,$(QEMU)) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=$(CONC_CPIO),addr=$(INITRD_$(BOARD)),force-raw=on
endif

man-index: mandoc
	@sh sdk/ports/mandoc/index.sh $(PORTS_WORK) $(MAN_PAGES)

test-man: less mandoc man-index $(if $(filter wyse,$(BOARD)),$(WYSE_TEST_IMG),$(TEST_IMG))
	@mkdir -p build/linux
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/manpty/main.c -o build/linux/manpty
	@$(PACK) build/linux/manpty $(APPS_DIR)/manpty.app --name manpty --version 1.0 --permissions shell > /dev/null
ifeq ($(BOARD),wyse)
	python3 -I scripts/wyse-run.py --label man --cpio $(CURDIR)/build/man-test.cpio --size-mib 64 --lazy -- \
	  python3 -I scripts/man-test.py $(APPS_DIR) $(PORTS_USR)/share/man $(MAN_PAGES) src/shell/commands.rs build/man-test.cpio @QEMU@
else
	@test "$(BOARD)" = virt || { echo "the man test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/man-test.py $(APPS_DIR) $(PORTS_USR)/share/man $(MAN_PAGES) src/shell/commands.rs build/man-test.cpio $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/man-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on
endif

test-ports: $(TEXT_PORTS) $(if $(filter wyse,$(BOARD)),$(WYSE_TEST_IMG),$(TEST_IMG))
ifeq ($(BOARD),wyse)
	python3 -I scripts/wyse-run.py --label ports --cpio $(CURDIR)/$(PORTS_CPIO) --size-mib 64 --lazy -- \
	  python3 -I scripts/ports-test.py $(APPS_DIR) $(PORTS_CPIO) @QEMU@
else
	@test "$(BOARD)" = virt || { echo "the ports test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/ports-test.py $(APPS_DIR) $(PORTS_CPIO) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=$(PORTS_CPIO),addr=$(INITRD_$(BOARD)),force-raw=on
endif

# The archive tools, in build order: zlib has to be there before the two ports that link it, and the
# ports are quick on a warm tree because each one stamps its own work directory.
ARCHIVE_PORTS = zlib tar zip gzip libarchive
ARCHIVE_APPS = zip unzip tar gzip bsdtar bsdcpio bsdunzip

archivers: pack
	@mkdir -p $(APPS_DIR)
	@for port in $(ARCHIVE_PORTS); do \
	    sh sdk/ports/$$port/build.sh $(abspath $(PORTS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(APPS_DIR)) || exit 1; \
	done
	@ls $(addprefix $(APPS_DIR)/,$(addsuffix .app,$(ARCHIVE_APPS)))

# The repo host keeps port-built apps in prebuilt/, with the version in NAME.version, and indexes
# everything with its own copy of scripts/build-repo.sh. What sits in $(REPO_HOME)/src is a copy of
# the tree rather than a checkout, so this copies the recipes and the port scripts over too, and then
# rebuilds the index from the files that are actually on the host. Apps already in the pool are
# re-indexed from the pool copy, so publishing a new port does not rebuild anything else.
# The host and its path are private to the publisher, so they come from the environment:
# REPO_HOST=the-host REPO_HOME=/srv/bramble make publish-ports
REPO_HOST ?=
REPO_HOME ?= /srv/bramble

publish-ports: archivers
	@test -n "$(REPO_HOST)" || { echo "publish-ports: set REPO_HOST to the repository host"; exit 1; }
	@for app in $(ARCHIVE_APPS); do \
	    scp -q $(APPS_DIR)/$$app.app $(REPO_HOST):$(REPO_HOME)/prebuilt/$$app.app; \
	    scp -q $(APPS_DIR)/$$app.version $(REPO_HOST):$(REPO_HOME)/prebuilt/$$app.version; \
	done
	@scp -q sdk/packages.txt $(REPO_HOST):$(REPO_HOME)/src/sdk/packages.txt
	@scp -q sdk/package-info.txt $(REPO_HOST):$(REPO_HOME)/src/sdk/package-info.txt
	@scp -q scripts/pkgrepo.py $(REPO_HOST):$(REPO_HOME)/src/pkgrepo.py
	@ssh $(REPO_HOST) "mkdir -p $(REPO_HOME)/src/sdk/ports"
	@COPYFILE_DISABLE=1 tar cf - -C sdk ports | ssh $(REPO_HOST) "tar xf - -C $(REPO_HOME)/src"
	@scp -q scripts/repo-index.sh $(REPO_HOST):$(REPO_HOME)/repo-index.sh
	@ssh $(REPO_HOST) "B=$(REPO_HOME) sh $(REPO_HOME)/repo-index.sh"
	@echo "now: make test-repo BOARD=virt, then pkg update && pkg install $(ARCHIVE_APPS) on a desktop"

REPO_PORTS_DIR := build/repo-ports
ifneq ($(PORT_ARCH),aarch64)
REPO_PORTS_DIR := build/$(PORT_ARCH)/repo-ports
endif

# The small SDK apps that are published as packages and are not on the card.
REPO_APPS := archive bedit bterm bview
.PHONY: repo-apps
repo-apps: pack
	@mkdir -p $(REPO_PORTS_DIR)
	@for a in $(REPO_APPS); do (cd sdk/apps/$$a && $(CURDIR)/$(PACK_APP) $(APP_BUILD) > /dev/null) || exit 1; cp sdk/apps/$$a/$$a.app $(REPO_PORTS_DIR)/; sed -n 's/^version *= *"\(.*\)"/\1/p' sdk/apps/$$a/Bramble.toml > $(REPO_PORTS_DIR)/$$a.version; done
	@echo "built $(REPO_APPS) into $(REPO_PORTS_DIR)"
NET_PORTS = traceroute netcat iperf3

# The ArtCraft office and picture programs for the desktop. They need the cargo and rustc of
# rustup with the target of the board, and the C library that sdk/ports/muslx86 builds. A first
# build of all six fetches several GB of sources and takes about an hour.
.PHONY: artcraft test-artcraft
ARTCRAFT_APPS ?= wordcraft gridcraft deckcraft photocraft pdfcraft vectorcraft
ARTCRAFT_TEST := build/artcraft-test
artcraft: pack
	@mkdir -p $(REPO_PORTS_DIR)
	sh sdk/ports/artcraft/build.sh $(abspath $(PORTS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(REPO_PORTS_DIR)) $(ARTCRAFT_APPS)

# GridCraft on the emulated Dell, installed from a repository signed with a key of its own: a table
# typed, the question about saving left open, the file dialog, and the .xlsx read back.
test-artcraft: usbstick
	@test "$(BOARD)" = wyse || { echo "the ArtCraft test runs on BOARD=wyse"; exit 1; }
	$(MAKE) --no-print-directory artcraft ARTCRAFT_APPS=gridcraft
	@rm -rf $(ARTCRAFT_TEST) && mkdir -p $(ARTCRAFT_TEST)
	@cp $(REPO_PORTS_DIR)/gridcraft.pkg $(REPO_PORTS_DIR)/gridcraft-app.app $(ARTCRAFT_TEST)/
	@v=$$(cat $(REPO_PORTS_DIR)/gridcraft.version); printf 'gridcraft-app %s gridcraft-app.app The GridCraft window\ngridcraft %s gridcraft.pkg Spreadsheet from the ArtCraft suite\n' $$v $$v > $(ARTCRAFT_TEST)/recipes
	@python3 -I scripts/pkgrepo.py keygen $(ARTCRAFT_TEST)/key > $(ARTCRAFT_TEST)/key.txt
	python3 -I scripts/pkgrepo.py build $(ARTCRAFT_TEST)/recipes $(ARTCRAFT_TEST)/repo $(ARTCRAFT_TEST)/key --arch x86_64
	python3 -I scripts/wyse-artcraft-test.py $(ARTCRAFT_TEST)/repo $$(grep -oE '[0-9a-f]{64}' $(ARTCRAFT_TEST)/key.txt | head -1) $(ARTCRAFT_TEST)/out --stick $(USBSTICK)

nettools: pack libs
	@mkdir -p $(REPO_PORTS_DIR)
	@for p in $(NET_PORTS); do sh sdk/ports/$$p/build.sh $(abspath $(PORTS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(REPO_PORTS_DIR)) || exit 1; done
	sh sdk/ports/ldns/build.sh $(abspath $(PORTS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(REPO_PORTS_DIR)) $(abspath $(LIBS_WORK)/root/usr)
	sh sdk/ports/curl/build.sh $(abspath $(PORTS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(REPO_PORTS_DIR)) $(abspath $(LIBS_WORK)/root/usr)

gitpkg: pack
	@mkdir -p $(REPO_PORTS_DIR)
	sh sdk/ports/git/package.sh $(abspath build/gitpkg) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(REPO_PORTS_DIR))

test-nettools: zsh nettools gitpkg $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the network tools test runs on BOARD=virt"; exit 1; }
	@rm -rf build/nettools-usr && cp -R $(PORTS_USR) build/nettools-usr
	@rm -rf build/nettools-usr/libexec/git-core build/nettools-usr/share/git-core build/nettools-usr/share/man/man[157]/git*.[157].gz build/nettools-usr/share/man/man1/scalar.1.gz
	python3 -I scripts/mkcpio.py build/nettools-test.cpio usr=@build/nettools-usr
	python3 -I scripts/nettools-test.py $(REPO_PORTS_DIR) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/nettools-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

BROWSER_PORTS = libstdcxx zlib/shared libffi/shared pcre2 glib expat/shared libpng/shared libjpeg-turbo/shared libwebp/shared brotli freetype/shared fontconfig/shared icu harfbuzz/shared libxml2/shared sqlite/shared openssl/shared wayland/shared wayland-protocols/shared libxkbcommon/shared libpsl nghttp2 libsoup glib-networking libgpg-error libgcrypt libtasn1
BROWSER_WORK := build/browser

browser: gl
	@test -f build/gcc/out/usr/lib/libc.so || { echo "run make devtools first"; exit 1; }
	@for p in $(BROWSER_PORTS); do \
	    case $$p in */*) s=sdk/ports/$$p.sh ;; *) s=sdk/ports/$$p/build.sh ;; esac; \
	    sh $$s $(abspath $(BROWSER_WORK)) || exit 1; \
	done
	@sh sdk/ports/mesa/shared.sh $(abspath $(BROWSER_WORK)) $(abspath $(LIBS_WORK)/stage/mesa)
	@for p in libwpe libepoxy wpewebkit cog; do sh sdk/ports/$$p/build.sh $(abspath $(BROWSER_WORK)) || exit 1; done

browserpkg: pack browser
	@mkdir -p $(REPO_PORTS_DIR)
	sh sdk/ports/browser/package.sh $(abspath $(BROWSER_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(REPO_PORTS_DIR))
	sh sdk/ports/web-fonts/package.sh $(abspath $(BROWSER_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(REPO_PORTS_DIR))

test-browser: browserpkg system-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the browser test runs on BOARD=pi3 GPU=sim"; exit 1; }
	BRAMBLE_PACK=$(abspath $(PACK)) python3 -I scripts/browser-test.py $(REPO_PORTS_DIR) build/browser-test.cpio system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR) $(BASE_LIB) -- $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/browser-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-browser-display: zsh browserpkg system-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the browser display test runs on BOARD=pi3"; exit 1; }
	BRAMBLE_PACK=$(abspath $(PACK)) BRAMBLE_BROWSER_TEST=display python3 -I scripts/browser-test.py $(REPO_PORTS_DIR) build/browser-display.cpio system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR) usr=@$(PORTS_USR) $(BASE_LIB) -- $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/browser-display.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-browser-scale: browserpkg system-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the browser scale test runs on BOARD=pi3"; exit 1; }
	BRAMBLE_PACK=$(abspath $(PACK)) BRAMBLE_BROWSER_TEST=scale python3 -I scripts/browser-test.py $(REPO_PORTS_DIR) build/browser-scale.cpio system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR) $(BASE_LIB) -- $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/browser-scale.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-browser-speed: browserpkg system-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the browser speed test runs on BOARD=pi3 GPU=sim"; exit 1; }
	python3 -I scripts/browser-speed.py $(REPO_PORTS_DIR) build/browser-speed.cpio system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR) $(BASE_LIB) -- $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/browser-speed.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

LIB_PORTS = zlib/lib libffi/build expat/build libpng/build libjpeg-turbo/build freetype/build fontconfig/build harfbuzz/build libwebp/build libuuid/build openssl/build

nginxpkg: pack libs
	@mkdir -p $(REPO_PORTS_DIR)
	sh sdk/ports/nginx/build.sh $(abspath $(PORTS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(REPO_PORTS_DIR)) $(abspath $(LIBS_WORK)/root/usr)

test-nginx: nginxpkg launchd zsh $(TEST_IMG)
	@case "$(BOARD)" in virt|pi3) ;; *) echo "the nginx test runs on BOARD=virt or BOARD=pi3"; exit 1;; esac
	NGINX_TEST_ZSH=$(abspath $(PORTS_USR))/bin/zsh NGINX_TEST_CPIO=$(abspath build/nginx-test-$(BOARD).cpio) NGINX_TEST_INITRD=$(INITRD_$(BOARD)) SYSTEM_DIR=$(SYSTEM_DIR) DAEMONS_DIR=$(DAEMONS_DIR) python3 -I scripts/nginx-test.py $(REPO_PORTS_DIR) $(PACK) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

OPENSSH_EXTRAS = rsync autossh sshpass

opensshpkg: pack libs
	@mkdir -p $(REPO_PORTS_DIR)
	sh sdk/ports/openssh/build.sh $(abspath $(PORTS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(REPO_PORTS_DIR)) $(abspath $(LIBS_WORK)/root/usr)
	@for p in $(OPENSSH_EXTRAS); do sh sdk/ports/openssh/$$p.sh $(abspath $(PORTS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(REPO_PORTS_DIR)) || exit 1; done

test-openssh: opensshpkg dropbear launchd zsh toybox $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the openssh test runs on BOARD=virt"; exit 1; }
	@test -f $(LDSO) || { echo "$(LDSO) is missing; run make devtools"; exit 1; }
	OPENSSH_TEST_ZSH=$(abspath $(PORTS_USR))/bin/zsh OPENSSH_TEST_LDSO=$(abspath $(LDSO)) OPENSSH_TEST_CPIO=$(abspath build/openssh-test.cpio) OPENSSH_TEST_INITRD=$(INITRD_$(BOARD)) SYSTEM_DIR=$(SYSTEM_DIR) DAEMONS_DIR=$(DAEMONS_DIR) python3 -I scripts/openssh-test.py $(REPO_PORTS_DIR) $(APPS_DIR) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

# The five after pcre2 are the ones a program links rather than runs: Python's standard library
# asks for each of them by name, and building them here is what puts sqlite3, bz2, lzma, zstd and
# curses back into it.
LIB_PORTS = zlib/lib libffi/build expat/build libpng/build libjpeg-turbo/build freetype/build fontconfig/build harfbuzz/build libwebp/build libuuid/build openssl/build pcre2/build sqlite/lib bzip2/lib xz/lib zstd/lib ncurses/lib libedit/lib
LIBS_WORK := build/libs
LIBS_DIR := $(LIBS_WORK)/pkg
ifneq ($(PORT_ARCH),aarch64)
LIBS_WORK := build/$(PORT_ARCH)/libs
LIBS_DIR := $(LIBS_WORK)/pkg
endif

VLC_WORK := build/vlc
VLC_DIR := $(VLC_WORK)/pkg

vlc: wayland-libs
	@test -n "$(VLC_DEPS)" || { echo "set VLC_DEPS to a folder holding the media library packages (ffmpeg, libass, taglib, ...)"; exit 1; }
	@mkdir -p $(VLC_DIR)
	@rm -rf $(VLC_WORK)/deps && python3 -I scripts/pkgroot.py $(VLC_WORK)/deps $(filter-out $(LIBS_DIR)/mesa.pkg $(LIBS_DIR)/sdl2.pkg,$(wildcard $(LIBS_DIR)/*.pkg)) $$(ls $(VLC_DEPS)/*.app $(VLC_DEPS)/*.pkg 2>/dev/null) >/dev/null
	sh sdk/ports/vlc/build.sh $(abspath $(VLC_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(VLC_DIR)) $(abspath $(VLC_WORK)/deps)

test-vlc: vlc $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the VLC test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/vlc-test.py $(PACK) $(VLC_DIR) build/vlc-test.cpio $(subst -m 512M,-m 2G,$(QEMU)) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/vlc-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-vlc-display: vlc system-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the VLC desktop test runs on BOARD=pi3"; exit 1; }
	python3 -I scripts/vlc-desktop-test.py $(VLC_DIR) build/vlc-display.cpio system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR) $(BASE_LIB) -- $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/vlc-display.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-calls: pack $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the system call test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/calls-test.py $(PACK_APP) build/calls-test.cpio $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/calls-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-dynlink: pack $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the dynamic linking test runs on BOARD=virt"; exit 1; }
	@test -f $(LDSO) || { echo "run make devtools first"; exit 1; }
	python3 -I scripts/dynlink-test.py $(PACK_APP) $(PACK) $(LDSO) build/dynlink-test.cpio $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/dynlink-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

# The Wyse counterpart of test-dynlink: the same checks, the test programs built with zig cc
# (there is no aarch64 gcc for x86_64), the guest the test kernel through scripts/wyse-run.py.
# The runner's stick is assembled with bramble-firmware.cpio = the test's cpio, so the guest
# runs exactly the /lib/ld-musl-x86_64.so.1 the usbstick rule puts on the real stick.
test-dynlink-wyse: $(LDSO_X86) $(WYSE_TEST_IMG)
	python3 -I scripts/wyse-run.py --label dynlink --lazy --cpio $(CURDIR)/build/dynlink-wyse.cpio -- \
	python3 -I scripts/dynlink-test.py --zig x86_64-linux-musl $(CURDIR)/$(LDSO_X86) $(CURDIR)/build/dynlink-wyse.cpio @QEMU@

test-admin: $(if $(filter wyse,$(BOARD)),$(WYSE_TEST_IMG),$(TEST_IMG))
ifeq ($(BOARD),wyse)
	cd tools/fs-host && $(CARGO) build --release --target $(HOST)
	@mkdir -p build/admin-x86/bin
	zig cc -target $(ZIG_TRIPLE_wyse) -fPIE -pie -O2 -Wall -o build/admin-x86/bin/cadmin user/linux/cadmin/main.c
	python3 -I scripts/mkcpio.py build/admin-test.cpio usr=@build/admin-x86
	python3 -I scripts/wyse-run.py --label admin --cpio $(CURDIR)/build/admin-test.cpio -- \
	  python3 -I scripts/admin-test.py $(CURDIR)/tools/fs-host/target/$(HOST)/release/fs-host build/admin-test.cpio @QEMU@
else
	@test "$(BOARD)" = virt || { echo "the admin system call test runs on BOARD=virt"; exit 1; }
	cd tools/fs-host && $(CARGO) build --release --target $(HOST)
	python3 -I scripts/admin-test.py $(CURDIR)/tools/fs-host/target/$(HOST)/release/fs-host build/admin-test.cpio $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/admin-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on
endif

libs: pack
	@rm -rf $(LIBS_WORK)/root && mkdir -p $(LIBS_DIR)
	@for port in $(LIB_PORTS); do \
	    sh sdk/ports/$$port.sh $(abspath $(LIBS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(LIBS_DIR)) || exit 1; \
	done
	@ls $(LIBS_DIR)/*.pkg

sysroot: libs
	sh sdk/ports/sysroot.sh build/gcc/out/usr $(LIBS_WORK)/root build/sysroot

test-libs: sysroot $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the library test runs on BOARD=virt"; exit 1; }
	@test -x build/gcc/out/usr/bin/gcc || { echo "run make devtools first"; exit 1; }
	python3 -I scripts/libs-test.py $(PACK) build/gcc/out/usr $(LIBS_DIR) build/libs-test.cpio $(subst -m 512M,-m 2G,$(QEMU)) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/libs-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

llvm:
	@sh sdk/ports/llvm/build.sh $(abspath $(LIBS_WORK))

gl: libs llvm
	@sh sdk/ports/mesa/build.sh $(abspath $(LIBS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(LIBS_DIR))

WAYLAND_PORTS = wayland wayland-protocols libxkbcommon sdl2
WAYLAND_APPS := build/wayland/apps

wayland-libs: libs
	@for port in $(WAYLAND_PORTS); do \
	    sh sdk/ports/$$port/build.sh $(abspath $(LIBS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(LIBS_DIR)) || exit 1; \
	done

wayland-clients: wayland-libs
	@rm -rf $(WAYLAND_APPS)
	@sh sdk/ports/wayland/clients.sh $(abspath $(LIBS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(WAYLAND_APPS))
	@(cd sdk/apps/calculator && $(CURDIR)/$(PACK_APP) build --release > /dev/null) || exit 1
	@cp sdk/apps/calculator/calculator.app $(WAYLAND_APPS)/

test-wayland: wayland-clients system-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the Wayland test runs on BOARD=pi3"; exit 1; }
	cd system/wayland && $(CARGO) test --release --target $(HOST) -q
	python3 -I scripts/mkcpio.py build/wayland.cpio apps=$(WAYLAND_APPS) system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR)
	python3 -I scripts/wayland-test.py $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/wayland.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-gl: gl $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the GL test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/gl-test.py $(PACK_APP) build/gcc/out/usr $(LIBS_WORK)/stage/mesa-llvm/usr build/gl-test.cpio $(subst -m 512M,-m 2G,$(QEMU)) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/gl-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-gl-native: gl $(RUN_IMG)
	@test "$(BOARD)" = virt || { echo "the native GL build test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/gl-test.py --native $(PACK_APP) build/gcc/out/usr $(LIBS_WORK)/stage/mesa/usr build/gl-native.cpio $(subst -m 512M,-m 2G,$(QEMU)) -kernel $(call BOOT,qemu) $(USB_$(BOARD)) -device loader,file=build/gl-native.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-gl-v3d: gl $(V3D_IMG)
	@test "$(BOARD)" = pi3 || { echo "the simulated V3D test runs on BOARD=pi3"; exit 1; }
	python3 -I scripts/gl-test.py --v3d-sim $(PACK_APP) build/gcc/out/usr $(LIBS_WORK)/stage/mesa-llvm/usr build/gl-v3d.cpio $(QEMU) -semihosting-config enable=on,target=native -kernel $(V3D_IMG) $(USB_$(BOARD)) -device loader,file=build/gl-v3d.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

gears: gl
	@rm -rf build/gl/apps && mkdir -p build/gl/apps
	@(cd sdk/apps/gears && GL=$(abspath $(LIBS_WORK)/stage/mesa-llvm/usr) GCC=$(abspath build/gcc/out/usr) $(CURDIR)/$(PACK_APP) port > /dev/null) || exit 1
	@mv sdk/apps/gears/gears.app build/gl/apps/ && rm -rf sdk/apps/gears/gears sdk/apps/gears/.bramble
	@ls -l build/gl/apps/gears.app

shot-gears: gears system-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the Gears screenshot runs on BOARD=pi3"; exit 1; }
	python3 -I scripts/mkcpio.py build/gears.cpio apps=build/gl/apps system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR)
	python3 -I scripts/gears-shot.py build/gl/shots $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/gears.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

.PHONY: llvm test-vk vkcube shot-vkcube

test-vk: gl $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the Vulkan test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/vk-test.py $(PACK_APP) build/gcc/out/usr $(LIBS_WORK)/stage/mesa-llvm/usr $(LIBS_WORK)/glslang-host/bin/glslangValidator build/vk-test.cpio $(subst -m 512M,-m 2G,$(QEMU)) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/vk-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

vkcube: gl
	@rm -rf build/vk/apps && mkdir -p build/vk/apps
	@sh sdk/ports/vkcube/build.sh $(abspath build/vk/work) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath build/vk/apps) $(abspath $(LIBS_WORK)/stage/mesa-llvm/usr)

shot-vkcube: vkcube system-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the vkcube screenshot runs on BOARD=pi3"; exit 1; }
	python3 -I scripts/mkcpio.py build/vkcube.cpio apps=build/vk/apps system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR)
	python3 -I scripts/vkcube-shot.py build/vk/shots $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=build/vkcube.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

MEDIA_PORTS = libogg libvorbis opus flac mpg123 dav1d fribidi libass libebml libmatroska libxml2 liblua libdvbpsi libsamplerate taglib ffmpeg

.PHONY: media-libs test-media-libs

media-libs: libs
	@for port in $(MEDIA_PORTS); do \
	    sh sdk/ports/$$port/build.sh $(abspath $(LIBS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(LIBS_DIR)) || exit 1; \
	done
	@ls $(addprefix $(LIBS_DIR)/,$(addsuffix .pkg,$(MEDIA_PORTS)))

test-media-libs: media-libs $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the media library test runs on BOARD=virt"; exit 1; }
	@test -x build/gcc/out/usr/bin/gcc || { echo "run make devtools first"; exit 1; }
	python3 -I scripts/media-libs-test.py build/gcc/out/usr $(LIBS_DIR) build/media-libs-test.cpio $(subst -m 512M,-m 2G,$(QEMU)) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/media-libs-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

TOOL_PORTS = pkgconf ninja python3 cmake
TOOLS_WORK := build/tools
TOOLS_DIR := $(TOOLS_WORK)/pkg
ifneq ($(PORT_ARCH),aarch64)
TOOLS_WORK := build/$(PORT_ARCH)/tools
TOOLS_DIR := $(TOOLS_WORK)/pkg
endif

tools: libs
	@mkdir -p $(TOOLS_DIR)
	@for port in $(TOOL_PORTS); do \
	    sh sdk/ports/$$port/build.sh $(abspath $(TOOLS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(TOOLS_DIR)) $(abspath $(LIBS_WORK)/root) || exit 1; \
	done
	@ls $(TOOLS_DIR)/*.pkg

test-tools: tools $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the tools test runs on BOARD=virt"; exit 1; }
	@test -x build/gcc/out/usr/bin/gcc || { echo "run make devtools first"; exit 1; }
	python3 -I scripts/tools-test.py $(PACK) build/gcc/out/usr $(LIBS_DIR) $(TOOLS_DIR) build/libs-test.cpio $(subst -m 512M,-m 2G,$(QEMU)) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/libs-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

SERVER_PORTS = erlang elixir postgresql
SERVERS_WORK := build/servers
SERVERS_DIR := $(SERVERS_WORK)/pkg
ifneq ($(PORT_ARCH),aarch64)
SERVERS_WORK := build/$(PORT_ARCH)/servers
SERVERS_DIR := $(SERVERS_WORK)/pkg
endif

.PHONY: servers test-servers test-servers-sd

servers: libs
	@mkdir -p $(SERVERS_DIR)
	@for port in $(SERVER_PORTS); do \
	    sh sdk/ports/$$port/build.sh $(abspath $(SERVERS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(SERVERS_DIR)) $(abspath $(LIBS_WORK)/root) || exit 1; \
	done
	@ls $(SERVERS_DIR)/*.pkg

test-servers: servers $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the servers test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/servers-test.py $(PACK) $(LIBS_DIR) $(SERVERS_DIR) $(SERVERS_WORK)/stage/postgresql-client $(LIBS_WORK)/root build/servers-test.cpio $(subst -m 512M,-m 2G,$(QEMU)) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/servers-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-servers-sd: servers $(TEST_IMG)
	@test "$(BOARD)" = pi3 || { echo "the PostgreSQL server test needs a card and runs on BOARD=pi3"; exit 1; }
	python3 -I scripts/servers-test.py $(PACK) $(LIBS_DIR) $(SERVERS_DIR) $(SERVERS_WORK)/stage/postgresql-client $(LIBS_WORK)/root build/servers-test.cpio $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/servers-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

devtools:
	sh sdk/ports/gcc/build.sh $(abspath build/gcc)
	python3 -I scripts/mkcpio.py $(DEVTOOLS) .=@build/gcc/out/usr
	@ls -l $(DEVTOOLS)

# musl 1.2.5 for x86_64, built with zig cc: the Wyse's /lib/ld-musl-x86_64.so.1. The build
# is its own port (sdk/ports/muslx86), output in build/muslx86, stamped like the rest.
musl-x86:
	sh sdk/ports/muslx86/build.sh $(CURDIR)/build/muslx86
	@ls -l $(LDSO_X86)

clippy:
ifeq ($(origin BOARD),command line)
	@if [ "$(BOARD)" = "wyse" ]; then RUSTC_BOOTSTRAP=1 RUSTFLAGS="-C target-cpu=$(CPU_wyse) $(EXTRA_RUSTFLAGS_wyse)" $(CARGO) clippy --release --no-default-features --features wyse $(WYSE_ZFLAGS) --target $(TRIPLE_wyse) --target-dir target/clippy-wyse -- -D warnings; else RUSTFLAGS="-C target-cpu=$(CPU_$(BOARD)) $(EXTRA_RUSTFLAGS_$(BOARD))" $(CARGO) clippy --release --no-default-features --features $(BOARD) --target $(TRIPLE_$(BOARD)) --target-dir target/clippy-$(BOARD) -- -D warnings; fi
else
	@$(foreach b,$(BOARDS) virt,RUSTFLAGS="-C target-cpu=$(CPU_$(b)) $(EXTRA_RUSTFLAGS_$(b))" $(CARGO) clippy --release --no-default-features --features $(b) --target $(TRIPLE_$(b)) --target-dir target/clippy-$(b) -- -D warnings &&) true
	@$(foreach b,wyse,RUSTC_BOOTSTRAP=1 RUSTFLAGS="-C target-cpu=$(CPU_$(b)) $(EXTRA_RUSTFLAGS_$(b))" $(CARGO) clippy --release --no-default-features --features $(b) $(WYSE_ZFLAGS) --target $(TRIPLE_$(b)) --target-dir target/clippy-$(b) -- -D warnings &&) true
endif

adduser:
	@test -n "$(NAME)" || { echo "usage: make adduser NAME=yourname"; exit 1; }
	python3 -I scripts/adduser.py accounts $(NAME)

build/firmware/%:
	@mkdir -p build/firmware
	curl -fsSL -o $@ $(FIRMWARE_URL)/$*

PREINSTALL ?= all
PREINSTALL_DIR := build/preinstall
PREINSTALL_ON = $(filter-out none,$(PREINSTALL))
PREINSTALL_FILES = $(if $(PREINSTALL_ANY),usr/share/licenses/preinstalled-sources.txt=$(PREINSTALL_DIR)/sources.txt)
PACKS_CPIO := $(PREINSTALL_DIR)/bramble-packages.cpio
CARD_CPIO = lib/firmware=boot/firmware $(BASE_LIB) apps=$(CARD_APPS_DIR) docs=build/card-docs system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR) usr=@$(PORTS_USR) $(PREINSTALL_FILES)
INITRAMFS_MAX := 243269632

PREINSTALL_LOCAL ?=
PREINSTALL_LOCAL_KEY ?= $(DEBIAN_REPO_KEY)
PREINSTALL_ANY = $(PREINSTALL_ON)$(PREINSTALL_LOCAL)
PACKS_MAX := 4294967295

preinstall:
	$(if $(PREINSTALL_ANY),python3 -I scripts/preinstall.py $(PREINSTALL_DIR) "$(or $(PREINSTALL_ON),none)" $(PORTS_USR) $(if $(PREINSTALL_REPO),--repo $(PREINSTALL_REPO)) $(foreach r,$(PREINSTALL_LOCAL),--local $(r) $(PREINSTALL_LOCAL_KEY)),@echo "PREINSTALL=none: the card image ships no packages")
	$(if $(PREINSTALL_ANY),python3 -I scripts/mkcpio.py $(PACKS_CPIO) preinstall=$(PREINSTALL_DIR)/bundle,@rm -f $(PACKS_CPIO))
	$(if $(PREINSTALL_ANY),@test $$(wc -c < $(PACKS_CPIO)) -le $(PACKS_MAX) || { echo "$(PACKS_CPIO) is 4 GiB or more and cannot go on a FAT32 card"; exit 1; })

test-preinstall: card-apps preinstall $(TEST_IMG)
	@test "$(BOARD)" = pi3 || { echo "the preinstall test runs on BOARD=pi3"; exit 1; }
	@test -n "$(PREINSTALL_ON)" || { echo "the preinstall test needs PREINSTALL=all or a list of packages"; exit 1; }
	@mkdir -p build/card-docs
	python3 -I scripts/mkpdf.py build/card-docs/sample.pdf --pages 3
	python3 -I scripts/mkcpio.py build/preinstall-test.cpio $(CARD_CPIO)
	python3 -I scripts/preinstall-test.py $(PREINSTALL_DIR) build/preinstall-test.cpio boot/config.txt $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/preinstall-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-preinst:
	$(MAKE) --no-print-directory test-preinstall BOARD=pi3

test-usroverlay: card-apps preinstall $(TEST_IMG)
	@test "$(BOARD)" = pi3 || { echo "the layered /usr test runs on BOARD=pi3"; exit 1; }
	@test "$(PREINSTALL)" = all || { echo "the layered /usr test needs PREINSTALL=all"; exit 1; }
	@test -f $(DEVTOOLS) || { echo "run make devtools first"; exit 1; }
	@mkdir -p build/card-docs
	python3 -I scripts/mkpdf.py build/card-docs/sample.pdf --pages 3
	python3 -I scripts/mkcpio.py build/usroverlay-test.cpio $(CARD_CPIO)
	python3 -I scripts/usroverlay-test.py $(PREINSTALL_DIR) build/usroverlay-test.cpio boot/config.txt $(DEVTOOLS) $(PACK) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/usroverlay-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-cardpkg: card-apps preinstall $(RUN_IMG)
	@test "$(BOARD)" = pi3 || { echo "the card package test runs on BOARD=pi3"; exit 1; }
	@mkdir -p build/card-docs
	python3 -I scripts/mkpdf.py build/card-docs/sample.pdf --pages 3
	python3 -I scripts/mkcpio.py build/cardpkg-test.cpio $(CARD_CPIO)
	python3 -I scripts/cardpkg-test.py $(PREINSTALL_DIR) build/cardpkg-test.cpio boot/config.txt $(PACK) $(QEMU) -kernel $(call BOOT,qemu) $(USB_$(BOARD)) -device loader,file=build/cardpkg-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

APPFIX_DIR := build/appfix
APPFIX_ENV = APPFIX_NANO=$(CARD_APPS_DIR)/nano.app APPS_DIR=$(APPS_DIR) PORTS_USR=$(PORTS_USR) SYSTEM_DIR=$(SYSTEM_DIR) SYSAPPS_DIR=$(SYSAPPS_DIR) DAEMONS_DIR=$(DAEMONS_DIR)

test-appfix: apps dropbear card-apps zsh
	@$(MAKE) --no-print-directory build/pi3/kernel8-test.img build/pi3/kernel8-gui-gpusim.img BOARD=pi3 GPU=sim
	@$(MAKE) --no-print-directory build/virt/kernel8-test.img BOARD=virt
	@rm -rf $(APPFIX_DIR) && mkdir -p $(APPFIX_DIR)/apps $(APPFIX_DIR)/tree/usr/bin build/linux
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/cpath/main.c -o build/linux/cpath
	$(PACK) build/linux/cpath $(APPFIX_DIR)/apps/cpath.app --name cpath --version 1.0 --permissions home > /dev/null
	$(PACK) build/linux/cpath $(APPFIX_DIR)/greet.app --name greet --version 1.0 > /dev/null
	cp build/linux/cpath $(APPFIX_DIR)/tree/usr/bin/pathtool
	$(PACK) --kind files $(APPFIX_DIR)/tree $(APPFIX_DIR)/pathtool.pkg --name pathtool --version 1.0 > /dev/null
	$(APPFIX_ENV) python3 -I scripts/appfix-test.py card $(APPFIX_DIR) qemu-system-aarch64 $(QEMU_pi3) -display none -serial stdio -semihosting-config enable=on,target=native -kernel build/pi3/kernel8-test.img $(USB_pi3)
	$(APPFIX_ENV) python3 -I scripts/appfix-test.py ssh $(APPFIX_DIR) qemu-system-aarch64 $(QEMU_virt) -display none -serial stdio -semihosting-config enable=on,target=native -kernel $(call ELF,target/virt-test) $(USB_virt)
	$(APPFIX_ENV) python3 -I scripts/appfix-test.py gui $(APPFIX_DIR) qemu-system-aarch64 $(QEMU_pi3) -display none -serial stdio -kernel build/pi3/kernel8-gui-gpusim.img $(USB_pi3)

sdcard: all-boards card-apps $(if $(PREINSTALL_ANY),preinstall) $(addprefix build/firmware/,$(FIRMWARE))
	rm -rf build/sdcard
	mkdir -p build/sdcard
	cp $(addprefix build/firmware/,$(FIRMWARE)) build/sdcard/
	cp boot/config.txt build/sdcard/
	for b in $(BOARDS); do cp build/$$b/kernel8.img build/sdcard/bramble-$$b.img; done
	@mkdir -p build/card-docs
	python3 -I scripts/mkpdf.py build/card-docs/sample.pdf --pages 3
	python3 -I scripts/mkcpio.py build/sdcard/bramble-firmware.cpio $(CARD_CPIO) $(if $(wildcard wifi.conf),wifi.conf=wifi.conf)
	@test $$(wc -c < build/sdcard/bramble-firmware.cpio) -le $(INITRAMFS_MAX) || { echo "bramble-firmware.cpio is over 232 MiB, more than config.txt leaves room for at 0x20000000"; exit 1; }
	$(if $(PREINSTALL_ANY),cp $(PACKS_CPIO) build/sdcard/)
	@ls -l build/sdcard/*.cpio
	@echo "Copy everything in build/sdcard to the FAT32 partition of an SD card."

.PHONY: zoneinfo test-tz test-tz-host

ZONEINFO := $(PORTS_WORK)/usr/share/zoneinfo
TZ_DIR := build/tz-test

zoneinfo:
	@sh sdk/ports/tzdata/build.sh $(abspath $(PORTS_WORK))

test-tz-host: zoneinfo
	cd sdk/crates/bramble-tz && BRAMBLE_ZONEINFO=$(abspath $(ZONEINFO)) $(CARGO) test --release --target $(HOST) --target-dir $(abspath target/tz-host)
	cd tools/tz-host && $(CARGO) build --release --target $(HOST) --target-dir $(abspath target/tz-host)
	python3 -I scripts/tz-host-check.py target/tz-host/$(HOST)/release/tz-host $(ZONEINFO)

test-tz: test-tz-host system-apps $(TEST_IMG) $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the time zone test runs on BOARD=pi3"; exit 1; }
	@mkdir -p $(TZ_DIR)/apps
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/tzc/main.c -o $(TZ_DIR)/tzc
	@$(PACK) $(TZ_DIR)/tzc $(TZ_DIR)/apps/tzc.app --name tzc --version 1.0 > /dev/null
	python3 -I scripts/tz-test.py $(ZONEINFO) $(TZ_DIR) $(SYSTEM_DIR) $(SYSAPPS_DIR) $(DAEMONS_DIR) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) -device loader,file=$(TZ_DIR)/tz-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on
	python3 -I scripts/tz-gui-test.py $(QEMU) -kernel $(call BOOT,$(GUI)) $(USB_$(BOARD)) -device loader,file=$(TZ_DIR)/tz-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

SYSTEM_RELEASE ?= build/system-release
RELEASE_VERSION ?= $(shell sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
RELEASE_SERIAL ?= 0

system-release: sdcard
	@test -n "$(RELEASE_KEY)" || { echo "set RELEASE_KEY to the repository signing key file"; exit 1; }
	python3 -I scripts/sysrelease.py build $(SYSTEM_RELEASE) $(RELEASE_KEY) $(RELEASE_VERSION) $(RELEASE_SERIAL) $(foreach b,$(BOARDS),$(b)=build/sdcard/bramble-$(b).img,build/sdcard/bramble-firmware.cpio) $(if $(RELEASE_NOTES),--notes "$(RELEASE_NOTES)")
	@echo "$(SYSTEM_RELEASE)/system goes next to the package index; publishing it needs a go-ahead"

clean:
	rm -rf target build tools/fs-host/target tools/eth-host/target tools/bt-host/target tools/audio-host/target tools/hdmi-host/target tools/v3d-host/target tools/update-host/target tools/v3d45-host/target tools/fw-host/target user/target

# The third-party crate licences of the programs we ship. `notices` rewrites
# docs/third-party-crates.txt from the registry and ends with 1 while any crate
# has no licence file or a licence outside the permissive set (a human looks);
# `check-notices` fails if the file would change.
.PHONY: notices check-notices
notices:
	python3 -I scripts/crate-notices.py

check-notices:
	python3 -I scripts/crate-notices.py --check

# Stage 3 items 2 and 3: every C test program in user/linux/* built for the Wyse's
# own architecture and run on the machine, one honest line each. This gate is a
# measurement of the x86 system-call dispatch, so most rows read FAIL while it still
# answers -ENOSYS, and a FAIL here is the answer rather than a broken gate. See
# scripts/wyse-stage3-test.py for what each row means and what is not run.
.PHONY: test-stage3 test-abi
# The kernel's copies of the C library's numbers, compared with its headers for both
# processors. Takes a few seconds; the program user/linux/cabi asks the kernel itself.
test-abi:
	python3 -I scripts/abi-check.py
STAGE3_APPS := chello cpath cposix csigchld cconc fileio cseccomp cptrace csock cnet6 smpthreads \
	smpstress cipc cread cfiles cgrow pcache cstore cadmin ckgaps osstone clatency \
	swaptest swappress tzc termfile fwatch netstall fwtest cpty manpty cvdso cgsbase cepoll ctimerfd cfpu cflags cabi csigwait cpidfd \
	cattach cacross cleave csockopt cslic slicebench cpi cmulticast
# A folder with strace.app and gdb.app for x86_64 adds the rows that run them.
STAGE3_SAVED_APPS ?=
STAGE3_DBG_APPS := $(if $(STAGE3_SAVED_APPS),strace gdb,)
STAGE3_NET := csock cnet6 netstall fwtest cmulticast
# What each program is packed with, beyond the network ones. Each line is what the rule that
# runs this program on the Pi packs it with, taken from the PACK lines, so the gate is not
# asking for more than the Pi test does. A program whose exec of a shell command is answered
# EACCES is not testing a shell command; it is testing a permission it was never given.
#   cpath mkdirs and renames in its home folder (`home`, Makefile:1525);
#   cfiles mkdirs in its own home folder (`home`, Makefile:1067);
#   cposix does the same, and the 10:16 log shows its umask, mkfifo and unix socket bind
#     checks all coming back EACCES for want of it (Makefile:1067 again);
#   cipc is packed by that same line (`cfiles cposix cipc`, Makefile:1067), and it showed
#     up only once the arch fix let it reach its ramfs section, which maps a file under
#     home: `home: read sees writes through a shared file mapping FAILED (errno 13)`;
#   csigchld runs shells and their children (`home,shell`, Makefile:374);
#   cconc runs `sleep` and `yes` on ptys it opens (`shell`, Makefile:1147 - the Pi's failure
#     for want of it is `zsh: permission denied: sleep`, which is every step of the row);
#   cseccomp's first step in the non-root case is `setgid(1000); setuid(1000)`, EPERM without
#     `accounts` (src/shell/app.rs:780), and the seccomp rule packs it `home,accounts`
#     (Makefile:370);
#   smpstress wants both, because it is the Pi's own line for it (`home,network`,
#     Makefile:333) and `STAGE3_NET` would otherwise be overwritten by this one;
#   termfile writes its log and its command into its home folder (`home`, Makefile:665);
#   ckgaps runs here as `ckgaps.app signalfd`, which is the first of its three variants and the
#     one the Pi's signalfd case uses (`home,network,shell`, Makefile:323 against
#     scripts/kgaps-test.py:143); `ckhome.app` and `ckids.app` cover the other two;
#   cpty reads /etc/shadow and runs a shell on a pty (`accounts,shell`, Makefile:1064);
#   manpty forks and execs /bin/man (`shell`, Makefile:1157);
#   fileio runs shell lines through the Bramble run call, which answers EPERM without `shell`
#     (src/shell/app.rs, Call::BrambleRun), so its inotify rows for shell commands failed;
#     it and cgrow, cstore, fwatch, cnet6, csock, fwtest, swaptest and swappress are packed
#     with the permissions their Pi test rules give them.
# cptrace is the raw-ptrace self-test (user/linux/cdebug/check.c) rebuilt as its own
#   program; it traces the children it forks itself, which the kernel lets any program
#   do (src/shell/group/trace.rs may_trace), so it needs no permission.
# Everything else here writes under /tmp, which the kernel lets any program write
# (src/shell/files.rs allowed()), so nothing else needs a permission to be tested.
STAGE3_PERMS := cpath=home cfiles=home cposix=home cipc=home cconc=shell csigchld=home,shell \
  cseccomp=home,accounts smpstress=home,network termfile=home ckgaps=home,network,shell \
  cpty=accounts,shell manpty=shell fileio=home,drives,network,shell cgrow=home cstore=home,drives \
  fwatch=home,drives cnet6=network csock=network fwtest=network swaptest=shell swappress=shell,jit \
  cpidfd=home cabi=home,drives,accounts,network \
  cattach=home,shell cacross=home,shell cleave=home csockopt=network cmulticast=network
# The stack the pack step should give a program, when the default is not enough. The
# packer's default is 64 KiB (tools/pack/src/main.rs STACK_DEFAULT) and the kernel
# maps exactly app.stack_size below the top of the user window (src/task.rs
# STACK_TOP), so a program with a big frame dies in its own prologue. swappress
# allocas 6 MiB of stack in stack_round before it looks at its arguments, and
# test-swap-pressure packs it `--stack 8M` (Makefile:630), which is the packer's
# ceiling as well.
# A second bundle of one program, packed with permissions the row above does not
# give it: `NAME=PROGRAM=PERMISSIONS`. cpidfd is tested as an ordinary program and
# as a login item, and a login item has to be an app that opens windows, which
# would take it off the command line and onto the desktop (src/shell/group.rs).
# cjail is cacross without `shell`: it may not trace a program that has it.
STAGE3_BUNDLES := clogin=cpidfd=home,window cjail=cacross=home
STAGE3_STACK := swappress=8M
# The mandoc and less ports the manpty line needs: /bin/man resolves to
# /Applications/man.app through the app table (src/shell/group.rs), and the port's
# pager is less (BINM_PAGER in its configure.local). They are packed from the port
# binaries the port build left in the shared x86 ports tree, never rebuilt here.
STAGE3_MAN_APPS := man apropos whatis makewhatis mandoc less
# STAGE3_ONLY=chello,csock runs a subset, for when the machine is busy.
STAGE3_ONLY ?=
# STAGE3_EXTRA goes to the gate script as it stands (--boot-timeout 600).
STAGE3_EXTRA ?=
test-stage3: override STAGE3_ARGS := $(if $(STAGE3_ONLY),--only $(STAGE3_ONLY),)$(if $(STAGE3_EXTRA), $(STAGE3_EXTRA),)
test-stage3: FORCE
	@$(MAKE) --no-print-directory test-idle-policy
	@$(MAKE) --no-print-directory BOARD=wyse usbstick
	@mkdir -p build/linux build/stage3-apps
	@for a in $(STAGE3_APPS); do \
	  zig cc -target $(ZIG_TRIPLE_wyse) -fPIE -pie -O2 user/linux/$$a/main.c -o build/linux/$$a.stage3 \
	    || { echo "stage3: $$a did not build for $(ZIG_TRIPLE_wyse)"; exit 1; }; \
	  perms=""; case " $(STAGE3_NET) " in *" $$a "*) perms="--permissions network";; esac; \
	  for p in $(STAGE3_PERMS); do \
	    n=$${p%%=*}; v=$${p#*=}; \
	    if [ "$$a" = "$$n" ]; then perms="--permissions $$v"; fi; \
	  done; \
	  stack=""; for p in $(STAGE3_STACK); do \
	    n=$${p%%=*}; v=$${p#*=}; \
	    if [ "$$a" = "$$n" ]; then stack="--stack $$v"; fi; \
	  done; \
	  PACK_ARCH=x86_64 $(PACK) build/linux/$$a.stage3 build/stage3-apps/$$a.app \
	    --name $$a --version 1.0 --launchpad no $$perms $$stack \
	    || { echo "stage3: $$a did not pack"; exit 1; }; \
	done
	# Pack the mandoc and less apps with the same permissions, launchpad and stack
	# their port build.sh would give them (sdk/ports/mandoc/build.sh pack_all, same
	# for less), so the port is not rebuilt for the stick. This must run before the
	# copy into $(APPS_DIR): the cpio takes its apps from there.
	@for n in $(STAGE3_MAN_APPS); do \
	  if [ "$$n" = less ]; then src=$(PORTS_WORK)/less-710/less v=710; \
	  else src=$(PORTS_WORK)/mandoc-1.14.6/mandoc v=1.14.6; fi; \
	  PACK_ARCH=x86_64 $(PACK) $$src build/stage3-apps/$$n.app --name $$n --version $$v \
	    --permissions home,drives,shell --launchpad no --stack 1M \
	    || { echo "stage3: $$n did not pack"; exit 1; }; \
	done
	@for b in $(STAGE3_BUNDLES); do \
	  n=$${b%%=*}; r=$${b#*=}; prog=$${r%%=*}; perms=$${r#*=}; \
	  PACK_ARCH=x86_64 $(PACK) build/linux/$$prog.stage3 build/stage3-apps/$$n.app \
	    --name $$n --version 1.0 --launchpad no --permissions $$perms \
	    || { echo "stage3: $$n did not pack"; exit 1; }; \
	done
	@cp build/stage3-apps/*.app $(APPS_DIR)/
	@test -z "$(STAGE3_SAVED_APPS)" || cp $(addprefix $(STAGE3_SAVED_APPS)/,$(addsuffix .app,$(STAGE3_DBG_APPS))) $(APPS_DIR)/
	# The architecture-rejection rows (`arch` in the gate) need programs of the other
	# machine on the stick. They are the kernel's own aarch64 ELF test data, packed the
	# way a package made before the arch key existed was: a manifest with no `arch` key,
	# which every machine reads as aarch64. They live in build/stage3-arch, not
	# build/stage3-apps, so the packed-list check and the copy above are untouched; they
	# are copied into $(APPS_DIR) here so the stage3 cpio carries them to /Applications.
	@rm -rf build/stage3-arch && mkdir -p build/stage3-arch/pkg/usr
	@echo note > build/stage3-arch/pkg/usr/note.txt
	@$(PACK) --kind files build/stage3-arch/pkg build/stage3-arch/wrongarch.pkg --name wrongarch --version 1.0 --arch aarch64
	@$(PACK) tools/elfx86-host/data/hello-arm64.bin build/stage3-arch/wrongarch.app --name wrongarch --version 1.0 --launchpad no --arch aarch64
	@$(PACK) tools/elfx86-host/data/hello-arm64.bin build/stage3-arch/wrongarch-win.app --name wrongarch-win --version 1.0 --launchpad no --permissions window --arch aarch64
	@cp build/stage3-arch/wrongarch.app build/stage3-arch/wrongarch-win.app build/stage3-arch/wrongarch.pkg $(APPS_DIR)/
	@cp tools/elfx86-host/data/hello-arm64.bin $(APPS_DIR)/wrongarch-elf
	@# The cpio and the stick are made here, not by `make usbstick`: that rule runs
	@# `apps`, and `apps` empties $(APPS_DIR) on its way through, which took the
	@# stage 3 programs out of the image that was then built from it.
	# The man pages and the makewhatis index the port needs go on the root as
	# /usr/share/man: the boot archive publishes any usr/ tree it carries to /usr
	# (src/initrd.rs), and the port's configure.local sets
	# MANPATH_BASE=/usr/share/man. Two trees, because the preinstalled wyse-usr
	# package owns the port's own pages and pkg refuses to install a package any of
	# whose files already sit in the root (src/shell/pkg.rs clashes): the card
	# layer keeps the port's 256 pages, and the root carries only what the port
	# does not ship - the docs/man pages (141, disjoint from the port's set) and
	# the index. The index itself is built over both trees so apropos and whatis
	# see the whole set, in a private staging folder, because index.sh writes the
	# index into the folder it is given and would otherwise touch the shared ports
	# tree.
	@rm -rf build/stage3-man && mkdir -p build/stage3-man/index/usr/share build/stage3-man/index/mandoc-host
	@cp -R $(PORTS_USR)/share/man build/stage3-man/index/usr/share/
	@cp -R $(MAN_PAGES) build/stage3-man/usr-share-man-tmp && mkdir -p build/stage3-man/usr/share && mv build/stage3-man/usr-share-man-tmp build/stage3-man/usr/share/man
	@cp $(PORTS_WORK)/mandoc-host/mandoc build/stage3-man/index/mandoc-host/
	@ln -sf mandoc build/stage3-man/index/mandoc-host/makewhatis
	@sh sdk/ports/mandoc/index.sh $(CURDIR)/build/stage3-man/index $(CURDIR)/$(MAN_PAGES)
	@cp build/stage3-man/index/usr/share/man/mandoc.db build/stage3-man/usr/share/man/
	python3 -I scripts/mkcpio.py $(dir $(USBSTICK))stage3-firmware.cpio apps=$(APPS_DIR) usr=@build/stage3-man/usr system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR)
	python3 -I scripts/mkstick.py $(dir $(USBSTICK))stage3-stick.img EFI/BOOT/BOOTX64.EFI=uefi/target/uefi/x86_64-unknown-uefi/release/bramble-uefi.efi bramble-wyse.img=$(WYSE_IMG) bramble-firmware.cpio=$(dir $(USBSTICK))stage3-firmware.cpio bramble-packages.cpio=$(dir $(USBSTICK))bramble-packages.cpio
	@echo "stage 3: $(words $(STAGE3_APPS)) programs and $(words $(STAGE3_BUNDLES)) further bundles in $(dir $(USBSTICK))stage3-firmware.cpio and stage3-stick.img"
	@rm -f $(addprefix $(APPS_DIR)/,$(addsuffix .app,$(STAGE3_APPS) $(STAGE3_MAN_APPS) $(subst =, ,$(STAGE3_BUNDLES))))
	@rm -f $(APPS_DIR)/wrongarch.app $(APPS_DIR)/wrongarch-win.app $(APPS_DIR)/wrongarch.pkg $(APPS_DIR)/wrongarch-elf
	@rm -rf build/stage3-arch
	@$(call text_stick,$(dir $(USBSTICK))stage3-stick.img)
	@python3 -I scripts/wyse-stage3-test.py --stick $(dir $(USBSTICK))stage3-stick-text.img \
	  --packed "$(STAGE3_APPS) $(STAGE3_DBG_APPS)" --smp $(SMP) $(STAGE3_ARGS) --keep-log $(CURDIR)/build/wyse/stage3.log

# HD Audio (the Intel 82801 the QEMU q35 machine is given): boot the same wyse
# stick twice, once with no controller on the machine and once with one, and print
# both ready times - the lane must not move that line, which is the rule the whole
# design follows from. The lane's own two checks come with the device: the line
# init prints before ready, and the line the after-ready half prints after it,
# whose interrupt count is the claim that codec verbs are answered by the message.
# `HDA_PROOF=1` builds the kernel with `--features hda-proof` (the tone and the
# idle meter, which burn seconds and are not a boot path); `HDA_WAV=f.wav` adds the
# capture run, which needs that build to have anything to capture. That third boot
# plays a tone through /dev/dsp twice, with a silence between the two, and judges the
# WAV QEMU wrote: the pitch is the proof the samples reached the codec in order, the
# kernel's own accounting line printed at each stop says what one period costs the
# core that refills it, and the count on the second one says whether anything at all
# arrived while the output stood stopped (HDA_TONE=freq,seconds, HDA_IDLE=seconds).
# Both boots are expected to PASS. The second one carries the lane's own two checks,
# which are only required when the machine has the controller: the line init prints
# before the ready line, and the line the walk prints after it - whose interrupt
# count must be non-zero, because that count is the claim that codec verbs are
# answered by the message and not by a poll. A run with no HD Audio in the kernel
# therefore FAILS those two rows, and that is the reading to chase.
HDA_STICK = build/wyse/hda-stick.img
HDA_PROOF ?=
HDA_WAV ?=
# The capture run needs `osstone.app`, the program that plays the tone, and that is
# a test program: it is packed into this one stick, which is otherwise the same
# image, rather than into $(APPS_DIR), which every other stick is built from.
HDA_TONE_STICK = build/wyse/hda-tone-stick.img
HDA_TONE ?= 440,2
HDA_IDLE ?= 5
EXTRA_FEATURES = $(if $(HDA_PROOF),$(comma)hda-proof)

test-hda: FORCE
	@test "$(BOARD)" = wyse || { echo "the HD Audio lane runs on BOARD=wyse"; exit 1; }
	@$(MAKE) --no-print-directory usbstick
	@$(call text_stick,$(USBSTICK))
	@mv $(TEXTSTICK) $(HDA_STICK)
	@echo "== no controller on the machine: the ready line is the whole check =="
	@python3 -I scripts/wyse-hda-test.py $(HDA_STICK) --timeout 180 --smp $(SMP) --hda none \
		--keep-log $(CURDIR)/build/wyse/hda-none.log
	@echo "== controller on the machine, logged in, so the after-ready half runs =="
	@python3 -I scripts/wyse-hda-test.py $(HDA_STICK) --timeout 180 --smp $(SMP) --hda duplex --login --linger 6 \
		--keep-log $(CURDIR)/build/wyse/hda.log
	@if [ -n "$(HDA_WAV)" ]; then \
		mkdir -p build/linux build/hda-tone-apps; \
		zig cc -target $(ZIG_TRIPLE_wyse) -fPIE -pie -O2 user/linux/osstone/main.c -o build/linux/osstone.hda; \
		PACK_ARCH=x86_64 $(PACK) build/linux/osstone.hda build/hda-tone-apps/osstone.app --name osstone --version 1.0 > /dev/null; \
		python3 -I scripts/mkcpio.py $(dir $(HDA_STICK))tone-firmware.cpio apps=$(APPS_DIR) \
			apps/osstone.app=build/hda-tone-apps/osstone.app system=$(SYSTEM_DIR) \
			sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR); \
		python3 -I scripts/mkstick.py $(HDA_TONE_STICK) EFI/BOOT/BOOTX64.EFI=uefi/target/uefi/x86_64-unknown-uefi/release/bramble-uefi.efi \
			bramble-wyse.img=$(WYSE_IMG) bramble-firmware.cpio=$(dir $(HDA_STICK))tone-firmware.cpio \
			bramble-packages.cpio=$(dir $(USBSTICK))bramble-packages.cpio; \
		echo "== capture runs: what the kernel played, into $(HDA_WAV), checked against the tone asked for =="; \
		for m in off on; do \
			echo "== codec with its amplifiers $$m =="; \
			python3 -I scripts/wyse-hda-test.py $(HDA_TONE_STICK) --timeout 300 --smp $(SMP) --wav $(HDA_WAV) --mixer $$m \
				--tone $(HDA_TONE) --idle $(HDA_IDLE) --linger 15 \
				--keep-log $(CURDIR)/build/wyse/hda-wav-$$m.log || exit 1; \
		done; \
	fi
