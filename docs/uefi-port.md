# Bramble on Dell Wyse 5070 - the UEFI boot handoff

This file is the kernel-side view of the loader contract. `uefi/` and its
docs belong to the loader; `docs/uefi-boot.md` (loader side) and this file
must not disagree - if they do, the loader wins and this file gets fixed.

## The stick

    make usbstick

writes `build/wyse/stick.img`: a GPT disk, one FAT32 ESP named BRAMBLE
(`scripts/mkstick.py`), containing exactly

    EFI/BOOT/BOOTX64.EFI      uefi/target/uefi/x86_64-unknown-uefi/release/bramble-uefi.efi
    bramble-wyse.img          the kernel, ELF64 (not a flat binary)
    bramble-firmware.cpio     the same app tree the Pi initrd carries
    bramble/                  empty, the saved-data folder

`make run BOARD=wyse` and `make test-wyse-boot` boot that stick in QEMU
q35 + OVMF (`/opt/homebrew/share/qemu/edk2-x86_64-code.fd` plus a scratch
copy of a vars template), qemu-xhci + usb-storage, bootindex 0. On the QEMU
we use, OVMF's vars template carries a preset Boot#### entry whose legacy
USB device path only resolves when the GPT protective MBR covers LBA 1..end
and the partition type is the ESP GUID C12A7328-F81F-11D2-BA4B-00A0C93EC9B6;
`scripts/mkstick.py` now satisfies both.

## Kernel image

* `link-wyse.ld` links at physical 0x01000000: every PT_LOAD has
  p_vaddr == p_paddr, the file is `ET_EXEC` (`-C relocation-model=static`,
  set by `EXTRA_RUSTFLAGS_wyse` in the Makefile), `_start` is e_entry and
  the first bytes of `.text.boot`. Nothing may run before the kernel
  relocates or maps, because the firmware identity map is what executes.
* Loaders are entitled to zero p_memsz beyond p_filesz; boot.S zeros
  `[__bss_start, __bss_end)` anyway, once, before anything reads a
  variable. That region is 4-byte-aligned stacks plus the .data/.bss
  objects; the core stacks (`__core_stacks`..`__stack_top`) are deliberately
  not zeroed: a poisoned stack catches uninitialized reads.

## The jump

The loader jumps to e_entry with:

    RDI  = physical address of the BootInfo block (uefi/src/bootinfo.rs,
           included by src/arch/x86_64/entry.rs with #[path], never copied)
    IF=0 (interrupts masked)
    paging = whatever OVMF left (4-level, WP/NX/PAE on), CR0/CR4 untouched
    RSP  = a loader stack of at least 64 KiB; red zone 128

From there, boot.S: checks RDI, clears BSS, stamps IA32_TSC_AUX=0 for the
boot core (arch::cpu::core_id reads RDTSCP from that moment), loads
`__stack_top`, and calls `entry_main(RDI)`. `entry_main` validates the
BootInfo magic/version/size, prints the console banner, and stops at the
halting point of step 3; steps 4+ replace the halt with the kernel proper.

## BootInfo

Magic "BRAMBLE1", version 1, 184 bytes: memory map (UEFI descriptor array,
parsed by `src/arch/x86_64/memmap.rs` - the kernel never trusts the loader
to pre-filter it), RSDP copy, initrd (the cpio above), kernel extents,
framebuffer (base/size/width/height/stride/pixel format), boot partition
handle info, and the loader's own TSC reading + frequency so early time can
be sane before the kernel measures. Fields the kernel does not use yet
still exist because the loader's struct is the wire format.

## Serial console at entry

`src/arch/x86_64/serial.rs` COM1 (0x3F8) is the entry console - the loader
leaves it initialized; entry_main re-inits (idempotent) and prints. This
stays the panic console until the framebuffer console arrives (step 5).

## Known gaps this file is not allowed to paper over

* The kernel trusts the firmware page tables until step 4 installs its
  own; `arch::mmu::enabled()` reports the truth of that moment.
* No trap tables until steps 3-6: exceptions are firmware's (which means
  the OVMF #GP handler prints our faults - useful, honest, temporary).
* Secondary cores (INIT-SIPI-SIPI) land in step 9; `arch::start::wake`
  returns false until they can arrive.
* `semihost::exit` writes isa-debug-exit port 0xf4; the Pi's Angel
  semantics are preserved for test scripts through the (value << 1) | 1
  QEMU status mapping.
