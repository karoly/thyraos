/* STM32H745 Cortex-M4: flash bank 2. */
ENTRY(reset)

MEMORY
{
    FLASH (rx) : ORIGIN = 0x08100000, LENGTH = 1024K
}

SECTIONS
{
    .vector_table ORIGIN(FLASH) : {
        KEEP(*(.vector_table))
    } > FLASH

    .text : { *(.text .text.*) } > FLASH

    /DISCARD/ : { *(.ARM.exidx* .comment .note*) }
}
