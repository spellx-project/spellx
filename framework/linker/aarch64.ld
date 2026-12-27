/* SPDX-License-Identifier: GPL-2.0-only */

KERNEL_PHYS_BASE = 0x40000000;
KERNEL_VIRT_OFFSET = 0xffff800000000000;
KERNEL_VIRT_BASE = KERNEL_PHYS_BASE + KERNEL_VIRT_OFFSET;

_start_physical = KERNEL_PHYS_BASE;
ENTRY(_start_physical)

SECTIONS
{
    . = KERNEL_VIRT_BASE;

    .boot.text : AT(KERNEL_PHYS_BASE + (. - KERNEL_VIRT_BASE)) {
        __boot_text_start = .;
        KEEP(*(.text.boot))
        KEEP(*(.text.smp))
        __boot_text_end = .;
    }

    . = ALIGN(4096);
    .boot.stack (NOLOAD) : AT(KERNEL_PHYS_BASE + (. - KERNEL_VIRT_BASE)) {
        __boot_stack_start = .;
        . += 0x4000;
        __boot_stack_top = .;
    }

    . = ALIGN(4096);
    .text : AT(KERNEL_PHYS_BASE + (. - KERNEL_VIRT_BASE)) {
        __text_start = .;
        *(.text .text.*)
        __text_end = .;
    }

    . = ALIGN(4096);
    .rodata : AT(KERNEL_PHYS_BASE + (. - KERNEL_VIRT_BASE)) {
        __rodata_start = .;
        *(.rodata .rodata.*)
        /* scripts/kernel-linker.sh adds this file. */
        __symbols_start = .;
        KEEP(*.symbols(.data))
        __symbols_end = .;
        __rodata_end = .;
    }

    . = ALIGN(4096);
    .got : AT(KERNEL_PHYS_BASE + (. - KERNEL_VIRT_BASE)) {
        __got_start = .;
        *(.got .got.*)
        __got_end = .;
    }

    /* What only changes while the kernel starts. Read-only from then on. */
    . = ALIGN(4096);
    .sealed : AT(KERNEL_PHYS_BASE + (. - KERNEL_VIRT_BASE)) {
        __sealed_start = .;
        *(.sealed)
        . = ALIGN(4096);
        __sealed_end = .;
    }

    . = ALIGN(4096);
    .data : AT(KERNEL_PHYS_BASE + (. - KERNEL_VIRT_BASE)) {
        __data_start = .;
        *(.data .data.*)
        __data_end = .;
    }

    . = ALIGN(4096);
    .bss (NOLOAD) : AT(KERNEL_PHYS_BASE + (. - KERNEL_VIRT_BASE)) {
        __bss_start = .;
        KEEP(*(.bss.boot))
        . = ALIGN(4096);
        __boot_tables_end = .;
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(16);
        __bss_end = .;
    }

    . = ALIGN(4096);
    .stack_guard (NOLOAD) : AT(KERNEL_PHYS_BASE + (. - KERNEL_VIRT_BASE)) {
        __stack_guard_start = .;
        . += 4096;
        __stack_guard_end = .;
    }

    . = ALIGN(4096);
    .stack (NOLOAD) : AT(KERNEL_PHYS_BASE + (. - KERNEL_VIRT_BASE)) {
        __stack_start = .;
        . += 0x10000;
        __stack_top = .;
    }

    . = ALIGN(4096);
    .exception_guard (NOLOAD) : AT(KERNEL_PHYS_BASE + (. - KERNEL_VIRT_BASE)) {
        __exception_guard_start = .;
        . += 4096;
        __exception_guard_end = .;
    }

    . = ALIGN(4096);
    .exception_stack (NOLOAD) : AT(KERNEL_PHYS_BASE + (. - KERNEL_VIRT_BASE)) {
        __exception_stack_start = .;
        . += 0x10000;
        __exception_stack_top = .;
    }

    __kernel_start = KERNEL_VIRT_BASE;
    __kernel_end = .;
    __kernel_image_size = __kernel_end - __kernel_start;
    __kernel_phys_start = KERNEL_PHYS_BASE;
    __kernel_virt_offset = KERNEL_VIRT_OFFSET;
    ASSERT(__kernel_image_size <= 0x02000000, "kernel image exceeds early page table coverage")

    /DISCARD/ : {
        *(.comment)
        *(.eh_frame*)
        *(.note*)
        *(.llvm_addrsig)
    }
}
