BOARD ?= pi3
BOARDS := pi3 pi4 pi5

CARGO := $(HOME)/.cargo/bin/cargo
RUSTC := $(HOME)/.cargo/bin/rustc
SYSROOT := $(shell $(RUSTC) --print sysroot)
OBJCOPY := $(wildcard $(SYSROOT)/lib/rustlib/*/bin/llvm-objcopy)

CPU_pi3 := cortex-a53
CPU_pi4 := cortex-a72
CPU_pi5 := cortex-a76
CPU_virt := cortex-a72

QEMU_pi3 := -M raspi3b
QEMU_pi4 := -M raspi4b
QEMU_virt := -M virt,gic-version=2,highmem=off -cpu cortex-a72 -smp 4 -m 512M -device qemu-xhci -netdev user,id=n0 -device virtio-net-device,netdev=n0

USB_pi3 := -device usb-kbd,id=kbd -device usb-mouse
USB_virt := -device usb-hub,bus=usb-bus.0,port=1 -device usb-kbd,bus=usb-bus.0,port=1.1,id=kbd -device usb-mouse,bus=usb-bus.0,port=2
HOTPLUG_pi3 := usb-kbd,id=kbd2
HOTPLUG_virt := usb-kbd,id=kbd2,bus=usb-bus.0,port=1.3

TARGET_DIR := target/$(BOARD)
ELF = $(1)/aarch64-unknown-none/release/bramble
IMG := build/$(BOARD)/kernel8.img
TEST_IMG := build/$(BOARD)/kernel8-test.img
RUN_IMG := build/$(BOARD)/kernel8-qemu.img
GUI_IMG := build/$(BOARD)/kernel8-gui.img
BOOT = $(if $(filter virt,$(BOARD)),$(call ELF,$(TARGET_DIR)-$(1)),build/$(BOARD)/kernel8-$(1).img)

QEMU = qemu-system-aarch64 $(QEMU_$(BOARD)) -display none -serial stdio
HAS_QEMU = $(QEMU_$(BOARD))
NO_QEMU = { echo "QEMU has no $(BOARD) machine; test on hardware"; exit 1; }

FIRMWARE_URL := https://github.com/raspberrypi/firmware/raw/master/boot
FIRMWARE := bootcode.bin start.elf fixup.dat start4.elf fixup4.dat LICENCE.broadcom

APPS := hello exitcode null kread kread-virt kexec kexec-virt udf spin sleeper fp badptr stack big bench sys abi mem echo-lines
LINUX := rhello chello rpanic rfiles cfiles
APPS_DIR := build/apps
PIE_RUSTFLAGS := -C relocation-model=pie -C linker=rust-lld -C link-self-contained=yes -C link-arg=-pie -C link-arg=--no-dynamic-linker -C link-arg=-z -C link-arg=max-page-size=4096
APPS_CPIO := build/apps.cpio
CARD_APPS := calculator textedit preview sketch mines
CARD_APPS_DIR := build/card-apps
INITRD_pi3 := 0x20000000
INITRD_virt := 0x58000000
PACK = target/pack/$(HOST)/release/pack
PACK_APP = target/pack/$(HOST)/release/bramble-app

.PHONY: all all-boards run test test-input test-net test-gui test-storage test-commands test-commands2 test-top test-links test-sd test-persist test-users test-apps test-apps-sd test-pkg test-gui-apps card-apps test-all test-image test-fs apps pack clippy adduser sdcard clean FORCE

all: $(IMG)

all-boards:
	@for b in $(BOARDS); do $(MAKE) --no-print-directory BOARD=$$b || exit 1; done

define build
	RUSTFLAGS="-C target-cpu=$(CPU_$(BOARD))" $(CARGO) build --release --no-default-features --features $(BOARD)$(2) --target-dir $(1)
	@mkdir -p $(dir $@)
	$(OBJCOPY) -O binary $(call ELF,$(1)) $@
endef

$(IMG): FORCE
	$(call build,$(TARGET_DIR),)

$(TEST_IMG): FORCE
	$(call build,$(TARGET_DIR)-test,$(comma)qemu-exit)

$(RUN_IMG): FORCE
	$(call build,$(TARGET_DIR)-qemu,$(comma)qemu)

$(GUI_IMG): FORCE
	$(call build,$(TARGET_DIR)-gui,$(comma)qemu$(comma)wifi-sim)

comma := ,

run: $(RUN_IMG)
	@test -n "$(HAS_QEMU)" || $(NO_QEMU)
	$(QEMU) -kernel $(call BOOT,qemu) $(USB_$(BOARD))

test: $(TEST_IMG)
	@test -n "$(HAS_QEMU)" || $(NO_QEMU)
	scripts/qemu-test.sh 30 $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) < /dev/null

test-input: $(TEST_IMG)
	@test -n "$(USB_$(BOARD))" || { echo "no QEMU USB set-up for $(BOARD)"; exit 1; }
	python3 -I scripts/input-test.py $(HOTPLUG_$(BOARD)) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

test-net: $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the network test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/net-test.py $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

test-storage: $(TEST_IMG)
	@test "$(BOARD)" = pi3 || test "$(BOARD)" = virt || { echo "the storage test runs on BOARD=pi3 and BOARD=virt"; exit 1; }
	python3 -I scripts/storage-test.py $(BOARD) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test)

test-commands: $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the commands test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/commands-test.py $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

test-commands2: $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the commands2 test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/commands2-test.py $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

test-top: $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the top test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/top-test.py $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

test-sd: $(TEST_IMG)
	@test "$(BOARD)" = pi3 || test "$(BOARD)" = pi4 || { echo "the SD card test runs on BOARD=pi3 and BOARD=pi4"; exit 1; }
	python3 -I scripts/sd-test.py $(BOARD) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test)

test-apps: apps $(TEST_IMG)
	@test -n "$(INITRD_$(BOARD))" || { echo "the apps test runs on BOARD=pi3 and BOARD=virt"; exit 1; }
	python3 -I scripts/sdk-apps.py $(PACK_APP) $(APPS_DIR)
	python3 -I scripts/apps-test.py $(APPS_DIR) $(APPS_CPIO) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD)) -device loader,file=$(APPS_CPIO),addr=$(INITRD_$(BOARD)),force-raw=on

test-gui: $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the desktop test runs on BOARD=pi3"; exit 1; }
	python3 -I scripts/gui-test.py $(QEMU) -kernel $(call BOOT,gui) $(USB_$(BOARD))

card-apps: pack
	@rm -rf $(CARD_APPS_DIR) && mkdir -p $(CARD_APPS_DIR)
	@for a in $(CARD_APPS); do (cd sdk/apps/$$a && $(CURDIR)/$(PACK_APP) build --release > /dev/null) || exit 1; cp sdk/apps/$$a/$$a.app $(CARD_APPS_DIR)/; done
	@echo "built $(CARD_APPS) into $(CARD_APPS_DIR)"

test-gui-apps: card-apps $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the GUI apps test runs on BOARD=pi3"; exit 1; }
	@mkdir -p build/card-docs
	python3 -I scripts/mkpdf.py build/card-docs/sample.pdf --pages 3
	python3 -I scripts/mkcpio.py build/card-apps.cpio apps=$(CARD_APPS_DIR) docs=build/card-docs
	python3 -I scripts/gui-apps-test.py $(QEMU) -kernel $(call BOOT,gui) $(USB_$(BOARD)) -device loader,file=build/card-apps.cpio,addr=$(INITRD_$(BOARD)),force-raw=on

test-pkg: apps $(TEST_IMG)
	@test "$(BOARD)" = virt || { echo "the package test runs on BOARD=virt"; exit 1; }
	python3 -I scripts/sdk-apps.py $(PACK_APP) $(APPS_DIR)
	python3 -I scripts/pkg-test.py $(APPS_DIR) $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) $(USB_$(BOARD))

test-apps-sd: apps $(TEST_IMG)
	@test "$(BOARD)" = pi3 || { echo "the SD card apps test runs on BOARD=pi3"; exit 1; }
	python3 -I scripts/mkcpio.py $(APPS_CPIO) apps=$(APPS_DIR)
	python3 -I scripts/apps-sd-test.py $(QEMU) -semihosting-config enable=on,target=native -kernel $(call BOOT,test) -device loader,file=$(APPS_CPIO),addr=$(INITRD_$(BOARD)),force-raw=on

test-persist: $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the settings test runs on BOARD=pi3"; exit 1; }
	cd tools/fs-host && $(CARGO) build --release --target $(HOST)
	FS_HOST=$(CURDIR)/tools/fs-host/target/$(HOST)/release/fs-host python3 -I scripts/persist-test.py $(QEMU) -kernel $(call BOOT,gui) $(USB_$(BOARD))

test-links: $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the links test runs on BOARD=pi3"; exit 1; }
	cd tools/fs-host && $(CARGO) build --release --target $(HOST)
	FS_HOST=$(CURDIR)/tools/fs-host/target/$(HOST)/release/fs-host python3 -I scripts/links-test.py $(QEMU) -kernel $(call BOOT,gui) $(USB_$(BOARD))

test-users: $(GUI_IMG)
	@test "$(BOARD)" = pi3 || { echo "the users test runs on BOARD=pi3"; exit 1; }
	cd tools/fs-host && $(CARGO) build --release --target $(HOST)
	FS_HOST=$(CURDIR)/tools/fs-host/target/$(HOST)/release/fs-host python3 -I scripts/users-test.py $(QEMU) -kernel $(call BOOT,gui) $(USB_$(BOARD))

test-all:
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

pack:
	$(CARGO) build --release --manifest-path tools/pack/Cargo.toml --target $(HOST) --target-dir target/pack

apps: pack
	cd user && $(CARGO) build --release
	@rm -rf $(APPS_DIR) && mkdir -p $(APPS_DIR)
	@for a in $(APPS); do $(PACK) user/target/aarch64-unknown-none/release/$$a $(APPS_DIR)/$$a.app --name $$a --version 1.0 || exit 1; done
	@mkdir -p build/linux
	$(RUSTC) --target aarch64-unknown-linux-musl -O $(PIE_RUSTFLAGS) -o build/linux/rhello user/linux/rhello/src/main.rs
	$(RUSTC) --target aarch64-unknown-linux-musl -O $(PIE_RUSTFLAGS) -o build/linux/rpanic user/linux/rpanic/src/main.rs
	$(RUSTC) --target aarch64-unknown-linux-musl -O $(PIE_RUSTFLAGS) -o build/linux/rfiles user/linux/rfiles/src/main.rs
	zig cc -target aarch64-linux-musl -fPIE -pie -O2 user/linux/chello/main.c -o build/linux/chello
	zig cc -target aarch64-linux-musl -fPIE -pie -O2 user/linux/cfiles/main.c -o build/linux/cfiles
	zig cc -target aarch64-linux-musl -fPIE -pie -O2 user/linux/cread/main.c -o build/linux/cread
	zig cc -target aarch64-linux-musl -fPIE -pie -O2 user/linux/cposix/main.c -o build/linux/cposix
	zig cc -target aarch64-linux-musl -fPIE -pie -O2 user/linux/csock/main.c -o build/linux/csock
	@$(PACK) build/linux/csock $(APPS_DIR)/csock.app --name csock --version 1.0 --permissions network
	@for a in rhello chello rpanic cread; do $(PACK) build/linux/$$a $(APPS_DIR)/$$a.app --name $$a --version 1.0 || exit 1; done
	@for a in rfiles cfiles cposix; do $(PACK) build/linux/$$a $(APPS_DIR)/$$a.app --name $$a --version 1.0 --permissions home || exit 1; done
	@$(PACK) build/linux/rfiles $(APPS_DIR)/rfiles-nohome.app --name rfiles-nohome --version 1.0


clippy:
	@$(foreach b,$(BOARDS) virt,RUSTFLAGS="-C target-cpu=$(CPU_$(b))" $(CARGO) clippy --release --no-default-features --features $(b) --target-dir target/clippy-$(b) -- -D warnings &&) true

adduser:
	@test -n "$(NAME)" || { echo "usage: make adduser NAME=yourname"; exit 1; }
	python3 -I scripts/adduser.py accounts $(NAME)

build/firmware/%:
	@mkdir -p build/firmware
	curl -fsSL -o $@ $(FIRMWARE_URL)/$*

sdcard: all-boards card-apps $(addprefix build/firmware/,$(FIRMWARE))
	rm -rf build/sdcard
	mkdir -p build/sdcard
	cp $(addprefix build/firmware/,$(FIRMWARE)) build/sdcard/
	cp boot/config.txt build/sdcard/
	for b in $(BOARDS); do cp build/$$b/kernel8.img build/sdcard/bramble-$$b.img; done
	@mkdir -p build/card-docs
	python3 -I scripts/mkpdf.py build/card-docs/sample.pdf --pages 3
	python3 -I scripts/mkcpio.py build/sdcard/bramble-firmware.cpio lib/firmware=boot/firmware apps=$(CARD_APPS_DIR) docs=build/card-docs $(if $(wildcard wifi.conf),wifi.conf=wifi.conf)
	@echo "Copy everything in build/sdcard to the FAT32 partition of an SD card."

clean:
	rm -rf target build tools/fs-host/target user/target
