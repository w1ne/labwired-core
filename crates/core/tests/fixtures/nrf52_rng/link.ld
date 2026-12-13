/* SPDX-License-Identifier: MIT */
ENTRY(Reset)
MEMORY { FLASH (rx) : ORIGIN = 0, LENGTH = 1024K }
SECTIONS {
  .vectors : { LONG(0x20040000); LONG(Reset); } > FLASH
  .text : { *(.text*) *(.rodata*) } > FLASH
  /DISCARD/ : { *(.ARM.exidx*) *(.note*) }
}
