#include <stdint.h>
extern uint32_t __stack, __data_start, __data_end, __data_load, __bss_start, __bss_end;
extern int main(void);
void Reset_Handler(void)
{
    uint32_t *from = &__data_load;
    for (uint32_t *to = &__data_start; to < &__data_end;) *to++ = *from++;
    for (uint32_t *to = &__bss_start; to < &__bss_end;) *to++ = 0;
    main();
    for (;;) {}
}
void Default_Handler(void) { for (;;) {} }
void NMI_Handler(void) __attribute__((weak, alias("Default_Handler")));
void HardFault_Handler(void) __attribute__((weak, alias("Default_Handler")));
__attribute__((section(".isr_vector"), used)) const void *const VectorTable[] = {
    &__stack, (void *)Reset_Handler, (void *)NMI_Handler, (void *)HardFault_Handler,
};
