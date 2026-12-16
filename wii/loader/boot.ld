OUTPUT_ARCH(powerpc:common)
ENTRY(_start)
/* PPCEarlyInit uses the same low-memory exception buffer as libogc_common.ld. */
PROVIDE_HIDDEN(__ppc_excpt_buf = 0x800000d0);

SECTIONS {
    .start 0x80004000 : {
        KEEP(*(.start))
        *(.text.PPCEarlyInit .text.PPCEarlyInitImpl)
        . = ALIGN(32);
    }
    __source = LOADADDR(.start) + SIZEOF(.start);
    .decoder 0x91c00000 : AT(__source) {
        __decoder = .;
        KEEP(*(.text.launch))
        *(.text .text.*)
        *(.rodata .rodata.* .sdata2 .sdata2.*)
        *(.data .data.* .sdata .sdata.* .got .got2)
        . = ALIGN(32);
        __payload = .;
        KEEP(*(.payload))
        __payload_end = .;
        . = ALIGN(32);
    }
    .bss (NOLOAD) : { *(.bss* .sbss* COMMON) }
    __size = SIZEOF(.decoder);
    __code_size = __payload - __decoder;
    __payload_size = __payload_end - __payload;
    ASSERT(SIZEOF(.bss) == 0, "Decoder must not require zero-initialized storage")
    ASSERT(__source + __size <= 0x8132fbe0, "Packed DOL exceeds the loader range")
    ASSERT(__decoder + __size <= 0x93200000, "Decoder overlaps the startup stack")
    /DISCARD/ : { *(.eh_frame* .comment* .note* .gnu.attributes) }
}
