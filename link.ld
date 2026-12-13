ENTRY(_start)

SECTIONS
{
    . = __kernel_base;
    __kernel_start = .;

    .text : {
        KEEP(*(.text.boot))
        *(.text .text.*)
    }

    . = ALIGN(4096);
    __text_end = .;

    .rodata : ALIGN(4096) {
        *(.rodata .rodata.*)
    }

    . = ALIGN(4096);
    __rodata_end = .;

    .data : ALIGN(4096) {
        *(.data .data.*)
    }

    .bss (NOLOAD) : ALIGN(16) {
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(16);
        __bss_end = .;
    }

    . = ALIGN(0x80000);

    .core_stacks (NOLOAD) : {
        __core_stacks = .;
        . += 0x30000;
        . += 0x4000;
        __emergency_stack_top = .;
    }

    . = ALIGN(. + 0x40000, 0x80000);
    __stack_guard = . - 0x40000;

    .stack (NOLOAD) : {
        __stack_bottom = .;
        . += 0x40000;
        __stack_top = .;
    }

    __kernel_end = .;

    ASSERT(__kernel_end - (__kernel_start & ~0x1FFFFF) <= 0xC00000, "kernel does not fit in its 12 MiB")
    ASSERT((__stack_bottom & 0x7FFFF) == 0, "stack must be 512 KiB aligned for overflow detection")
    ASSERT((__core_stacks & 0x7FFFF) == 0 && __emergency_stack_top - __core_stacks <= 0x40000, "core stacks must sit in the low half of a 512 KiB block for overflow detection")

    /DISCARD/ : {
        *(.comment)
        *(.note .note.*)
        *(.eh_frame .eh_frame_hdr)
    }
}
