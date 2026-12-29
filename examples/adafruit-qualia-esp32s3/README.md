# Adafruit Qualia ESP32-S3 RGB-666 (5800)

[Adafruit](https://www.adafruit.com/product/5800) specifies 16 MiB flash and
8 MiB octal PSRAM. Both capacities are set explicitly for S3 fast boot.
[Pinouts](https://learn.adafruit.com/adafruit-qualia-esp32-s3-for-rgb666-displays/pinouts)
and the [Eagle schematic](https://github.com/adafruit/Adafruit-Qualia-S3-RGB666-PCB/blob/main/Adafruit%20Qualia%20S3%20RGB666.sch)
show BOOT grounding U3 GPIO0 (BOOT0_B4) and CS on GPIO15 (JP1 pin 5).
With no panel attached, firmware reads the switch after startup, drives CS
low on press and high on release, then writes R to UART0.

Run from the Core root with CARGO_TARGET_DIR pointing to the shared target.

```sh
d=examples/adafruit-qualia-esp32s3
mkdir -p target/qualia
~/.platformio/packages/toolchain-xtensa-esp-elf/bin/xtensa-esp32s3-elf-gcc \
  -Os -ffreestanding -nostdlib -nostartfiles -mtext-section-literals \
  -Wl,--build-id=none,-T,examples/esp32-s3-devkitc-1-n16r8/firmware/link.ld \
  "$d/boot.c" -o target/qualia/boot.elf &&
"$CARGO_TARGET_DIR/release/labwired" test --script "$d/boot.yaml" --output-dir target/qualia/run
```

Expect two CS edges and R. For a negative control, move only the switch
to GPIO1 in a copy. Both assertions should fail with the same ELF.

```sh
sed 's/pin: 0/pin: 1/' configs/systems/adafruit-qualia-esp32s3.yaml > target/qualia/miswired.yaml
sed -i 's|../chips/|../../configs/chips/|' target/qualia/miswired.yaml
"$CARGO_TARGET_DIR/release/labwired" test --script "$d/boot.yaml" --system target/qualia/miswired.yaml --output-dir target/qualia/control
```

This tests digital GPIO with a freestanding IRAM ELF. It skips reset strapping,
flash boot and memory testing. No CS resistor model, RGB scanout, panel, touch,
backlight or PCA9554A (including UP/DN) is attached. No hardware validation.
