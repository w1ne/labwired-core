// Adafruit QT Py ESP32-S3 (PID 5426, ESP32-S3FN8) + BME280 STEMMA QT smoke.
//
// setup() is the copy-paste Arduino example. labwired_entry() is the local
// fast-boot harness: it bypasses Arduino startup and runs the same paths at
// register level. It reads the BME280 through I2C1 on the STEMMA QT pads
// (Arduino Wire1: SDA1 = GPIO41, SCL1 = GPIO40), then sends one WS2812 pixel
// from RMT channel 0 to the onboard NeoPixel on GPIO39 (power on GPIO38).
// Pin numbers: arduino-esp32 variants/adafruit_qtpy_esp32s3_nopsram.
#include <Arduino.h>
#include <Wire.h>

namespace {
constexpr uint8_t kSdaPin = 41;  // SDA1
constexpr uint8_t kSclPin = 40;  // SCL1
constexpr uint8_t kBme280Address = 0x77;
constexpr unsigned kNeoPixelPin = 39;       // PIN_NEOPIXEL
constexpr unsigned kNeoPixelPowerPin = 38;  // NEOPIXEL_POWER

constexpr uintptr_t kUart0Fifo = 0x60000000;
constexpr uintptr_t kUart0Status = 0x6000001C;
constexpr uintptr_t kSystemPeripClkEn0 = 0x600C0018;
constexpr uintptr_t kSystemPeripRstEn0 = 0x600C0020;
constexpr uintptr_t kIoMuxBase = 0x60009000;
constexpr uintptr_t kGpioBase = 0x60004000;
constexpr uintptr_t kGpioEnable1W1ts = kGpioBase + 0x30;
constexpr uintptr_t kGpioOutSelSda = kGpioBase + 0x554 + kSdaPin * 4;
constexpr uintptr_t kGpioOutSelScl = kGpioBase + 0x554 + kSclPin * 4;
constexpr uintptr_t kGpioInSelSda = kGpioBase + 0x154 + 92 * 4; // I2CEXT1_SDA
constexpr uintptr_t kGpioInSelScl = kGpioBase + 0x154 + 91 * 4; // I2CEXT1_SCL
constexpr uint32_t kGpioOutSimple = 0x100;  // SIG_GPIO_OUT_IDX

constexpr uintptr_t kI2cBase = 0x60027000;  // I2C1
constexpr uintptr_t kI2cSclLow = kI2cBase + 0x00;
constexpr uintptr_t kI2cCtr = kI2cBase + 0x04;
constexpr uintptr_t kI2cFifoConf = kI2cBase + 0x18;
constexpr uintptr_t kI2cData = kI2cBase + 0x1C;
constexpr uintptr_t kI2cIntRaw = kI2cBase + 0x20;
constexpr uintptr_t kI2cIntClear = kI2cBase + 0x24;
constexpr uintptr_t kI2cSdaHold = kI2cBase + 0x30;
constexpr uintptr_t kI2cSdaSample = kI2cBase + 0x34;
constexpr uintptr_t kI2cSclHigh = kI2cBase + 0x38;
constexpr uintptr_t kI2cStartHold = kI2cBase + 0x40;
constexpr uintptr_t kI2cRestartSetup = kI2cBase + 0x44;
constexpr uintptr_t kI2cStopHold = kI2cBase + 0x48;
constexpr uintptr_t kI2cStopSetup = kI2cBase + 0x4C;
constexpr uintptr_t kI2cClkConf = kI2cBase + 0x54;
constexpr uintptr_t kI2cCommand0 = kI2cBase + 0x58;

constexpr uint32_t kMasterMode = 1u << 4;
constexpr uint32_t kForceOut = 3u;
constexpr uint32_t kClockEnable = 1u << 8;
constexpr uint32_t kConfUpdate = 1u << 11;
constexpr uint32_t kTransStart = 1u << 5;
constexpr uint32_t kFifoRun = (1u << 14) | (8u << 5) | 1u;
constexpr uint32_t kFifoReset = kFifoRun | (1u << 13) | (1u << 12);
constexpr uint32_t kIntTransComplete = 1u << 7;
constexpr uint32_t kIntNack = 1u << 10;
constexpr uint32_t kOpRestart = 6u;
constexpr uint32_t kOpWrite = 1u;
constexpr uint32_t kOpRead = 3u;
constexpr uint32_t kOpStop = 2u;
constexpr uint32_t kAckCheck = 1u << 8;
constexpr uint32_t kNackLast = 1u << 10;


constexpr uintptr_t kRmtBase = 0x60016000;
constexpr uintptr_t kRmtCh0Conf0 = kRmtBase + 0x20;
constexpr uintptr_t kRmtIntRaw = kRmtBase + 0x70;
constexpr uintptr_t kRmtIntClr = kRmtBase + 0x7C;
constexpr uintptr_t kRmtSysConf = kRmtBase + 0xC0;
constexpr uintptr_t kRmtMem = kRmtBase + 0x400;
constexpr uint32_t kRmtSigOut0 = 81;  // RMT_SIG_OUT0_IDX
constexpr uint32_t kPeriphRmt = 1u << 9;
// IO_MUX: MCU_SEL = 1 (GPIO matrix), FUN_DRV = 2.
constexpr uint32_t kPadMatrix = (1u << 12) | (2u << 10);
// SYS_CONF: CLK_EN, SCLK_ACTIVE, SCLK_SEL = 1 (APB 80 MHz), SCLK_DIV_NUM = 0.
constexpr uint32_t kSclkApbDiv1 = (1u << 31) | (1u << 26) | (1u << 24);
constexpr uint32_t kTxStart = 1u << 0;
constexpr uint32_t kMemRdRst = 1u << 1;
constexpr uint32_t kIdleOutEn = 1u << 6;
constexpr uint32_t kRmtConfUpdate = 1u << 24;
constexpr uint32_t kTxEnd = 1u << 0;
// One colour with distinct bytes so a swapped or shifted decode fails.
constexpr uint32_t kGrb = 0x341256;  // R=0x12, G=0x34, B=0x56


inline void writeReg(uintptr_t address, uint32_t value) {
  *reinterpret_cast<volatile uint32_t *>(address) = value;
}

inline uint32_t readReg(uintptr_t address) {
  return *reinterpret_cast<volatile uint32_t *>(address);
}


inline volatile uint32_t &reg(uintptr_t address) {
  return *reinterpret_cast<volatile uint32_t *>(address);
}

void uartText(const char *text) {
  auto *fifo = reinterpret_cast<volatile uint32_t *>(kUart0Fifo);
  auto *status = reinterpret_cast<volatile uint32_t *>(kUart0Status);
  while (*text != '\0') {
    for (uint32_t i = 0; i < 100000; ++i) {
      if (((*status >> 16) & 0x3FFu) < 128u) break;
    }
    *fifo = static_cast<uint8_t>(*text++);
  }
}

void uartHexByte(uint8_t value) {
  constexpr char kHex[] = "0123456789ABCDEF";
  char text[3] = {kHex[value >> 4], kHex[value & 0x0F], '\0'};
  uartText(text);
}

void uartHex20(uint32_t value) {
  uartHexByte(static_cast<uint8_t>(value >> 16));
  uartHexByte(static_cast<uint8_t>(value >> 8));
  uartHexByte(static_cast<uint8_t>(value));
}

void i2cCommand(uint32_t index, uint32_t opcode, uint32_t byteCount,
                uint32_t flags) {
  writeReg(kI2cCommand0 + index * 4,
           (opcode << 11) | (byteCount & 0xFFu) | flags);
}

void setupFastBootI2c() {
  // S3 GPIO matrix: output signal 92 is I2CEXT1_SDA; 91 is I2CEXT1_SCL.
  writeReg(kGpioOutSelSda, 92);
  writeReg(kGpioOutSelScl, 91);
  writeReg(kGpioInSelSda, (1u << 7) | kSdaPin);
  writeReg(kGpioInSelScl, (1u << 7) | kSclPin);
  writeReg(kGpioEnable1W1ts, (1u << (kSdaPin - 32)) | (1u << (kSclPin - 32)));

  writeReg(kI2cCtr, kMasterMode | kForceOut | kClockEnable);
  writeReg(kI2cClkConf, 1u << 21); // 40 MHz XTAL source, no divider.
  writeReg(kI2cSclLow, 199);
  writeReg(kI2cSclHigh, 180 | (19u << 9));
  writeReg(kI2cSdaHold, 29);
  writeReg(kI2cSdaSample, 39);
  writeReg(kI2cStartHold, 199);
  writeReg(kI2cRestartSetup, 199);
  writeReg(kI2cStopHold, 199);
  writeReg(kI2cStopSetup, 199);
  writeReg(kI2cCtr,
           kMasterMode | kForceOut | kClockEnable | kConfUpdate);
}

bool readRegister(uint8_t reg, uint8_t &value) {
  writeReg(kI2cFifoConf, kFifoReset);
  writeReg(kI2cFifoConf, kFifoRun);
  writeReg(kI2cIntClear, 0xFFFFFFFFu);
  writeReg(kI2cData, uint32_t(kBme280Address) << 1);
  writeReg(kI2cData, reg);
  writeReg(kI2cData, (uint32_t(kBme280Address) << 1) | 1u);
  i2cCommand(0, kOpRestart, 0, 0);
  i2cCommand(1, kOpWrite, 2, kAckCheck);
  i2cCommand(2, kOpRestart, 0, 0);
  i2cCommand(3, kOpWrite, 1, kAckCheck);
  i2cCommand(4, kOpRead, 1, kNackLast);
  i2cCommand(5, kOpStop, 0, 0);
  writeReg(kI2cCtr,
           kMasterMode | kForceOut | kClockEnable | kTransStart);

  for (uint32_t i = 0; i < 500000; ++i) {
    const uint32_t status = readReg(kI2cIntRaw);
    if (status & kIntNack) return false;
    if (status & kIntTransComplete) {
      value = static_cast<uint8_t>(readReg(kI2cData));
      return true;
    }
  }
  return false;
}

bool writeRegister(uint8_t reg, uint8_t value) {
  writeReg(kI2cFifoConf, kFifoReset);
  writeReg(kI2cFifoConf, kFifoRun);
  writeReg(kI2cIntClear, 0xFFFFFFFFu);
  writeReg(kI2cData, uint32_t(kBme280Address) << 1);
  writeReg(kI2cData, reg);
  writeReg(kI2cData, value);
  i2cCommand(0, kOpRestart, 0, 0);
  i2cCommand(1, kOpWrite, 3, kAckCheck);
  i2cCommand(2, kOpStop, 0, 0);
  writeReg(kI2cCtr,
           kMasterMode | kForceOut | kClockEnable | kTransStart);

  for (uint32_t i = 0; i < 500000; ++i) {
    const uint32_t status = readReg(kI2cIntRaw);
    if (status & kIntNack) return false;
    if (status & kIntTransComplete) return true;
  }
  return false;
}

// Configure the sensor as a driver does: ctrl_hum, then ctrl_meas with
// osrs_t = osrs_p = x1 and normal mode (datasheet 5.4.3-5.4.5), then wait
// until status.measuring (0xF3 bit 3) clears before reading results.
bool startMeasurement() {
  if (!writeRegister(0xF2, 0x01) || !writeRegister(0xF4, 0x27)) return false;
  for (uint32_t i = 0; i < 1000; ++i) {
    uint8_t status = 0;
    if (!readRegister(0xF3, status)) return false;
    if ((status & 0x08) == 0) return true;
  }
  return false;
}

bool readRawTemperature(uint32_t &raw) {
  uint8_t msb, lsb, xlsb;
  if (!readRegister(0xFA, msb) || !readRegister(0xFB, lsb) ||
      !readRegister(0xFC, xlsb)) {
    return false;
  }
  raw = (uint32_t(msb) << 12) | (uint32_t(lsb) << 4) | (xlsb >> 4);
  return true;
}

bool printBme280Result() {
  uint8_t id = 0;
  if (!readRegister(0xD0, id)) {
    uartText("QTPY_S3_BME280_I2C_ERROR\n");
    return false;
  }
  if (id != 0x60) {
    uartText("QTPY_S3_BME280_ID_ERROR=0x");
    uartHexByte(id);
    uartText("\n");
    return false;
  }
  uartText("QTPY_S3_BME280_ID=0x");
  uartHexByte(id);
  uartText("\n");

  uint32_t raw = 0;
  if (!startMeasurement() || !readRawTemperature(raw)) {
    uartText("QTPY_S3_BME280_I2C_ERROR\n");
    return false;
  }
  uartText("QTPY_S3_BME280_TEMP_RAW=0x");
  uartHex20(raw);
  uartText("\n");
  return true;
}

uint32_t rmtBit(bool one) {
  // DIV_CNT 8 on an 80 MHz RMT_SCLK = 100 ns ticks (Arduino's 10 MHz).
  // WS2812: 0 = 400 ns high / 800 ns low, 1 = 800 ns high / 400 ns low.
  const uint32_t high = one ? 8u : 4u;
  const uint32_t low = one ? 4u : 8u;
  return high | (1u << 15) | (low << 16);
}

bool sendPixel() {
  // NEOPIXEL_POWER: the board switches the LED supply from GPIO38.
  reg(kIoMuxBase + 0x04 + 4 * kNeoPixelPowerPin) = kPadMatrix;
  reg(kGpioBase + 0x554 + 4 * kNeoPixelPowerPin) = kGpioOutSimple;
  reg(kGpioBase + 0x30) = 1u << (kNeoPixelPowerPin - 32);  // ENABLE1_W1TS
  reg(kGpioBase + 0x14) = 1u << (kNeoPixelPowerPin - 32);  // OUT1_W1TS
  reg(kSystemPeripClkEn0) |= kPeriphRmt;
  reg(kSystemPeripRstEn0) &= ~kPeriphRmt;
  reg(kIoMuxBase + 0x04 + 4 * kNeoPixelPin) = kPadMatrix;
  reg(kGpioBase + 0x554 + 4 * kNeoPixelPin) = kRmtSigOut0;  // FUNC39_OUT_SEL
  reg(kGpioBase + 0x30) = 1u << (kNeoPixelPin - 32);        // GPIO_ENABLE1_W1TS

  reg(kRmtSysConf) = kSclkApbDiv1;
  for (int bit = 23, word = 0; bit >= 0; --bit, ++word) {
    reinterpret_cast<volatile uint32_t *>(kRmtMem)[word] =
        rmtBit((kGrb >> bit) & 1u);
  }
  reinterpret_cast<volatile uint32_t *>(kRmtMem)[24] = 0;  // end marker

  reg(kRmtIntClr) = kTxEnd;
  // One memory block, DIV_CNT 8, idle output enabled (low).
  constexpr uint32_t kConfig = (1u << 16) | (8u << 8) | kIdleOutEn;
  reg(kRmtCh0Conf0) = kConfig | kMemRdRst | kRmtConfUpdate;
  reg(kRmtCh0Conf0) = kConfig | kRmtConfUpdate | kTxStart;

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


bool readBme280ChipIdWithWire(uint8_t &id) {
  Wire1.beginTransmission(kBme280Address);
  Wire1.write(0xD0);
  if (Wire1.endTransmission(false) != 0 ||
      Wire1.requestFrom(kBme280Address, uint8_t(1)) != 1) {
    return false;
  }
  id = Wire1.read();
  return true;
}
}  // namespace

extern "C" __attribute__((used, noinline)) void labwired_entry() {
  setupFastBootI2c();
  printBme280Result();
  uartText(sendPixel() ? "QTPY_S3_NEOPIXEL_GPIO39_TX_DONE\n"
                       : "QTPY_S3_NEOPIXEL_GPIO39_TX_TIMEOUT\n");
  for (;;) asm volatile("nop");
}

void setup() {
  Serial.begin(115200);
  Wire1.begin(SDA1, SCL1, 100000);
  uint8_t id = 0;
  if (readBme280ChipIdWithWire(id) && id == 0x60) {
    Serial.printf("QTPY_S3_BME280_ID=0x%02X\n", id);
  } else {
    Serial.println("QTPY_S3_BME280_I2C_ERROR");
  }
  pinMode(NEOPIXEL_POWER, OUTPUT);
  digitalWrite(NEOPIXEL_POWER, NEOPIXEL_POWER_ON);
  rgbLedWrite(PIN_NEOPIXEL, 0x12, 0x34, 0x56);  // R, G, B
}

void loop() { delay(1000); }
