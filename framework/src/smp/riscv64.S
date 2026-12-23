// SPDX-License-Identifier: GPL-2.0-only

.section .text.smp, "ax"
.balign 4
.global spellx_secondary_entry
.type spellx_secondary_entry, @function
spellx_secondary_entry:
    ld t0, 0(a1)
    ld t1, 16(a1)
    ld sp, 24(a1)
    ld tp, 40(a1)
    ld a0, 48(a1)
    srli t2, t0, 12
    li t3, 8
    slli t3, t3, 60
    or t2, t2, t3
    csrw satp, t2
    sfence.vma zero, zero
    jr t1

.section .text
.balign 4
.global spellx_secondary_resume
.type spellx_secondary_resume, @function
spellx_secondary_resume:
    ld t0, 0(tp)
    csrw sscratch, t0
    call spellx_secondary_main
1:
    wfi
    j 1b
