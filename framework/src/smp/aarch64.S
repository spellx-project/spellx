// SPDX-License-Identifier: GPL-2.0-only

.section .text.smp, "ax"
.balign 4
.global spellx_secondary_entry_0
.global spellx_secondary_entry_1
.global spellx_secondary_entry_2
.global spellx_secondary_entry_3
.global spellx_secondary_entry_4
.global spellx_secondary_entry_5
.global spellx_secondary_entry_6
.global spellx_secondary_entry_7
.global spellx_secondary_entry
.type spellx_secondary_entry, %function
spellx_secondary_entry_0:
    mov x0, #0
    b spellx_secondary_entry
spellx_secondary_entry_1:
    mov x0, #1
    b spellx_secondary_entry
spellx_secondary_entry_2:
    mov x0, #2
    b spellx_secondary_entry
spellx_secondary_entry_3:
    mov x0, #3
    b spellx_secondary_entry
spellx_secondary_entry_4:
    mov x0, #4
    b spellx_secondary_entry
spellx_secondary_entry_5:
    mov x0, #5
    b spellx_secondary_entry
spellx_secondary_entry_6:
    mov x0, #6
    b spellx_secondary_entry
spellx_secondary_entry_7:
    mov x0, #7
    b spellx_secondary_entry
spellx_secondary_entry:
    adrp x19, SPELLX_BOOT_PARAMS
    add x19, x19, :lo12:SPELLX_BOOT_PARAMS
    lsl x1, x0, #6
    add x19, x19, x1
    mov x1, #1
    str x1, [x19, #56]
    mov x0, #0x300000
    msr cpacr_el1, x0
    isb
    ldr x20, [x19, #0]
    ldr x21, [x19, #8]
    ldr x22, [x19, #16]
    ldr x23, [x19, #24]
    ldr x25, [x19, #40]
    ldr x26, [x19, #48]
    ldr x0, =0x4404ff
    msr mair_el1, x0
    ldr x0, =0x2b5103510
    msr tcr_el1, x0
    msr ttbr0_el1, x21
    msr ttbr1_el1, x20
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
    mov x1, #2
    str x1, [x19, #56]
    mov sp, x23
    msr tpidr_el1, x25
    mov x0, x26
    br x22
.ltorg

.section .text
.balign 4
.global spellx_secondary_resume
.type spellx_secondary_resume, %function
spellx_secondary_resume:
    mov x1, #3
    str x1, [x19, #56]
    msr ttbr0_el1, xzr
    dsb ish
    tlbi vmalle1
    dsb ish
    isb
    mov x29, #0
    bl spellx_secondary_main
1:
    wfi
    b 1b
