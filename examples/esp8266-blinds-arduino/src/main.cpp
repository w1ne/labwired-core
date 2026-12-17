#include <Arduino.h>
#include <EEPROM.h>

#ifdef WRONG_COIL
constexpr uint8_t lastPin = D1;
#else
constexpr uint8_t lastPin = D8;
#endif
constexpr uint8_t coils[] = {D5, D6, D7, lastPin};
constexpr uint8_t sequence[] = {1, 3, 2, 6, 4, 12, 8, 9};
uint8_t position;

void drive(uint8_t mask) {
  for (int i = 0; i < 4; ++i) digitalWrite(coils[i], (mask >> i) & 1);
}

void setup() {
  Serial.begin(115200);
  pinMode(D3, INPUT_PULLUP);
  for (auto pin : coils) pinMode(pin, OUTPUT);
  drive(0);
  EEPROM.begin(64);
  position = EEPROM.read(0);
  Serial.printf("BOOT POS=%u BTN=%d\n", position, digitalRead(D3));
  if (position == 8) Serial.println("RESTORED POS=8");
}

void loop() {
  if (position == 255 && !digitalRead(D3)) {
    position = 0;
    Serial.print("MOVE");
    auto start = micros();
    for (auto step : sequence) {
      drive(step);
      ++position;
      Serial.printf(" %X", step);
      delay(2);
    }
    drive(0);
    delayMicroseconds(100);
    Serial.printf("\nELAPSED_US=%lu\n", micros() - start);
    EEPROM.write(0, position);
#ifndef NO_COMMIT
    if (!EEPROM.commit()) {
      Serial.println("COMMIT FAILED");
      return;
    }
    Serial.printf("SAVED POS=%u\n", position);
#else
    Serial.println("SKIPPED COMMIT");
#endif
    while (!digitalRead(D3)) delay(1);
    Serial.println("RESTART");
    Serial.flush();
    ESP.restart();
  }
  delay(1);
}
