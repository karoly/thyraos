/* nRF5340 application core: 1 MiB flash at zero, 512 KiB RAM. */
ENTRY(reset)
EXTERN(_reset_vector)
EXTERN(_exception_vectors)
EXTERN(_irq_vectors)

MEMORY
{
    FLASH (rx) : ORIGIN = 0x00000000, LENGTH = 1024K
    RAM (rwx)  : ORIGIN = 0x20000000, LENGTH = 512K
}

__stack_top = ORIGIN(RAM) + LENGTH(RAM);

SECTIONS
{
    .vector_table ORIGIN(FLASH) : {
        LONG(__stack_top);
        KEEP(*(.vector_table.reset));
        KEEP(*(.vector_table.exceptions));
        KEEP(*(.vector_table.interrupts));
    } > FLASH

    .text : { *(.text .text.*) } > FLASH
    .rodata : { *(.rodata .rodata.*) } > FLASH

    /* Shell command registry (kernel feature `shell`). */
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
