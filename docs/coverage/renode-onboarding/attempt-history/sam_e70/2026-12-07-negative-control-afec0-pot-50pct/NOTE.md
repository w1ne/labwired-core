# Negative control: AFEC0 AD0 at 50 % instead of 25 % (2026-12-07)

Same firmware and system as the passing run. Only the smoke stimulus changed:
`pot_afec0_ad0` position 25.0 -> 50.0 (1650 mV instead of 825 mV).

Command (already-built CLI, smoke copied to /tmp with absolute paths):

    ./target/debug/labwired test --script /tmp/nc-same70/smoke.yaml \
        --output-dir /tmp/nc-same70/out --no-uart-stdout

Result: FAIL 6/8. The firmware reads `ad0=7ff` (round(4096 * 1650 / 3300) - 1
= 2047, Table 51-11 mid scale), so check bit 15 stays clear: summary
`0xE7007FFF`, not `0xE700FFFF`. The `uart_ordered` and `memory_value`
assertions fail. The AFEC0 line therefore depends on the converted voltage,
not on a constant.
