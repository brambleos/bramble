BOARD ?= pi3
BOARDS := pi3 pi4 pi5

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
# Where cargo put the ELF. A custom target spec is named by path, and cargo
# directories by the file stem, so strip the directory and the .json.
ELF = $(1)/$(notdir $(patsubst %.json,%,$(TRIPLE_$(BOARD))))/release/bramble
IMG := build/$(BOARD)/kernel8.img
WYSE_IMG := build/wyse/bramble-wyse.img
USBSTICK := build/wyse/stick.img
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
CARD_APPS := calculator textedit preview sketch mines notes console characters grapher clock diskmap player
TEXT_PORTS := awk toybox less bc bzip2 xz mandoc
MAN_PAGES := docs/man
CARD_APPS_DIR := build/card-apps
ifneq ($(PORT_ARCH),aarch64)
CARD_APPS_DIR := build/$(PORT_ARCH)/card-apps
endif
SYSTEM_DIR := build/system
DAEMONS_DIR := build/daemons
LAUNCHD_TOOLS := launchd launchctl log logger sshd plutil
LAUNCHD_BIN := system/launchd/target/$(USER_TRIPLE_$(BOARD))/release
PERMS_launchd := home,drives,network,accounts,shell
PERMS_sshd := home,network,accounts,shell
PERMS_plutil := home,drives
SYSAPPS_DIR := build/sysapps
INITRD_pi3 := 0x20000000
INITRD_virt := 0x58000000
PACK = target/pack/$(HOST)/release/pack
PACK_APP = target/pack/$(HOST)/release/bramble-app

.PHONY: test-hat-host launchd test-launchd libs sysroot test-libs gl test-gl test-gl-native gears shot-gears tools test-tools vlc test-vlc test-vlc-display test-calls test-dynlink test-fileio test-pcache test-ext4 test-admin sim sim-build sim-run system-apps test-decoders test-eth test-tcp test-dtb test-bt-host dropbear nano textports test-ports test-man man-index $(TEXT_PORTS) devports vim lua sqlite jq gnumake tmux git test-ports2 devtools test-cc test-devtools-sd test-ssh all all-boards run test test-input test-net test-netfs test-gui test-files-netfs test-files-copy test-storage test-commands test-commands2 test-top test-links test-sd test-persist test-repo test-archive test-archive-gui test-users test-apps test-apps-sd test-pkg test-gui-apps card-apps test-all test-image test-fs apps pack clippy adduser sdcard clean FORCE archivers publish-ports test-audio test-audio-host test-ipv6 test-store preinstall test-preinstall test-preinst test-usroverlay test-kgaps zsh test-zsh test-zsh-gui test-hdmi test-gl-v3d test-v3d-host test-surf test-launchd-gui test-launchd3 test-update system-release test-fw test-oss test-v3d45-host wayland-libs wayland-clients test-wayland test-swap test-sshpane test-appfix test-pkgapp nettools gitpkg test-nettools browser browserpkg test-browser test-browser-display test-browser-scale test-smpthreads test-smpstress test-winserver test-winserver-calls test-winserver-restart test-sigchld test-sigchld-gui test-flicker test-webkern webkern-run node test-node nginxpkg test-nginx test-bootsplash test-bootsplash-run test-kiosk test-kiosk-run opensshpkg test-openssh debian-sdk debian-base debian-gtk debian-firefox debian-gui debian-pkgs debian-sources test-glibc-firefox glibc-tests test-glibc glibc-run test-glibc-gui test-glibc-pkg test-browser-speed test-dock test-dock-run test-preview test-pi5fix test-pi5fix-ssh test-pi5fix-desktop test-storegrow test-testfix testfix-run test-cardpkg test-launchpad test-launchpad-run test-swap-pressure debian-firefox-pkgs debian-repo test-firefox-desktop usbstick test-boot test-wyse-boot test-wyse-smpstress test-stage2 test-stage2-persist usbstick

all: $(if $(filter wyse,$(BOARD)),$(WYSE_IMG),$(IMG))

all-boards:
	@for b in $(BOARDS); do $(MAKE) --no-print-directory BOARD=$$b || exit 1; done

