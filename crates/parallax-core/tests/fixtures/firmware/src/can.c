#include "ecu.h"
typedef struct { uint32_t baudrate; uint8_t sjw, tseg1, tseg2, mode; uint16_t rxIds[8]; } Can_ConfigType;
__attribute__((section(".calib.Can_Config"))) const Can_ConfigType Can_Config = {
#ifdef V2
    500000u, 2, 13, 2, 1, { 0x100, 0x120, 0x18A, 0x1F0, 0x2A0, 0x321, 0x3C0, 0x7DF },
#else
    500000u, 1, 13, 2, 1, { 0x100, 0x120, 0x18A, 0x1F0, 0x2A0, 0x320, 0x3C0, 0x7DF },
#endif
};
volatile uint32_t Can_Registers[16];
static uint8_t state;
static void init(void)
{
    Can_Registers[0] = 8000000u / Can_Config.baudrate;
    Can_Registers[1] = Can_Config.sjw | (uint32_t)Can_Config.tseg1 << 8 | (uint32_t)Can_Config.tseg2 << 16;
    for (int i = 0; i < 8; i++) Can_Registers[2 + i] = Can_Config.rxIds[i];
}
__attribute__((noinline)) void Can_Init(void)
{
    init();
    state = 1;
}
__attribute__((noinline)) int Can_MainFunction(uint32_t id)
{
#ifdef V2
    if (state != 1) return -1;
#endif
    for (int i = 0; i < 8; i++)
        if (Can_Config.rxIds[i] == id) return i;
    return -1;
}
#ifdef V2
__attribute__((noinline)) void Can_BusOff(void)
{
    state = 0;
    Can_Registers[0] = 0;
}
#endif
