OUTPUT_ARCH(mips)
ENTRY(_start)
PHDRS { ram PT_LOAD FLAGS(7); }
SECTIONS {
    . = 0x100000;
    .text : { *(.text .text.*) } :ram
    .rodata : { *(.rodata .rodata.*) }
    .data : { *(.data .data.* .sdata .sdata.*) }
    .bss (NOLOAD) : { *(.bss .bss.* .sbss .sbss.* COMMON) }
    /DISCARD/ : { *(.MIPS.abiflags .reginfo .pdr .comment .note.*) }
}
