#include <Arduino.h>
#include <BLEDevice.h>

void setup() {
  Serial.begin(115200);
  Serial.println("PRE_BLE");
  BLEDevice::init("lw-probe");
  Serial.println("BLE_INIT_OK");
  auto *advertising = BLEDevice::getAdvertising();
  advertising->addServiceUUID("12345678-1234-1234-1234-1234567890ab");
  advertising->start();
  Serial.println("ADV_ON");
}

void loop() {
  Serial.println("ALIVE");
  delay(1000);
}
