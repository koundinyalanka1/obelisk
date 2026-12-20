OUTPUT_ARCH(mips)
ENTRY(reset)
SECTIONS {
    . = 0xbfc00000;
    .text : { *(.text.boot) *(.text .text.*) }
    .rodata : { *(.rodata .rodata.*) }
    /DISCARD/ : { *(.MIPS.abiflags .reginfo .pdr .comment .note.* .eh_frame .got) }
}
