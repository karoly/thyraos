/* A loadable app is linked at 0; the kernel's loader adds the real
 * base via the .tapp fixup table. Section order defines the blob. */
ENTRY(app_main)
SECTIONS {
    . = 0;
    .text : { *(.text*) }
    .rodata : { *(.rodata*) }
    .data : { *(.data*) }
    .bss : { *(.bss*) *(COMMON) }
    /DISCARD/ : { *(.ARM.exidx*) *(.ARM.extab*) *(.eh_frame*) *(.comment) }
}
