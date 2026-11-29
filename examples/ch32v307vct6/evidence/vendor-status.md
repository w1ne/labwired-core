# CH32V307VCT6 vendor and buyability status

- Checked live on 2026-11-29 04:52 UTC in Chrome (LCSC page clock: Sun, Nov 29,
  12:52 GMT+8).
- Exact part: [WCH CH32V307VCT6, LCSC C2943979](https://www.lcsc.com/product-detail/C2943979.html).
  The rendered page showed `In-Stock: 1,745`, “1,745 In stock, ships now,” and
  `1+ $3.4469`. It displayed no NRND or discontinued marker. This is current
  distributor buyability evidence; LCSC does not state the manufacturer's
  lifecycle status.
- WCH's [live CH32V307 product page](https://www.wch-ic.com/products/CH32V307.html)
  lists QingKe V4F up to 144 MHz, hardware floating point, 64 KB SRAM, 256 KB
  flash, LQFP64/LQFP100 packages, and the CH32V307 datasheet and
  CH32FV2x_V3xRM reference manual. The page has no lifecycle field.
- Evaluation board: [WCH CH32V307V-EVT-R1, LCSC C2943980](https://www.lcsc.com/product-detail/C2943980.html).
  Checked live in Chrome at 2026-11-29 04:53 UTC. The rendered page showed
  `In-Stock: 1`, “1 In stock, ships now,” and `1+ $12.4816`; it displayed no
  NRND or discontinued marker.
- WCH's [CH32V30x Evaluation Board Reference](https://www.wch.cn/uploads/file/20220327/1648348521180114.pdf)
  identifies the CH32V307VCT6 as the board MCU and documents its USB, GPIO,
  USER key, LED header, and WCH-Link resources. WCH does not publish a
  lifecycle field for this evaluation board on the product page; the LCSC
  stock listing is buyability evidence, not a formal lifecycle status.
- Pin and polarity reference: [Zephyr's maintained CH32V307V-EVT-R1 board page](https://docs.zephyrproject.org/latest/boards/wch/ch32v307v_evt_r1/doc/index.html)
  maps LED1 to PD0 and LED2 to PD1 and states that both need jumper wires
  between J3 and J4. Its [board DTS](https://raw.githubusercontent.com/zephyrproject-rtos/zephyr/main/boards/wch/ch32v307v_evt_r1/ch32v307v_evt_r1_common.dtsi)
  marks both LEDs active low.
- Board schematic: [OpenWCH CH32V307V-R1 schematic](https://github.com/openwch/ch32v307/blob/main/SCHPCB/CH32V307V-R1-1v0/SCH_PCB/CH32V307V-R1.pdf).
- Secondary lifecycle corroboration: [tryriscv.org's CH32V307VCT6 entry](https://tryriscv.org/en/mcu/wch-ch32v307vct6/)
  labels it “In production.” Its page says the data was last verified
  2026-11-04 and is extracted by AI from public sources; treat it as a
  secondary snapshot, not a live WCH lifecycle statement.
- Model references: CH32V307DS0 V3.9
  (https://www.wch-ic.com/download/file?id=356), Table 2-1-1 (100 pins:
  256 KB flash, 64 KB SRAM, 80 GPIO; configurable flash/SRAM split note);
  QingKeV4 Microprocessor Manual V1.5
  (https://www.wch-ic.com/download/file?id=367), Table 8-5 (FS at bits
  14:13; F instructions trap with FS=0), CSR list (`fflags` 0x001, `frm`
  0x002, `fcsr` 0x003), and section 3.4 note 3 (software saves floating-
  point registers across the hardware interrupt stack).
