#include "ecu.h"
extern const char Engine_Version[];
volatile uint32_t output;
int main(void)
{
    Can_Init();
    for (;;) {
        if (Can_MainFunction(0x7DF) < 0) {
#ifdef V2
            Can_BusOff();
#endif
            output = (uint32_t)Engine_Version[0];
        }
        Engine_MainFunction();
        output = Engine_Ignition(3500) + Engine_Fuel(3500, 60);
    }
}
