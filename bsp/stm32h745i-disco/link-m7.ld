/* STM32H745I-DISCO, Cortex-M7 side: flash bank 1, DTCM for data + stack. */
ENTRY(reset)
EXTERN(_reset_vector)
EXTERN(_exception_vectors)
EXTERN(_irq_vectors)

MEMORY
{
    FLASH (rx) : ORIGIN = 0x08000000, LENGTH = 1024K
    DTCM (rwx) : ORIGIN = 0x20000000, LENGTH = 128K
    /* A window of the 512 KiB AXI SRAM, for statics too big for the
     * 128 KiB of DTCM everything else lives in -- a task stack that
     * draws on the panel is 24 KiB on its own.
     *
     * Placed by hand around what the tree already carves out of AXI:
     * dmatest's transient scratch has the first 128 KiB, GUI_SRAM the
     * 64 KiB at 0x24020000, ETH_SRAM the 64 KiB at 0x24070000. This
     * takes the 64 KiB above GUI_SRAM and leaves 192 KiB spare. */
    AXI (rwx) : ORIGIN = 0x24030000, LENGTH = 64K
}

/* The RAM this image was linked into, for the kernel to reserve as
 * its own: nothing may claim a span inside it. */
__ram_start = ORIGIN(DTCM);
__stack_top = ORIGIN(DTCM) + LENGTH(DTCM);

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
    } > DTCM AT> FLASH
    __data_load = LOADADDR(.data);

    .bss (NOLOAD) : ALIGN(4) {
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(4);
        __bss_end = .;
    } > DTCM

    /* Zeroed by the image rather than by the reset handler, which
     * knows only about the one contiguous DTCM .bss. */
    .axi_bss (NOLOAD) : ALIGN(8) {
        __axi_bss_start = .;
        *(.axi_bss .axi_bss.*)
        . = ALIGN(4);
        __axi_bss_end = .;
    } > AXI

    /DISCARD/ : { *(.ARM.exidx* .comment .note*) }
}

/* The boot/interrupt stack (MSP) grows down from the DTCM top into
 * whatever follows .bss. Statics creeping up silently ate it once:
 * 512 bytes of headroom let exception frames smash the last .bss
 * object (swtimer's state) and the board fault-looped at the first
 * tick. Keep the collision a build error, not a boot mystery. */
ASSERT(__stack_top - __bss_end >= 0x800, "DTCM: less than 2 KiB left for the boot/interrupt stack")
