// SPDX-License-Identifier: GPL-2.0-only

.section .text.boot, "ax"
.global _start

_start:
    mov x19, x0

    adrp x0, __stack_top
    add x0, x0, :lo12:__stack_top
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
    mov x0, x19
    bl spellx_entry

3:
    wfi
    b 3b
