// SPDX-License-Identifier: GPL-2.0-only

.section .text.boot, "ax"
.global _start_physical
.global _start

// arm64 Linux Image header, layout from Linux arch/arm64/include/asm/image.h.
// Bootloaders enter at the image start and execute the header branch, while
// QEMU's ELF loader enters at the same symbol because the linker script points
// ENTRY at the physical image base.
boot_image_start:
_start_physical:
    nop
    b _start
    .quad 0
    .quad __kernel_image_size
    .quad 0xa
    .quad 0
    .quad 0
    .quad 0
    .ascii "ARM\x64"
    .long 0

_start:
    mov x19, x0
    mrs x21, currentel
    lsr x21, x21, #2

    // Drop from EL2 to EL1 before installing EL1 page tables.
    mrs x0, currentel
    lsr x0, x0, #2
    cmp x0, #2
    b.ne el1_entry
    movz x0, #0x8000, lsl #16
    msr hcr_el2, x0
    movz x0, #3
    msr cnthctl_el2, x0
    msr cntvoff_el2, xzr
    msr cptr_el2, xzr
    adr x0, el1_entry
    msr elr_el2, x0
    mov x0, #0x3c5
    msr spsr_el2, x0
    eret

el1_entry:
    // Record the runtime image base. S-Boot placement is not fixed, so the
    // early high mapping and final kernel mapping both derive from this
    // address instead of the link-time physical base.
    adr x20, boot_image_start

    // Firmware may leave any value here, and zero means that the per-CPU record
    // is not installed yet.
    msr tpidr_el1, xzr

    mov x0, #0x300000
    msr cpacr_el1, x0
    isb
    // Before the MMU is enabled, PC-relative relocations resolve to the
    // physical load addresses because every section has the same VMA-LMA
    // offset.
    adrp x0, __boot_stack_top
    add x0, x0, :lo12:__boot_stack_top
    mov sp, x0

    adrp x1, __bss_start
    add x1, x1, :lo12:__bss_start
    adrp x2, __bss_end
    add x2, x2, :lo12:__bss_end
1:
    cmp x1, x2
    b.hs 2f
    str xzr, [x1], #8
    b 1b
2:
    // Build minimal boot page tables. TTBR0 identity-maps the first 512 GiB
    // so runtime code, early ramoops writes and the firmware devicetree stay
    // reachable before the final tables replace this map. TTBR1 maps the
    // kernel's linked virtual range to the runtime physical base with 4 KiB
    // pages, because S-Boot's load address need not match the link base.
    adrp x1, __boot_l0_low
    add x1, x1, :lo12:__boot_l0_low
    adrp x2, __boot_l1_low
    add x2, x2, :lo12:__boot_l1_low
    orr x3, x2, #3
    str x3, [x1, #0]

    ldr x10, =0x701
    mov x7, #0
    mov x8, #512
4:
    lsl x9, x7, #30
    orr x9, x9, x10
    lsl x11, x7, #3
    add x12, x2, x11
    str x9, [x12]
    add x7, x7, #1
    cmp x7, x8
    b.lo 4b

    // High half: L0 entry for the linked kernel virtual window points to the
    // high L1 table, whose single 1 GiB entry covers the image. The image is
    // asserted below 32 MiB by the linker and stays within one 1 GiB window
    // for the supported link bases.
    adrp x4, __boot_l0_high
    add x4, x4, :lo12:__boot_l0_high
    adrp x5, __boot_l1_high
    add x5, x5, :lo12:__boot_l1_high
    orr x15, x5, #3
    ldr x11, =__kernel_start
    lsr x12, x11, #39
    and x12, x12, #511
    lsl x13, x12, #3
    add x14, x4, x13
    str x15, [x14]

    adrp x6, __boot_l2_high
    add x6, x6, :lo12:__boot_l2_high
    orr x15, x6, #3
    lsr x12, x11, #30
    and x12, x12, #511
    lsl x13, x12, #3
    add x14, x5, x13
    str x15, [x14]

    // Fill L2/L3 entries for [__kernel_start, __kernel_end), mapping each
    // virtual page to runtime_base plus the same offset into the image. Each
    // L3 table covers one 2 MiB window.
    adrp x24, __boot_l2_high
    add x24, x24, :lo12:__boot_l2_high
    adrp x25, __boot_l3_high
    add x25, x25, :lo12:__boot_l3_high
    ldr x12, =__kernel_end
    ldr x30, =0x703
    mov x22, x11
    mov x23, x20
5:
    cmp x22, x12
    b.hs 8f
    lsr x26, x22, #21
    and x26, x26, #511
    lsl x26, x26, #3
    add x26, x24, x26
    orr x27, x25, #3
    str x27, [x26]

    lsr x28, x22, #12
    and x28, x28, #511
    lsl x27, x28, #3
    add x27, x25, x27
    mov x29, #512
    sub x29, x29, x28
6:
    cmp x22, x12
    b.hs 7f
    orr x9, x23, x30
    str x9, [x27], #8
    add x22, x22, #4096
    add x23, x23, #4096
    subs x29, x29, #1
    b.ne 6b
7:
    add x25, x25, #4096
    b 5b
8:

    dsb ishst
    ldr x0, =0x4404ff
    msr mair_el1, x0
    ldr x0, =0x2b5103510
    msr tcr_el1, x0
    msr ttbr0_el1, x1
    msr ttbr1_el1, x4
    isb
    tlbi vmalle1
    dsb sy
    isb

    mrs x0, sctlr_el1
    orr x0, x0, #0x1000
    orr x0, x0, #0x4
    orr x0, x0, #0x1
    msr sctlr_el1, x0
    isb

    ldr x0, =__stack_top
    mov sp, x0
    // The end of the list of stack frames.
    mov x29, #0
    ldr x3, =spellx_entry
    mov x0, x19
    mov x1, x20
    mov x2, x21
    br x3

3:
    wfi
    b 3b

.ltorg

.section .bss.boot, "aw", @nobits
.balign 4096
.global __boot_l0_low
__boot_l0_low:
    .skip 4096
__boot_l1_low:
    .skip 4096
__boot_l0_high:
    .skip 4096
__boot_l1_high:
    .skip 4096
__boot_l2_high:
    .skip 4096
// Seventeen L3 tables cover a 32 MiB image even when the linked kernel base is
// not aligned to a 2 MiB L3 window, as on the A30s 0x10008000 link address.
__boot_l3_high:
    .skip 69632
