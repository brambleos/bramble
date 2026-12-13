/* Bramble x86_64 entry, called by the UEFI loader (docs/uefi-boot.md):
   RDI = physical BootInfo address, interrupts off, paging as the firmware
   left it (identity), on the loader's 64 KiB stack. We clear BSS here rather
   than rely on the loader's zero-fill of p_memsz past p_filesz, set the core
   0 stack from link-wyse.ld (same layout rules as the Pi), and record this
   core's index in IA32_TSC_AUX so arch::cpu::core_id works at once. Intel
   syntax, the asm! default. */

.section .text.boot, "ax"
.code64
.global _start
_start:
    cli
    cld
    test    rdi, rdi
    jz      .Ldead                  /* no BootInfo: halt at once */
    mov     rsi, rdi                /* rep stosq moves RDI; park BootInfo */

    xor     eax, eax
    lea     rdi, [rip + __bss_start]
    lea     rcx, [rip + __bss_end]
    sub     rcx, rdi
    shr     rcx, 3
    rep     stosq

    mov     ecx, 0xc0000103          /* IA32_TSC_AUX */
    xor     eax, eax                 /* boot core is core 0 */
    xor     edx, edx
    wrmsr

    lea     rsp, [rip + __stack_top]
    and     rsp, -16
    mov     rdi, rsi
    call    entry_main

.Ldead:
    cli
    hlt
    jmp     .Ldead
