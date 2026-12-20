// SPDX-License-Identifier: GPL-2.0-only

.section .text
.balign 2048
.global spellx_vectors

.macro vector_entry target
    .balign 128
    b \target
.endm

spellx_vectors:
    vector_entry entry_sync
    vector_entry entry_irq
    vector_entry entry_error
    vector_entry entry_error

    vector_entry entry_sync
    vector_entry entry_irq
    vector_entry entry_error
    vector_entry entry_error

    vector_entry entry_sync
    vector_entry entry_irq
    vector_entry entry_error
    vector_entry entry_error

    vector_entry entry_sync
    vector_entry entry_irq
    vector_entry entry_error
    vector_entry entry_error

.macro save_frame kind
    msr sp_el0, x0
    mov x0, sp
    msr tpidr_el1, x0
    adrp x0, __exception_stack_top
    add x0, x0, :lo12:__exception_stack_top
    mov sp, x0
    sub sp, sp, #272
    stp x1, x2, [sp, #8]
    stp x3, x4, [sp, #24]
    stp x5, x6, [sp, #40]
    stp x7, x8, [sp, #56]
    stp x9, x10, [sp, #72]
    stp x11, x12, [sp, #88]
    stp x13, x14, [sp, #104]
    stp x15, x16, [sp, #120]
    stp x17, x18, [sp, #136]
    stp x19, x20, [sp, #152]
    stp x21, x22, [sp, #168]
    stp x23, x24, [sp, #184]
    stp x25, x26, [sp, #200]
    stp x27, x28, [sp, #216]
    stp x29, x30, [sp, #232]
    mrs x1, sp_el0
    str x1, [sp, #0]
    mrs x1, tpidr_el1
    str x1, [sp, #248]
    mrs x1, elr_el1
    str x1, [sp, #256]
    mrs x1, spsr_el1
    str x1, [sp, #264]
    mov x0, sp
    mov x1, #\kind
    bl spellx_exception_entry
    b restore_frame
.endm

entry_sync:
    save_frame 0
entry_irq:
    save_frame 1
entry_error:
    save_frame 2

restore_frame:
    ldr x1, [sp, #256]
    msr elr_el1, x1
    ldr x1, [sp, #264]
    msr spsr_el1, x1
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
    ldr x1, [sp, #8]
    ldr x0, [sp, #248]
    mov sp, x0
    adrp x0, __exception_stack_top
    add x0, x0, :lo12:__exception_stack_top
    sub x0, x0, #272
    ldr x0, [x0]
    eret

.global spellx_install_vectors
spellx_install_vectors:
    adrp x0, spellx_vectors
    add x0, x0, :lo12:spellx_vectors
    msr vbar_el1, x0
    isb
    ret
