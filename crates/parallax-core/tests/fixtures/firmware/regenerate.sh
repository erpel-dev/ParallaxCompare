#!/bin/sh
# Two builds of a small Cortex-M program, with the files a build leaves: the image
# (HEX, S-record), the ELF file and the linker map. In v2 two calibration values, a
# start value and Can_MainFunction change and Can_BusOff is new, so code after it moves.
# Needs gcc-arm-none-eabi.
set -e
cd "$(dirname "$0")"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
for v in v1 v2; do
    mkdir -p "$v" "$tmp/$v"
    [ $v = v2 ] && define=-DV2 || define=
    for f in startup can engine main; do
        arm-none-eabi-gcc -c -mcpu=cortex-m4 -mthumb -Os -ffreestanding -ffunction-sections -fdata-sections \
            $define -Isrc "src/$f.c" -o "$tmp/$v/$f.o"
    done
    (cd "$tmp/$v" && arm-none-eabi-gcc -mcpu=cortex-m4 -mthumb -nostdlib -T "$OLDPWD/src/ecu.ld" \
        startup.o can.o engine.o main.o -Wl,-Map=ecu.map -o ecu.elf -lgcc)
    arm-none-eabi-objcopy -O ihex "$tmp/$v/ecu.elf" "$v/ecu.hex"
    arm-none-eabi-objcopy -O srec "$tmp/$v/ecu.elf" "$v/ecu.s19"
    cp "$tmp/$v/ecu.elf" "$tmp/$v/ecu.map" "$v/"
    # The addresses of the calibration objects from the ELF file, as an A2L updater does.
    cp src/ecu.a2l "$v/ecu.a2l"
    arm-none-eabi-nm "$v/ecu.elf" | while read -r address _ name; do
        sed -i "s/@$name@/0x$address/" "$v/ecu.a2l"
    done
done
