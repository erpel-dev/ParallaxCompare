@ A static variable, in two files of the same name.
.syntax unified
.file "driver.c"
.section .rodata, "a"
.type state, %object
state:
    .byte VALUE
.size state, . - state
