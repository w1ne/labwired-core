# i.MX RT1064 DTCM smoke test

Run `cargo test -p labwired-core --test gates test_imxrt1064_teensy41_smoke_survival`.
The historical ELF filename includes Teensy 4.1. This test loads the RT1064
profile, checks the program counter in DTCM and expects `OK` on LPUART6.
It does not cover external flash boot or physical pin timing.

For the MIMXRT1062 board, use the [Teensy 4.1 system](teensy-41.md).
