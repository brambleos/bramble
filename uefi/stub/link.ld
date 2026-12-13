/* Stub kernel: linked at physical 0x0100_0000, every section in a PT_LOAD. */
OUTPUT_FORMAT(elf64-x86-64)
ENTRY(stub_start)

PHDRS {
    text PT_LOAD FLAGS(5); /* R-X */
    data PT_LOAD FLAGS(6); /* RW- */
}

SECTIONS {
    . = 0x01000000;

    .text : ALIGN(0x1000) {
        KEEP(*(.text.stub_start))
        *(.text .text.*)
    } :text

    .rodata : ALIGN(0x1000) {
        *(.rodata .rodata.*)
    } :text

    .data : ALIGN(0x1000) {
        *(.data .data.*)
        *(.got .got.*)
    } :data

    .bss : ALIGN(0x1000) {
        *(.bss .bss.*)
        *(COMMON)
    } :data

    /DISCARD/ : {
        *(.comment)
        *(.note .note.*)
        *(.eh_frame .eh_frame.*)
        *(.rela .rela.*)
        *(.gnu*)
    }
}
