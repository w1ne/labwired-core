#include <Arduino.h>
#include <BLEDevice.h>
#include <BLEScan.h>

static uint8_t tag;
static uint8_t counter;

class ScanCallbacks : public BLEAdvertisedDeviceCallbacks {
  void onResult(BLEAdvertisedDevice device) override {
    const auto data = device.getManufacturerData();
    if (data.size() != 4 || uint8_t(data[0]) != 0xe5 || uint8_t(data[1]) != 0x02 ||
        uint8_t(data[2]) == tag)
      return;
    // The dual-run tests stop on the counter plus LF. Print the address
    // first so a UART poll cannot stop mid-address.
    Serial.printf("PEER tag=%u from=%s val=%u\n", uint8_t(data[2]),
                  device.getAddress().toString().c_str(), uint8_t(data[3]));
  }
};

static void publish() {
  const uint8_t bytes[] = {0xe5, 0x02, tag, counter};
  BLEAdvertisementData data;
  data.setManufacturerData(std::string(reinterpret_cast<const char *>(bytes), sizeof(bytes)));
  auto *advertising = BLEDevice::getAdvertising();
  advertising->stop();
  advertising->setAdvertisementData(data);
  advertising->start();
}

void setup() {
  Serial.begin(115200);
  BLEDevice::init("lw-node");
  Serial.println("BLE_INIT_OK");
  tag = (*BLEDevice::getAddress().getNative())[5];
  Serial.printf("MYTAG %u\n", tag);
  publish();
  Serial.println("ADV_ON");

  auto *scan = BLEDevice::getScan();
  // Deliver repeated advertisements from a peer, including changing counters.
  scan->setAdvertisedDeviceCallbacks(new ScanCallbacks(), true);
  scan->setActiveScan(false);
  scan->setInterval(100);
  scan->setWindow(80);
  scan->start(0, nullptr, false);
  Serial.println("SCAN_ON");
}

void loop() {
  ++counter;
  publish();
  Serial.printf("TICK %u\n", counter);
  delay(700);
}
