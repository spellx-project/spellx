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
    stp x19, x20, [sp, #-96]!
    stp x21, x22, [sp, #16]
    stp x23, x24, [sp, #32]
    stp x25, x26, [sp, #48]
    stp x27, x28, [sp, #64]
    stp x29, x30, [sp, #80]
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
    sub sp, x3, #272
    mov x2, #0
1:
    add x6, x1, x2
    ldp x4, x5, [x6]
    add x7, sp, x2
    stp x4, x5, [x7]
    add x2, x2, #16
    cmp x2, #272
    b.lo 1b

    ldr x2, [sp, #264]
    msr spsr_el1, x2
    ldr x2, [sp, #256]
    msr elr_el1, x2
    ldr x2, [sp, #248]
    msr sp_el0, x2
    ldp x2, x3, [sp, #16]
    ldp x4, x5, [sp, #32]
    ldp x6, x7, [sp, #48]
    ldp x8, x9, [sp, #64]
    ldp x10, x11, [sp, #80]
    ldp x12, x13, [sp, #96]
    ldp x14, x15, [sp, #112]
    ldp x16, x17, [sp, #128]
    ldp x18, x19, [sp, #144]
    ldp x20, x21, [sp, #160]
    ldp x22, x23, [sp, #176]
    ldp x24, x25, [sp, #192]
    ldp x26, x27, [sp, #208]
    ldp x28, x29, [sp, #224]
    ldr x30, [sp, #240]
    ldp x0, x1, [sp, #0]
    add sp, sp, #272
    eret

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
    add sp, sp, #96
    mov x0, xzr
    ret
