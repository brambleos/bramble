/*
 * Link script for the vDSO image, plan 3.3.
 *
 * Four things about this file are load-bearing, all of them forced by how a
 * program finds its way into the image (the ELF/ABI documents and the lookup
 * every musl program performs):
 *
 *  1. One PT_LOAD, read+execute, at link address zero, whose p_offset equals
 *     its p_vaddr. A reader computes the image's runtime base as
 *     `header + p_offset - p_vaddr` over the load segments, so a segment where
 *     the two differ moves the symbol table out from under it. The kernel maps
 *     the image at a fixed address, so linking at zero costs nothing and keeps
 *     every address in the file inside one page.
 *
 *  2. No dynamic relocations of any kind. musl reads `.dynamic` entries as
 *     absolute link-time addresses and processes no relocations, exactly like
 *     Linux's own vDSO, which is why the kernel runs its image through vdso2c.
 *     Ours is built relocation-free instead: `-z text`, everything absolute in
 *     one file page at a known run address, entry points found through the
 *     symbol table. `scripts/vdso-check.py` rejects an image that grew any
 *     relocation section, DT_PLTGOT, DT_NEEDED or DT_VERNEED.
 *
 *  3. `.gnu.version_d` holds exactly one definition: the ABI version string
 *     (`LINUX_2.6` on x86_64, `LINUX_2.6.39` on aarch64) at index 1, and every
 *     exported entry point carries that index in `.gnu.version`. The lookup
 *     compares the first definition it finds against the string it was given
 *     and the symbol's index against 1, so there is deliberately no
 *     file/object version record in front of it - which is why the link passes
 *     no `-soname` and why scripts/vdso-build.py folds the table afterwards.
 *
 *  4. The data page is absent from the file. It is the page immediately after
 *     the code page, filled by the kernel rather than loaded from bytes, and
 *     the code reaches it from its own instruction address (see user/vdso). A
 *     NOLOAD segment here would either carry a p_offset that disagrees with its
 *     p_vaddr or push the file past one page.
 *
 * The PT_LOAD and PT_DYNAMIC headers are laid out by scripts/vdso-build.py
 * after the link, because the point of this script is the byte order and a
 * segment table that says "one loadable page, read and execute, no more" is
 * easier to state in the step that also checks the result.
 */

/* There is no entry point: the image is a shared object whose entry points are
   found through the symbol table, so e_entry is left at zero. Naming one here
   would only make the linker warn about a symbol that does not exist. */

SECTIONS
{
    /* The first 0xC0 bytes belong to the ELF header and the program header
       table, which the file must carry at their address as well as their
       offset - that equality is what lets a reader find its base without
       applying relocations. Reserving the space here is how the linker is told
       to leave it alone rather than push the content out to the next page. */
    . = 0xC0;
    .text : { *(.text .text.*) }
    .rodata : { *(.rodata .rodata.*) }
    . = ALIGN(8);
    .dynsym  : { *(.dynsym) }
    .dynstr  : { *(.dynstr) }
    .hash    : { *(.hash) }
    .gnu.hash : { *(.gnu.hash) }
    .gnu.version : { *(.gnu.version) }
    .gnu.version_d : { *(.gnu.version_d) }
    .dynamic : { *(.dynamic) }
    /DISCARD/ : { *(.comment .note*) *(.eh_frame*) *(.gcc_except_table*) *(.symtab .strtab) }
}
