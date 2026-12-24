// SPDX-License-Identifier: GPL-2.0-only

.section .text.boot, "ax"
.option push
.option norelax
.global _start

_start:
    mv s0, a1
    mv s2, a0
    // Firmware may leave any value here, and zero means that the per-CPU record
    // is not installed yet.
    mv tp, zero
    lla s1, _start

    lla sp, __boot_stack_top
    lla t0, __bss_start
    lla t1, __bss_end
1:
    bgeu t0, t1, 2f
    sd zero, 0(t0)
    addi t0, t0, 8
    j 1b
2:
    lla t0, SPELLX_BOOT_HART_ID
    sd s2, 0(t0)
    // Build a minimal Sv39 root with a 1 GiB identity gigapage at 0x80000000
    // and a 1 GiB high mapping for the kernel window.
    lla t0, __boot_root
    li t1, 0x200000cf
    sd t1, 16(t0)
    li t2, 0x810
    add t3, t0, t2
    sd t1, 0(t3)
    li t2, 8
    slli t2, t2, 60
    srli t3, t0, 12
    or t2, t2, t3
    csrw satp, t2
    sfence.vma zero, zero

    lla t0, high_stack_top_literal
    ld t0, 0(t0)
    mv sp, t0
    lla t0, high_entry_literal
    ld t0, 0(t0)
    mv a0, s0
    mv a1, s1
    li a2, 1
    jr t0

high_entry_literal:
    .dword spellx_entry
high_stack_top_literal:
    .dword __stack_top

.option pop

.section .bss.boot, "aw", @nobits
.balign 4096
__boot_root:
    .skip 4096
