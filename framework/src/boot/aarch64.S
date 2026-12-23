// SPDX-License-Identifier: GPL-2.0-only

.section .text.boot, "ax"
.global _start_physical
.global _start

// arm64 Linux Image header, layout from Linux arch/arm64/include/asm/image.h.
// Bootloaders enter at the image start and execute the header branch, while
// QEMU's ELF loader enters at the same symbol because the linker script points
// ENTRY at the physical image base.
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

    // Identity map the first 4 GiB so early pstore writes and the firmware
    // devicetree pointer stay reachable after the MMU is enabled and before
    // the final page tables are installed.
    ldr x10, =0x701
    mov x7, #0
    mov x8, #4
4:
    lsl x9, x7, #30
    orr x9, x9, x10
    lsl x11, x7, #3
    add x12, x2, x11
    str x9, [x12]
    add x7, x7, #1
    cmp x7, x8
    b.lo 4b

    // Both halves describe the same 1 GiB physical block that contains the
    // kernel: L1 index is (phys_base >> 30) & 511 and the L0 index for the
    // high half is (virt_base >> 39) & 511.
    ldr x6, =__kernel_phys_start
    lsr x7, x6, #30
    and x7, x7, #511
    lsl x8, x7, #3
    lsr x9, x6, #30
    lsl x9, x9, #30
    orr x9, x9, x10

    adrp x4, __boot_l0_high
    add x4, x4, :lo12:__boot_l0_high
    adrp x5, __boot_l1_high
    add x5, x5, :lo12:__boot_l1_high
    ldr x11, =__kernel_start
    lsr x12, x11, #39
    and x12, x12, #511
    lsl x13, x12, #3
    add x14, x4, x13
    orr x15, x5, #3
    str x15, [x14]
    add x15, x5, x8
    str x9, [x15]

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
