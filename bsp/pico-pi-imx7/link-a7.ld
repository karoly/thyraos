/* Pico-Pi i.MX7D: U-Boot enters at 0x8080_0000 (DRAM starts at
 * 0x8000_0000; U-Boot itself lives up near 0x9FF6_0000). */
ENTRY(_start)

SECTIONS
{
    . = 0x80800000;
    /* The RAM this image was linked into, for the kernel to reserve
     * as its own: nothing may claim a span inside it. */
    __ram_start = .;

    .text : {
        KEEP(*(.text.boot))
        *(.text .text.*)
    }

    .rodata : ALIGN(8) { *(.rodata .rodata.*) }

    /* Shell command registry (thyra-cmd). */
    .thyra_commands : ALIGN(8) {
        __thyra_commands_start = .;
        KEEP(*(.thyra_commands));
        __thyra_commands_end = .;
    }

    /* #[task] registrations walked by spawn_registered(). */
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

    .data : ALIGN(8) { *(.data .data.*) }

    .bss (NOLOAD) : ALIGN(16) {
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(16);
        __bss_end = .;
    }

    /* Per-mode stacks: ARMv7-A takes exceptions in their own modes. */
    . = ALIGN(16);
    . += 0x1000;
    __und_stack_top = .;
    . += 0x1000;
    __fiq_stack_top = .;
    . += 0x1000;
    __abt_stack_top = .;
    . += 0x2000;
    __irq_stack_top = .;
    . += 0x10000;
    __stack_top = .;

    /DISCARD/ : { *(.comment .note .eh_frame* .ARM.exidx*) }
}

/* Everything above has to fit below the window the A7 copies the M4's
 * image into. Nothing derives one from the other, so without this the
 * image simply grows into it: .bss had already crossed the old
 * 0x80A0_0000 line, and the only symptom was that starting the M4 and
 * loading an app corrupted each other. M4_IMAGE_ADDR in board.dts. */
__m4_image_addr = 0x80C00000;
ASSERT(__stack_top <= __m4_image_addr,
    "A7 image, .bss and stacks run into the M4 image window: raise M4_IMAGE_ADDR in board.dts (and the M4's link.ld with it)")
