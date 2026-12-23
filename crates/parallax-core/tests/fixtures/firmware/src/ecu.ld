MEMORY
{
  FLASH (rx)  : ORIGIN = 0x08000000, LENGTH = 64K
  CALIB (r)   : ORIGIN = 0x08010000, LENGTH = 16K
  RAM (rwx)   : ORIGIN = 0x20000000, LENGTH = 16K
}
ENTRY(Reset_Handler)
SECTIONS
{
  .isr_vector : { KEEP(*(.isr_vector)) } > FLASH
  .text       : { *(.text .text.*) *(.rodata .rodata.*) . = ALIGN(4); } > FLASH
  .calib      : { KEEP(*(.calib .calib.*)) . = ALIGN(4); } > CALIB
  .data       : { __data_start = .; *(.data .data.*) . = ALIGN(4); __data_end = .; } > RAM AT > FLASH
  __data_load = LOADADDR(.data);
  .bss (NOLOAD) : { __bss_start = .; *(.bss .bss.* COMMON) . = ALIGN(4); __bss_end = .; } > RAM
  __stack = ORIGIN(RAM) + LENGTH(RAM);
}
