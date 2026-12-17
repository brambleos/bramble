OUTPUT_FORMAT("elf64-x86-64")
ENTRY(_start)

/* The 5070 kernel, linked at 16 MiB: below it sits nothing UEFI hands us,
   above it the identity map covers all of RAM. Every section is allocated
   and read by its virtual address, which the entry's identity map makes
   physical addresses too. The multiboot header leads .text by hand: gas
   would otherwise file it away as dead code. */
SECTIONS
{
    . = 0x1000000;

    .text ALIGN(4K) : {
        __kernel_start = .;
        KEEP(*(.multiboot_header))
        *(.text .text.*)
        . = ALIGN(0x1000);
        __text_end = .;
    }

    .rodata ALIGN(4K) : {
        *(.rodata .rodata.*)
        . = ALIGN(16);
        __fixup_start = .;
        KEEP(*(.fixup))
        __fixup_end = .;
        . = ALIGN(0x1000);
        __rodata_end = .;
    }

    /* smpboot's trampoline blob (.tramp) is 16-byte aligned inside its own
       8 KiB region: the ASSERT is the blob-size ceiling, and the padding
       keeps the region whole for a later remap at its own rights. */
    . = ALIGN(16);

    .smpboot ALIGN(16) : {
        __smpboot_start = .;
        KEEP(*(.tramp .tramp.*))
        . = __smpboot_start + 0x2000;
        __smpboot_end = .;
    }
    ASSERT(__smpboot_end - __smpboot_start == 0x2000, "smpboot blob is not 8 KiB")

    .data ALIGN(0x1000) : { *(.data .data.*) }

    .bss ALIGN(0x1000) (NOLOAD) : {
        __bss_start = .;
        *(.bss .bss.*)
        . = ALIGN(0x1000);
        __bss_end = .;
    }

    /* Every kernel stack, and each one behind its own 4 KiB guard page.
       The region is inside the kernel image, so it is identity-mapped
       RAM, but KernelMap.holes unmaps the guards (split out of the 2 MiB
       mapping): an untouched guard answers a clean #PF, and a stack that
       runs off its bottom trips the guard, fails to push its own #PF
       frame, and escalates to #DF on the core's IST1 stack.

       Core 0 first, lowest to highest: its three IST stacks (16 KiB each,
       each directly above its own guard, DF the lowest), then the guard
       page under the main stack, then the main stack itself: the stack
       grows down from `__stack_top` on ordinary calls, so the IST stacks
       sit below the reach of a normal frame but each behind its own
       guard, and an overflow hits `__core0_main_guard` before it can
       reach anything else. The region's first guard is what sits on a
       512 KiB boundary, so the address alone says "core 0" the way the
       ARM trap code uses the bottom of its own stack. Then cores 1-3,
       64 KiB each in claim order (guard + stack, one stride); then the
       shared emergency stack a fourth trampoline claimant lands on; then
       twelve IST stacks (three per secondary, guard + 16 KiB each). */
    .stacks ALIGN(0x80000) (NOLOAD) : {
        __core0_guard = .;
        . += 0x1000;
        __ist1_core0 = .;
        . += 0x4000;
        __ist2_core0_guard = .;
        . += 0x1000;
        __ist2_core0 = .;
        . += 0x4000;
        __ist3_core0_guard = .;
        . += 0x1000;
        __ist3_core0 = .;
        . += 0x4000;
        __core0_main_guard = .;
        . += 0x1000;
        __stack_bottom = .;
        . += 0x30000;
        __stack_top = .;

        __core_stacks = .;
        . += 3 * 0x11000;

        __emergency_guard = .;
        . += 0x1000;
        __emergency_stack_bottom = .;
        . += 0x4000;
        __emergency_stack_top = .;

        __ist_area = .;
        . += 9 * 0x11000;

        /* Entry stacks: the stack a trap or SYSCALL from ring 3 starts
           on, one per core, guard page below. The scheduler's frames of
           the task being run live on that core's kernel stack *above*
           the point that entered ring 3, and an entry from ring 3 can
           not use that same stack without overwriting them: the kernel
           stack top is already spent on the way in. Ring-3 entries
           therefore land here, and the scheduler is resumed through the
           saved frame the entry stub reads, never through live stack. */
        /* Each slot is a 4 KiB guard and 8 KiB of stack, page-aligned:
           the guard hole unmaps whole pages, so an unaligned slot loses
           its live stack page (ap.rs ENTRY_STRIDE). */
        . = ALIGN(0x1000);
        __entry_stacks = .;
        . += 4 * 0x3000;
        . = ALIGN(0x1000);
    }
    ASSERT((__entry_stacks & 0xFFF) == 0, "entry stacks are not page-aligned")
    ASSERT((__core0_guard & 0x7FFFF) == 0, "core 0 stack guard is not on a 512 KiB boundary")
    ASSERT(__stack_top - __core0_guard == 0x40000, "core 0 stack region is not 256 KiB")

    /* A marker, not a mapping: paging maps the whole image region read-write,
       and .text/.rodata are re-taken at 4 KiB precision from it. */
    . = ALIGN(0x1000);
    __kernel_end = .;

    /DISCARD/ : {
        *(.note*)
        *(.eh_frame*)
        *(.comment)
        *(.debug*)
        *(.llvm.*)
        *(.ABS)
    }
}
