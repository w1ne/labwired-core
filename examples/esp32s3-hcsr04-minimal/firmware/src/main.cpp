#include <Arduino.h>

namespace {
constexpr uint8_t kTriggerPin = 4;
constexpr uint8_t kEchoPin = 5;
constexpr uint32_t kEchoTimeoutUs = 8000;
constexpr uint32_t kSampleIntervalMs = 60;

uint32_t measureEchoMicroseconds() {
  digitalWrite(kTriggerPin, LOW);
  delayMicroseconds(2);
  digitalWrite(kTriggerPin, HIGH);
  delayMicroseconds(10);
  digitalWrite(kTriggerPin, LOW);

  return pulseIn(kEchoPin, HIGH, kEchoTimeoutUs);
}
} // namespace

void setup() {
  Serial.begin(115200);
  pinMode(kTriggerPin, OUTPUT);
  pinMode(kEchoPin, INPUT);
  digitalWrite(kTriggerPin, LOW);
  Serial.println("SONAR_READY");
}

void loop() {
  const uint32_t echoUs = measureEchoMicroseconds();
  if (echoUs == 0) {
    Serial.println("SONAR_TIMEOUT");
  } else {
    // HC-SR04 echo width is approximately 58 microseconds per centimetre.
    const uint32_t distanceCm = (echoUs + 29) / 58;
    Serial.printf("SONAR_CM=%lu\n", static_cast<unsigned long>(distanceCm));
  }
  delay(kSampleIntervalMs);
}
