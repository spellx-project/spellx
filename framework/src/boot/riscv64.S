# SPDX-License-Identifier: GPL-2.0-only

.section .text.boot, "ax"
.global _start

_start:
    mv s0, a1

    la sp, __stack_top
    la t0, __bss_start
    la t1, __bss_end
1:
    bgeu t0, t1, 2f
    sd zero, 0(t0)
    addi t0, t0, 8
    j 1b
2:
    mv a0, s0
    call spellx_entry

3:
    wfi
    j 3b
