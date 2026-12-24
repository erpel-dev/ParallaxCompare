#include "ecu.h"
__attribute__((section(".calib.KL_IgnitionAdvance"))) const uint16_t KL_IgnitionAdvance[8] = {
#ifdef V2
    80, 95, 120, 164, 180, 210, 240, 255,
#else
    80, 95, 120, 150, 180, 210, 240, 255,
#endif
};
__attribute__((section(".calib.K_IdleSpeed"))) const uint16_t K_IdleSpeed = 750;
__attribute__((section(".calib.KF_FuelMap"))) const uint8_t KF_FuelMap[4][8] = {
    { 10, 12, 14, 16, 18, 20, 22, 24 },
    { 12, 14, 17, 20, 23, 26, 29, 32 },
    { 14, 17, 21, 25, 29, 33, 37, 41 },
    { 16, 20, 25, 30, 35, 40, 45, 50 },
};
#ifdef V2
uint16_t Engine_TargetSpeed = 820;
#else
uint16_t Engine_TargetSpeed = 750;
#endif
const char Engine_Version[] = "ENGINE 4.2.0";
static uint16_t speed;
static uint32_t limit(uint32_t v, uint32_t max) { return v > max ? max : v; }
__attribute__((noinline)) uint16_t Engine_Ignition(uint16_t rpm)
{
    uint32_t i = limit(rpm / 1000u, 7);
    return KL_IgnitionAdvance[i];
}
__attribute__((noinline)) uint8_t Engine_Fuel(uint16_t rpm, uint16_t load)
{
    return KF_FuelMap[limit(load / 25u, 3)][limit(rpm / 1000u, 7)];
}
__attribute__((noinline)) void Engine_MainFunction(void)
{
    speed = speed < Engine_TargetSpeed ? speed + 1 : speed;
    if (speed < K_IdleSpeed) speed = K_IdleSpeed;
}
