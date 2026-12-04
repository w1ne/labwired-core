// Adafruit ESP32-S3 Reverse TFT Feather (PID 5691) ST7789 smoke.
// setup() is an ordinary SPI display write. labwired_entry() is a fast-boot
// harness that uses the same SPI/display path without claiming Arduino startup,
// USB, or the board's power circuits are modeled.
#include <Arduino.h>

namespace {
constexpr uintptr_t kGpioBase = 0x60004000;
constexpr uintptr_t kIoMuxBase = 0x60009000;
constexpr uintptr_t kSpi2Base = 0x60024000;
constexpr uintptr_t kUart0Fifo = 0x60000000;
constexpr uintptr_t kUart0Status = 0x6000001C;

constexpr unsigned kSck = 36;
constexpr unsigned kMosi = 35;
constexpr unsigned kCs = 7;
constexpr unsigned kDc = 39;
constexpr unsigned kReset = 40;
constexpr unsigned kPower = 21;
constexpr unsigned kBacklight = 45;
constexpr uint32_t kFspiClockOut = 101;
constexpr uint32_t kFspiDataOut = 103;
constexpr uint32_t kGpioOut = 256;
constexpr uint32_t kPadMatrix = (1u << 12) | (2u << 10) | (1u << 9);
constexpr uint32_t kSpiUsr = 1u << 24;
constexpr uint32_t kSpiUsrMosi = 1u << 27;

inline volatile uint32_t &reg(uintptr_t address) {
  return *reinterpret_cast<volatile uint32_t *>(address);
}

void output(unsigned pin, uint32_t signal) {
  reg(kIoMuxBase + 4 + 4 * pin) = kPadMatrix;
  reg(kGpioBase + 0x554 + 4 * pin) = signal;
  if (pin < 32) {
    reg(kGpioBase + 0x24) = 1u << pin;
  } else {
    reg(kGpioBase + 0x30) = 1u << (pin - 32);
  }
}

void level(unsigned pin, bool high) {
  const uintptr_t offset = pin < 32 ? (high ? 0x08 : 0x0C)
                                    : (high ? 0x14 : 0x18);
  const unsigned bit = pin < 32 ? pin : pin - 32;
  reg(kGpioBase + offset) = 1u << bit;
}

void sendBytes(const uint8_t *bytes, size_t size) {
  while (size != 0) {
    const size_t count = size > 64 ? 64 : size;
    for (size_t i = 0; i < count; i += 4) {
      uint32_t word = 0;
      for (size_t lane = 0; lane < 4 && i + lane < count; ++lane) {
        word |= uint32_t(bytes[i + lane]) << (lane * 8);
      }
      reg(kSpi2Base + 0x98 + 4 * (i / 4)) = word;
    }
    reg(kSpi2Base + 0x1C) = uint32_t(count * 8 - 1);
    reg(kSpi2Base + 0x10) = kSpiUsrMosi;
    reg(kSpi2Base + 0x00) = kSpiUsr;
    for (uint32_t spins = 0; spins < 100000; ++spins) {
      if ((reg(kSpi2Base) & kSpiUsr) == 0) break;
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
  output(kSck, kFspiClockOut);
  output(kMosi, kFspiDataOut);
  output(kCs, kGpioOut);
  output(kDc, kGpioOut);
  output(kReset, kGpioOut);
  output(kPower, kGpioOut);
  output(kBacklight, kGpioOut);

  level(kCs, true);
  level(kDc, true);
  level(kPower, true);
  level(kBacklight, true);
  level(kReset, false);
  level(kReset, true);

  reg(kSpi2Base + 0xE8) = 7;  // S3 SPI2 clock gate, master clocks enabled
  reg(kSpi2Base + 0xE0) = 0;  // master mode
  reg(kSpi2Base + 0x0C) = (3u << 12) | (1u << 6) | 3u;  // ~20 MHz from 80 MHz APB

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
      if (((reg(kUart0Status) >> 16) & 0x3FFu) < 128u) break;
    }
    reg(kUart0Fifo) = static_cast<uint8_t>(*text++);
  }
}
}  // namespace

extern "C" __attribute__((used, noinline)) void labwired_entry() {
  paintTestPattern();
  uartText("FEATHER_S3_REVERSE_TFT_PIXELS_OK\n");
  for (;;) asm volatile("nop");
}

void setup() {
  Serial.begin(115200);
  paintTestPattern();
  Serial.println("FEATHER_S3_REVERSE_TFT_PIXELS_OK");
}

void loop() { delay(1000); }
