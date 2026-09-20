/* NUCLEO-L053R8 (STM32L053R8T6): 64 KiB flash, 8 KiB SRAM.
 *
 * The whole memory budget is smaller than one task stack on most of the
 * other boards here, so the assert at the bottom is not a formality. */
ENTRY(reset)
EXTERN(_reset_vector)
EXTERN(_exception_vectors)
EXTERN(_irq_vectors)

MEMORY
{
    FLASH (rx) : ORIGIN = 0x08000000, LENGTH = 64K
    RAM  (rwx) : ORIGIN = 0x20000000, LENGTH = 8K
}

/* The RAM this image was linked into, for the kernel to reserve as its
 * own: nothing may claim a span inside it. */
__ram_start = ORIGIN(RAM);
__stack_top = ORIGIN(RAM) + LENGTH(RAM);

SECTIONS
{
    .vector_table ORIGIN(FLASH) : {
        LONG(__stack_top);                    /* slot 0: initial SP */
        KEEP(*(.vector_table.reset));         /* slot 1: reset */
        KEEP(*(.vector_table.exceptions));    /* slots 2..=15 */
        KEEP(*(.vector_table.interrupts));    /* NVIC IRQs 0..=31 */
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
    } > FLASH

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

    /* Most-aligned first. A task's stack wants 256-byte alignment and
       the fault stacks want 8: in link order the big one lands after
       the small ones and the gap before it is real RAM, 240 bytes of
       the eight kilobytes here. Sorted, every object follows one at
       least as strictly aligned as itself, so there is nothing to pad
       and the layout no longer depends on which crate the linker
       happened to see first. */
    .bss (NOLOAD) : ALIGN(4) {
        __bss_start = .;
        *(SORT_BY_ALIGNMENT(.bss .bss.*))
        *(COMMON)
        . = ALIGN(4);
        __bss_end = .;
    } > RAM

    /DISCARD/ : { *(.ARM.exidx* .comment .note*) }
}

/* The boot/interrupt stack (MSP) grows down from the RAM top into
 * whatever follows .bss. One kilobyte, rather than the two the larger
 * boards insist on: this part has eight in total, the fault handler
 * runs on its own stack, and the exception frame here is eight words
 * with no floating-point state to stack. Keep a collision a build
 * error, not a boot mystery. */
ASSERT(__stack_top - __bss_end >= 0x400, "SRAM: less than 1 KiB left for the boot/interrupt stack")
