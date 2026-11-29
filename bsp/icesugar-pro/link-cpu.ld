/* Muselab iCESugar Pro, ThyraOS SoC: the core resets into the SPI
 * flash at 0x2010_0000 (offset 1 MiB, above the bitstream). The boot
 * code runs there in place, from the 8 KiB SRAM's stack, long enough
 * to bring the SDRAM up; then boot.s copies everything else into the
 * SDRAM and the kernel runs from it. The flash is read-only and slow
 * (1x SPI), so nothing but the boot path stays in it. */
ENTRY(_start)

MEMORY
{
    FLASH (rx)  : ORIGIN = 0x20100000, LENGTH = 15M
    SRAM  (rwx) : ORIGIN = 0x10000000, LENGTH = 8K
    SDRAM (rwx) : ORIGIN = 0x40000000, LENGTH = 31M
}

SECTIONS
{
    /* Runs in place from flash: the reset entry and the board's early
     * hook, and the read-only data that hook uses. */
    .boot : {
        KEEP(*(.text.boot))
        KEEP(*(.text.early))
        *(.rodata.early)
        /* boot.s copies the RAM part as one block, so its layout in
         * flash must be its layout in RAM byte for byte: both bases
         * aligned well past any section's alignment (task stacks ask
         * for 256), or the padding differs and every pointer into
         * .rodata and .data lands short. */
        . = ALIGN(4096);
    } > FLASH

    __boot_stack_top = ORIGIN(SRAM) + LENGTH(SRAM);

    /* The RAM this image was linked into, for the kernel to reserve
     * as its own: nothing may claim a span inside it. */
    __ram_start = ORIGIN(SDRAM);

    .text : ALIGN(4) {
        __copy_vma = .;
        *(.text .text.*)
    } > SDRAM AT > FLASH
    __copy_lma = LOADADDR(.text);

    .rodata : ALIGN(8) {
        *(.rodata .rodata.*)
        *(.srodata .srodata.*)
    } > SDRAM AT > FLASH

    /* Shell command registry (thyra-cmd). */
    .thyra_commands : ALIGN(8) {
        __thyra_commands_start = .;
        KEEP(*(.thyra_commands));
        __thyra_commands_end = .;
    } > SDRAM AT > FLASH

    /* #[task] registrations walked by spawn_registered(). */
    .thyra_tasks : ALIGN(8) {
        __thyra_tasks_start = .;
        KEEP(*(.thyra_tasks));
        __thyra_tasks_end = .;
    } > SDRAM AT > FLASH

    /* The default app (init): the one user-facing program the kernel
       starts after services. See docs/adr/0001. */
    .thyra_init : ALIGN(8) {
        __thyra_init_start = .;
        KEEP(*(.thyra_init));
        __thyra_init_end = .;
    } > SDRAM AT > FLASH

    .data : ALIGN(8) {
        *(.data .data.*)
        *(.sdata .sdata.*)
        . = ALIGN(4);
        __copy_vma_end = .;
    } > SDRAM AT > FLASH

    .bss (NOLOAD) : ALIGN(16) {
        __bss_start = .;
        *(.bss .bss.*)
        *(.sbss .sbss.*)
        *(COMMON)
        . = ALIGN(16);
        __bss_end = .;
    } > SDRAM

    /* Kernel stack, 64 KiB. */
    .stack (NOLOAD) : ALIGN(16) {
        . += 0x10000;
        __stack_top = .;
    } > SDRAM

    /DISCARD/ : { *(.comment .note .eh_frame*) }
}

/* The copy in boot.s is one block: a section whose place in flash and
 * place in RAM sit at different distances from the block's start would
 * be copied to the wrong address. Refuse to link such an image. */
ASSERT(LOADADDR(.data) - __copy_lma == ADDR(.data) - __copy_vma,
       "link-cpu.ld: flash and RAM layouts of the copied image differ")
ASSERT(LOADADDR(.rodata) - __copy_lma == ADDR(.rodata) - __copy_vma,
       "link-cpu.ld: flash and RAM layouts of the copied image differ")
