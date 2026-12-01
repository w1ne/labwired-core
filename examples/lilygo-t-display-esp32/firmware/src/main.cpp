// LilyGO T-Display (ESP32, 4 MB [Q224]) ST7789V smoke.
// setup() is an ordinary SPI display write. labwired_entry() is a fast-boot
// harness that uses the same VSPI/display path without claiming Arduino
// startup, USB-serial, buttons, or the battery-ADC circuit are modeled.
#include <Arduino.h>

namespace {
constexpr uintptr_t kGpioBase = 0x3FF44000;
constexpr uintptr_t kIoMuxBase = 0x3FF49000;
constexpr uintptr_t kSpi3Base = 0x3FF65000;  // VSPI
constexpr uintptr_t kUart0Fifo = 0x3FF40000;
constexpr uintptr_t kUart0Status = 0x3FF4001C;

// Vendor pin table (Xinyuan-LilyGO/TTGO-T-Display README, "Name V18").
constexpr unsigned kSck = 18;
constexpr unsigned kMosi = 19;
constexpr unsigned kCs = 5;
constexpr unsigned kDc = 16;
constexpr unsigned kReset = 23;
constexpr unsigned kBacklight = 4;
constexpr uint32_t kVspiClockOut = 63;  // VSPICLK_OUT_IDX
constexpr uint32_t kVspiDataOut = 65;   // VSPID_OUT_IDX
constexpr uint32_t kGpioOut = 256;      // simple GPIO output
// IO_MUX: MCU_SEL = 2 (GPIO matrix), FUN_DRV = 2, FUN_IE.
constexpr uint32_t kPadMatrix = (2u << 12) | (2u << 10) | (1u << 9);
constexpr uint32_t kSpiUsr = 1u << 18;
constexpr uint32_t kSpiUsrMosi = 1u << 27;

inline volatile uint32_t &reg(uintptr_t address) {
  return *reinterpret_cast<volatile uint32_t *>(address);
}

// Classic ESP32 IO_MUX pad registers are not in GPIO order.
uintptr_t ioMuxOffset(unsigned pin) {
  switch (pin) {
    case 4: return 0x48;
    case 5: return 0x6C;
    case 16: return 0x4C;
    case 18: return 0x70;
    case 19: return 0x74;
    case 23: return 0x8C;
    default: return 0;
  }
}

void output(unsigned pin, uint32_t signal) {
  reg(kIoMuxBase + ioMuxOffset(pin)) = kPadMatrix;
  reg(kGpioBase + 0x530 + 4 * pin) = signal;  // GPIO_FUNCn_OUT_SEL_CFG
  reg(kGpioBase + 0x24) = 1u << pin;          // GPIO_ENABLE_W1TS
}

void level(unsigned pin, bool high) {
  reg(kGpioBase + (high ? 0x08 : 0x0C)) = 1u << pin;
}

void sendBytes(const uint8_t *bytes, size_t size) {
  while (size != 0) {
    const size_t count = size > 64 ? 64 : size;
    for (size_t i = 0; i < count; i += 4) {
      uint32_t word = 0;
      for (size_t lane = 0; lane < 4 && i + lane < count; ++lane) {
        word |= uint32_t(bytes[i + lane]) << (lane * 8);
      }
      reg(kSpi3Base + 0x80 + 4 * (i / 4)) = word;  // SPI_W0..W15
    }
    reg(kSpi3Base + 0x28) = uint32_t(count * 8 - 1);  // SPI_MOSI_DLEN
    reg(kSpi3Base + 0x1C) = kSpiUsrMosi;               // SPI_USER
    reg(kSpi3Base + 0x00) = kSpiUsr;                   // SPI_CMD
    for (uint32_t spins = 0; spins < 100000; ++spins) {
      if ((reg(kSpi3Base) & kSpiUsr) == 0) break;
    }
    bytes += count;
    size -= count;
  }
}

void command(uint8_t opcode, const uint8_t *args = nullptr, size_t size = 0) {
  level(kCs, false);
  level(kDc, false);
  sendBytes(&opcode, 1);
  if (size != 0) {
    level(kDc, true);
    sendBytes(args, size);
  }
  level(kCs, true);
}

void rectangle(uint16_t x, uint16_t y, uint16_t width, uint16_t height,
               uint16_t rgb565) {
  const uint8_t cols[] = {uint8_t(x >> 8), uint8_t(x),
                          uint8_t((x + width - 1) >> 8), uint8_t(x + width - 1)};
  const uint8_t rows[] = {uint8_t(y >> 8), uint8_t(y),
                          uint8_t((y + height - 1) >> 8), uint8_t(y + height - 1)};
  command(0x2A, cols, sizeof(cols));  // CASET
  command(0x2B, rows, sizeof(rows));  // RASET
  const uint8_t ramwr = 0x2C;
  level(kCs, false);
  level(kDc, false);
  sendBytes(&ramwr, 1);
  level(kDc, true);
  uint8_t pixels[64];
  for (size_t i = 0; i < sizeof(pixels); i += 2) {
    pixels[i] = uint8_t(rgb565 >> 8);
    pixels[i + 1] = uint8_t(rgb565);
  }
  for (uint16_t row = 0; row < height; ++row) {
    for (uint16_t col = 0; col < width; col += 32) {
      const uint16_t count = width - col < 32 ? width - col : 32;
      sendBytes(pixels, count * 2);
    }
  }
  level(kCs, true);
}

void paintTestPattern() {
  output(kSck, kVspiClockOut);
  output(kMosi, kVspiDataOut);
  output(kCs, kGpioOut);
  output(kDc, kGpioOut);
  output(kReset, kGpioOut);
  output(kBacklight, kGpioOut);

  level(kCs, true);
  level(kDc, true);
  level(kBacklight, true);
  level(kReset, false);
  level(kReset, true);

  reg(kSpi3Base + 0x38) = 0;  // SPI_SLAVE: master mode
  reg(kSpi3Base + 0x18) = (3u << 12) | (1u << 6) | 3u;  // 20 MHz from 80 MHz APB

  command(0x01);  // SWRESET
  command(0x11);  // SLPOUT
  const uint8_t rgb565 = 0x55;
  command(0x3A, &rgb565, 1);  // COLMOD: 16-bit pixels
  command(0x21);             // INVON
  command(0x29);             // DISPON
  rectangle(8, 8, 32, 24, 0xF800);
  rectangle(48, 8, 32, 24, 0x07E0);
  rectangle(88, 8, 32, 24, 0x001F);
}

void uartText(const char *text) {
  while (*text != '\0') {
    for (uint32_t spins = 0; spins < 100000; ++spins) {
      if (((reg(kUart0Status) >> 16) & 0xFFu) < 128u) break;
    }
    reg(kUart0Fifo) = static_cast<uint8_t>(*text++);
  }
}
}  // namespace

extern "C" __attribute__((used, noinline)) void labwired_entry() {
  paintTestPattern();
  uartText("T_DISPLAY_ST7789_PIXELS_OK\n");
  for (;;) asm volatile("nop");
}

void setup() {
  Serial.begin(115200);
  paintTestPattern();
  Serial.println("T_DISPLAY_ST7789_PIXELS_OK");
}

void loop() { delay(1000); }
