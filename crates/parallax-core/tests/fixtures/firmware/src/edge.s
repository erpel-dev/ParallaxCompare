@ Code at address 0, and a section without symbols.
.syntax unified
.text
.global entry
.thumb_func
.type entry, %function
entry:
    nop
    bx lr
.size entry, . - entry
.section .payload, "a"
.byte 1, 2, 3, 4
