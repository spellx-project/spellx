// SPDX-License-Identifier: GPL-2.0-only

.section .text
.balign 4
.global spellx_enter_user

// a0 is the user page-table root, or 0 to keep the current page tables and run a
// kernel thread. a1 is the TrapFrame in kernel memory.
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

    beqz a0, 2f
    srli t0, a0, 12
    li t1, 8
    slli t1, t1, 60
    or t0, t0, t1
    csrw satp, t0
    sfence.vma zero, zero
    // The program may have been written by another hart, and fence.i acts only
    // on this one.
    fence.i
2:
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

// Stops the running kernel thread. a0 is its TrapFrame and a1 the processor state
// to continue with. The registers that a call may change are not saved, and the
// thread continues as if this call had returned.
.global spellx_give_way
spellx_give_way:
    sd sp, 16(a0)
    sd gp, 24(a0)
    sd tp, 32(a0)
    sd s0, 64(a0)
    sd s1, 72(a0)
    sd s2, 144(a0)
    sd s3, 152(a0)
    sd s4, 160(a0)
    sd s5, 168(a0)
    sd s6, 176(a0)
    sd s7, 184(a0)
    sd s8, 192(a0)
    sd s9, 200(a0)
    sd s10, 208(a0)
    sd s11, 216(a0)
    sd sp, 256(a0)
    sd ra, 264(a0)
    sd a1, 272(a0)
    j spellx_return_to_kernel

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
