/* LPC55S69 core 0: the flash up to the 32 KiB run-time store at 0x48000 (core 1's image follows at 0x50000) and
 * the first 140 KiB of SRAM; the rest is core 1's and SRAMX the shared area. */
ENTRY(reset)
EXTERN(_reset_vector)
EXTERN(_exception_vectors)
EXTERN(_irq_vectors)

MEMORY
{
    FLASH (rx) : ORIGIN = 0x00000000, LENGTH = 0x48000
    RAM (rwx)  : ORIGIN = 0x20000000, LENGTH = 0x23000
}

/* The RAM this image was linked into, for the kernel to reserve as
 * its own: nothing may claim a span inside it. */
__ram_start = ORIGIN(RAM);
__stack_top = ORIGIN(RAM) + LENGTH(RAM);

SECTIONS
{
    /* The boot ROM reads words 8, 9, 10 and 13 of this table as the
       image header and boots a plain image only if they are zero; the
       arch crate emits zeros there. */
    .vector_table ORIGIN(FLASH) : {
        LONG(__stack_top);
        KEEP(*(.vector_table.reset));
        KEEP(*(.vector_table.exceptions));
        KEEP(*(.vector_table.interrupts));
    } > FLASH

    .text : { *(.text .text.*) } > FLASH
    .rodata : { *(.rodata .rodata.*) } > FLASH

    /* Shell command registry (thyra-cmd). */
    .thyra_commands : ALIGN(8) {
        __thyra_commands_start = .;
        KEEP(*(.thyra_commands));
        __thyra_commands_end = .;
    } > FLASH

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
    } > FLASH

    .data : ALIGN(4) {
        __data_start = .;
        *(.data .data.*)
        . = ALIGN(4);
        __data_end = .;
    } > RAM AT> FLASH
    __data_load = LOADADDR(.data);

    .bss (NOLOAD) : ALIGN(4) {
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(4);
        __bss_end = .;
    } > RAM

    /DISCARD/ : { *(.ARM.exidx* .comment .note*) }
}
