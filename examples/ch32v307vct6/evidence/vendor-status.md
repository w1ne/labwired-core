# CH32V307VCT6 vendor status

- Checked: 2026-11-28 21:28 UTC, live, in a new Chrome tab (LCSC pages
  render in JS). LCSC's page clock showed "Sun, Nov 29, 05:28:08 GMT+8".
- URL: https://www.lcsc.com/product-detail/C2943979.html
- Page text: "WCH CH32V307VCT6", "In-Stock: 1,745", "1,745 In stock, ships
  now", price break "1+ $ 3.4469". No "Not Recommended for New Designs" or
  "Discontinued" marker on the page.
- Evaluation board, same check: https://www.lcsc.com/product-detail/C2943980.html
  lists "WCH CH32V307V-EVT-R1", "In-Stock: 1", "1+ $ 12.4816".
- WCH product page: https://www.wch-ic.com/products/CH32V307.html, read live
  the same day: "QingKe V4F processor, up to 144MHz system frequency",
  "hardware floating point operation (FPU)", "64KB SRAM, 256KB Flash",
  "Package: LQFP64M, LQFP100", "Datasheet: CH32V307DS0.PDF,
  CH32FV2x_V3xRM.PDF". The page has no lifecycle field. The distributor
  listing is the buyability evidence; this is not a WCH lifecycle claim.
- Refreshed: 2026-11-29. WCH's live product page still lists CH32V307VCT6
  and its QingKe V4F/FPU features:
  https://www.wch-ic.com/products/CH32V307.html. It still has no lifecycle
  field, so this is not an explicit WCH "In Production" classification.
- Buyability checked 2026-11-29: LCSC's WCH MCU catalog
  (https://www.lcsc.com/brand/941-271.html) lists CH32V307VCT6 / C2943979
  at "1,745 In Stock" and 1+ $3.4469 (catalog result crawled today).
- Secondary lifecycle corroboration: https://tryriscv.org/en/mcu/wch-ch32v307vct6/
  lists the part as "In production" (checked 2026-11-29). This is an
  independent directory, not a WCH lifecycle statement.
- Documents read for the model:
  - CH32V307DS0 V3.9 (https://www.wch-ic.com/download/file?id=356):
    Table 2-1-1 (100 pins: 256K flash, 64K SRAM, 80 GPIO ports, note 1 on
    the configurable flash/SRAM split).
  - QingKeV4 Microprocessor Manual V1.5
    (https://www.wch-ic.com/download/file?id=367): Table 8-5 (mstatus: FS at
    bits 14:13, bits 31:15 reserved; FS = 0 makes a floating-point
    instruction raise an exception, FS = 1 or 2 becomes 3 when one runs),
    the CSR list (fflags 0x001, frm 0x002, fcsr 0x003) and section 3.4 note
    3 (with the hardware stack, the compiler still saves and restores the
    floating-point registers in software).
