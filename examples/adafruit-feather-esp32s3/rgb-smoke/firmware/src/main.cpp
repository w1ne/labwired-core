// Adafruit ESP32-S3 Feather onboard NeoPixel smoke.
// The stock Feather pin map uses GPIO33 for pixel data and GPIO21 to enable
// the NeoPixel supply. This sends one red WS2812 frame through S3 RMT0.
#include <Arduino.h>

namespace {
constexpr uintptr_t kGpioOutW1ts = 0x60004008;
constexpr uintptr_t kGpioEnableW1ts = 0x60004024;
constexpr uintptr_t kGpioFunc33OutSelCfg = 0x600045D8;
constexpr uintptr_t kRmtBase = 0x60016000;
constexpr uintptr_t kRmtCh0Conf0 = kRmtBase + 0x20;
constexpr uintptr_t kRmtIntRaw = kRmtBase + 0x70;
constexpr uintptr_t kRmtIntClr = kRmtBase + 0x7C;
constexpr uintptr_t kRmtSysConf = kRmtBase + 0xC0;
constexpr uintptr_t kRmtMem = kRmtBase + 0x400;
constexpr uint32_t kRmtOut0Signal = 81;
constexpr uint32_t kTxStart = 1u;
constexpr uint32_t kTxEnd = 1u;
constexpr uint32_t kPixelPowerMask = 1u << 21;

uint32_t rmtBit(bool one) {
  // DIV_CNT=8 on an 80 MHz RMT_SCLK gives 100 ns ticks. WS2812: 0 = 400 ns
  // high / 800 ns low, 1 = 800 ns high / 400 ns low.
  const uint32_t highTicks = one ? 8u : 4u;
  const uint32_t lowTicks = one ? 4u : 8u;
  return highTicks | (1u << 15) | (lowTicks << 16);
}

void enablePixelPower() {
  auto *gpioEnable = reinterpret_cast<volatile uint32_t *>(kGpioEnableW1ts);
  auto *gpioOut = reinterpret_cast<volatile uint32_t *>(kGpioOutW1ts);
  *gpioEnable = kPixelPowerMask;
  *gpioOut = kPixelPowerMask;
}

bool sendRedPixel() {
  auto *gpioRoute = reinterpret_cast<volatile uint32_t *>(kGpioFunc33OutSelCfg);
  auto *channelConf = reinterpret_cast<volatile uint32_t *>(kRmtCh0Conf0);
  auto *interruptRaw = reinterpret_cast<volatile uint32_t *>(kRmtIntRaw);
  auto *interruptClear = reinterpret_cast<volatile uint32_t *>(kRmtIntClr);
  auto *memory = reinterpret_cast<volatile uint32_t *>(kRmtMem);

  *gpioRoute = kRmtOut0Signal;

  // WS2812 transmits most-significant-bit first in GRB order. 0x00FF00 is red.
  constexpr uint32_t kRedGrb = 0x00FF00;
  for (int bit = 23, word = 0; bit >= 0; --bit, ++word) {
    memory[word] = rmtBit((kRedGrb >> bit) & 1u);
  }
  memory[24] = 0; // RMT end marker

  // RMT_SCLK = APB 80 MHz / 1: CLK_EN, SCLK_ACTIVE, SCLK_SEL = 1, DIV_NUM = 0.
  *reinterpret_cast<volatile uint32_t *>(kRmtSysConf) =
      (1u << 31) | (1u << 26) | (1u << 24);
  *interruptClear = kTxEnd;
  constexpr uint32_t kConfUpdate = 1u << 24;
  constexpr uint32_t kChannelConfig = (8u << 8) | (1u << 16); // divider / one block
  *channelConf = kChannelConfig | kConfUpdate;
  *channelConf = kChannelConfig | kConfUpdate | kTxStart;

  for (uint32_t i = 0; i < 10000000; ++i) {
    if ((*interruptRaw & kTxEnd) != 0) {
      *interruptClear = kTxEnd;
      for (uint32_t i = 0; i < 16000; ++i) {
        asm volatile("nop");
      }
      return true;
    }
  }
  return false;
}

void writeUart0(const char *marker) {
  auto *fifo = reinterpret_cast<volatile uint32_t *>(0x60000000);
  auto *status = reinterpret_cast<volatile uint32_t *>(0x6000001C);
  for (const char *p = marker; *p; ++p) {
    for (uint32_t i = 0; i < 100000; ++i) {
      if (((*status >> 16) & 0x3FFu) < 128u) break;
    }
    *fifo = static_cast<uint8_t>(*p);
  }
}
} // namespace

// Local fast-boot fixture entry: same RMT routine as the Arduino sketch below.
extern "C" __attribute__((used, noinline)) void labwired_entry() {
  enablePixelPower();
  const bool sent = sendRedPixel();
  writeUart0(sent ? "FEATHER_S3_GPIO33_RGB_TX_DONE\r\n"
                  : "FEATHER_S3_GPIO33_RGB_TX_TIMEOUT\r\n");
  for (;;) asm volatile("nop");
}

void setup() {
  Serial.begin(115200);
  pinMode(21, OUTPUT);
  digitalWrite(21, HIGH);
  Serial.println(sendRedPixel() ? "FEATHER_S3_GPIO33_RGB_TX_DONE"
                                : "FEATHER_S3_GPIO33_RGB_TX_TIMEOUT");
}

void loop() { delay(1000); }
