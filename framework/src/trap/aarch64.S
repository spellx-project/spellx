// SPDX-License-Identifier: GPL-2.0-only

.section .text
.balign 2048
.global spellx_vectors

.macro vector_entry target
    .balign 128
    b \target
.endm

spellx_vectors:
    vector_entry kernel_entry_sync
    vector_entry kernel_entry_irq
    vector_entry kernel_entry_error
    vector_entry kernel_entry_error

    vector_entry kernel_entry_sync
    vector_entry kernel_entry_irq
    vector_entry kernel_entry_error
    vector_entry kernel_entry_error

    vector_entry lower_entry_sync
    vector_entry lower_entry_irq
    vector_entry lower_entry_error
    vector_entry lower_entry_error

    vector_entry lower_entry_error
    vector_entry lower_entry_error
    vector_entry lower_entry_error
    vector_entry lower_entry_error

.macro save_kernel_frame kind
    msr daifset, #0xf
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

.macro save_lower_frame kind
    msr daifset, #0xf
    sub sp, sp, #272
    stp x0, x1, [sp, #0]
    stp x2, x3, [sp, #16]
    stp x4, x5, [sp, #32]
    stp x6, x7, [sp, #48]
    stp x8, x9, [sp, #64]
    stp x10, x11, [sp, #80]
    stp x12, x13, [sp, #96]
    stp x14, x15, [sp, #112]
    stp x16, x17, [sp, #128]
    stp x18, x19, [sp, #144]
    stp x20, x21, [sp, #160]
    stp x22, x23, [sp, #176]
    stp x24, x25, [sp, #192]
    stp x26, x27, [sp, #208]
    stp x28, x29, [sp, #224]
    str x30, [sp, #240]
    mrs x0, sp_el0
    str x0, [sp, #248]
    mrs x0, elr_el1
    str x0, [sp, #256]
    mrs x0, spsr_el1
    str x0, [sp, #264]
    mov x0, sp
    mov x1, #\kind
    bl spellx_exception_entry
    b restore_frame
.endm

kernel_entry_sync:
    save_kernel_frame 0
kernel_entry_irq:
    save_kernel_frame 1
kernel_entry_error:
    save_kernel_frame 2

lower_entry_sync:
    save_lower_frame 3
lower_entry_irq:
    save_lower_frame 4
lower_entry_error:
    save_lower_frame 5

restore_frame:
    ldr x1, [sp, #256]
    msr elr_el1, x1
    ldr x1, [sp, #264]
    msr spsr_el1, x1
    ldr x2, [sp, #264]
    and x2, x2, #0xf
    cbz x2, restore_user_frame
    mov x2, sp
    msr tpidr_el1, x2
    ldr x2, [sp, #248]
    mov sp, x2
    mrs x2, tpidr_el1
    ldr x0, [x2, #0]
    ldr x1, [x2, #8]
    ldr x3, [x2, #24]
    ldr x4, [x2, #32]
    ldr x5, [x2, #40]
    ldr x6, [x2, #48]
    ldr x7, [x2, #56]
    ldr x8, [x2, #64]
    ldr x9, [x2, #72]
    ldr x10, [x2, #80]
    ldr x11, [x2, #88]
    ldr x12, [x2, #96]
    ldr x13, [x2, #104]
    ldr x14, [x2, #112]
    ldr x15, [x2, #120]
    ldr x16, [x2, #128]
    ldr x17, [x2, #136]
    ldr x18, [x2, #144]
    ldr x19, [x2, #152]
    ldr x20, [x2, #160]
    ldr x21, [x2, #168]
    ldr x22, [x2, #176]
    ldr x23, [x2, #184]
    ldr x24, [x2, #192]
    ldr x25, [x2, #200]
    ldr x26, [x2, #208]
    ldr x27, [x2, #216]
    ldr x28, [x2, #224]
    ldr x29, [x2, #232]
    ldr x30, [x2, #240]
    ldr x2, [x2, #16]
    eret

restore_user_frame:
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

.global spellx_install_vectors
spellx_install_vectors:
    adrp x0, spellx_vectors
    add x0, x0, :lo12:spellx_vectors
    msr vbar_el1, x0
    isb
    ret
