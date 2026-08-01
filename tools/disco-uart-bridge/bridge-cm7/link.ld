/* STM32H745 Cortex-M7: flash bank 1. Stack lives in DTCM. */
ENTRY(reset)

MEMORY
{
    FLASH (rx) : ORIGIN = 0x08000000, LENGTH = 1024K
}

SECTIONS
{
    .vector_table ORIGIN(FLASH) : {
        KEEP(*(.vector_table))
    } > FLASH

    .text : { *(.text .text.*) } > FLASH
    .rodata : { *(.rodata .rodata.*) } > FLASH

    /DISCARD/ : { *(.ARM.exidx* .comment .note*) }
}

/* This firmware is statics-free by design (no .data/.bss init in reset);
 * fail the link if that ever changes. */
ASSERT(SIZEOF(.data) == 0, "bridge-cm7 must not contain .data")
ASSERT(SIZEOF(.bss) == 0, "bridge-cm7 must not contain .bss")