define build
	RUSTFLAGS="-C target-cpu=$(CPU_$(BOARD)) $(EXTRA_RUSTFLAGS_$(BOARD))" $(CARGO) build --release --no-default-features --features $(BOARD)$(2) --target $(TRIPLE_$(BOARD)) --target-dir $(1)
	@mkdir -p $(dir $@)
	$(if $(filter wyse,$(BOARD)),cp $(call ELF,$(1)) $@,$(OBJCOPY) -O binary $(call ELF,$(1)) $@)
endef

$(WYSE_IMG): FORCE
	RUSTC_BOOTSTRAP=1 RUSTFLAGS="-C target-cpu=$(CPU_wyse) $(EXTRA_RUSTFLAGS_wyse)" $(CARGO) build --release --no-default-features --features wyse$(EXTRA_FEATURES) $(WYSE_ZFLAGS) --target $(TRIPLE_wyse) --target-dir $(TARGET_DIR)
	@mkdir -p $(dir $@)
	cp $(TARGET_DIR)/$(WYSE_STEM)/release/bramble $@

usbstick: $(USBSTICK)

$(USBSTICK): FORCE
	@$(MAKE) --no-print-directory BOARD=wyse $(WYSE_IMG)
	@$(MAKE) --no-print-directory apps
	@cd uefi && $(CARGO) build --release --target x86_64-unknown-uefi --target-dir target/uefi
	@mkdir -p $(dir $(USBSTICK))
	python3 -I scripts/mkcpio.py $(dir $(USBSTICK))bramble-firmware.cpio apps=$(APPS_DIR)
	python3 -I scripts/mkstick.py $(USBSTICK) EFI/BOOT/BOOTX64.EFI=uefi/target/uefi/x86_64-unknown-uefi/release/bramble-uefi.efi bramble-wyse.img=$(WYSE_IMG) bramble-firmware.cpio=$(dir $(USBSTICK))bramble-firmware.cpio

$(IMG): FORCE
	$(call build,$(TARGET_DIR),)

$(TEST_IMG): FORCE
	$(call build,$(TARGET_DIR)-test,$(comma)qemu-exit)

$(RUN_IMG): FORCE
	$(call build,$(TARGET_DIR)-qemu,$(comma)qemu)

$(SIM_IMG): FORCE
	$(call build,$(TARGET_DIR)-sim,$(comma)sim)

$(V3D_IMG): FORCE
	$(call build,$(TARGET_DIR)-v3dsim,$(comma)qemu-exit$(comma)v3d-sim)

$(GUI_IMG): FORCE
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
# image set (the stick is snapshotted read-only; emmc/sata are fresh). Exit 0
# only when every goal -- the device list, the keyboard echo, and the two-boot
# persistence proof -- is satisfied; FAILs with the missing-goal list otherwise.
test-stage2: FORCE
	@$(MAKE) --no-print-directory usbstick
	@python3 -I scripts/wyse-stage2-test.py $(USBSTICK) --timeout 180 --smp $(SMP) --keep-log $(CURDIR)/build/wyse/stage2.log

# Stage 2 persistence (s2-storage.md): a stick of its own carrying a
# wyse-savetest kernel, so the everyday stick never has the test hook. The
# checker's --persist phase proves the two-boot round trip: boot 1 reads the
# stored dock_size and writes 0.8, boot 2 must read 0.8 back.
SAVETEST_STICK := build/wyse/stick-savetest.img
test-stage2-persist: FORCE
	@$(MAKE) --no-print-directory BOARD=wyse EXTRA_FEATURES=,wyse-savetest TARGET_DIR=target/wyse-savetest WYSE_IMG=build/wyse/bramble-wyse-savetest.img USBSTICK=$(SAVETEST_STICK) usbstick
	@python3 -I scripts/wyse-stage2-test.py $(SAVETEST_STICK) --persist --timeout 180 --smp $(SMP) --keep-log $(CURDIR)/build/wyse/stage2-persist.log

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

test-netfs: $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the network share test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/netfs-test.py $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

