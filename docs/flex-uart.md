# Flex UART transport

Flex runs private labwired.part/v1 descriptors with behavior.primitive: uart_device.
It constructs the same DeclarativeUartDevice used on the MCU path. Protocol parsing,
variables, checksums, delayed responses and stimulus slots stay in that descriptor.
No device-specific protocol implementation is added to Flex.

A manifest declares uart_buses with a name, baud_rate and devices. Each device has
an id, type, numeric config, optional input-channel-to-signal bindings, and optional
outputs mapping existing integer variables to observed signals. Variable signals
use unit count. A firmware read port must declare the same unit. Input channels retain
the descriptor's unit, including a scaled unit such as 0.1 V.

The optional direction_signal is Boolean: high enables controller transmission;
low enables device reception. A write while transmit is disabled, simultaneous
responders, a response while the controller is transmitting, unknown variables,
baud mismatch and receive-buffer overflow stop the run explicitly. The receive queue
holds at most 4,096 bytes. The byte trace keeps 8,192 events and reports dropped history.

## Portable ABI

- labwired.uart_configure(bus, baud)
- labwired.uart_write(bus, byte)
- labwired.uart_available(bus) -> i32
- labwired.uart_read(bus) -> i32, returning -1 for an empty queue
- labwired.console_available() -> i32
- labwired.console_read() -> i32

A UART write publishes one octet to all devices on that bus. The caller advances the
clock by one 8N1 character. Devices advance on fixed one-microsecond boundaries
of the shared Flex clock, independent of how the host partitions its calls. Reception is driven by actual model replies, never by
echoing a transmitted packet.

The browser binding exposes these methods plus uart_bus_id, uart_trace_snapshot
and bounded console_inject(bytes). Console input requires the explicit manifest
capability `console: {name: serial, input: true}`. The default is output only:
`console_inject`, `console_available` and `console_read` all reject with
`Flex console input requires console.input: true` when `input` is absent or false.
The false/default field is omitted when a manifest is serialized, and output-only
run reports retain `input_to_firmware` in their unmodeled scope. Output capture is
unchanged. Enabled console input has no modeled USB latency or UART baud. Injection over the 4,096-byte limit fails
atomically.

## Scope

This is functional byte transport, not electrical or register-level UART simulation.
Only 8N1 characters and device-paced descriptors are supported. UART inputs and
direction must bind explicit write ports and remain held between host calls.
Internal co-simulation outputs cannot drive them in this increment; that needs
boundary interleaving. UART outputs likewise cannot feed internal cosim/bus/sink
consumers yet. An external plant must declare its feedback sample schedule. Pad voltage, level shifting, line impedance,
edge waveforms, parity faults and MCU interrupt timing are not modeled. A collision
means multiple model replies in the same polling boundary; it is not a bus-voltage
solution. The descriptor's framing and response-delay assumptions remain visible.

Observed command variables are not measured motion. A motor or servo plant must
consume command outputs and supply measured telemetry through the declared input
channels before mechanical behavior can be claimed.

Run the generic regression target:
cargo test -p labwired-core --features flex-script --test flex_uart_functional

## Binary packet length fields

Length-framed UART descriptors use the same raw-byte matcher and checksum rules
as silence-framed devices. For example:

```yaml
frames:
  framing: length_field
  sync: [165, 90]
  length_field: {offset: 2, add: 3}
  max_bytes: 32
```

The unsigned octet at the zero-based offset gives the complete packet length
minus add. Complete packets dispatch immediately, including adjacent packets with
no idle gap. Optional sync octets discard preceding noise. A length outside the
buffer bound is discarded and synchronization resumes. Short packets do not
answer; the model retains their bytes until the declared length arrives. There
is no implied inter-byte timeout. No protocol-specific packet parser lives in
Flex; both MCU UART and Flex use this descriptor framing in DeclarativeUartDevice.
