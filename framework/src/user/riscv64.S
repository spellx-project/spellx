// SPDX-License-Identifier: GPL-2.0-only

.section .text
.balign 4
.global spellx_enter_user

// a0 is the user page-table root, a1 is the TrapFrame in kernel memory.
// Saves the kernel callee-saved state, copies the frame onto the per-CPU
// exception stack, and returns to U-mode. spellx_return_to_kernel restores
// this context.
spellx_enter_user:
    // An interrupt taken while the exception stack is being filled would
    // overwrite the user frame and the saved kernel context. SRET restores the
    // user interrupt state.
    csrci sstatus, 2
    addi sp, sp, -112
    sd ra, 0(sp)
    sd s0, 8(sp)
    sd s1, 16(sp)
    sd s2, 24(sp)
    sd s3, 32(sp)
    sd s4, 40(sp)
    sd s5, 48(sp)
    sd s6, 56(sp)
    sd s7, 64(sp)
    sd s8, 72(sp)
    sd s9, 80(sp)
    sd s10, 88(sp)
    sd s11, 96(sp)
    sd sp, 8(tp)

    srli t0, a0, 12
    li t1, 8
    slli t1, t1, 60
    or t0, t0, t1
    csrw satp, t0
    sfence.vma zero, zero
    // The program may have been written by another hart, and fence.i acts only
    // on this one.
    fence.i

    ld t0, 0(tp)
    addi t0, t0, -544
    li t2, 0
1:
    add t3, a1, t2
    ld t4, 0(t3)
    add t5, t0, t2
    sd t4, 0(t5)
    addi t2, t2, 8
    li t6, 544
    blt t2, t6, 1b

    mv sp, t0
    j spellx_restore_frame

.global spellx_return_to_kernel
spellx_return_to_kernel:
    ld t0, 8(tp)
    mv sp, t0
    ld ra, 0(sp)
    ld s0, 8(sp)
    ld s1, 16(sp)
    ld s2, 24(sp)
    ld s3, 32(sp)
    ld s4, 40(sp)
    ld s5, 48(sp)
    ld s6, 56(sp)
    ld s7, 64(sp)
    ld s8, 72(sp)
    ld s9, 80(sp)
    ld s10, 88(sp)
    ld s11, 96(sp)
    addi sp, sp, 112
    li a0, 0
    ret
