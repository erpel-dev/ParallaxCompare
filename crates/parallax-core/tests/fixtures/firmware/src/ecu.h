#include <stdint.h>
void Can_Init(void);
int Can_MainFunction(uint32_t id);
#ifdef V2
void Can_BusOff(void);
#endif
uint16_t Engine_Ignition(uint16_t rpm);
uint8_t Engine_Fuel(uint16_t rpm, uint16_t load);
void Engine_MainFunction(void);
