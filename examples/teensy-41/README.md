# Teensy 4.1 smoke checks

Run from the repository root with ARM GCC and the LabWired CLI on PATH.

```bash
mkdir -p target/teensy41
arm-none-eabi-gcc -nostdlib -mcpu=cortex-m7 -mthumb \
  -Wl,--build-id=none,-s,-N,-e,reset,-Ttext,0x60000000 \
  examples/teensy-41/serial1.S -o target/teensy41/serial1.elf
for test in uart-smoke io-smoke; do
  labwired test --script "examples/teensy-41/$test.yaml" \
    --output-dir "target/teensy41/$test" --no-uart-stdout
done
```

The [RT1062 system](system.yaml) captures Serial1 (LPUART6, pins 0/1).
The UART smoke expects `OK`. The I/O smoke uses the existing RT1062
board fixture and checks D13 on GPIO7 bit 3. Both images are for simulation
only. See [validation](VALIDATION.md) and [vendor references](REQUIRED_DOCS.md).
