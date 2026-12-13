#!/bin/sh
# Run the Dell Wyse 5070 build of Bramble in QEMU, in a window, the way the
# Bramble Simulator app runs the Pi 3 build. Build first with
# `make BOARD=wyse usbstick`; the "Bramble Wyse Simulator" app does both.
#
# The machine is a q35 PC with UEFI (OVMF), four Atom (Goldmont) cores and
# the 5070's devices as far as QEMU has them:
#   - the boot stick on USB 3 (qemu-xhci + usb-storage), USB keyboard and tablet;
#   - an 8 GiB eMMC on a PCI SD host controller (the 5070's built-in storage);
#   - Intel HD Audio with an output codec, played through Core Audio (no
#     input, so macOS never asks for the microphone);
#   - a virtio network card on PCI (QEMU has no RTL8111; plan stage 5);
#   - isa-debug-exit so the kernel can switch the emulator off.
# The firmware's settings (vars.fd) and the eMMC live in
# ~/Library/Application Support/Bramble Wyse Simulator and survive runs; the
# stick is a fresh copy of build/wyse/stick.img each run, so a rebuild by
# anyone else never changes a running simulator.
#
# Options: --headless (serial only, no window), --smp N, --mem SIZE.
set -eu

cd "$(dirname "$0")/.."
SMP=4
MEM=4G
DISPLAY_ARGS="-display cocoa,zoom-to-fit=on,full-grab=on"
while [ $# -gt 0 ]; do
    case "$1" in
        --headless) DISPLAY_ARGS="-display none" ;;
        --smp) SMP="$2"; shift ;;
        --mem) MEM="$2"; shift ;;
        *) echo "wyse-sim: unknown option $1" >&2; exit 2 ;;
    esac
    shift
done

STICK=build/wyse/stick.img
FW=/opt/homebrew/share/qemu
DATA="$HOME/Library/Application Support/Bramble Wyse Simulator"

[ -f "$STICK" ] || { echo "wyse-sim: no $STICK; run make BOARD=wyse usbstick" >&2; exit 1; }
command -v qemu-system-x86_64 > /dev/null || { echo "wyse-sim: qemu-system-x86_64 not found (brew install qemu)" >&2; exit 1; }
mkdir -p "$DATA"
[ -f "$DATA/vars.fd" ] || cp "$FW/edk2-i386-vars.fd" "$DATA/vars.fd"
[ -f "$DATA/emmc.img" ] || mkfile -n 8g "$DATA/emmc.img"
# APFS clone when it can (instant, no extra space), plain copy otherwise.
rm -f "$DATA/stick.img"
cp -c "$STICK" "$DATA/stick.img" 2> /dev/null || cp "$STICK" "$DATA/stick.img"

# TCG cannot give the guest TSC-deadline, SPEC_CTRL, ARCH_CAPABILITIES, SSBD,
# XSAVEC or MPX, so they are taken out of the Atom model rather than warned
# about on every core; the kernel must fall back to the LAPIC one-shot timer.
CPU="Denverton,-tsc-deadline,-spec-ctrl,-arch-capabilities,-ssbd,-xsavec,-mpx"

# shellcheck disable=SC2086
exec qemu-system-x86_64 -name "Bramble Wyse 5070" \
    -machine q35 -accel tcg,thread=multi,tb-size=1024 -cpu "$CPU" \
    -smp "$SMP" -m "$MEM" \
    $DISPLAY_ARGS -serial stdio \
    -drive if=pflash,format=raw,readonly=on,file="$FW/edk2-x86_64-code.fd" \
    -drive if=pflash,format=raw,file="$DATA/vars.fd" \
    -device qemu-xhci,id=xhci \
    -drive if=none,id=stick,format=raw,file="$DATA/stick.img" \
    -device usb-storage,bus=xhci.0,drive=stick,bootindex=0 \
    -device usb-kbd,bus=xhci.0 -device usb-tablet,bus=xhci.0 \
    -device sdhci-pci \
    -drive if=none,id=emmc,format=raw,file="$DATA/emmc.img" \
    -device emmc,drive=emmc \
    -audiodev coreaudio,id=snd0,in.voices=0 -device intel-hda -device hda-output,audiodev=snd0 \
    -netdev user,id=net0 -device virtio-net-pci,netdev=net0 \
    -device isa-debug-exit,iobase=0xf4,iosize=0x04
