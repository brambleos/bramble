.section .text.boot, "ax"
.global _start
_start:
    mov     x20, x0
    mrs     x0, mpidr_el1
    and     x0, x0, #0xffff
    cbnz    x0, 9f

    mrs     x19, CurrentEL
    lsr     x19, x19, #2
    cmp     x19, #3
    b.eq    1f
    cmp     x19, #2
    b.eq    2f
    b       3f

1:
    mov     x2, #0x531
    msr     scr_el3, x2
    mov     x2, #0x3c9
    msr     spsr_el3, x2
    adr     x2, 2f
    msr     elr_el3, x2
    eret

2:
    mov     x2, #(1 << 31)
    msr     hcr_el2, x2
    mrs     x2, cnthctl_el2
    orr     x2, x2, #3
    msr     cnthctl_el2, x2
    msr     cntvoff_el2, xzr
    mov     x2, #0x33ff
    msr     cptr_el2, x2
    msr     hstr_el2, xzr
    mrs     x2, id_aa64dfr0_el1
    ubfx    x2, x2, #8, #4
    cbz     x2, 21f
    mrs     x2, pmcr_el0
    ubfx    x2, x2, #11, #5
21:
    msr     mdcr_el2, x2
    ldr     x2, =0x30d00800
    msr     sctlr_el1, x2
    mov     x2, #0x3c5
    msr     spsr_el2, x2
    adr     x2, 3f
    msr     elr_el2, x2
    eret

3:
    mov     x2, #(3 << 20)
    msr     cpacr_el1, x2
    isb
    adrp    x2, __stack_top
    add     x2, x2, :lo12:__stack_top
    mov     sp, x2
    adrp    x2, __bss_start
    add     x2, x2, :lo12:__bss_start
    adrp    x3, __bss_end
    add     x3, x3, :lo12:__bss_end
4:
    cmp     x2, x3
    b.hs    5f
    str     xzr, [x2], #8
    b       4b
5:
    mov     x0, x19
    mov     x1, x20
    bl      kernel_main

9:
    wfe
    b       9b

.global _secondary
_secondary:
    mrs     x19, CurrentEL
    lsr     x19, x19, #2
    cmp     x19, #3
    b.eq    11f
    cmp     x19, #2
    b.eq    12f
    b       13f

11:
    mov     x2, #0x531
    msr     scr_el3, x2
    mov     x2, #0x3c9
    msr     spsr_el3, x2
    adr     x2, 12f
    msr     elr_el3, x2
    eret

12:
    mov     x2, #(1 << 31)
    msr     hcr_el2, x2
    mrs     x2, cnthctl_el2
    orr     x2, x2, #3
    msr     cnthctl_el2, x2
    msr     cntvoff_el2, xzr
    mov     x2, #0x33ff
    msr     cptr_el2, x2
    msr     hstr_el2, xzr
    mrs     x2, id_aa64dfr0_el1
    ubfx    x2, x2, #8, #4
    cbz     x2, 22f
    mrs     x2, pmcr_el0
    ubfx    x2, x2, #11, #5
22:
    msr     mdcr_el2, x2
    mov     x2, #0x3c5
    msr     spsr_el2, x2
    adr     x2, 13f
    msr     elr_el2, x2
    eret

13:
    ldr     x2, =0x30d00800
    msr     sctlr_el1, x2
    mov     x2, #(3 << 20)
    msr     cpacr_el1, x2
    isb
    adrp    x2, secondary_boot
    add     x2, x2, :lo12:secondary_boot
    ldr     x3, [x2]
    msr     mair_el1, x3
    ldr     x3, [x2, #8]
    msr     tcr_el1, x3
    ldr     x3, [x2, #16]
    msr     ttbr0_el1, x3
    isb
    tlbi    vmalle1
    dsb     nsh
    isb
    ic      iallu
    ldr     x3, [x2, #24]
    msr     sctlr_el1, x3
    isb
    adrp    x3, exception_vectors
    add     x3, x3, :lo12:exception_vectors
    msr     vbar_el1, x3
    msr     tpidr_el1, xzr
    isb
    mrs     x0, mpidr_el1
    and     x1, x0, #0xff
    ubfx    x0, x0, #8, #8
    orr     x0, x0, x1
    and     x0, x0, #3
    adrp    x2, __core_stacks
    add     x2, x2, :lo12:__core_stacks
    mov     x3, #0x10000
    madd    x2, x0, x3, x2
    mov     sp, x2
    bl      secondary_main
14:
    wfe
    b       14b

.ltorg
