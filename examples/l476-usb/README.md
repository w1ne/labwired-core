# STM32L476 full-speed composite USB device

Build with Arm GNU GCC and a local STM32CubeL4 tree. Tested with
PlatformIO framework-stm32cubel4 1.18.2 and STM32L4 HAL 1.13.6. The build
uses ST's unmodified PCD, PCD extension and USB low-level drivers. The
application supplies its own descriptors and endpoint callbacks. No
vendor sources or binaries are included.

```sh
make -C examples/l476-usb CUBE="$HOME/.platformio/packages/framework-stm32cubel4"
cargo test --locked -p labwired-core --test stm32 l476_usb_composite -- --ignored --nocapture
```

The test uses the STM32L476 profile at 4 MHz and a scripted host. The
host assigns address 5, reads the 100-byte configuration through two EP0
packets, selects the configuration and requests a vendor-defined HID
report descriptor. It sets CDC ACM to 115200 8N1 with DTR and RTS,
sends five bytes and checks the echo and a four-byte HID interrupt IN
report. Firmware disconnects and reconnects. Both sessions must complete.
The firmware polls the HAL IRQ handler. A register test checks IRQ 67.

Use `host_steps` in the peripheral configuration for application traffic
after enumeration. Endpoints are numbered without a direction bit.
The `host` peripheral log records data, status and timeouts.

```yaml
host: true
host_steps:
  - out: 1
    data: "41 42 43 44 45"
  - in: 1
    max: 64
  - in: 3
    max: 4
```

This example uses FIFO device mode and shortened bus delays. No hardware
or OS USB access is required. It does not test USB/IP, host mode, USB
DMA, isochronous scheduling, physical timing or class certification.
