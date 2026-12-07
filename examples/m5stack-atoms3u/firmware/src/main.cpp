// M5Stack AtomS3U (ESP32-S3FN8) onboard WS2812 smoke.
// setup() is an ordinary register-level RMT write. labwired_entry() is a
// fast-boot harness that runs the same RMT/GPIO path without claiming Arduino
// startup, USB, the button, the IR LED, the microphone or the Grove port are
// modeled.
#include <Arduino.h>

namespace {
constexpr uintptr_t kSystemPeripClkEn0 = 0x600C0018;
constexpr uintptr_t kSystemPeripRstEn0 = 0x600C0020;
constexpr uintptr_t kGpioBase = 0x60004000;
constexpr uintptr_t kIoMuxBase = 0x60009000;
constexpr uintptr_t kRmtBase = 0x60016000;
constexpr uintptr_t kRmtCh0Conf0 = kRmtBase + 0x20;
constexpr uintptr_t kRmtIntRaw = kRmtBase + 0x70;
constexpr uintptr_t kRmtIntClr = kRmtBase + 0x7C;
constexpr uintptr_t kRmtSysConf = kRmtBase + 0xC0;
constexpr uintptr_t kRmtMem = kRmtBase + 0x400;
constexpr uintptr_t kUart0Fifo = 0x60000000;
constexpr uintptr_t kUart0Status = 0x6000001C;

// M5Stack docs pin map: "IR & WS2812 & BUTTON: G12 G35 G41".
constexpr unsigned kRgbPin = 35;
constexpr uint32_t kRmtSigOut0 = 81;  // RMT_SIG_OUT0_IDX
constexpr uint32_t kPeriphRmt = 1u << 9;
// IO_MUX: MCU_SEL = 1 (GPIO matrix), FUN_DRV = 2.
constexpr uint32_t kPadMatrix = (1u << 12) | (2u << 10);
// SYS_CONF: CLK_EN, SCLK_ACTIVE, SCLK_SEL = 1 (APB 80 MHz), SCLK_DIV_NUM = 0.
constexpr uint32_t kSclkApbDiv1 = (1u << 31) | (1u << 26) | (1u << 24);
constexpr uint32_t kTxStart = 1u << 0;
constexpr uint32_t kMemRdRst = 1u << 1;
constexpr uint32_t kIdleOutEn = 1u << 6;
constexpr uint32_t kConfUpdate = 1u << 24;
constexpr uint32_t kTxEnd = 1u << 0;
// One colour with distinct bytes so a swapped or shifted decode fails.
constexpr uint32_t kGrb = 0x341256;  // R=0x12, G=0x34, B=0x56

inline volatile uint32_t &reg(uintptr_t address) {
  return *reinterpret_cast<volatile uint32_t *>(address);
}

uint32_t rmtBit(bool one) {
  // DIV_CNT 8 on an 80 MHz RMT_SCLK = 100 ns ticks (Arduino's 10 MHz).
  // WS2812: 0 = 400 ns high / 800 ns low, 1 = 800 ns high / 400 ns low.
  const uint32_t high = one ? 8u : 4u;
  const uint32_t low = one ? 4u : 8u;
  return high | (1u << 15) | (low << 16);
}

bool sendPixel() {
  reg(kSystemPeripClkEn0) |= kPeriphRmt;
  reg(kSystemPeripRstEn0) &= ~kPeriphRmt;
  reg(kIoMuxBase + 0x04 + 4 * kRgbPin) = kPadMatrix;
  reg(kGpioBase + 0x554 + 4 * kRgbPin) = kRmtSigOut0;  // FUNC35_OUT_SEL
  reg(kGpioBase + 0x30) = 1u << (kRgbPin - 32);        // GPIO_ENABLE1_W1TS

  reg(kRmtSysConf) = kSclkApbDiv1;
  for (int bit = 23, word = 0; bit >= 0; --bit, ++word) {
    reinterpret_cast<volatile uint32_t *>(kRmtMem)[word] =
        rmtBit((kGrb >> bit) & 1u);
  }
  reinterpret_cast<volatile uint32_t *>(kRmtMem)[24] = 0;  // end marker

  reg(kRmtIntClr) = kTxEnd;
  // One memory block, DIV_CNT 8, idle output enabled (low).
  constexpr uint32_t kConfig = (1u << 16) | (8u << 8) | kIdleOutEn;
  reg(kRmtCh0Conf0) = kConfig | kMemRdRst | kConfUpdate;
  reg(kRmtCh0Conf0) = kConfig | kConfUpdate | kTxStart;

  for (uint32_t i = 0; i < 10000000; ++i) {
    if ((reg(kRmtIntRaw) & kTxEnd) != 0) {
      reg(kRmtIntClr) = kTxEnd;
      // Hold the line low longer than the WS2812 reset time.
      for (uint32_t spin = 0; spin < 32000; ++spin) asm volatile("nop");
      return true;
    }
  }
  return false;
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
  uartText(sendPixel() ? "ATOMS3U_WS2812_G35_TX_DONE\n"
                       : "ATOMS3U_WS2812_G35_TX_TIMEOUT\n");
  for (;;) asm volatile("nop");
}

void setup() {
  Serial.begin(115200);
  Serial.println(sendPixel() ? "ATOMS3U_WS2812_G35_TX_DONE"
                             : "ATOMS3U_WS2812_G35_TX_TIMEOUT");
}

void loop() { delay(1000); }
