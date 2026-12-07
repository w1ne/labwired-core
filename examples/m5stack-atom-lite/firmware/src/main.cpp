// M5Stack ATOM Lite (ESP32-PICO-D4) onboard SK6812 smoke.
// setup() is an ordinary register-level RMT write. labwired_entry() is a
// fast-boot harness that runs the same RMT/GPIO path without claiming Arduino
// startup, USB-serial, the button, the IR LED or the Grove port are modeled.
#include <Arduino.h>

namespace {
constexpr uintptr_t kDportPeriphClkEn = 0x3FF000C0;
constexpr uintptr_t kDportPeriphRstEn = 0x3FF000C4;
constexpr uintptr_t kGpioBase = 0x3FF44000;
constexpr uintptr_t kIoMuxGpio27 = 0x3FF4902C;
constexpr uintptr_t kRmtBase = 0x3FF56000;
constexpr uintptr_t kRmtCh0Conf0 = kRmtBase + 0x20;
constexpr uintptr_t kRmtCh0Conf1 = kRmtBase + 0x24;
constexpr uintptr_t kRmtIntRaw = kRmtBase + 0xA0;
constexpr uintptr_t kRmtIntClr = kRmtBase + 0xAC;
constexpr uintptr_t kRmtApbConf = kRmtBase + 0xF0;
constexpr uintptr_t kRmtMem = kRmtBase + 0x800;
constexpr uintptr_t kUart0Fifo = 0x3FF40000;
constexpr uintptr_t kUart0Status = 0x3FF4001C;

// M5Stack docs and M5Atom LED_DisPlay.h: SK6812 data on G27.
constexpr unsigned kRgbPin = 27;
constexpr uint32_t kRmtSigOut0 = 87;  // RMT_SIG_OUT0_IDX
constexpr uint32_t kPeriphRmt = 1u << 9;
// IO_MUX: MCU_SEL = 2 (GPIO matrix), FUN_DRV = 2.
constexpr uint32_t kPadMatrix = (2u << 12) | (2u << 10);
constexpr uint32_t kTxStart = 1u << 0;
constexpr uint32_t kMemRdRst = 1u << 3;
constexpr uint32_t kRefAlwaysOn = 1u << 17;  // count APB (80 MHz)
constexpr uint32_t kIdleOutEn = 1u << 19;
constexpr uint32_t kTxEnd = 1u << 0;
// One colour with distinct bytes so a swapped or shifted decode fails.
constexpr uint32_t kGrb = 0x341256;  // R=0x12, G=0x34, B=0x56

inline volatile uint32_t &reg(uintptr_t address) {
  return *reinterpret_cast<volatile uint32_t *>(address);
}

uint32_t rmtBit(bool one) {
  // DIV_CNT 8 on APB = 100 ns ticks (the 10 MHz resolution Arduino uses).
  // SK6812: 0 = 400 ns high / 800 ns low, 1 = 800 ns high / 400 ns low.
  const uint32_t high = one ? 8u : 4u;
  const uint32_t low = one ? 4u : 8u;
  return high | (1u << 15) | (low << 16);
}

bool sendPixel() {
  reg(kDportPeriphClkEn) |= kPeriphRmt;
  reg(kDportPeriphRstEn) &= ~kPeriphRmt;
  reg(kIoMuxGpio27) = kPadMatrix;
  reg(kGpioBase + 0x530 + 4 * kRgbPin) = kRmtSigOut0;  // FUNC27_OUT_SEL
  reg(kGpioBase + 0x24) = 1u << kRgbPin;               // GPIO_ENABLE_W1TS

  reg(kRmtApbConf) = 1u;  // fifo_mask: direct RMTMEM access
  for (int bit = 23, word = 0; bit >= 0; --bit, ++word) {
    reinterpret_cast<volatile uint32_t *>(kRmtMem)[word] =
        rmtBit((kGrb >> bit) & 1u);
  }
  reinterpret_cast<volatile uint32_t *>(kRmtMem)[24] = 0;  // end marker

  reg(kRmtIntClr) = kTxEnd;
  reg(kRmtCh0Conf0) = (1u << 24) | 8u;  // one memory block, DIV_CNT 8
  reg(kRmtCh0Conf1) = kRefAlwaysOn | kIdleOutEn | kMemRdRst;
  reg(kRmtCh0Conf1) = kRefAlwaysOn | kIdleOutEn | kTxStart;

  for (uint32_t i = 0; i < 10000000; ++i) {
    if ((reg(kRmtIntRaw) & kTxEnd) != 0) {
      reg(kRmtIntClr) = kTxEnd;
      // Hold the line low longer than the SK6812 80 us reset time.
      for (uint32_t spin = 0; spin < 32000; ++spin) asm volatile("nop");
      return true;
    }
  }
  return false;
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
  uartText(sendPixel() ? "ATOM_LITE_SK6812_G27_TX_DONE\n"
                       : "ATOM_LITE_SK6812_G27_TX_TIMEOUT\n");
  for (;;) asm volatile("nop");
}

void setup() {
  Serial.begin(115200);
  Serial.println(sendPixel() ? "ATOM_LITE_SK6812_G27_TX_DONE"
                             : "ATOM_LITE_SK6812_G27_TX_TIMEOUT");
}

void loop() { delay(1000); }