test-ipv6: pack $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the IPv6 test runs on BOARD=virt"; exit 1; }
	@mkdir -p build/linux build/ipv6-apps
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/cnet6/main.c -o build/linux/cnet6
	@$(PACK) build/linux/cnet6 build/ipv6-apps/cnet6.app --name cnet6 --version 1.0 --permissions network
	python3 -I scripts/mkcpio.py build/ipv6.cpio apps=build/ipv6-apps
	python3 -I scripts/ipv6-test.py $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/ipv6.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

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

DEBIAN_DIR := build/debian
DEBROOT := python3 -I scripts/debroot.py
DEBIAN_CACHE := $(DEBIAN_DIR)/cache
DEBIAN_LOCALES := C.UTF-8 en_US.UTF-8 en_GB.UTF-8 pl_PL.UTF-8
DEBIAN_VERSION := 13.8
GLIBC_TEST_DIR := build/glibctest
GLIBC_TEST_SRC := $(wildcard user/linux/glibctest/*)
GLIBC_NET_pi3 := -device usb-net,netdev=n0 -netdev user,id=n0

debian-sdk: $(DEBIAN_DIR)/sdk.built

$(DEBIAN_DIR)/sdk.built: sdk/debian/sdk.list scripts/debroot.py scripts/debroot-configure.sh
	$(DEBROOT) build --cache $(DEBIAN_CACHE) --out $(DEBIAN_DIR)/sdk sdk/debian/sdk.list
	$(DEBROOT) configure $(DEBIAN_DIR)/sdk
	touch $@

$(DEBIAN_DIR)/python3.13: $(DEBIAN_DIR)/sdk.built sdk/debian/python3-launcher.c
	@rm -rf $(DEBIAN_DIR)/work && mkdir -p $(DEBIAN_DIR)/work
	cp sdk/debian/python3-launcher.c $(DEBIAN_DIR)/work/
	$(DEBROOT) run $(DEBIAN_DIR)/sdk $(DEBIAN_DIR)/work "gcc -O2 -fPIE -pie -I/usr/include/python3.13 -I/usr/include/aarch64-linux-gnu/python3.13 python3-launcher.c -o python3.13 -lpython3.13"
	cp $(DEBIAN_DIR)/work/python3.13 $@

DEBIAN_LISTS_base := sdk/debian/base.list
DEBIAN_LISTS_gtk := sdk/debian/base.list sdk/debian/gtk.list
DEBIAN_LISTS_firefox := sdk/debian/base.list sdk/debian/gtk.list sdk/debian/firefox.list
DEBIAN_LISTS_gui := sdk/debian/gtk.list

define DEBIAN_TREE
$(DEBIAN_DIR)/$(1).built: $(DEBIAN_DIR)/python3.13 scripts/debroot.py scripts/debroot-configure.sh $(DEBIAN_LISTS_$(1))
	$(DEBROOT) build --cache $(DEBIAN_CACHE) --out $(DEBIAN_DIR)/$(1) $(DEBIAN_LISTS_$(1))
	if [ -e $(DEBIAN_DIR)/$(1)/usr/bin/python3.13 ]; then cp $(DEBIAN_DIR)/python3.13 $(DEBIAN_DIR)/$(1)/usr/bin/python3.13; fi
	$(DEBROOT) configure $(DEBIAN_DIR)/$(1) $(DEBIAN_LOCALES)
	touch $$@
endef
$(foreach t,base gtk firefox gui,$(eval $(call DEBIAN_TREE,$(t))))

debian-base: $(DEBIAN_DIR)/base.built
debian-gtk: $(DEBIAN_DIR)/gtk.built
debian-firefox: $(DEBIAN_DIR)/firefox.built
debian-gui: $(DEBIAN_DIR)/gui.built

debian-pkgs: pack debian-base debian-gtk
	@rm -rf $(DEBIAN_DIR)/pkg
	$(DEBROOT) pack --pack $(PACK) --out $(DEBIAN_DIR)/pkg --name debian-base --version $(DEBIAN_VERSION) --summary "Debian 13 C library, shells, Python, Perl, Git and curl for glibc programs" $(DEBIAN_DIR)/base
	$(DEBROOT) pack --pack $(PACK) --out $(DEBIAN_DIR)/pkg --name debian-gtk --version $(DEBIAN_VERSION) --depends debian-base --lower $(DEBIAN_DIR)/base --summary "Debian 13 GTK 3 with its demo programs, icons and fonts" $(DEBIAN_DIR)/gtk
	cat $(DEBIAN_DIR)/pkg/debian-base.recipes $(DEBIAN_DIR)/pkg/debian-gtk.recipes > $(DEBIAN_DIR)/pkg/recipes

FIREFOX_VERSION := 153.5.1
DEBIAN_REPO := $(DEBIAN_DIR)/repo
DEBIAN_REPO_KEY := $(DEBIAN_DIR)/repo.key
FIREFOX_ICON := $(DEBIAN_DIR)/firefox/usr/share/icons/hicolor/128x128/apps/firefox-esr.png

debian-firefox-pkgs: pack debian-firefox
	@mkdir -p $(DEBIAN_DIR)/pkg build/linux
	install -m 644 sdk/debian/firefox-prefs.js $(DEBIAN_DIR)/firefox/usr/lib/firefox-esr/defaults/pref/bramble.js
	$(DEBROOT) pack --pack $(PACK) --out $(DEBIAN_DIR)/pkg --name debian-firefox --version $(FIREFOX_VERSION) --depends debian-gtk --lower $(DEBIAN_DIR)/base --lower $(DEBIAN_DIR)/gtk --summary "Firefox ESR 153 from Debian 13" $(DEBIAN_DIR)/firefox
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 sdk/debian/firefox-launcher.c -o build/linux/firefox-launcher
	$(PACK) build/linux/firefox-launcher $(DEBIAN_DIR)/pkg/firefox.app --name firefox --version $(FIREFOX_VERSION) --title Firefox --permissions network,home --launchpad yes --icon $(FIREFOX_ICON) > /dev/null
	echo "firefox $(FIREFOX_VERSION) firefox.app Firefox ESR, opened from the Launchpad on the desktop" >> $(DEBIAN_DIR)/pkg/debian-firefox.recipes

debian-repo:
	@test -f $(DEBIAN_DIR)/pkg/debian-base.recipes && test -f $(DEBIAN_DIR)/pkg/debian-gtk.recipes && test -f $(DEBIAN_DIR)/pkg/debian-firefox.recipes || { echo "run make debian-pkgs debian-firefox-pkgs first"; exit 1; }
	@test -f $(DEBIAN_REPO_KEY) || python3 -I scripts/pkgrepo.py keygen $(DEBIAN_REPO_KEY) > /dev/null
	@rm -rf $(DEBIAN_REPO)
	cat $(DEBIAN_DIR)/pkg/debian-base.recipes $(DEBIAN_DIR)/pkg/debian-gtk.recipes $(DEBIAN_DIR)/pkg/debian-firefox.recipes > $(DEBIAN_DIR)/pkg/local.recipes
	python3 -I scripts/pkgrepo.py build $(DEBIAN_DIR)/pkg/local.recipes $(DEBIAN_REPO) $(DEBIAN_REPO_KEY) --info sdk/debian/package-info.txt

debian-sources: debian-base debian-gtk debian-firefox
	$(DEBROOT) sources --cache $(DEBIAN_CACHE) --out $(DEBIAN_DIR)/sources $(DEBIAN_DIR)/base $(DEBIAN_DIR)/gtk $(DEBIAN_DIR)/firefox

glibc-tests: $(DEBIAN_DIR)/sdk.built $(GLIBC_TEST_SRC)
	@rm -rf $(DEBIAN_DIR)/gt && mkdir -p $(DEBIAN_DIR)/gt $(GLIBC_TEST_DIR)/usr/lib/glibctest
	cp user/linux/glibctest/* $(DEBIAN_DIR)/gt/
	$(DEBROOT) run $(DEBIAN_DIR)/sdk $(DEBIAN_DIR)/gt "sh build.sh"
	cp $(DEBIAN_DIR)/gt/out/* $(GLIBC_TEST_DIR)/usr/lib/glibctest/
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -dynamic -O2 user/linux/glibctest/mrelay.c -o $(GLIBC_TEST_DIR)/usr/lib/glibctest/mrelay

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

test-fw: pack system-apps $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the firewall test runs on BOARD=virt"; exit 1; }
	cd tools/fw-host && $(CARGO) test --release --target $(HOST)
	@mkdir -p build/linux build/fw-apps
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/fwtest/main.c -o build/linux/fwtest
	@$(PACK) build/linux/fwtest build/fw-apps/fwtest.app --name fwtest --version 1.0 --permissions network
	python3 -I scripts/mkcpio.py build/fw.cpio apps=build/fw-apps
	python3 -I scripts/mkcpio.py build/fw-gui.cpio apps=build/fw-apps system=$(SYSTEM_DIR) sysapps=$(SYSAPPS_DIR) daemons=$(DAEMONS_DIR)
	@$(MAKE) --no-print-directory BOARD=pi3 GPU=sim build/pi3/kernel8-gui-gpusim.img
	python3 -I scripts/fw-test.py qemu-system-aarch64 $(QEMU_pi3) -display none -serial stdio -kernel build/pi3/kernel8-gui-gpusim.img $(USB_pi3) -device loader,file=build/fw-gui.cpio,addr=$(INITRD_pi3),force-raw=on -- $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/fw.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-storage: $(TEST_IMG)
	@test "$(BOARD)" = pi3 || test "$(BOARD)" = virt || { echo "the storage test runs on BOARD=pi3 and BOARD=virt"; exit 1; }
	python3 -I scripts/storage-test.py $(BOARD) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test)

test-commands: $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the commands test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/commands-test.py $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

test-commands2: $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the commands2 test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/commands2-test.py $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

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

test-storegrow: pack $(TEST_IMG)
	@test "$(BOARD)" = pi3 || { echo "the store growing test runs on BOARD=pi3"; exit 1; }
	@mkdir -p $(STOREGROW_DIR)
	cd tools/fs-host && $(CARGO) run --release --target $(HOST) -- $(CURDIR)/build/fs-test storegrow
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/cgrow/main.c -o $(STOREGROW_DIR)/cgrow
	@$(PACK) $(STOREGROW_DIR)/cgrow $(STOREGROW_DIR)/cgrow.app --name cgrow --version 1.0 --permissions home
	python3 -I scripts/mkcpio.py $(STOREGROW_DIR)/storegrow.cpio apps/cgrow.app=$(abspath $(STOREGROW_DIR)/cgrow.app)
	FS_HOST=$(CURDIR)/tools/fs-host/target/$(HOST)/release/fs-host python3 -I scripts/storegrow-test.py $(abspath $(STOREGROW_DIR)/storegrow.cpio) $(INITRD_$(BOARD)) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test)

test-top: $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the top test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/top-test.py $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

test-swap: pack $(TEST_IMG)
	@test "$(BOARD)" = virt || test "$(BOARD)" = pi3 || { echo "the swap test runs on BOARD=virt and BOARD=pi3"; exit 1; }
	@mkdir -p $(SWAP_DIR)
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/swaptest/main.c -o $(SWAP_DIR)/swaptest
	@$(PACK) $(SWAP_DIR)/swaptest $(SWAP_DIR)/swaptest.app --name swaptest --version 1.0 --permissions shell
	cd tools/fs-host && $(CARGO) run --release --target $(HOST) -- $(CURDIR)/build/fs-test swap
	python3 -I scripts/mkcpio.py $(SWAP_CPIO) apps/swaptest.app=$(abspath $(SWAP_DIR)/swaptest.app)
	python3 -I scripts/swap-test.py $(BOARD) $(abspath $(SWAP_CPIO)) $(INITRD_$(BOARD)) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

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
	@for t in $(LAUNCHD_TOOLS); do case $$t in launchd) p="--permissions $(PERMS_launchd)";; sshd) p="--permissions $(PERMS_sshd)";; plutil) p="--permissions $(PERMS_plutil)";; *) p="";; esac; $(PACK) $(LAUNCHD_BIN)/$$t $(SYSTEM_DIR)/$$t.app --name $$t --version 1.0.0 --launchpad no --stack 1M $$p > /dev/null || exit 1; done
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
	@for a in activity terminal calendar settings files sysinfo about packages glance; do (cd sdk/apps/$$a && $(CURDIR)/$(PACK_APP) $(APP_BUILD) > /dev/null) || exit 1; cp sdk/apps/$$a/$$a.app $(SYSAPPS_DIR)/; done
	@$(PACK) sdk/apps/glance/target/$(USER_TRIPLE_$(BOARD))/release/glance $(SYSTEM_DIR)/glancehat.app --name glancehat --version 1.0.0 --launchpad no --permissions network,home > /dev/null

card-apps: pack system-apps player-libs
	@rm -rf $(CARD_APPS_DIR) && mkdir -p $(CARD_APPS_DIR)
	@for a in $(CARD_APPS); do (cd sdk/apps/$$a && $(CURDIR)/$(PACK_APP) build --release > /dev/null) || exit 1; cp sdk/apps/$$a/$$a.app $(CARD_APPS_DIR)/; done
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
# boots with the key built into the kernel and installs what midi-serv serves today.
test-repo: apps archivers $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the repository check runs on BOARD=virt"; exit 1; }
	python3 -I scripts/repo-check.py $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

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

apps: pack
	cd user && $(CARGO) build --release
	@rm -rf $(APPS_DIR) && mkdir -p $(APPS_DIR)
	@for a in $(APPS); do PACK_ARCH=aarch64 $(PACK) user/target/aarch64-unknown-none/release/$$a $(APPS_DIR)/$$a.app --name $$a --version 1.0 || exit 1; done
	@mkdir -p build/linux
	$(RUSTC) --target $(USER_TRIPLE_$(BOARD)) -O $(PIE_RUSTFLAGS) -o build/linux/rhello user/linux/rhello/src/main.rs
	$(RUSTC) --target $(USER_TRIPLE_$(BOARD)) -O $(PIE_RUSTFLAGS) -o build/linux/rpanic user/linux/rpanic/src/main.rs
	$(RUSTC) --target $(USER_TRIPLE_$(BOARD)) -O $(PIE_RUSTFLAGS) -o build/linux/rfiles user/linux/rfiles/src/main.rs
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/chello/main.c -o build/linux/chello
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/cfiles/main.c -o build/linux/cfiles
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/cread/main.c -o build/linux/cread
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/cposix/main.c -o build/linux/cposix
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/cipc/main.c -o build/linux/cipc
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/csock/main.c -o build/linux/csock
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/cpty/main.c -o build/linux/cpty
	@PACK_ARCH=$(PACK_ARCH_$(BOARD)) $(PACK) build/linux/cpty $(APPS_DIR)/cpty.app --name cpty --version 1.0 --permissions accounts,shell
	@PACK_ARCH=$(PACK_ARCH_$(BOARD)) $(PACK) build/linux/csock $(APPS_DIR)/csock.app --name csock --version 1.0 --permissions network
	@for a in rhello chello rpanic cread; do PACK_ARCH=$(PACK_ARCH_$(BOARD)) $(PACK) build/linux/$$a $(APPS_DIR)/$$a.app --name $$a --version 1.0 || exit 1; done
	@for a in rfiles cfiles cposix cipc; do PACK_ARCH=$(PACK_ARCH_$(BOARD)) $(PACK) build/linux/$$a $(APPS_DIR)/$$a.app --name $$a --version 1.0 --permissions home || exit 1; done
	@PACK_ARCH=$(PACK_ARCH_$(BOARD)) $(PACK) build/linux/rfiles $(APPS_DIR)/rfiles-nohome.app --name rfiles-nohome --version 1.0


dropbear: pack
	sh sdk/ports/dropbear/build.sh $(abspath build/dropbear) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(APPS_DIR)) $(abspath $(PORTS_USR))

nano: pack
	sh sdk/ports/nano/build.sh $(abspath $(PORTS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(APPS_DIR))

zsh: pack
	sh sdk/ports/zsh/build.sh $(abspath $(PORTS_WORK)) $(abspath $(PACK_APP)) $(abspath $(PACK)) $(abspath $(APPS_DIR))

test-zsh: zsh $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the zsh test runs on BOARD=virt and then starts the desktop part on BOARD=pi3 GPU=sim"; exit 1; }
	@mkdir -p build/linux build/zsh-test
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/czsh/main.c -o build/linux/czsh
	$(PACK) build/linux/czsh build/zsh-test/czsh.app --name czsh --version 1.0 --permissions home,shell
	python3 -I scripts/zsh-test.py build/zsh-test $(PORTS_USR) build/zsh-test.cpio $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/zsh-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on
	@$(MAKE) --no-print-directory test-zsh-gui BOARD=pi3 GPU=sim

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
test-conc: pack dropbear launchd awk toybox tmux $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the concurrency test runs on BOARD=virt"; exit 1; }
	@mkdir -p build/linux
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/cconc/main.c -o build/linux/cconc
	@$(PACK) build/linux/cconc $(APPS_DIR)/cconc.app --name cconc --version 1.0 --permissions shell > /dev/null
	SYSTEM_DIR=$(SYSTEM_DIR) DAEMONS_DIR=$(DAEMONS_DIR) python3 -I scripts/conc-test.py $(APPS_DIR) $(PORTS_USR) $(CONC_CPIO) $(subst -m 512M,-m 2G,$(QEMU)) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=$(CONC_CPIO),addr=$(INITRD_$(BOARD)),force-raw=on

man-index: mandoc
	@sh sdk/ports/mandoc/index.sh $(PORTS_WORK) $(MAN_PAGES)

test-man: less mandoc man-index $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the man test runs on BOARD=virt"; exit 1; }
	@mkdir -p build/linux
	zig cc -target $(ZIG_TRIPLE_$(BOARD)) -fPIE -pie -O2 user/linux/manpty/main.c -o build/linux/manpty
	@$(PACK) build/linux/manpty $(APPS_DIR)/manpty.app --name manpty --version 1.0 --permissions shell > /dev/null
	python3 -I scripts/man-test.py $(APPS_DIR) $(PORTS_USR)/share/man $(MAN_PAGES) src/shell/commands.rs build/man-test.cpio $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/man-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-ports: $(TEXT_PORTS) $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the ports test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/ports-test.py $(APPS_DIR) $(PORTS_CPIO) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=$(PORTS_CPIO),addr=$(INITRD_$(BOARD)),force-raw=on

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
REPO_HOST ?= midi-serv
REPO_HOME ?= /media/drive3/bramble

publish-ports: archivers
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
NET_PORTS = traceroute netcat iperf3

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

LIB_PORTS = zlib/lib libffi/build expat/build libpng/build libjpeg-turbo/build freetype/build fontconfig/build harfbuzz/build libwebp/build libuuid/build openssl/build pcre2/build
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

test-admin: $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the admin system call test runs on BOARD=virt"; exit 1; }
	cd tools/fs-host && $(CARGO) build --release --target $(HOST)
	python3 -I scripts/admin-test.py $(CURDIR)/tools/fs-host/target/$(HOST)/release/fs-host build/admin-test.cpio $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=build/admin-test.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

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

clippy:
	@$(foreach b,$(BOARDS) virt,RUSTFLAGS="-C target-cpu=$(CPU_$(b)) $(EXTRA_RUSTFLAGS_$(b))" $(CARGO) clippy --release --no-default-features --features $(b) --target $(TRIPLE_$(b)) --target-dir target/clippy-$(b) -- -D warnings &&) true
	@$(foreach b,wyse,RUSTC_BOOTSTRAP=1 RUSTFLAGS="-C target-cpu=$(CPU_$(b)) $(EXTRA_RUSTFLAGS_$(b))" $(CARGO) clippy --release --no-default-features --features $(b) $(WYSE_ZFLAGS) --target $(TRIPLE_$(b)) --target-dir target/clippy-$(b) -- -D warnings &&) true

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
