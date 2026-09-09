/* QEMU virt (aarch64): RAM starts at 0x4000_0000; load a bit above it. */
ENTRY(_start)

SECTIONS
{
    . = 0x40080000;
    /* The RAM this image was linked into, for the kernel to reserve
     * as its own: nothing may claim a span inside it. */
    __ram_start = .;

    .text : {
        KEEP(*(.text.boot))
        *(.text .text.*)
    }

    .rodata : ALIGN(8) {
        *(.rodata .rodata.*)
    }

    /* Shell command registry (thyra-cmd). */
    .thyra_commands : ALIGN(8) {
        __thyra_commands_start = .;
        KEEP(*(.thyra_commands));
        __thyra_commands_end = .;
    }

    /* #[task] registrations: spawn hooks walked by spawn_registered(). */
    .thyra_tasks : ALIGN(8) {
        __thyra_tasks_start = .;
        KEEP(*(.thyra_tasks));
        __thyra_tasks_end = .;
    }
    /* The default app (init): the one user-facing program the kernel
       starts after services. See docs/adr/0001. */
    .thyra_init : ALIGN(8) {
        __thyra_init_start = .;
        KEEP(*(.thyra_init));
        __thyra_init_end = .;
    }

    .data : ALIGN(8) {
        *(.data .data.*)
    }

    .bss (NOLOAD) : ALIGN(16) {
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(16);
        __bss_end = .;
    }

    /* Boot-core stack, 64 KiB, grows down from __stack_top. */
    . = ALIGN(16);
    . += 0x10000;
    __stack_top = .;

    /DISCARD/ : { *(.comment .note .eh_frame*) }
}
