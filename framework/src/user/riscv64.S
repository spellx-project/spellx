// SPDX-License-Identifier: GPL-2.0-only

.section .text
.balign 4
.global spellx_enter_user

// a0 is the user page-table root, a1 is the TrapFrame in kernel memory.
// Saves the kernel callee-saved state, copies the frame onto the per-CPU
// exception stack, and returns to U-mode. spellx_return_to_kernel restores
// this context. tp remains the kernel per-CPU pointer.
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
    csrw sscratch, t0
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
    ld t0, 264(sp)
    csrw sepc, t0
    ld t0, 272(sp)
    csrw sstatus, t0
    ld t0, 280(sp)
    fscsr t0
    fld f0, 288(sp)
    fld f1, 296(sp)
    fld f2, 304(sp)
    fld f3, 312(sp)
    fld f4, 320(sp)
    fld f5, 328(sp)
    fld f6, 336(sp)
    fld f7, 344(sp)
    fld f8, 352(sp)
    fld f9, 360(sp)
    fld f10, 368(sp)
    fld f11, 376(sp)
    fld f12, 384(sp)
    fld f13, 392(sp)
    fld f14, 400(sp)
    fld f15, 408(sp)
    fld f16, 416(sp)
    fld f17, 424(sp)
    fld f18, 432(sp)
    fld f19, 440(sp)
    fld f20, 448(sp)
    fld f21, 456(sp)
    fld f22, 464(sp)
    fld f23, 472(sp)
    fld f24, 480(sp)
    fld f25, 488(sp)
    fld f26, 496(sp)
    fld f27, 504(sp)
    fld f28, 512(sp)
    fld f29, 520(sp)
    fld f30, 528(sp)
    fld f31, 536(sp)
    ld ra, 8(sp)
    ld gp, 24(sp)
    ld t1, 48(sp)
    ld t2, 56(sp)
    ld s0, 64(sp)
    ld s1, 72(sp)
    ld a0, 80(sp)
    ld a1, 88(sp)
    ld a2, 96(sp)
    ld a3, 104(sp)
    ld a4, 112(sp)
    ld a5, 120(sp)
    ld a6, 128(sp)
    ld a7, 136(sp)
    ld s2, 144(sp)
    ld s3, 152(sp)
    ld s4, 160(sp)
    ld s5, 168(sp)
    ld s6, 176(sp)
    ld s7, 184(sp)
    ld s8, 192(sp)
    ld s9, 200(sp)
    ld s10, 208(sp)
    ld s11, 216(sp)
    ld t3, 224(sp)
    ld t4, 232(sp)
    ld t5, 240(sp)
    ld t6, 248(sp)
    ld t0, 256(sp)
    csrw sscratch, t0
    ld t0, 0(tp)
    mv sp, t0
    csrrw sp, sscratch, sp
    ld t0, 0(tp)
    addi t0, t0, -544
    ld t0, 40(t0)
    sret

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
