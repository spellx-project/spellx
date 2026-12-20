// SPDX-License-Identifier: GPL-2.0-only

.section .text.boot, "ax"
.global _start

_start:
    mov x19, x0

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
    // Build minimal boot page tables: a 1 GiB identity block in TTBR0 and a
    // 1 GiB high kernel block in TTBR1. The framework replaces these with
    // fine-grained final tables and removes the TTBR0 identity map.
    adrp x1, __boot_l0_low
    add x1, x1, :lo12:__boot_l0_low
    adrp x2, __boot_l1_low
    add x2, x2, :lo12:__boot_l1_low
    orr x3, x2, #3
    str x3, [x1, #0]
    ldr x3, =0x0040000040000701
    str x3, [x2, #8]

    adrp x4, __boot_l0_high
    add x4, x4, :lo12:__boot_l0_high
    adrp x5, __boot_l1_high
    add x5, x5, :lo12:__boot_l1_high
    orr x6, x5, #3
    str x6, [x4, #2048]
    ldr x3, =0x0040000040000701
    str x3, [x5, #8]

    ldr x0, =0x04ff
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
    ldr x1, =spellx_entry
    mov x0, x19
    br x1

3:
    wfi
    b 3b

.ltorg

.section .bss.boot, "aw", @nobits
.balign 4096
__boot_l0_low:
    .skip 4096
__boot_l1_low:
    .skip 4096
__boot_l0_high:
    .skip 4096
__boot_l1_high:
    .skip 4096
