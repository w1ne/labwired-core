// ESP32-S3-Zero + GC9A01 + rotary encoder + button controller (PR #5045 e2e).
// Paints the whole panel with an RGB565 colour that encodes its own state,
// (presses << 11) | (detents << 5) | 1, so each input leaves a distinct mark
// on the final framebuffer. REACT=0 is the input-ignoring negative control.
#include <Arduino.h>
#include <SPI.h>

// Pins from the composed diagram (esp32-s3-zero SPI2 defaults).
#define PIN_SCK 12
#define PIN_MOSI 11
#define PIN_CS 10
#define PIN_DC 6
#define PIN_RST 7
#define PIN_BLK 14
#define PIN_ENC_A 1
#define PIN_ENC_B 2
#define PIN_BTN 5
#define REACT 1

static void cmd(uint8_t c) {
  digitalWrite(PIN_DC, LOW);
  digitalWrite(PIN_CS, LOW);
  SPI.transfer(c);
  digitalWrite(PIN_CS, HIGH);
}

static void data(const uint8_t *d, size_t n) {
  digitalWrite(PIN_DC, HIGH);
  digitalWrite(PIN_CS, LOW);
  SPI.writeBytes(d, n);
  digitalWrite(PIN_CS, HIGH);
}

static void fill(uint16_t colour) {
  static uint8_t row[240 * 2];
  for (int i = 0; i < 240; i++) { row[2 * i] = colour >> 8; row[2 * i + 1] = colour & 0xff; }
  const uint8_t win[4] = {0, 0, 0, 239};
  cmd(0x2A); data(win, 4);
  cmd(0x2B); data(win, 4);
  cmd(0x2C);
  digitalWrite(PIN_DC, HIGH);
  digitalWrite(PIN_CS, LOW);
  for (int y = 0; y < 240; y++) SPI.writeBytes(row, sizeof(row));
  digitalWrite(PIN_CS, HIGH);
}

static int presses = 0;
static int detents = 0;
static int lastBtn = HIGH;
static int lastA = HIGH;
static uint16_t shown = 0xffff;

void setup() {
  Serial.begin(115200);
  pinMode(PIN_CS, OUTPUT); digitalWrite(PIN_CS, HIGH);
  pinMode(PIN_DC, OUTPUT);
  pinMode(PIN_RST, OUTPUT); digitalWrite(PIN_RST, HIGH);
  pinMode(PIN_BLK, OUTPUT); digitalWrite(PIN_BLK, HIGH);
  pinMode(PIN_BTN, INPUT_PULLUP);
  pinMode(PIN_ENC_A, INPUT_PULLUP);
  pinMode(PIN_ENC_B, INPUT_PULLUP);
  SPI.begin(PIN_SCK, -1, PIN_MOSI, PIN_CS);
  SPI.beginTransaction(SPISettings(40000000, MSBFIRST, SPI_MODE0));
  cmd(0x11);
  const uint8_t colmod = 0x55;
  cmd(0x3A); data(&colmod, 1);
  cmd(0x29);
  lastBtn = digitalRead(PIN_BTN);
  lastA = digitalRead(PIN_ENC_A);
  Serial.println("GC9A01_READY");
}

void loop() {
  int btn = digitalRead(PIN_BTN);
  if (REACT && btn == LOW && lastBtn == HIGH) presses++;
  lastBtn = btn;
  int a = digitalRead(PIN_ENC_A);
  if (REACT && a == LOW && lastA == HIGH) detents += digitalRead(PIN_ENC_B) == HIGH ? 1 : -1;
  lastA = a;
  uint16_t colour = (uint16_t)(((presses & 0x1f) << 11) | ((detents & 0x3f) << 5) | 1);
  if (colour != shown) {
    fill(colour);
    shown = colour;
    Serial.printf("STATE presses=%d detents=%d colour=0x%04X\n", presses, detents, colour);
  }
}
