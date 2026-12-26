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

// TPIDR_EL1 holds the per-CPU pointer. Of the record behind it, this code uses the
// exception stack top at offset 0 and two places for registers at 16 and 24.
.macro save_simd
    stp q0, q1, [sp, #272]
    stp q2, q3, [sp, #304]
    stp q4, q5, [sp, #336]
    stp q6, q7, [sp, #368]
    stp q8, q9, [sp, #400]
    stp q10, q11, [sp, #432]
    stp q12, q13, [sp, #464]
    stp q14, q15, [sp, #496]
    stp q16, q17, [sp, #528]
    stp q18, q19, [sp, #560]
    stp q20, q21, [sp, #592]
    stp q22, q23, [sp, #624]
    stp q24, q25, [sp, #656]
    stp q26, q27, [sp, #688]
    stp q28, q29, [sp, #720]
    stp q30, q31, [sp, #752]
    mrs x1, fpcr
    mrs x2, fpsr
    str x1, [sp, #784]
    str x2, [sp, #792]
    mrs x1, tpidr_el0
    str x1, [sp, #800]
.endm

.macro save_kernel_frame kind
    msr daifset, #0xf
    msr sp_el0, x0
    mrs x0, tpidr_el1
    str x1, [x0, #16]
    mov x1, sp
    str x1, [x0, #24]
    // A fault on the exception stack goes on below the frames there, because the report
    // needs them, unless less than 16 KiB of the stack are left.
    ldr x0, [x0, #0]
    sub x1, x0, x1
    cmp x1, #12, lsl #12
    b.lo 1f
    mov sp, x0
1:
    mrs x0, tpidr_el1
    ldr x1, [x0, #16]
    sub sp, sp, #816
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
    ldr x1, [x1, #24]
    str x1, [sp, #248]
    mrs x1, elr_el1
    str x1, [sp, #256]
    mrs x1, spsr_el1
    str x1, [sp, #264]
    save_simd
    // The backtrace finds the saved registers here.
    mov x29, sp
    mov x0, sp
    mov x1, #\kind
    bl spellx_exception_entry
    b spellx_restore_frame
.endm

.macro save_lower_frame kind
    msr daifset, #0xf
    sub sp, sp, #816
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
    save_simd
    // The backtrace finds the saved registers here.
    mov x29, sp
    mov x0, sp
    mov x1, #\kind
    bl spellx_exception_entry
    b spellx_restore_frame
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

// Loads every register from the frame at sp and returns from the exception.
.global spellx_restore_frame
spellx_restore_frame:
    ldp q0, q1, [sp, #272]
    ldp q2, q3, [sp, #304]
    ldp q4, q5, [sp, #336]
    ldp q6, q7, [sp, #368]
    ldp q8, q9, [sp, #400]
    ldp q10, q11, [sp, #432]
    ldp q12, q13, [sp, #464]
    ldp q14, q15, [sp, #496]
    ldp q16, q17, [sp, #528]
    ldp q18, q19, [sp, #560]
    ldp q20, q21, [sp, #592]
    ldp q22, q23, [sp, #624]
    ldp q24, q25, [sp, #656]
    ldp q26, q27, [sp, #688]
    ldp q28, q29, [sp, #720]
    ldp q30, q31, [sp, #752]
    ldr x1, [sp, #784]
    ldr x2, [sp, #792]
    msr fpcr, x1
    msr fpsr, x2
    ldr x1, [sp, #800]
    msr tpidr_el0, x1
    ldr x1, [sp, #264]
    msr spsr_el1, x1
    ldr x1, [sp, #256]
    msr elr_el1, x1
    ldr x2, [sp, #264]
    and x2, x2, #0xf
    cbz x2, restore_user_frame
    mov x0, sp
    ldr x1, [x0, #248]
    mov sp, x1
    ldp x2, x3, [x0, #16]
    ldp x4, x5, [x0, #32]
    ldp x6, x7, [x0, #48]
    ldp x8, x9, [x0, #64]
    ldp x10, x11, [x0, #80]
    ldp x12, x13, [x0, #96]
    ldp x14, x15, [x0, #112]
    ldp x16, x17, [x0, #128]
    ldp x18, x19, [x0, #144]
    ldp x20, x21, [x0, #160]
    ldp x22, x23, [x0, #176]
    ldp x24, x25, [x0, #192]
    ldp x26, x27, [x0, #208]
    ldp x28, x29, [x0, #224]
    ldr x30, [x0, #240]
    ldr x1, [x0, #8]
    ldr x0, [x0, #0]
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
    add sp, sp, #816
    eret

.global spellx_install_vectors
spellx_install_vectors:
    adrp x0, spellx_vectors
    add x0, x0, :lo12:spellx_vectors
    msr vbar_el1, x0
    isb
    ret
