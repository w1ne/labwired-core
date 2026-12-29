ENTRY(reset)
SECTIONS {
    . = 0;
    .text : { KEEP(*(.vectors)) *(.text*) *(.rodata*) }
    .bss 0x20002000 (NOLOAD) : { *(.bss*) }
}
