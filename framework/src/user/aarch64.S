// SPDX-License-Identifier: GPL-2.0-only

.section .text
.balign 4
.global spellx_enter_user

// x0 is the user page-table root, x1 is the TrapFrame in kernel memory.
// Saves the kernel callee-saved state, copies the frame onto the per-CPU
// exception stack, and returns to EL0. spellx_return_to_kernel restores this
// context.
spellx_enter_user:
    // An interrupt taken while the exception stack is being filled would
    // overwrite the user frame and the saved kernel context. ERET restores the
    // user interrupt state.
    msr daifset, #0xf
    stp x19, x20, [sp, #-160]!
    stp x21, x22, [sp, #16]
    stp x23, x24, [sp, #32]
    stp x25, x26, [sp, #48]
    stp x27, x28, [sp, #64]
    stp x29, x30, [sp, #80]
    stp d8, d9, [sp, #96]
    stp d10, d11, [sp, #112]
    stp d12, d13, [sp, #128]
    stp d14, d15, [sp, #144]
    mrs x2, tpidr_el1
    mov x3, sp
    str x3, [x2, #8]

    msr ttbr0_el1, x0
    dsb ish
    tlbi vmalle1
    dsb ish
    isb

    mrs x3, tpidr_el1
    ldr x3, [x3, #0]
    sub sp, x3, #816
    mov x2, #0
1:
    add x6, x1, x2
    ldp x4, x5, [x6]
    add x7, sp, x2
    stp x4, x5, [x7]
    add x2, x2, #16
    cmp x2, #816
    b.lo 1b

    b spellx_restore_frame

.global spellx_return_to_kernel
spellx_return_to_kernel:
    mrs x0, tpidr_el1
    ldr x1, [x0, #8]
    mov sp, x1
    ldp x19, x20, [sp, #0]
    ldp x21, x22, [sp, #16]
    ldp x23, x24, [sp, #32]
    ldp x25, x26, [sp, #48]
    ldp x27, x28, [sp, #64]
    ldp x29, x30, [sp, #80]
    ldp d8, d9, [sp, #96]
    ldp d10, d11, [sp, #112]
    ldp d12, d13, [sp, #128]
    ldp d14, d15, [sp, #144]
    add sp, sp, #160
    mov x0, xzr
    ret
