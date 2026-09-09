/* i.MX7D Cortex-M4 image, resident in DDR: the A7 copies it to
 * M4_IMAGE_ADDR and hands the first two words (SP, PC) to the boot
 * location in OCRAM_S. VMA == LMA, so the startup .data copy is a
 * no-op by construction. */
ENTRY(reset)
EXTERN(_reset_vector)
EXTERN(_exception_vectors)
EXTERN(_irq_vectors)

MEMORY
{
    /* M4_IMAGE_ADDR / M4_IMAGE_MAX in board.dts. Keep in step. */
    DDR (rwx) : ORIGIN = 0x80C00000, LENGTH = 2M
}

/* The RAM this image was linked into, for the kernel to reserve as
 * its own: nothing may claim a span inside it. */
__ram_start = ORIGIN(DDR);
__stack_top = ORIGIN(DDR) + LENGTH(DDR);

SECTIONS
{
    .vector_table ORIGIN(DDR) : {
        LONG(__stack_top);
        KEEP(*(.vector_table.reset));
        KEEP(*(.vector_table.exceptions));
        KEEP(*(.vector_table.interrupts));
    } > DDR

    .text : { *(.text .text.*) } > DDR
    .rodata : { *(.rodata .rodata.*) } > DDR

    .thyra_commands : ALIGN(8) {
        __thyra_commands_start = .;
        KEEP(*(.thyra_commands));
        __thyra_commands_end = .;
    } > DDR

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
    } > DDR

    .data : ALIGN(4) {
        __data_start = .;
        *(.data .data.*)
        . = ALIGN(4);
        __data_end = .;
    } > DDR
    __data_load = LOADADDR(.data);

    .bss (NOLOAD) : ALIGN(4) {
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(4);
        __bss_end = .;
    }

    /DISCARD/ : { *(.ARM.exidx* .comment .note*) }
}
