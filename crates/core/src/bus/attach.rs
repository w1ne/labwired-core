// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! I2C/SPI attach funnels and chip pad wiring.

use super::*;

/// ESP32-S3 UART instance names as `[programmatic, yaml]`. The programmatic
/// builder (`configure_xtensa_esp32s3`, used by every flash/ROM boot path)
/// registers `uart0_s3`/`uart1_s3`/`uart2_s3`; a yaml-built bus and every run
/// manifest (`debug_uart: uart0`) spell them without the suffix. Both are the
/// same silicon block, so every lookup by name accepts both.
pub(crate) const ESP32S3_UART_INSTANCE_NAMES: [[&str; 2]; 3] = [
    ["uart0_s3", "uart0"],
    ["uart1_s3", "uart1"],
    ["uart2_s3", "uart2"],
];

/// One STM32 V2 timer channel pad: `(timer, port, pin, AF, channel 0-based,
/// func)`.
type TimerAfPad = (&'static str, char, u8, u8, u8, &'static str);

/// AT32F421 timer channel pads (RM_AT32F421 V2.05 Tables 6-1 and 6-2,
/// GPIOx_MUX* multiplexed functions): TMR1 CH1..3 on PA8..PA10 (MUX2), TMR3
/// CH1..4 on PA6/PA7/PB0/PB1 and CH1/CH2 on PB4/PB5 (MUX1). Only pads bonded
/// on the QFN28 package are listed; TMR14..17 and complementary CHxN pads
/// are not routed yet. Selected by `pad_map: at32f421`.
const AT32F421_TIMER_PADS: &[TimerAfPad] = &[
    ("tim1", 'a', 8, 2, 0, "TMR1_CH1"),
    ("tim1", 'a', 9, 2, 1, "TMR1_CH2"),
    ("tim1", 'a', 10, 2, 2, "TMR1_CH3"),
    ("tim3", 'a', 6, 1, 0, "TMR3_CH1"),
    ("tim3", 'a', 7, 1, 1, "TMR3_CH2"),
    ("tim3", 'b', 0, 1, 2, "TMR3_CH3"),
    ("tim3", 'b', 1, 1, 3, "TMR3_CH4"),
    ("tim3", 'b', 4, 1, 0, "TMR3_CH1"),
    ("tim3", 'b', 5, 1, 1, "TMR3_CH2"),
];

/// F4 timer channel pads (STM32F401 DS9716 / F411 DS10314 / F405-7 DS8626
/// "Alternate function mapping": AF1 = TIM1/TIM2, AF2 = TIM3/TIM4/TIM5, AF3 =
/// TIM9/TIM10/TIM11), for timers declaring `input_capture: stm32f4`. Shared by
/// the capture (input) and output passes.
const STM32F4_TIMER_PADS: &[TimerAfPad] = &[
    ("tim1", 'a', 8, 1, 0, "TIM1_CH1"),
    ("tim1", 'a', 9, 1, 1, "TIM1_CH2"),
    ("tim1", 'a', 10, 1, 2, "TIM1_CH3"),
    ("tim1", 'a', 11, 1, 3, "TIM1_CH4"),
    ("tim1", 'e', 9, 1, 0, "TIM1_CH1"),
    ("tim1", 'e', 11, 1, 1, "TIM1_CH2"),
    ("tim1", 'e', 13, 1, 2, "TIM1_CH3"),
    ("tim1", 'e', 14, 1, 3, "TIM1_CH4"),
    ("tim2", 'a', 0, 1, 0, "TIM2_CH1"),
    ("tim2", 'a', 5, 1, 0, "TIM2_CH1"),
    ("tim2", 'a', 15, 1, 0, "TIM2_CH1"),
    ("tim2", 'a', 1, 1, 1, "TIM2_CH2"),
    ("tim2", 'b', 3, 1, 1, "TIM2_CH2"),
    ("tim2", 'a', 2, 1, 2, "TIM2_CH3"),
    ("tim2", 'b', 10, 1, 2, "TIM2_CH3"),
    ("tim2", 'a', 3, 1, 3, "TIM2_CH4"),
    ("tim3", 'a', 6, 2, 0, "TIM3_CH1"),
    ("tim3", 'b', 4, 2, 0, "TIM3_CH1"),
    ("tim3", 'c', 6, 2, 0, "TIM3_CH1"),
    ("tim3", 'a', 7, 2, 1, "TIM3_CH2"),
    ("tim3", 'b', 5, 2, 1, "TIM3_CH2"),
    ("tim3", 'c', 7, 2, 1, "TIM3_CH2"),
    ("tim3", 'b', 0, 2, 2, "TIM3_CH3"),
    ("tim3", 'c', 8, 2, 2, "TIM3_CH3"),
    ("tim3", 'b', 1, 2, 3, "TIM3_CH4"),
    ("tim3", 'c', 9, 2, 3, "TIM3_CH4"),
    ("tim4", 'b', 6, 2, 0, "TIM4_CH1"),
    ("tim4", 'd', 12, 2, 0, "TIM4_CH1"),
    ("tim4", 'b', 7, 2, 1, "TIM4_CH2"),
    ("tim4", 'd', 13, 2, 1, "TIM4_CH2"),
    ("tim4", 'b', 8, 2, 2, "TIM4_CH3"),
    ("tim4", 'd', 14, 2, 2, "TIM4_CH3"),
    ("tim4", 'b', 9, 2, 3, "TIM4_CH4"),
    ("tim4", 'd', 15, 2, 3, "TIM4_CH4"),
    ("tim5", 'a', 0, 2, 0, "TIM5_CH1"),
    ("tim5", 'a', 1, 2, 1, "TIM5_CH2"),
    ("tim5", 'a', 2, 2, 2, "TIM5_CH3"),
    ("tim5", 'a', 3, 2, 3, "TIM5_CH4"),
    ("tim9", 'a', 2, 3, 0, "TIM9_CH1"),
    ("tim9", 'a', 3, 3, 1, "TIM9_CH2"),
    ("tim9", 'e', 5, 3, 0, "TIM9_CH1"),
    ("tim9", 'e', 6, 3, 1, "TIM9_CH2"),
    ("tim10", 'b', 8, 3, 0, "TIM10_CH1"),
    ("tim11", 'b', 9, 3, 0, "TIM11_CH1"),
];

/// STM32G0 timer channel pads, selected by the timer's `pad_map: stm32g0`.
/// Read off stm32duino's `PinMap_TIM` for the G071R/G081R variant
/// (`variants/STM32G0xx/G071R(6-8)T_G071RB(I-T)_G081RB(I-T)/PeripheralPins.c`,
/// generated from ST's open pin data): TIM2 on AF2, TIM3 on AF1. A G0 moves
/// TIM2/TIM3 off the F4 AF numbers, so the F4 table must not be guessed here.
const STM32G0_TIMER_PADS: &[TimerAfPad] = &[
    ("tim2", 'a', 0, 2, 0, "TIM2_CH1"),
    ("tim2", 'a', 5, 2, 0, "TIM2_CH1"),
    ("tim2", 'a', 15, 2, 0, "TIM2_CH1"),
    ("tim2", 'c', 4, 2, 0, "TIM2_CH1"),
    ("tim2", 'a', 1, 2, 1, "TIM2_CH2"),
    ("tim2", 'b', 3, 2, 1, "TIM2_CH2"),
    ("tim2", 'c', 5, 2, 1, "TIM2_CH2"),
    ("tim2", 'a', 2, 2, 2, "TIM2_CH3"),
    ("tim2", 'b', 10, 2, 2, "TIM2_CH3"),
    ("tim2", 'c', 6, 2, 2, "TIM2_CH3"),
    ("tim2", 'a', 3, 2, 3, "TIM2_CH4"),
    ("tim2", 'b', 11, 2, 3, "TIM2_CH4"),
    ("tim2", 'c', 7, 2, 3, "TIM2_CH4"),
    ("tim3", 'a', 6, 1, 0, "TIM3_CH1"),
    ("tim3", 'b', 4, 1, 0, "TIM3_CH1"),
    ("tim3", 'c', 6, 1, 0, "TIM3_CH1"),
    ("tim3", 'a', 7, 1, 1, "TIM3_CH2"),
    ("tim3", 'b', 5, 1, 1, "TIM3_CH2"),
    ("tim3", 'c', 7, 1, 1, "TIM3_CH2"),
    ("tim3", 'b', 0, 1, 2, "TIM3_CH3"),
    ("tim3", 'c', 8, 1, 2, "TIM3_CH3"),
    ("tim3", 'b', 1, 1, 3, "TIM3_CH4"),
    ("tim3", 'c', 9, 1, 3, "TIM3_CH4"),
];

/// STM32C0 timer channel pads, selected by the timer's `pad_map: stm32c0`.
/// Read off stm32duino's `PinMap_TIM` for the C031C variant
/// (`variants/STM32C0xx/C031C(4-6)(T-U)/PeripheralPins.c`, generated from
/// ST's open pin data), complementary (CHxN) and remapped `_R` pads omitted.
/// The C0 moves TIM1 off the F4/G0 AF numbers (PA5 = TIM1_CH1 on AF5), so no
/// other family's table may be reused here.
const STM32C0_TIMER_PADS: &[TimerAfPad] = &[
    ("tim1", 'a', 0, 5, 0, "TIM1_CH1"),
    ("tim16", 'a', 0, 2, 0, "TIM16_CH1"),
    ("tim1", 'a', 1, 5, 1, "TIM1_CH2"),
    ("tim17", 'a', 1, 2, 0, "TIM17_CH1"),
    ("tim1", 'a', 2, 5, 2, "TIM1_CH3"),
    ("tim1", 'a', 3, 5, 3, "TIM1_CH4"),
    ("tim14", 'a', 4, 4, 0, "TIM14_CH1"),
    ("tim1", 'a', 5, 5, 0, "TIM1_CH1"),
    ("tim3", 'a', 6, 1, 0, "TIM3_CH1"),
    ("tim16", 'a', 6, 5, 0, "TIM16_CH1"),
    ("tim3", 'a', 7, 1, 1, "TIM3_CH2"),
    ("tim14", 'a', 7, 4, 0, "TIM14_CH1"),
    ("tim17", 'a', 7, 5, 0, "TIM17_CH1"),
    ("tim1", 'a', 8, 2, 0, "TIM1_CH1"),
    ("tim3", 'a', 8, 11, 2, "TIM3_CH3"),
    ("tim3", 'a', 8, 12, 3, "TIM3_CH4"),
    ("tim14", 'a', 8, 13, 0, "TIM14_CH1"),
    ("tim1", 'a', 9, 2, 1, "TIM1_CH2"),
    ("tim1", 'a', 10, 2, 2, "TIM1_CH3"),
    ("tim1", 'a', 11, 2, 3, "TIM1_CH4"),
    ("tim1", 'a', 14, 10, 0, "TIM1_CH1"),
    ("tim1", 'a', 15, 2, 0, "TIM1_CH1"),
    ("tim3", 'b', 0, 1, 2, "TIM3_CH3"),
    ("tim3", 'b', 1, 1, 3, "TIM3_CH4"),
    ("tim14", 'b', 1, 0, 0, "TIM14_CH1"),
    ("tim1", 'b', 3, 1, 1, "TIM1_CH2"),
    ("tim3", 'b', 3, 3, 1, "TIM3_CH2"),
    ("tim3", 'b', 4, 1, 0, "TIM3_CH1"),
    ("tim3", 'b', 5, 1, 1, "TIM3_CH2"),
    ("tim3", 'b', 5, 3, 2, "TIM3_CH3"),
    ("tim1", 'b', 6, 11, 1, "TIM1_CH2"),
    ("tim1", 'b', 6, 1, 2, "TIM1_CH3"),
    ("tim3", 'b', 6, 12, 0, "TIM3_CH1"),
    ("tim3", 'b', 6, 13, 1, "TIM3_CH2"),
    ("tim3", 'b', 6, 3, 2, "TIM3_CH3"),
    ("tim1", 'b', 7, 1, 3, "TIM1_CH4"),
    ("tim3", 'b', 7, 11, 0, "TIM3_CH1"),
    ("tim3", 'b', 7, 3, 3, "TIM3_CH4"),
    ("tim16", 'b', 7, 10, 0, "TIM16_CH1"),
    ("tim3", 'b', 8, 3, 0, "TIM3_CH1"),
    ("tim16", 'b', 8, 2, 0, "TIM16_CH1"),
    ("tim3", 'b', 9, 3, 1, "TIM3_CH2"),
    ("tim17", 'b', 9, 2, 0, "TIM17_CH1"),
    ("tim3", 'c', 6, 1, 0, "TIM3_CH1"),
    ("tim3", 'c', 7, 1, 1, "TIM3_CH2"),
    ("tim3", 'c', 14, 11, 1, "TIM3_CH2"),
    ("tim17", 'c', 14, 10, 0, "TIM17_CH1"),
    ("tim3", 'c', 15, 3, 2, "TIM3_CH3"),
    ("tim16", 'd', 0, 2, 0, "TIM16_CH1"),
    ("tim17", 'd', 1, 2, 0, "TIM17_CH1"),
    ("tim14", 'f', 0, 2, 0, "TIM14_CH1"),
    ("tim1", 'f', 2, 1, 3, "TIM1_CH4"),
];

/// STM32G4 timer channel pads, selected by the timer's `pad_map: stm32g4`.
/// Read off stm32duino's `PinMap_TIM` for the G474R variant
/// (`variants/STM32G4xx/G473R(B-C)T_G473RETx(Z)_G474R(B-C-E)T_G483RET_G484RET/PeripheralPins.c`):
/// TIM2 on AF1 (AF10 for PA9/PA10), TIM3 on AF2 (AF10 for PB7).
const STM32G4_TIMER_PADS: &[TimerAfPad] = &[
    ("tim1", 'a', 8, 6, 0, "TIM1_CH1"),
    ("tim2", 'a', 0, 1, 0, "TIM2_CH1"),
    ("tim2", 'a', 5, 1, 0, "TIM2_CH1"),
    ("tim2", 'a', 15, 1, 0, "TIM2_CH1"),
    ("tim2", 'a', 1, 1, 1, "TIM2_CH2"),
    ("tim2", 'b', 3, 1, 1, "TIM2_CH2"),
    ("tim2", 'a', 2, 1, 2, "TIM2_CH3"),
    ("tim2", 'a', 9, 10, 2, "TIM2_CH3"),
    ("tim2", 'b', 10, 1, 2, "TIM2_CH3"),
    ("tim2", 'a', 3, 1, 3, "TIM2_CH4"),
    ("tim2", 'a', 10, 10, 3, "TIM2_CH4"),
    ("tim2", 'b', 11, 1, 3, "TIM2_CH4"),
    ("tim3", 'a', 6, 2, 0, "TIM3_CH1"),
    ("tim3", 'b', 4, 2, 0, "TIM3_CH1"),
    ("tim3", 'c', 6, 2, 0, "TIM3_CH1"),
    ("tim3", 'a', 4, 2, 1, "TIM3_CH2"),
    ("tim3", 'a', 7, 2, 1, "TIM3_CH2"),
    ("tim3", 'b', 5, 2, 1, "TIM3_CH2"),
    ("tim3", 'c', 7, 2, 1, "TIM3_CH2"),
    ("tim3", 'b', 0, 2, 2, "TIM3_CH3"),
    ("tim3", 'c', 8, 2, 2, "TIM3_CH3"),
    ("tim3", 'b', 1, 2, 3, "TIM3_CH4"),
    ("tim3", 'b', 7, 10, 3, "TIM3_CH4"),
    ("tim3", 'c', 9, 2, 3, "TIM3_CH4"),
];

/// STM32G4 TIM1 complementary outputs, selected by `pad_map: stm32g4`.
/// Read off stm32duino's `PinMap_TIM` for the G431R and G474R variants
/// (`variants/STM32G4xx/G431R(6-8)(I-T)_G431RB(I-T)x(Z)_G441RB(I-T)/` and
/// `G473R(B-C)T_G473RETx(Z)_G474R(B-C-E)T_G483RET_G484RET/PeripheralPins.c`
/// agree row for row): AF6, except PB15/PC13 on AF4 and PB9 on AF12.
/// Native timer wire indices 4..6 are CH1N..CH3N. TIM1_CH4N (PC5 AF6) has
/// no timer wire and is left out. Output-only: the capture pass also binds
/// these rows, but the timer drops capture edges on `ti >= 4`.
const STM32G4_COMPLEMENTARY_PADS: &[TimerAfPad] = &[
    ("tim1", 'a', 7, 6, 4, "TIM1_CH1N"),
    ("tim1", 'a', 11, 6, 4, "TIM1_CH1N"),
    ("tim1", 'b', 13, 6, 4, "TIM1_CH1N"),
    ("tim1", 'c', 13, 4, 4, "TIM1_CH1N"),
    ("tim1", 'a', 12, 6, 5, "TIM1_CH2N"),
    ("tim1", 'b', 0, 6, 5, "TIM1_CH2N"),
    ("tim1", 'b', 14, 6, 5, "TIM1_CH2N"),
    ("tim1", 'b', 1, 6, 6, "TIM1_CH3N"),
    ("tim1", 'b', 9, 12, 6, "TIM1_CH3N"),
    ("tim1", 'b', 15, 4, 6, "TIM1_CH3N"),
    ("tim1", 'f', 0, 6, 6, "TIM1_CH3N"),
];

/// STM32L0 timer channel pads, selected by the timer's `pad_map: stm32l0`.
/// Read off stm32duino's `PinMap_TIM` for the L072R/L073R variant
/// (`variants/STM32L0xx/L072R(B-Z)T_L073R(B-Z)T_L083R(B-Z)T/PeripheralPins.c`):
/// TIM2 on AF2 (AF5 for PA5/PA15), TIM3 on AF2 (AF4 for PB5).
/// Only TIM1-TIM5 OCx rows; the complementary OCxN pads are not generated
/// by the timer model, so they are left out.
const STM32L0_TIMER_PADS: &[TimerAfPad] = &[
    ("tim2", 'a', 0, 2, 0, "TIM2_CH1"),
    ("tim2", 'a', 5, 5, 0, "TIM2_CH1"),
    ("tim2", 'a', 15, 5, 0, "TIM2_CH1"),
    ("tim2", 'a', 1, 2, 1, "TIM2_CH2"),
    ("tim2", 'b', 3, 2, 1, "TIM2_CH2"),
    ("tim2", 'a', 2, 2, 2, "TIM2_CH3"),
    ("tim2", 'b', 10, 2, 2, "TIM2_CH3"),
    ("tim2", 'a', 3, 2, 3, "TIM2_CH4"),
    ("tim2", 'b', 11, 2, 3, "TIM2_CH4"),
    ("tim3", 'a', 6, 2, 0, "TIM3_CH1"),
    ("tim3", 'b', 4, 2, 0, "TIM3_CH1"),
    ("tim3", 'c', 6, 2, 0, "TIM3_CH1"),
    ("tim3", 'a', 7, 2, 1, "TIM3_CH2"),
    ("tim3", 'b', 5, 4, 1, "TIM3_CH2"),
    ("tim3", 'c', 7, 2, 1, "TIM3_CH2"),
    ("tim3", 'b', 0, 2, 2, "TIM3_CH3"),
    ("tim3", 'c', 8, 2, 2, "TIM3_CH3"),
    ("tim3", 'b', 1, 2, 3, "TIM3_CH4"),
    ("tim3", 'c', 9, 2, 3, "TIM3_CH4"),
];

/// STM32L4 timer channel pads, selected by the timer's `pad_map: stm32l4`.
/// Read off stm32duino's `PinMap_TIM` for the L476R variant
/// (`variants/STM32L4xx/L475R(C-E-G)T_L476R(C-E-G)T_L486RGT/PeripheralPins.c`):
/// TIM1/TIM2 on AF1, TIM3/TIM4/TIM5 on AF2.
/// Main OCx rows shared by capture and output routing. Complementary outputs
/// have no TIx input path and are listed separately below.
const STM32L4_TIMER_PADS: &[TimerAfPad] = &[
    ("tim1", 'a', 8, 1, 0, "TIM1_CH1"),
    ("tim1", 'a', 9, 1, 1, "TIM1_CH2"),
    ("tim1", 'a', 10, 1, 2, "TIM1_CH3"),
    ("tim1", 'a', 11, 1, 3, "TIM1_CH4"),
    ("tim2", 'a', 0, 1, 0, "TIM2_CH1"),
    ("tim2", 'a', 5, 1, 0, "TIM2_CH1"),
    ("tim2", 'a', 15, 1, 0, "TIM2_CH1"),
    ("tim2", 'a', 1, 1, 1, "TIM2_CH2"),
    ("tim2", 'b', 3, 1, 1, "TIM2_CH2"),
    ("tim2", 'a', 2, 1, 2, "TIM2_CH3"),
    ("tim2", 'b', 10, 1, 2, "TIM2_CH3"),
    ("tim2", 'a', 3, 1, 3, "TIM2_CH4"),
    ("tim2", 'b', 11, 1, 3, "TIM2_CH4"),
    ("tim3", 'a', 6, 2, 0, "TIM3_CH1"),
    ("tim3", 'b', 4, 2, 0, "TIM3_CH1"),
    ("tim3", 'c', 6, 2, 0, "TIM3_CH1"),
    ("tim3", 'a', 7, 2, 1, "TIM3_CH2"),
    ("tim3", 'b', 5, 2, 1, "TIM3_CH2"),
    ("tim3", 'c', 7, 2, 1, "TIM3_CH2"),
    ("tim3", 'b', 0, 2, 2, "TIM3_CH3"),
    ("tim3", 'c', 8, 2, 2, "TIM3_CH3"),
    ("tim3", 'b', 1, 2, 3, "TIM3_CH4"),
    ("tim3", 'c', 9, 2, 3, "TIM3_CH4"),
    ("tim4", 'b', 6, 2, 0, "TIM4_CH1"),
    ("tim4", 'b', 7, 2, 1, "TIM4_CH2"),
    ("tim4", 'b', 8, 2, 2, "TIM4_CH3"),
    ("tim4", 'b', 9, 2, 3, "TIM4_CH4"),
    ("tim5", 'a', 0, 2, 0, "TIM5_CH1"),
    ("tim5", 'a', 1, 2, 1, "TIM5_CH2"),
    ("tim5", 'a', 2, 2, 2, "TIM5_CH3"),
    ("tim5", 'a', 3, 2, 3, "TIM5_CH4"),
];

/// Output-only routes from STM32L476 DS10198 Rev 11, table 17. Native timer
/// wire indices 4..6 are CH1N..CH3N. These must never enter the TIx capture map.
const STM32L4_COMPLEMENTARY_PADS: &[TimerAfPad] = &[
    ("tim1", 'a', 7, 1, 4, "TIM1_CH1N"),
    ("tim1", 'b', 13, 1, 4, "TIM1_CH1N"),
    ("tim1", 'e', 8, 1, 4, "TIM1_CH1N"),
    ("tim1", 'b', 0, 1, 5, "TIM1_CH2N"),
    ("tim1", 'b', 14, 1, 5, "TIM1_CH2N"),
    ("tim1", 'e', 10, 1, 5, "TIM1_CH2N"),
    ("tim1", 'b', 1, 1, 6, "TIM1_CH3N"),
    ("tim1", 'b', 15, 1, 6, "TIM1_CH3N"),
    ("tim1", 'e', 12, 1, 6, "TIM1_CH3N"),
];

/// STM32WB timer channel pads, selected by the timer's `pad_map: stm32wb`.
/// Read off stm32duino's `PinMap_TIM` for the WB55R variant
/// (`variants/STM32WBxx/WB55R(C-E-G)V/PeripheralPins.c`):
/// TIM1/TIM2 on AF1; no TIM3-5 on a WB55.
/// Only TIM1-TIM5 OCx rows; the complementary OCxN pads are not generated
/// by the timer model, so they are left out.
const STM32WB_TIMER_PADS: &[TimerAfPad] = &[
    ("tim1", 'a', 8, 1, 0, "TIM1_CH1"),
    ("tim1", 'a', 9, 1, 1, "TIM1_CH2"),
    ("tim1", 'a', 10, 1, 2, "TIM1_CH3"),
    ("tim1", 'a', 11, 1, 3, "TIM1_CH4"),
    ("tim2", 'a', 0, 1, 0, "TIM2_CH1"),
    ("tim2", 'a', 5, 1, 0, "TIM2_CH1"),
    ("tim2", 'a', 15, 1, 0, "TIM2_CH1"),
    ("tim2", 'a', 1, 1, 1, "TIM2_CH2"),
    ("tim2", 'b', 3, 1, 1, "TIM2_CH2"),
    ("tim2", 'a', 2, 1, 2, "TIM2_CH3"),
    ("tim2", 'b', 10, 1, 2, "TIM2_CH3"),
    ("tim2", 'a', 3, 1, 3, "TIM2_CH4"),
    ("tim2", 'b', 11, 1, 3, "TIM2_CH4"),
];

/// STM32WBA timer channel pads, selected by the timer's `pad_map: stm32wba`.
/// Read off stm32duino's `PinMap_TIM` for the WBA52C variant
/// (`variants/STM32WBAxx/WBA52C(E-G)U_WBA54C(E-G)U/PeripheralPins.c`):
/// TIM1/TIM2 on AF1, TIM3 on AF2, on a pinout unlike any other family here.
/// Only TIM1-TIM5 OCx rows; the complementary OCxN pads are not generated
/// by the timer model, so they are left out.
const STM32WBA_TIMER_PADS: &[TimerAfPad] = &[
    ("tim1", 'a', 11, 1, 0, "TIM1_CH1"),
    ("tim1", 'b', 8, 1, 0, "TIM1_CH1"),
    ("tim1", 'a', 12, 1, 1, "TIM1_CH2"),
    ("tim1", 'b', 4, 1, 2, "TIM1_CH3"),
    ("tim1", 'b', 3, 1, 3, "TIM1_CH4"),
    ("tim2", 'a', 5, 1, 0, "TIM2_CH1"),
    ("tim2", 'b', 6, 1, 0, "TIM2_CH1"),
    ("tim2", 'b', 12, 1, 0, "TIM2_CH1"),
    ("tim2", 'a', 8, 1, 1, "TIM2_CH2"),
    ("tim2", 'a', 7, 1, 2, "TIM2_CH3"),
    ("tim2", 'a', 6, 1, 3, "TIM2_CH4"),
    ("tim3", 'a', 2, 2, 0, "TIM3_CH1"),
    ("tim3", 'a', 10, 2, 0, "TIM3_CH1"),
    ("tim3", 'b', 5, 2, 0, "TIM3_CH1"),
    ("tim3", 'a', 1, 2, 1, "TIM3_CH2"),
    ("tim3", 'a', 9, 2, 1, "TIM3_CH2"),
    ("tim3", 'a', 0, 2, 2, "TIM3_CH3"),
    ("tim3", 'b', 14, 2, 2, "TIM3_CH3"),
    ("tim3", 'b', 9, 2, 3, "TIM3_CH4"),
    ("tim3", 'b', 13, 2, 3, "TIM3_CH4"),
];

/// STM32U5 timer channel pads, selected by the timer's `pad_map: stm32u5`.
/// Read off stm32duino's `PinMap_TIM` for the U575Z variant
/// (`variants/STM32U5xx/U575Z(G-I)TxQ_U585ZITxQ/PeripheralPins.c`):
/// TIM1/TIM2 on AF1, TIM3/TIM4/TIM5 on AF2.
/// The U545R variant's rows are a subset of these.
/// Only TIM1-TIM5 OCx rows; the complementary OCxN pads are not generated
/// by the timer model, so they are left out.
const STM32U5_TIMER_PADS: &[TimerAfPad] = &[
    ("tim1", 'a', 8, 1, 0, "TIM1_CH1"),
    ("tim1", 'e', 9, 1, 0, "TIM1_CH1"),
    ("tim1", 'a', 9, 1, 1, "TIM1_CH2"),
    ("tim1", 'e', 11, 1, 1, "TIM1_CH2"),
    ("tim1", 'a', 10, 1, 2, "TIM1_CH3"),
    ("tim1", 'e', 13, 1, 2, "TIM1_CH3"),
    ("tim1", 'a', 11, 1, 3, "TIM1_CH4"),
    ("tim1", 'e', 14, 1, 3, "TIM1_CH4"),
    ("tim2", 'a', 0, 1, 0, "TIM2_CH1"),
    ("tim2", 'a', 5, 1, 0, "TIM2_CH1"),
    ("tim2", 'a', 15, 1, 0, "TIM2_CH1"),
    ("tim2", 'a', 1, 1, 1, "TIM2_CH2"),
    ("tim2", 'b', 3, 1, 1, "TIM2_CH2"),
    ("tim2", 'a', 2, 1, 2, "TIM2_CH3"),
    ("tim2", 'b', 10, 1, 2, "TIM2_CH3"),
    ("tim2", 'a', 3, 1, 3, "TIM2_CH4"),
    ("tim2", 'b', 11, 1, 3, "TIM2_CH4"),
    ("tim3", 'a', 6, 2, 0, "TIM3_CH1"),
    ("tim3", 'b', 4, 2, 0, "TIM3_CH1"),
    ("tim3", 'c', 6, 2, 0, "TIM3_CH1"),
    ("tim3", 'e', 3, 2, 0, "TIM3_CH1"),
    ("tim3", 'a', 7, 2, 1, "TIM3_CH2"),
    ("tim3", 'b', 5, 2, 1, "TIM3_CH2"),
    ("tim3", 'c', 7, 2, 1, "TIM3_CH2"),
    ("tim3", 'e', 4, 2, 1, "TIM3_CH2"),
    ("tim3", 'b', 0, 2, 2, "TIM3_CH3"),
    ("tim3", 'c', 8, 2, 2, "TIM3_CH3"),
    ("tim3", 'e', 5, 2, 2, "TIM3_CH3"),
    ("tim3", 'b', 1, 2, 3, "TIM3_CH4"),
    ("tim3", 'c', 9, 2, 3, "TIM3_CH4"),
    ("tim3", 'e', 6, 2, 3, "TIM3_CH4"),
    ("tim4", 'b', 6, 2, 0, "TIM4_CH1"),
    ("tim4", 'd', 12, 2, 0, "TIM4_CH1"),
    ("tim4", 'b', 7, 2, 1, "TIM4_CH2"),
    ("tim4", 'd', 13, 2, 1, "TIM4_CH2"),
    ("tim4", 'b', 8, 2, 2, "TIM4_CH3"),
    ("tim4", 'd', 14, 2, 2, "TIM4_CH3"),
    ("tim4", 'b', 9, 2, 3, "TIM4_CH4"),
    ("tim4", 'd', 15, 2, 3, "TIM4_CH4"),
    ("tim5", 'a', 0, 2, 0, "TIM5_CH1"),
    ("tim5", 'f', 6, 2, 0, "TIM5_CH1"),
    ("tim5", 'a', 1, 2, 1, "TIM5_CH2"),
    ("tim5", 'f', 7, 2, 1, "TIM5_CH2"),
    ("tim5", 'a', 2, 2, 2, "TIM5_CH3"),
    ("tim5", 'f', 8, 2, 2, "TIM5_CH3"),
    ("tim5", 'a', 3, 2, 3, "TIM5_CH4"),
    ("tim5", 'f', 9, 2, 3, "TIM5_CH4"),
];

/// STM32H5 timer channel pads, selected by the timer's `pad_map: stm32h5`.
/// Read off stm32duino's `PinMap_TIM` for the H563Z variant
/// (`variants/STM32H5xx/H563Z(G-I)T_H573ZIT/PeripheralPins.c`):
/// TIM1/TIM2 on AF1,
/// TIM3/TIM4/TIM5 on AF2.
/// Only TIM1-TIM5 OCx rows; the complementary OCxN pads are not generated
/// by the timer model, so they are left out.
const STM32H5_TIMER_PADS: &[TimerAfPad] = &[
    ("tim1", 'a', 8, 1, 0, "TIM1_CH1"),
    ("tim1", 'e', 9, 1, 0, "TIM1_CH1"),
    ("tim1", 'a', 9, 1, 1, "TIM1_CH2"),
    ("tim1", 'e', 11, 1, 1, "TIM1_CH2"),
    ("tim1", 'a', 10, 1, 2, "TIM1_CH3"),
    ("tim1", 'e', 13, 1, 2, "TIM1_CH3"),
    ("tim1", 'a', 11, 1, 3, "TIM1_CH4"),
    ("tim1", 'e', 14, 1, 3, "TIM1_CH4"),
    ("tim2", 'a', 0, 1, 0, "TIM2_CH1"),
    ("tim2", 'a', 5, 1, 0, "TIM2_CH1"),
    ("tim2", 'a', 15, 1, 0, "TIM2_CH1"),
    ("tim2", 'a', 1, 1, 1, "TIM2_CH2"),
    ("tim2", 'b', 3, 1, 1, "TIM2_CH2"),
    ("tim2", 'a', 2, 1, 2, "TIM2_CH3"),
    ("tim2", 'b', 10, 1, 2, "TIM2_CH3"),
    ("tim2", 'a', 3, 1, 3, "TIM2_CH4"),
    ("tim2", 'c', 4, 1, 3, "TIM2_CH4"),
    ("tim3", 'a', 6, 2, 0, "TIM3_CH1"),
    ("tim3", 'b', 4, 2, 0, "TIM3_CH1"),
    ("tim3", 'c', 6, 2, 0, "TIM3_CH1"),
    ("tim3", 'a', 7, 2, 1, "TIM3_CH2"),
    ("tim3", 'b', 5, 2, 1, "TIM3_CH2"),
    ("tim3", 'c', 7, 2, 1, "TIM3_CH2"),
    ("tim3", 'b', 0, 2, 2, "TIM3_CH3"),
    ("tim3", 'c', 8, 2, 2, "TIM3_CH3"),
    ("tim3", 'b', 1, 2, 3, "TIM3_CH4"),
    ("tim3", 'c', 9, 2, 3, "TIM3_CH4"),
    ("tim4", 'b', 6, 2, 0, "TIM4_CH1"),
    ("tim4", 'd', 12, 2, 0, "TIM4_CH1"),
    ("tim4", 'b', 7, 2, 1, "TIM4_CH2"),
    ("tim4", 'd', 13, 2, 1, "TIM4_CH2"),
    ("tim4", 'b', 8, 2, 2, "TIM4_CH3"),
    ("tim4", 'd', 14, 2, 2, "TIM4_CH3"),
    ("tim4", 'b', 9, 2, 3, "TIM4_CH4"),
    ("tim4", 'c', 2, 2, 3, "TIM4_CH4"),
    ("tim4", 'd', 15, 2, 3, "TIM4_CH4"),
    ("tim5", 'a', 0, 2, 0, "TIM5_CH1"),
    ("tim5", 'a', 1, 2, 1, "TIM5_CH2"),
    ("tim5", 'a', 2, 2, 2, "TIM5_CH3"),
    ("tim5", 'a', 3, 2, 3, "TIM5_CH4"),
];

/// STM32H7 (RM0468: H723/H733/H725/H735/H730) timer channel pads, selected by
/// the timer's `pad_map: stm32h7`. Read off stm32duino's `PinMap_TIM` for the
/// H723Z variant (`variants/STM32H7xx/H723Z(E-G)T_H730ZBT_H733ZGT/PeripheralPins.c`):
/// TIM1/TIM2 on AF1, TIM3/TIM4 on AF2, TIM8 on AF3. The H5 table is close but
/// not equal: it carries PC4 TIM2_CH4 and PC2 TIM4_CH4, which the H7 lacks.
/// Only the OCx rows of the timers the H723/H735 descriptors declare; the
/// complementary OCxN pads are not generated by the timer model.
const STM32H7_TIMER_PADS: &[TimerAfPad] = &[
    ("tim1", 'a', 8, 1, 0, "TIM1_CH1"),
    ("tim1", 'e', 9, 1, 0, "TIM1_CH1"),
    ("tim1", 'a', 9, 1, 1, "TIM1_CH2"),
    ("tim1", 'e', 11, 1, 1, "TIM1_CH2"),
    ("tim1", 'a', 10, 1, 2, "TIM1_CH3"),
    ("tim1", 'e', 13, 1, 2, "TIM1_CH3"),
    ("tim1", 'a', 11, 1, 3, "TIM1_CH4"),
    ("tim1", 'e', 14, 1, 3, "TIM1_CH4"),
    ("tim2", 'a', 0, 1, 0, "TIM2_CH1"),
    ("tim2", 'a', 5, 1, 0, "TIM2_CH1"),
    ("tim2", 'a', 15, 1, 0, "TIM2_CH1"),
    ("tim2", 'a', 1, 1, 1, "TIM2_CH2"),
    ("tim2", 'b', 3, 1, 1, "TIM2_CH2"),
    ("tim2", 'a', 2, 1, 2, "TIM2_CH3"),
    ("tim2", 'b', 10, 1, 2, "TIM2_CH3"),
    ("tim2", 'a', 3, 1, 3, "TIM2_CH4"),
    ("tim2", 'b', 11, 1, 3, "TIM2_CH4"),
    ("tim3", 'a', 6, 2, 0, "TIM3_CH1"),
    ("tim3", 'b', 4, 2, 0, "TIM3_CH1"),
    ("tim3", 'c', 6, 2, 0, "TIM3_CH1"),
    ("tim3", 'a', 7, 2, 1, "TIM3_CH2"),
    ("tim3", 'b', 5, 2, 1, "TIM3_CH2"),
    ("tim3", 'c', 7, 2, 1, "TIM3_CH2"),
    ("tim3", 'b', 0, 2, 2, "TIM3_CH3"),
    ("tim3", 'c', 8, 2, 2, "TIM3_CH3"),
    ("tim3", 'b', 1, 2, 3, "TIM3_CH4"),
    ("tim3", 'c', 9, 2, 3, "TIM3_CH4"),
    ("tim4", 'b', 6, 2, 0, "TIM4_CH1"),
    ("tim4", 'd', 12, 2, 0, "TIM4_CH1"),
    ("tim4", 'b', 7, 2, 1, "TIM4_CH2"),
    ("tim4", 'd', 13, 2, 1, "TIM4_CH2"),
    ("tim4", 'b', 8, 2, 2, "TIM4_CH3"),
    ("tim4", 'd', 14, 2, 2, "TIM4_CH3"),
    ("tim4", 'b', 9, 2, 3, "TIM4_CH4"),
    ("tim4", 'd', 15, 2, 3, "TIM4_CH4"),
    ("tim8", 'c', 6, 3, 0, "TIM8_CH1"),
    ("tim8", 'c', 7, 3, 1, "TIM8_CH2"),
    ("tim8", 'c', 8, 3, 2, "TIM8_CH3"),
    ("tim8", 'c', 9, 3, 3, "TIM8_CH4"),
];

/// CH32V003 (WCH V00x) timer channel pads, selected by the timer's
/// `pad_map: wch_v00x`. Fixed map, no AF nibble: the WCH GPIO port has one
/// CFGLR word and the F1-style decode already answers "this pad is handed to
/// a peripheral". Pads are the default (non-remapped) map in the openwch
/// Arduino core's `variants/CH32V00x/CH32V003F4/PeripheralPins.c`, which is
/// generated from WCH's pin data and agrees with CH32V003DS0 V1.8 Table 2-1:
/// TIM1 CH1..4 = PD2/PA1/PC3/PC4, TIM2 CH1..4 = PD4/PD3/PC0/PD7.
/// The complementary TIM1 outputs (PD0/PA2/PD1) are separate silicon pins
/// with their own enable bits; this table routes only the main channels, so
/// a complementary pad stays a plain GPIO in the model. AFIO remaps are not
/// decoded, the same gap the F1 table carries.
const WCH_V00X_TIMER_PADS: &[(&str, char, u8, u8, &str)] = &[
    ("tim1", 'd', 2, 0, "TIM1_CH1"),
    ("tim1", 'a', 1, 1, "TIM1_CH2"),
    ("tim1", 'c', 3, 2, "TIM1_CH3"),
    ("tim1", 'c', 4, 3, "TIM1_CH4"),
    ("tim2", 'd', 4, 0, "TIM2_CH1"),
    ("tim2", 'd', 3, 1, "TIM2_CH2"),
    ("tim2", 'c', 0, 2, "TIM2_CH3"),
    ("tim2", 'd', 7, 3, "TIM2_CH4"),
];

/// Every V2 timer AF table with the `pad_map` that selects it (`None`: the
/// F4 table, for a timer declaring `input_capture: stm32f4` and no map).
/// One list for the capture (input) and output passes, so a timer's inputs
/// and outputs always come from the same table. Fixed-map tables that carry
/// no AF selector (`wch_v00x`) are separate, because a V2 port would refuse
/// a row without an AF nibble.
const V2_TIMER_PAD_TABLES: &[(&[TimerAfPad], Option<&str>)] = &[
    (STM32F4_TIMER_PADS, None),
    (AT32F421_TIMER_PADS, Some("at32f421")),
    (STM32G0_TIMER_PADS, Some("stm32g0")),
    (STM32C0_TIMER_PADS, Some("stm32c0")),
    (STM32G4_TIMER_PADS, Some("stm32g4")),
    (STM32G4_COMPLEMENTARY_PADS, Some("stm32g4")),
    (STM32L0_TIMER_PADS, Some("stm32l0")),
    (STM32L4_TIMER_PADS, Some("stm32l4")),
    (STM32L4_COMPLEMENTARY_PADS, Some("stm32l4")),
    (STM32WB_TIMER_PADS, Some("stm32wb")),
    (STM32WBA_TIMER_PADS, Some("stm32wba")),
    (STM32U5_TIMER_PADS, Some("stm32u5")),
    (STM32H5_TIMER_PADS, Some("stm32h5")),
    (STM32H7_TIMER_PADS, Some("stm32h7")),
];

impl SystemBus {
    /// Attach an I²C slave without a physical route. This remains suitable for
    /// fixed-pin controllers and low-level test fixtures; ESP32-C3 rejects it
    /// because C3's GPIO matrix makes a controller-only binding ambiguous.
    pub fn attach_i2c_slave(
        &mut self,
        controller: &str,
        dev: Box<dyn crate::peripherals::i2c::I2cDevice>,
    ) -> anyhow::Result<()> {
        self.attach_i2c_slave_with_route(controller, dev, None)
    }

    /// Bind a DVP camera sensor to the chip's camera interface — the first
    /// peripheral whose [`Peripheral::attach_dvp_sensor`] takes it. Returns
    /// `false` on a chip with no camera interface; the caller decides whether
    /// that is an error (a camera kit keeps its SCCB side working either way).
    ///
    /// [`Peripheral::attach_dvp_sensor`]: crate::Peripheral::attach_dvp_sensor
    pub fn attach_dvp_sensor(
        &mut self,
        sensor: std::sync::Arc<dyn crate::peripherals::components::DvpSensor>,
    ) -> bool {
        self.peripherals
            .iter_mut()
            .any(|p| p.dev.attach_dvp_sensor(sensor.clone()))
    }

    /// The single funnel through which every manifest-backed I²C slave reaches
    /// a controller. `route` is a target-neutral signal map (`sda`/`scl` for
    /// I²C); ESP32-C3 lowers it to real GPIO-matrix pads and rejects missing,
    /// unsupported, or ambiguous routes instead of silently attaching by bus
    /// name alone. Other controller families preserve the generic shape for
    /// forward-compatible physical routing while retaining their fixed-pin
    /// behavior today.
    pub fn attach_i2c_slave_with_route(
        &mut self,
        controller: &str,
        dev: Box<dyn crate::peripherals::i2c::I2cDevice>,
        route: Option<&std::collections::BTreeMap<String, String>>,
    ) -> anyhow::Result<()> {
        let wrapped = bus_trace::wrap_i2c(controller, &self.bus_trace, dev);
        let idx = self
            .find_peripheral_index_by_name(controller)
            .ok_or_else(|| anyhow::anyhow!("attach_i2c_slave: no peripheral '{controller}'"))?;
        if let Some(host) = self.peripherals[idx].dev.i2c_slave_host() {
            host.attach_slave_with_route(wrapped, route)
                .map_err(|err| anyhow::anyhow!("attach_i2c_slave: '{controller}': {err}"))?;
            return Ok(());
        }
        let any = self.peripherals[idx].dev.as_any_mut().ok_or_else(|| {
            anyhow::anyhow!("attach_i2c_slave: '{controller}' is not downcastable")
        })?;
        if let Some(c) = any.downcast_mut::<crate::peripherals::i2c::I2c>() {
            c.push_slave(wrapped);
        } else if let Some(c) = any.downcast_mut::<crate::peripherals::imxrt::lpi2c::ImxrtLpi2c>() {
            c.push_slave(wrapped);
        } else if let Some(c) = any.downcast_mut::<crate::peripherals::esp32c3::i2c::Esp32c3I2c>() {
            let route = route.ok_or_else(|| {
                anyhow::anyhow!(
                    "ESP32-C3 I2C external device on '{controller}' requires both route.sda and route.scl"
                )
            })?;
            let route =
                crate::peripherals::esp32c3::i2c::C3I2cPadRoute::from_manifest_route(route)?;
            c.push_slave_with_route(wrapped, route);
        } else if let Some(c) = any.downcast_mut::<crate::peripherals::esp32::i2c::Esp32I2c>() {
            c.push_slave(wrapped);
        } else if let Some(c) = any.downcast_mut::<crate::peripherals::nrf52::twim::Nrf52Twim>() {
            c.push_slave(wrapped);
        } else if let Some(c) = any.downcast_mut::<crate::peripherals::nrf54l::twim::Nrf54lTwim>() {
            // Same kit → attach_i2c_device path as every other family. Without
            // this arm, smart-ring sensors could only reach the bus via the
            // nRF54L factory's build_i2c_tree loop — a second home for "what
            // does type X mean on this MCU".
            c.push_slave(wrapped);
        } else if let Some(c) =
            any.downcast_mut::<crate::peripherals::nrf52::serial_instance::Nrf52SerialInstance>()
        {
            // SPIM0/TWIM0 share one MMIO window; an I²C slave belongs to the
            // TWIM half. The nRF52 factory attaches manifest-declared externals
            // itself, but a programmatic attach to `i2c0` must land here too.
            c.attach_i2c(wrapped);
        } else if let Some(c) = any.downcast_mut::<crate::peripherals::rp2040::i2c::Rp2040I2c>() {
            c.push_slave(wrapped);
        } else {
            anyhow::bail!("attach_i2c_slave: '{controller}' is not an I2C controller");
        }
        Ok(())
    }

    /// Wire the ESP32 C3/C5/C61 I²C0 bit engine to the shared GPIO model: GPIO
    /// reads the live SDA/SCL waveform, while I²C reads GPIO's live input/output
    /// matrix state before allowing a physically routed slave to acknowledge.
    /// No-op unless both compatible controller and GPIO models are on the bus.
    pub(crate) fn wire_esp32c3_i2c_pads(&mut self) {
        use crate::peripherals::esp32c3::gpio::Esp32c3Gpio;
        use crate::peripherals::esp32c3::i2c::Esp32c3I2c;
        let i2c_idx = self.peripherals.iter().position(|p| {
            p.dev
                .as_any()
                .map(|a| a.is::<Esp32c3I2c>())
                .unwrap_or(false)
        });
        let gpio_idx = self.peripherals.iter().position(|p| {
            p.dev
                .as_any()
                .map(|a| a.is::<Esp32c3Gpio>())
                .unwrap_or(false)
        });
        let (Some(i2c_idx), Some(gpio_idx)) = (i2c_idx, gpio_idx) else {
            return;
        };
        let matrix_route = self.peripherals[gpio_idx]
            .dev
            .as_any()
            .and_then(|a| a.downcast_ref::<Esp32c3Gpio>())
            .map(|g| g.i2c_matrix_route_state());
        let lines = self.peripherals[i2c_idx]
            .dev
            .as_any_mut()
            .and_then(|a| a.downcast_mut::<Esp32c3I2c>())
            .and_then(|c| {
                matrix_route.map(|route| {
                    c.set_matrix_route_state(route);
                    c.line_levels_arc()
                })
            });
        if let (Some(lines), Some(gpio)) = (
            lines,
            self.peripherals[gpio_idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<Esp32c3Gpio>()),
        ) {
            gpio.set_i2c_lines(lines);
        }
    }

    /// Share the P4 GPIO7/8 matrix selections with its HP I2C0 controller.
    /// The P4 uses the same command-list register engine as C3/C5/C61, but has
    /// its own signal IDs (SCL=68, SDA=69) and GPIO selector addresses. The
    /// P4 GPIO head lowers those selectors into the shared route-state shape.
    pub(crate) fn wire_esp32p4_i2c_pads(&mut self) {
        use crate::peripherals::esp32_gpio_head::EspGpioHead;
        use crate::peripherals::esp32c3::i2c::Esp32c3I2c;

        let i2c_idx = self
            .peripherals
            .iter()
            .position(|p| p.dev.as_any().is_some_and(|a| a.is::<Esp32c3I2c>()));
        let gpio_idx = self.peripherals.iter().position(|p| {
            p.dev.as_any().is_some_and(|a| {
                a.downcast_ref::<EspGpioHead>()
                    .and_then(|g| g.i2c_matrix_route_state())
                    .is_some()
            })
        });
        let (Some(i2c_idx), Some(gpio_idx)) = (i2c_idx, gpio_idx) else {
            return;
        };
        let route = self.peripherals[gpio_idx]
            .dev
            .as_any()
            .and_then(|a| a.downcast_ref::<EspGpioHead>())
            .and_then(|g| g.i2c_matrix_route_state());
        if let (Some(route), Some(i2c)) = (
            route,
            self.peripherals[i2c_idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<Esp32c3I2c>()),
        ) {
            i2c.set_matrix_route_state(route);
        }
    }

    /// Share the classic-ESP32 (LX6) I²C0 controller's live SCL/SDA levels with
    /// the classic GPIO port, so pads whose output matrix routes `I2CEXT0_SCL`
    /// (signal 29) / `I2CEXT0_SDA` (signal 30) read the real waveform through
    /// `read_gpio_pad` — which is what the in-engine logic analyzer samples.
    ///
    /// The S3 counterpart is [`Self::wire_esp32s3_i2c_pads`]; like it this is
    /// one-way, because the classic I²C model resolves its slaves by address
    /// rather than by physical pad route. Unlike it, `from_config` is not the
    /// only caller: `configure_xtensa_esp32` registers the classic peripheral
    /// bank in Rust and bypasses the chip YAML's peripheral list, so the classic
    /// call site lives there too. Both are no-ops unless both models are present.
    ///
    /// I2C0 (`i2c0`, signals 29/30) and I2C1 (`i2c1` at 0x3FF6_7000, signals
    /// 95/96) are resolved by NAME: both are the same model, and
    /// `configure_xtensa_esp32` registers `i2c1` from the table BEFORE it
    /// builds `i2c0`, so "the first one found" would bind I2C1's wire to
    /// I2C0's signals. A hand-built bus with one unnamed controller still
    /// wires it as I2C0.
    pub(crate) fn wire_esp32_i2c_pads(&mut self) {
        use crate::peripherals::esp32::gpio::{Esp32Gpio, I2C0_SIGNALS, I2C1_SIGNALS};
        use crate::peripherals::esp32::i2c::Esp32I2c;

        let is_i2c = |p: &crate::bus::PeripheralEntry| {
            p.dev.as_any().map(|a| a.is::<Esp32I2c>()).unwrap_or(false)
        };
        let mut controllers: Vec<_> = [("i2c0", I2C0_SIGNALS), ("i2c1", I2C1_SIGNALS)]
            .into_iter()
            .filter_map(|(name, signals)| {
                self.find_peripheral_index_by_name(name)
                    .filter(|&i| is_i2c(&self.peripherals[i]))
                    .map(|i| (i, signals))
            })
            .collect();
        if controllers.is_empty() {
            if let Some(i) = self.peripherals.iter().position(is_i2c) {
                controllers.push((i, I2C0_SIGNALS));
            }
        }
        let gpio_idx = self
            .peripherals
            .iter()
            .position(|p| p.dev.as_any().map(|a| a.is::<Esp32Gpio>()).unwrap_or(false));
        // Resolve BOTH before touching either: `pad_lines_arc` CREATES the wire
        // cell, and a controller owning a cell no GPIO port reaches would
        // narrate every transaction into something nothing reads.
        let Some(gpio_idx) = gpio_idx else {
            return;
        };
        for (i2c_idx, signals) in controllers {
            let Some(lines) = self.peripherals[i2c_idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<Esp32I2c>())
                .map(Esp32I2c::pad_lines_arc)
            else {
                continue;
            };
            if let Some(gpio) = self.peripherals[gpio_idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<Esp32Gpio>())
            {
                gpio.bind_i2c_lines(&lines, signals);
            }
        }
    }

    /// Bind the classic-ESP32 **VSPI** (`spi3`) and **HSPI** (`spi2`) wires to
    /// the pads their output matrix can route them to, so a probe on GPIO18
    /// shows the shifted bytes rather than the GPIO output latch, and a pad on
    /// a world `gpio_net` carries the controller's lines both ways.
    ///
    /// # Why VSPI and HSPI, and not SPI0/SPI1
    ///
    /// Classic ESP32 has FOUR SPI controllers and three matrix signal groups
    /// (ESP32 datasheet v5.3 §4.8.2 p36 and Appendix A p61): SPI0/SPI1 drive the
    /// `SPI*` group and are the flash path, SPI2 drives `HSPI*`, SPI3 drives
    /// `VSPI*`. Arduino's `SPI` object is VSPI on this part
    /// (`libraries/SPI/src/SPI.cpp` :348 `SPIClass SPI(VSPI);`), and `spi3`
    /// (`0x3FF6_5000`) is the instance this engine registers for it; `spi2`
    /// (`0x3FF6_4000`) is HSPI. SPI0/1 carry flash traffic on the bonded flash
    /// pins, which no board routes to a probe, and stay on the latch fallback.
    ///
    /// Resolution is by NAME, and only by name. Several `Esp32Spi` instances
    /// sit on a classic bus and they are indistinguishable by type, so "the
    /// first one found" would bind VSPI's signals onto whichever flash
    /// controller happened to be registered first. Both production builders
    /// spell the instances `spi2`/`spi3` (`ESP32_PERIPHERALS`); anything else is
    /// a no-op, deliberately.
    ///
    /// Each cell carries MISO as well (`VSPIQ` / `HSPIQ`, an input line until a
    /// slave on a net drives it); see [`crate::peripherals::esp_gpspi_net`].
    pub(crate) fn wire_esp32_spi_pads(&mut self) {
        use crate::peripherals::esp32::gpio::{Esp32Gpio, HSPI_SIGNALS, VSPI_SIGNALS};
        use crate::peripherals::esp32::spi::Esp32Spi;

        let gpio_idx = self
            .peripherals
            .iter()
            .position(|p| p.dev.as_any().map(|a| a.is::<Esp32Gpio>()).unwrap_or(false));
        let Some(gpio_idx) = gpio_idx else {
            return;
        };
        // VSPI is `spi3`; HSPI is `spi2` where the bus carries it.
        for (name, signals) in [("spi3", VSPI_SIGNALS), ("spi2", HSPI_SIGNALS)] {
            let spi_idx = self.find_peripheral_index_by_name(name).filter(|&i| {
                self.peripherals[i]
                    .dev
                    .as_any()
                    .map(|a| a.is::<Esp32Spi>())
                    .unwrap_or(false)
            });
            // ⚠️ Resolve BOTH before touching either: `pad_lines_arc` CREATES
            // the wire cell, and a controller that owns a cell no route
            // reaches still buffers every launched transaction, arms a wakeup
            // per burst, and narrates into a wire nothing reads.
            let Some(spi_idx) = spi_idx else {
                continue;
            };
            let Some(lines) = self.peripherals[spi_idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<Esp32Spi>())
                .map(Esp32Spi::pad_lines_arc)
            else {
                continue;
            };
            if let Some(gpio) = self.peripherals[gpio_idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<Esp32Gpio>())
            {
                gpio.bind_spi_lines(&lines, signals);
            }
        }
    }

    /// Bind each classic-ESP32 UART's TX wire to the pads its output matrix can
    /// route it to, so serial output is a waveform on a remapped pad rather than
    /// the idle GPIO latch. No-op unless classic GPIO and at least one
    /// `Esp32Uart` are on the bus.
    ///
    /// ⚠️ The IO_MUX verdict is NOT the C3's or the S3's. On classic, ALL THREE
    /// UARTs have an IO_MUX default pad — U0TXD on GPIO1 at function 0, U1TXD on
    /// GPIO10 and U2TXD on GPIO17 at function 4 — so none of them is
    /// matrix-visible on a stock default-pin `Serial.begin()`, and that is
    /// correct: the pad genuinely is showing its GPIO state. Every route lights
    /// the moment firmware remaps TX, which `uart_set_pin` does through
    /// `gpio_matrix_out` for any non-default pin. See
    /// `peripherals::esp32::gpio`'s `SIG_U0TXD` for the header citations.
    ///
    /// ⚠️ `configs/chips/esp32.yaml` declares `uart0` as the vendor-neutral
    /// `uart` type (the STM32 register map) rather than `esp32_uart`, so a
    /// `from_config` build of this chip binds UART1/UART2 only. The programmatic
    /// `configure_xtensa_esp32` — the builder every real classic lab uses —
    /// registers all three as `Esp32Uart` and binds all three.
    ///
    /// TX ONLY; see `Esp32Gpio::bind_uart_tx_lines`.
    pub(crate) fn wire_esp32_uart_pads(&mut self) {
        use crate::peripherals::esp32::gpio::Esp32Gpio;
        use crate::peripherals::esp32::uart::Esp32Uart;

        let Some(gpio_idx) = self
            .peripherals
            .iter()
            .position(|p| p.dev.as_any().map(|a| a.is::<Esp32Gpio>()).unwrap_or(false))
        else {
            return;
        };
        for (instance, name) in ["uart0", "uart1", "uart2"].iter().enumerate() {
            let Some(idx) = self.find_peripheral_index_by_name(name) else {
                continue;
            };
            let Some(lines) = self.peripherals[idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<Esp32Uart>())
                .map(Esp32Uart::pad_lines_arc)
            else {
                continue;
            };
            if let Some(gpio) = self.peripherals[gpio_idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<Esp32Gpio>())
            {
                gpio.bind_uart_tx_lines(instance, &lines);
            }
        }
    }

    /// Bind every peripheral's GPIO-matrix output wire
    /// ([`crate::Peripheral::matrix_output_lines`], the ESP32-S2 RMT and LEDC) to the
    /// `gpio` port, through capabilities rather than concrete types. A port
    /// that does not route peripheral wires declines, and the peripheral
    /// keeps whatever fallback it has.
    pub(crate) fn wire_matrix_output_lines(&mut self) {
        let Some(gpio_idx) = self.find_peripheral_index_by_name("gpio") else {
            return;
        };
        for idx in 0..self.peripherals.len() {
            if idx == gpio_idx {
                continue;
            }
            if let Some((first, lines)) = self.peripherals[idx].dev.matrix_output_lines() {
                self.peripherals[gpio_idx]
                    .dev
                    .bind_matrix_output_lines(first, &lines);
            }
        }
    }

    /// Bind the classic-ESP32 LEDC controller's 16 channel outputs to the pads
    /// the GPIO output matrix can route them to (signals 71..86,
    /// `LEDC_HS_SIG_OUT0_IDX`..`LEDC_LS_SIG_OUT7_IDX`), so a pad attached with
    /// `ledcAttachPin` carries the PWM waveform for `read_gpio_pad`, the logic
    /// analyzer and `--watch-gpio` instead of the idle GPIO latch. No-op
    /// unless both models are on the bus.
    pub(crate) fn wire_esp32_ledc_pads(&mut self) {
        use crate::peripherals::esp32::gpio::Esp32Gpio;
        use crate::peripherals::esp32::ledc::Ledc;
        self.wire_esp_ledc_pads(
            |_: &Esp32Gpio| true,
            |l: &mut Ledc| Some(l.pad_lines_arc()),
            Esp32Gpio::bind_ledc_lines,
        );
    }

    /// Feed the classic PCNT's 32 input signals (`PCNT_SIGNALS`: SIG_CH0,
    /// SIG_CH1, CTRL_CH0, CTRL_CH1 per unit) from the GPIO input matrix to its
    /// timer inputs `4·unit + k`, so every level change a routed pad makes
    /// reaches the counter at the cycle it happened
    /// ([`Self::deliver_timer_input_edges`]). No-op without both blocks.
    pub(crate) fn wire_esp32_pcnt_inputs(&mut self) {
        use crate::peripherals::esp32::pcnt::PCNT_SIGNALS;
        let (Some(pcnt_idx), Some(gpio_idx)) = (
            self.find_peripheral_index_by_name("pcnt"),
            self.find_peripheral_index_by_name("gpio"),
        ) else {
            return;
        };
        let taps: Vec<(u32, u8)> = PCNT_SIGNALS
            .iter()
            .flatten()
            .enumerate()
            .map(|(ti, &sig)| (sig, ti as u8))
            .collect();
        if self.peripherals[gpio_idx]
            .dev
            .bind_matrix_input_taps(&taps, pcnt_idx)
        {
            self.timer_capture_wired = true;
        }
    }

    /// Bind classic SAR ADC2_CH8 / CH9 to the DAC1 / DAC2 outputs: they are
    /// the same pads (GPIO25 / GPIO26), so a conversion of either reads what
    /// the DAC drives there. No-op without both blocks.
    pub(crate) fn wire_esp32_dac_adc(&mut self) {
        let (Some(rtc_idx), Some(sens_idx)) = (
            self.find_peripheral_index_by_name("rtcio"),
            self.find_peripheral_index_by_name("sens_sar_adc"),
        ) else {
            return;
        };
        for (dac, channel) in [(0u8, 8u8), (1, 9)] {
            if let Some(probe) = self.peripherals[rtc_idx].dev.analog_output_probe(dac) {
                self.peripherals[sens_idx]
                    .dev
                    .bind_adc_channel_probe(channel, probe);
            }
        }
    }

    /// The ESP32-C3 counterpart of [`Self::wire_esp32_ledc_pads`]: bind the six
    /// LEDC channel outputs to the C3 output matrix (`LEDC_LS_SIG_OUT0..5` =
    /// 45..50), so `ledcWrite`/`analogWrite` duty is a waveform on the pad
    /// `ledc_channel_config` routed.
    ///
    /// The C6 reuses both the C3 LEDC engine and the C3 GPIO model; its GPIO
    /// layout numbers the six outputs 0..5 (its 45/46 are I²C), so the same
    /// pass binds them there.
    pub(crate) fn wire_esp32c3_ledc_pads(&mut self) {
        use crate::peripherals::esp32c3::gpio::Esp32c3Gpio;
        use crate::peripherals::esp32c3::ledc::Esp32c3Ledc;
        self.wire_esp_ledc_pads(
            Esp32c3Gpio::has_ledc_signals,
            |l: &mut Esp32c3Ledc| Some(l.pad_lines_arc()),
            Esp32c3Gpio::bind_ledc_lines,
        );
    }

    /// The ESP32-S3 counterpart of [`Self::wire_esp32_ledc_pads`]: bind the
    /// eight LEDC channel outputs to the S3 output matrix
    /// (`LEDC_LS_SIG_OUT0..7` = 73..80).
    pub(crate) fn wire_esp32s3_ledc_pads(&mut self) {
        use crate::peripherals::esp32s3::gpio::Esp32s3Gpio;
        use crate::peripherals::esp32s3::ledc::Esp32s3Ledc;
        self.wire_esp_ledc_pads(
            |_: &Esp32s3Gpio| true,
            Esp32s3Ledc::s3_pad_lines,
            Esp32s3Gpio::bind_ledc_lines,
        );
    }

    /// The shared body of the three ESP LEDC pad-wiring passes. Resolves both
    /// models by NAME, as `wire_esp32_spi_pads` resolves `spi3`: every ESP
    /// builder registers them as `gpio` and `ledc`. One generic body serves
    /// all three chips for one extra `downcast_mut` over the classic pass
    /// alone (see `tests::downcast_ratchet`).
    fn wire_esp_ledc_pads<G: 'static, L: 'static>(
        &mut self,
        gpio_accepts: fn(&G) -> bool,
        lines_of: fn(&mut L) -> Option<std::sync::Arc<crate::peripherals::pad_lines::PadLines>>,
        bind: fn(&mut G, &std::sync::Arc<crate::peripherals::pad_lines::PadLines>),
    ) {
        let (Some(ledc_idx), Some(gpio_idx)) = (
            self.find_peripheral_index_by_name("ledc"),
            self.find_peripheral_index_by_name("gpio"),
        ) else {
            return;
        };
        // Resolve BOTH types before touching either: `pad_lines_arc` CREATES
        // the wire cell, and a controller owning a cell no route reaches
        // publishes edges nothing reads.
        let gpio_takes_it = self.peripherals[gpio_idx]
            .dev
            .as_any_mut()
            .and_then(|a| a.downcast_mut::<G>())
            .is_some_and(|g| gpio_accepts(g));
        if !gpio_takes_it {
            return;
        }
        let Some(lines) = self.peripherals[ledc_idx]
            .dev
            .as_any_mut()
            .and_then(|a| a.downcast_mut::<L>())
            .and_then(lines_of)
        else {
            return;
        };
        if let Some(gpio) = self.peripherals[gpio_idx]
            .dev
            .as_any_mut()
            .and_then(|a| a.downcast_mut::<G>())
        {
            bind(gpio, &lines);
        }
    }

    /// Bind the RP2040 UARTs' TX/RX wires to the pads IO_BANK0 can route them
    /// to, so a probe on GP0 shows the serial waveform rather than the SIO
    /// output latch. No-op unless IO_BANK0, SIO and a UART are all on the bus.
    ///
    /// The pad map is transcribed from the RP2040 SVD's `GPIOn_CTRL.FUNCSEL`
    /// enumerations (`uart0_tx`, `uart1_tx`, …) rather than derived, because it
    /// is not derivable: GP0–GP7 alternate instance every four pads, but GP8/GP9
    /// are UART**1**, not UART0, and any parity rule silently mis-assigns them.
    ///
    /// TX ONLY. The SVD also names eight `uart*_rx` pads, and binding them was
    /// tempting and wrong: nothing in the engine ever drives the RX line, so a
    /// routed RX pad would report a confident constant idle-high — including
    /// while an attached GPS or modem was actually sending. That is worse than
    /// the SIO-latch fallback it would replace, because it looks authoritative.
    /// RX joins the table when something drives it, not before. CTS/RTS carry no
    /// narrated waveform either.
    pub(crate) fn wire_rp2040_uart_pads(&mut self) {
        use crate::peripherals::rp2040::io_bank0::{Rp2040IoBank0, GPIO_FUNC_UART};
        use crate::peripherals::rp2040::sio::Rp2040Sio;
        use crate::peripherals::uart::{Uart, LINE_TX};

        /// `(pad, uart instance, line, function name)` — straight from the SVD.
        const PADS: &[(u8, usize, usize, &str)] = &[
            (0, 0, LINE_TX, "UART0_TX"),
            (4, 1, LINE_TX, "UART1_TX"),
            (8, 1, LINE_TX, "UART1_TX"),
            (12, 0, LINE_TX, "UART0_TX"),
            (16, 0, LINE_TX, "UART0_TX"),
            (20, 1, LINE_TX, "UART1_TX"),
            (24, 1, LINE_TX, "UART1_TX"),
            (28, 0, LINE_TX, "UART0_TX"),
        ];

        let Some((bank_idx, functions, bank_irq)) =
            self.peripherals.iter().enumerate().find_map(|(idx, p)| {
                p.dev
                    .as_any()
                    .and_then(|a| a.downcast_ref::<Rp2040IoBank0>())
                    .map(|bank| (idx, bank.pad_functions(), bank.bank_irq()))
            })
        else {
            return;
        };
        // Resolve SIO BEFORE touching a UART: `pad_lines_arc` CREATES the pad
        // cell, and a UART that owns a cell no route reaches still buffers and
        // narrates on every transmitted byte, into a wire nothing reads.
        let Some(sio_idx) = self.find_peripheral_index_by_name("sio") else {
            return;
        };
        // The GPIO interrupt rides on the same pairing: SIO reports every
        // `GPIO_IN` change to IO_BANK0, which owns INTR/PROC0_INTE and raises
        // IO_IRQ_BANK0, and arms that block's event chain as its wake owner.
        match self.peripherals[sio_idx]
            .dev
            .as_any_mut()
            .and_then(|a| a.downcast_mut::<Rp2040Sio>())
        {
            Some(sio) => sio.attach_io_bank0(functions.clone(), bank_irq, bank_idx),
            None => return,
        }

        for (instance, name) in ["uart0", "uart1"].iter().enumerate() {
            let Some(idx) = self.find_peripheral_index_by_name(name) else {
                continue;
            };
            if !PADS.iter().any(|&(_, inst, _, _)| inst == instance) {
                continue;
            }
            let Some(lines) = self.peripherals[idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<Uart>())
                .map(Uart::pad_lines_arc)
            else {
                continue;
            };
            let Some(sio) = self.peripherals[sio_idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<Rp2040Sio>())
            else {
                return;
            };
            for &(pin, pad_instance, line, func) in PADS {
                if pad_instance != instance {
                    continue;
                }
                sio.bind_pad_route(functions.clone(), &lines, pin, GPIO_FUNC_UART, line, func);
            }
        }
    }

    /// Bind the RP2040 I²C controllers' wires to the pads IO_BANK0 can route
    /// them to, so `read_gpio_pad` — and the logic analyzer through it — sees
    /// the bus rather than the SIO output latch. No-op unless IO_BANK0, SIO and
    /// an I²C controller are all on the bus.
    ///
    /// Pad assignment is the fixed RP2040 map (datasheet Table 2-19): with
    /// `FUNCSEL = GPIO_FUNC_I2C`, an EVEN pad carries SDA and an odd pad SCL,
    /// and the instance alternates every two pads — GP0/GP1 are I2C0, GP2/GP3
    /// are I2C1, GP4/GP5 are I2C0 again, and so on. Nothing here is chosen by
    /// us: which pads exist is the datasheet's, and which one is live at any
    /// moment is FUNCSEL's.
    pub(crate) fn wire_rp2040_i2c_pads(&mut self) {
        use crate::peripherals::rp2040::i2c::{Rp2040I2c, LINE_SCL, LINE_SDA};
        use crate::peripherals::rp2040::io_bank0::{Rp2040IoBank0, GPIO_FUNC_I2C, PAD_COUNT};
        use crate::peripherals::rp2040::sio::Rp2040Sio;

        let Some(functions) = self
            .peripherals
            .iter()
            .find_map(|p| {
                p.dev
                    .as_any()
                    .and_then(|a| a.downcast_ref::<Rp2040IoBank0>())
            })
            .map(Rp2040IoBank0::pad_functions)
        else {
            return;
        };

        for (instance, name) in ["i2c0", "i2c1"].iter().enumerate() {
            let Some(idx) = self.find_peripheral_index_by_name(name) else {
                continue;
            };
            let Some(lines) = self.peripherals[idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<Rp2040I2c>())
                .map(Rp2040I2c::pad_lines_arc)
            else {
                continue;
            };
            let Some(sio_idx) = self.find_peripheral_index_by_name("sio") else {
                return;
            };
            let Some(sio) = self.peripherals[sio_idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<Rp2040Sio>())
            else {
                return;
            };
            for pin in 0..PAD_COUNT {
                if usize::from(pin / 2) % 2 != instance {
                    continue;
                }
                let (line, func) = if pin % 2 == 0 {
                    (
                        LINE_SDA,
                        if instance == 0 {
                            "I2C0_SDA"
                        } else {
                            "I2C1_SDA"
                        },
                    )
                } else {
                    (
                        LINE_SCL,
                        if instance == 0 {
                            "I2C0_SCL"
                        } else {
                            "I2C1_SCL"
                        },
                    )
                };
                sio.bind_pad_route(functions.clone(), &lines, pin, GPIO_FUNC_I2C, line, func);
            }
        }
    }

    /// Bind the RP2040 SPI controllers' SCK/MOSI/CSn wires to the pads IO_BANK0
    /// can route them to, so a probe on GP3 shows the shifted bytes rather than
    /// the SIO output latch. No-op unless IO_BANK0, SIO and an SPI controller
    /// are all on the bus.
    ///
    /// The pad map is transcribed from the RP2040 SVD's `GPIOn_CTRL.FUNCSEL`
    /// enumerations (`spi0_sclk`, `spi1_tx`, `spi0_ss_n`, …) rather than derived,
    /// because it is not derivable: the roles repeat every four pads
    /// (rx, ss_n, sclk, tx) but the INSTANCE flips every eight — GP0–7 spi0,
    /// GP8–15 spi1, GP16–23 spi0, GP24–29 spi1 — and any parity rule
    /// mis-assigns half the board. The group is also truncated at the top: GP28
    /// is `spi1_rx` and GP29 is `spi1_ss_n`, with no sclk/tx above GP27.
    ///
    /// SCK / MOSI / CSn ONLY. The SVD also names eight `spi*_rx` pads (GP0, 4,
    /// 8, 12, 16, 20, 24, 28) and binding them was tempting and wrong: nothing
    /// in the engine drives MISO — `Rp2040Spi` has no attached devices and
    /// clocks in the idle level `0x00` — so a routed RX pad would report a
    /// confident constant level, including while an attached flash or display
    /// was supposedly answering. That is worse than the SIO-latch fallback it
    /// would replace, because it looks authoritative. Same call as
    /// [`Self::wire_rp2040_uart_pads`]'s TX-only rationale. RX joins the table
    /// when something drives it, not before.
    ///
    /// CSn IS bound, because the SSP really does drive it whenever firmware
    /// hands the pad over — arduino-pico's `SPIClassRP2040::begin(true)` calls
    /// `gpio_set_function(_CS, GPIO_FUNC_SPI)`. Firmware that keeps chip select
    /// on SIO (the default) simply never makes the route live, and the pad keeps
    /// reading the GPIO latch, which is correct.
    pub(crate) fn wire_rp2040_spi_pads(&mut self) {
        use crate::peripherals::rp2040::io_bank0::GPIO_FUNC_SPI;
        use crate::peripherals::rp2040::spi::{Rp2040Spi, LINE_CSN, LINE_MOSI, LINE_RX, LINE_SCK};

        /// `(pad, spi instance, line, function name)` — straight from the SVD.
        /// The RX pads (`SPIn_RX`, FUNCSEL 1 on GP0/4/16/20 and GP8/12/24/28)
        /// carry the one line the controller only reads: an input, so the
        /// pad keeps reading what is outside it.
        const PADS: &[(u8, usize, usize, &str)] = &[
            (0, 0, LINE_RX, "SPI0_RX"),
            (4, 0, LINE_RX, "SPI0_RX"),
            (8, 1, LINE_RX, "SPI1_RX"),
            (12, 1, LINE_RX, "SPI1_RX"),
            (16, 0, LINE_RX, "SPI0_RX"),
            (20, 0, LINE_RX, "SPI0_RX"),
            (24, 1, LINE_RX, "SPI1_RX"),
            (28, 1, LINE_RX, "SPI1_RX"),
            (1, 0, LINE_CSN, "SPI0_CSn"),
            (2, 0, LINE_SCK, "SPI0_SCK"),
            (3, 0, LINE_MOSI, "SPI0_TX"),
            (5, 0, LINE_CSN, "SPI0_CSn"),
            (6, 0, LINE_SCK, "SPI0_SCK"),
            (7, 0, LINE_MOSI, "SPI0_TX"),
            (9, 1, LINE_CSN, "SPI1_CSn"),
            (10, 1, LINE_SCK, "SPI1_SCK"),
            (11, 1, LINE_MOSI, "SPI1_TX"),
            (13, 1, LINE_CSN, "SPI1_CSn"),
            (14, 1, LINE_SCK, "SPI1_SCK"),
            (15, 1, LINE_MOSI, "SPI1_TX"),
            (17, 0, LINE_CSN, "SPI0_CSn"),
            (18, 0, LINE_SCK, "SPI0_SCK"),
            (19, 0, LINE_MOSI, "SPI0_TX"),
            (21, 0, LINE_CSN, "SPI0_CSn"),
            (22, 0, LINE_SCK, "SPI0_SCK"),
            (23, 0, LINE_MOSI, "SPI0_TX"),
            (25, 1, LINE_CSN, "SPI1_CSn"),
            (26, 1, LINE_SCK, "SPI1_SCK"),
            (27, 1, LINE_MOSI, "SPI1_TX"),
            (29, 1, LINE_CSN, "SPI1_CSn"),
        ];

        // ⚠️ Resolve SIO BEFORE touching an SPI: `pad_lines_arc` CREATES the pad
        // cell, and a controller that owns a cell no route reaches still buffers
        // every shifted word, arms a scheduler wakeup per burst, and narrates
        // into a wire nothing reads. Same ordering hazard as
        // `wire_rp2040_uart_pads`.
        let Some((functions, sio_idx)) = self.rp2040_pad_route_target() else {
            return;
        };

        for (instance, name) in ["spi0", "spi1"].iter().enumerate() {
            let Some(idx) = self.find_peripheral_index_by_name(name) else {
                continue;
            };
            if !PADS.iter().any(|&(_, inst, _, _)| inst == instance) {
                continue;
            }
            let Some(lines) = self.peripherals[idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<Rp2040Spi>())
                .map(Rp2040Spi::pad_lines_arc)
            else {
                continue;
            };
            let Some(sio) = self.rp2040_sio_mut(sio_idx) else {
                return;
            };
            for &(pin, pad_instance, line, func) in PADS {
                if pad_instance != instance {
                    continue;
                }
                sio.bind_pad_route(functions.clone(), &lines, pin, GPIO_FUNC_SPI, line, func);
            }
        }
    }

    /// IO_BANK0's live pad-function table and the index of the RP2040 SIO that
    /// resolves pad reads through it — both or nothing.
    fn rp2040_pad_route_target(
        &mut self,
    ) -> Option<(
        Arc<crate::peripherals::rp2040::io_bank0::PadFunctions>,
        usize,
    )> {
        use crate::peripherals::rp2040::io_bank0::Rp2040IoBank0;
        let functions = self.rp2040_io_bank0().map(Rp2040IoBank0::pad_functions)?;
        let sio_idx = self.find_peripheral_index_by_name("sio")?;
        self.rp2040_sio_mut(sio_idx)?;
        Some((functions, sio_idx))
    }

    fn rp2040_io_bank0(&self) -> Option<&crate::peripherals::rp2040::io_bank0::Rp2040IoBank0> {
        use crate::peripherals::rp2040::io_bank0::Rp2040IoBank0;
        self.peripherals.iter().find_map(|p| {
            p.dev
                .as_any()
                .and_then(|a| a.downcast_ref::<Rp2040IoBank0>())
        })
    }

    /// What an off-chip part clocked by an RP2040/RP2350 peripheral wire
    /// needs to follow and answer pads: IO_BANK0's pad levels (to follow a
    /// SIO-driven select) and the SIO's [`HeldPads`] (to answer a pad the
    /// firmware reads with `gpio_get`). `None` off those chips.
    ///
    /// [`HeldPads`]: crate::peripherals::rp2040::sio::HeldPads
    pub(crate) fn rp2040_part_pads(
        &mut self,
    ) -> Option<(
        Arc<crate::peripherals::rp2040::io_bank0::BankIrq>,
        Arc<crate::peripherals::rp2040::sio::HeldPads>,
    )> {
        let irq = self.rp2040_io_bank0()?.bank_irq();
        let sio_idx = self.find_peripheral_index_by_name("sio")?;
        let held = self.rp2040_sio_mut(sio_idx)?.held_pads();
        Some((irq, held))
    }

    fn rp2040_sio_mut(
        &mut self,
        sio_idx: usize,
    ) -> Option<&mut crate::peripherals::rp2040::sio::Rp2040Sio> {
        self.peripherals[sio_idx]
            .dev
            .as_any_mut()
            .and_then(|a| a.downcast_mut::<crate::peripherals::rp2040::sio::Rp2040Sio>())
    }

    /// Bind the RP2040/RP2350 PWM slices' A/B outputs to every pad IO_BANK0
    /// can hand them to, so `analogWrite` on GP25 is a waveform on the pad, not
    /// the SIO latch. No-op unless IO_BANK0, SIO and a `pwm` block are all on
    /// the bus.
    ///
    /// The map is the fixed RP2040 one (datasheet Table 2-19, `FUNCSEL = 4`):
    /// GPn carries slice `(n >> 1) & 7`, channel A on even pads and B on odd,
    /// so GP16..GP29 repeat GP0..GP13. Which one is live at any moment is
    /// FUNCSEL's.
    pub(crate) fn wire_rp2040_pwm_pads(&mut self) {
        use crate::peripherals::rp2040::io_bank0::{GPIO_FUNC_PWM, PAD_COUNT};
        use crate::peripherals::rp2040::pwm::LINE_NAMES;

        // SIO first: arming the wire makes the PWM publish every edge.
        let Some((functions, sio_idx)) = self.rp2040_pad_route_target() else {
            return;
        };
        let Some(pwm_idx) = self.find_peripheral_index_by_name("pwm") else {
            return;
        };
        let Some(lines) = self.peripherals[pwm_idx].dev.timer_output_lines(false) else {
            return;
        };
        // RP2040: 16 lines (8 slices); RP2350: 24 (12 slices).
        let names = lines.names();
        if names.len() < 16 || !LINE_NAMES.starts_with(names) {
            return;
        }
        let Some(sio) = self.rp2040_sio_mut(sio_idx) else {
            return;
        };
        for pin in 0..PAD_COUNT {
            // GP0..31 -> slice (n >> 1) & 7; RP2350B GP32..47 -> slices 8..11
            // (pico-sdk PWM_GPIO_SLICE_NUM).
            let line = if pin < 32 {
                usize::from(pin & 15)
            } else {
                16 + usize::from(pin & 7)
            };
            if line >= names.len() {
                continue;
            }
            sio.bind_pad_route(
                functions.clone(),
                &lines,
                pin,
                GPIO_FUNC_PWM,
                line,
                LINE_NAMES[line],
            );
        }
        self.peripherals[pwm_idx].dev.timer_output_lines(true);
    }

    /// Bind each PIO block's 32 pin outputs to the pads IO_BANK0 can hand it
    /// (`FUNCSEL` 6/7/8 = PIO0/PIO1/PIO2, RP2040 datasheet Table 2-19, RP2350
    /// Table 9.1.1), so a `ws2812` program's side-set is a waveform on its pad
    /// and not the SIO latch. PIO output `n` reaches GPIOn (GPIOBASE 0, so an
    /// RP2350B's GPIO32..47 stay unbound). No-op unless IO_BANK0, SIO and a
    /// `pioN` block are all on the bus.
    pub(crate) fn wire_rp2040_pio_pads(&mut self) {
        use crate::peripherals::pio::LINE_NAMES;
        use crate::peripherals::rp2040::io_bank0::{GPIO_FUNC_PIO0, PAD_COUNT};

        let Some((functions, sio_idx)) = self.rp2040_pad_route_target() else {
            return;
        };
        for (n, name) in ["pio0", "pio1", "pio2"].into_iter().enumerate() {
            let Some(pio_idx) = self.find_peripheral_index_by_name(name) else {
                continue;
            };
            let Some(lines) = self.peripherals[pio_idx].dev.timer_output_lines(false) else {
                continue;
            };
            if lines.names() != LINE_NAMES {
                continue;
            }
            let function = GPIO_FUNC_PIO0 + n as u32;
            let Some(sio) = self.rp2040_sio_mut(sio_idx) else {
                return;
            };
            for pin in 0..PAD_COUNT.min(32) {
                let line = usize::from(pin);
                sio.bind_pad_route(
                    functions.clone(),
                    &lines,
                    pin,
                    function,
                    line,
                    LINE_NAMES[line],
                );
            }
            self.peripherals[pio_idx].dev.timer_output_lines(true);
        }
    }

    /// Share the ESP32-S3 I²C0 controller's live SCL/SDA levels with S3 GPIO,
    /// so pads whose output matrix routes `I2CEXT0_SCL`/`SDA` read the real
    /// waveform through `read_gpio_pad` (which is what the in-engine logic
    /// analyzer samples). No-op unless both S3 models are on the bus.
    ///
    /// The C3 counterpart is [`Self::wire_esp32c3_i2c_pads`]; unlike the C3
    /// this direction is one-way, because the S3 I²C model resolves its slaves
    /// by address rather than by physical pad route.
    pub(crate) fn wire_esp32s3_i2c_pads(&mut self) {
        use crate::peripherals::esp32s3::gpio::{Esp32s3Gpio, I2C0_SIGNALS, I2C1_SIGNALS};
        use crate::peripherals::esp32s3::i2c::Esp32s3I2c;

        let is_i2c = |p: &crate::bus::PeripheralEntry| {
            p.dev
                .as_any()
                .map(|a| a.is::<Esp32s3I2c>())
                .unwrap_or(false)
        };
        // By name: I2C0 (signals 89/90) and I2C1 (91/92) are the same model,
        // and the programmatic builder registers i2c1 BEFORE i2c0, so "the
        // first one found" bound I2C1's wire to I2C0's signals. A hand-built
        // bus with one unnamed controller still wires it as I2C0.
        let mut controllers: Vec<_> = [("i2c0", I2C0_SIGNALS), ("i2c1", I2C1_SIGNALS)]
            .into_iter()
            .filter_map(|(name, signals)| {
                self.find_peripheral_index_by_name(name)
                    .filter(|&i| is_i2c(&self.peripherals[i]))
                    .map(|i| (i, signals))
            })
            .collect();
        if controllers.is_empty() {
            if let Some(i) = self.peripherals.iter().position(is_i2c) {
                controllers.push((i, I2C0_SIGNALS));
            }
        }
        let gpio_idx = self.peripherals.iter().position(|p| {
            p.dev
                .as_any()
                .map(|a| a.is::<Esp32s3Gpio>())
                .unwrap_or(false)
        });
        let (false, Some(gpio_idx)) = (controllers.is_empty(), gpio_idx) else {
            return;
        };
        let lines: Vec<_> = controllers
            .into_iter()
            .filter_map(|(i2c_idx, signals)| {
                self.peripherals[i2c_idx]
                    .dev
                    .as_any_mut()
                    .and_then(|a| a.downcast_mut::<Esp32s3I2c>())
                    .map(|c| (c.pad_lines_arc(), signals))
            })
            .collect();
        let matrix = self.peripherals[gpio_idx]
            .dev
            .as_any_mut()
            .and_then(|a| a.downcast_mut::<Esp32s3Gpio>())
            .map(|gpio| {
                for (lines, signals) in &lines {
                    gpio.bind_i2c_lines(lines, *signals);
                }
                gpio.out_sel_view()
            });
        // Every I²C controller on the bus learns the live output matrix, so a
        // slave can be reached through whichever one the firmware routes to
        // its pads (`attach_i2c_matrix_twins`). Controllers with fixed pins
        // ignore it.
        if let Some(matrix) = matrix {
            let matrix: std::sync::Arc<dyn crate::peripherals::i2c_matrix::PadOutMatrix> = matrix;
            for p in self.peripherals.iter_mut() {
                if let Some(host) = p.dev.i2c_slave_host() {
                    host.set_pad_matrix(matrix.clone());
                }
            }
        }
    }

    /// Give a slave attached on `controller` twins on every OTHER controller
    /// that reaches pads through the chip's GPIO output matrix. Each twin
    /// claims its address only while that controller's SCL/SDA are routed to
    /// the route's pads, so the slave answers whichever controller the
    /// firmware wires to it — as it does on the board. `make` builds each twin
    /// (a second handle on the same device state); `wrap` is the same bus-trace
    /// choke the primary went through. Returns how many twins were attached:
    /// 0 on a chip without a matrix, or for a route that names no `GPIOn` pads.
    ///
    /// See [`crate::peripherals::i2c_matrix`] for why this is per part.
    pub fn attach_i2c_matrix_twins(
        &mut self,
        controller: &str,
        route: &std::collections::BTreeMap<String, String>,
        mut make: impl FnMut() -> Box<dyn crate::peripherals::i2c::I2cDevice>,
    ) -> usize {
        let Some((scl_pad, sda_pad)) = crate::peripherals::i2c_matrix::route_pads(route) else {
            return 0;
        };
        let mut attached = 0;
        for i in 0..self.peripherals.len() {
            if self.peripherals[i].name == controller {
                continue;
            }
            let name = self.peripherals[i].name.clone();
            let Some(reach) = self.peripherals[i]
                .dev
                .i2c_slave_host()
                .and_then(|h| h.matrix_reach())
            else {
                continue;
            };
            let twin = Box::new(crate::peripherals::i2c_matrix::MatrixRoutedI2c::new(
                make(),
                reach,
                scl_pad,
                sda_pad,
            ));
            let wrapped = bus_trace::wrap_i2c(&name, &self.bus_trace, twin);
            if let Some(host) = self.peripherals[i].dev.i2c_slave_host() {
                host.attach_slave(wrapped);
                attached += 1;
            }
        }
        attached
    }

    /// Bind the ESP32-C3 GP-SPI2 (FSPI) controller's SCK/MOSI/CS wire to the
    /// pads its output matrix can route them to, so a probe on GPIO6 shows the
    /// shifted bytes rather than the GPIO output latch. No-op unless both C3
    /// models are on the bus.
    ///
    /// Unlike the RP2040 there is no pad table to transcribe: the ESP32 GPIO
    /// matrix can route ANY peripheral signal to ANY pad, so every pad is bound
    /// to all three signals and `FUNCn_OUT_SEL_CFG` decides which one is live.
    /// The signal indices are C3-specific — see `SIG_FSPICLK` and friends in
    /// `peripherals::esp32c3::gpio`, cited to esp-idf `gpio_sig_map.h`.
    ///
    /// MISO is deliberately unbound; see [`crate::peripherals::esp_gpspi_wire`].
    pub(crate) fn wire_esp32c3_spi_pads(&mut self) {
        use crate::peripherals::esp32c3::gpio::Esp32c3Gpio;
        use crate::peripherals::esp32c3::spi::Esp32c3Spi;

        let spi_idx = self.peripherals.iter().position(|p| {
            p.dev
                .as_any()
                .map(|a| a.is::<Esp32c3Spi>())
                .unwrap_or(false)
        });
        let gpio_idx = self.peripherals.iter().position(|p| {
            p.dev
                .as_any()
                .map(|a| a.is::<Esp32c3Gpio>())
                .unwrap_or(false)
        });
        // ⚠️ Resolve BOTH before touching either: `pad_lines_arc` CREATES the
        // wire cell, and a controller that owns a cell no route reaches still
        // buffers every launched transaction, arms a wakeup per burst, and
        // narrates into a wire nothing reads.
        let (Some(spi_idx), Some(gpio_idx)) = (spi_idx, gpio_idx) else {
            return;
        };
        let Some(lines) = self.peripherals[spi_idx]
            .dev
            .as_any_mut()
            .and_then(|a| a.downcast_mut::<Esp32c3Spi>())
            .map(Esp32c3Spi::pad_lines_arc)
        else {
            return;
        };
        if let Some(gpio) = self.peripherals[gpio_idx]
            .dev
            .as_any_mut()
            .and_then(|a| a.downcast_mut::<Esp32c3Gpio>())
        {
            gpio.bind_spi_lines(&lines);
        }
    }

    /// Bind each ESP32-C3 UART's TX wire to the pads its output matrix can route
    /// it to, so serial output is a waveform on a remapped pad rather than the
    /// idle GPIO latch. No-op unless C3 GPIO and at least one C3 UART are on the
    /// bus.
    ///
    /// ⚠️ The stock `Serial` console is NOT visible through this, and that is
    /// correct: `U0TXD`'s default pad (GPIO21) is driven through IO_MUX
    /// function 0, bypassing the matrix entirely, so `FUNCn_OUT_SEL` never
    /// names it and the pad genuinely is showing its GPIO state. The binding
    /// goes live the moment firmware remaps TX to a non-IO_MUX pin — which is
    /// what `uart_set_pin` does through `gpio_matrix_out` — and UART1 has no
    /// IO_MUX route on this part at all, so it is matrix-only.
    ///
    /// TX ONLY; see `Esp32c3Gpio::bind_uart_tx_lines`.
    pub(crate) fn wire_esp32c3_uart_pads(&mut self) {
        use crate::peripherals::esp32c3::gpio::Esp32c3Gpio;
        use crate::peripherals::esp_uart::EspUart;

        let Some(gpio_idx) = self.peripherals.iter().position(|p| {
            p.dev
                .as_any()
                .map(|a| a.is::<Esp32c3Gpio>())
                .unwrap_or(false)
        }) else {
            return;
        };
        for (instance, name) in ["uart0", "uart1"].iter().enumerate() {
            let Some(idx) = self.find_peripheral_index_by_name(name) else {
                continue;
            };
            let Some(lines) = self.peripherals[idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<EspUart>())
                .map(EspUart::pad_lines_arc)
            else {
                continue;
            };
            if let Some(gpio) = self.peripherals[gpio_idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<Esp32c3Gpio>())
            {
                gpio.bind_uart_tx_lines(instance, &lines);
            }
        }
    }

    /// The ESP32-S3 counterpart of [`Self::wire_esp32c3_spi_pads`]: bind SPI2
    /// (and SPI3, when the bus carries it) to the S3 output matrix.
    ///
    /// ⚠️ The signal indices are NOT the C3's. `FSPICLK`/`FSPID`/`FSPICS0` are
    /// 101/103/110 here against the C3's 63/65/68, and 63 on the S3 is not a SPI
    /// signal at all — a borrowed constant would decode routed pads as plain and
    /// plain pads as routed, silently, in both directions.
    ///
    /// SPI2 (`FSPI*`, 101..110) and SPI3 (`SPI3_*`, 66..71) are both bound,
    /// each by NAME with its own signal set: the two GP-SPI instances are the
    /// same model type, so the type cannot say which is which.
    pub(crate) fn wire_esp32s3_spi_pads(&mut self) {
        use crate::peripherals::esp32s3::gpio::{Esp32s3Gpio, SPI2_SIGNALS, SPI3_SIGNALS};
        use crate::peripherals::esp32s3::gpspi::Esp32s3Spi;

        let gpio_idx = self.peripherals.iter().position(|p| {
            p.dev
                .as_any()
                .map(|a| a.is::<Esp32s3Gpio>())
                .unwrap_or(false)
        });
        let is_spi = |i: usize| {
            self.peripherals[i]
                .dev
                .as_any()
                .map(|a| a.is::<Esp32s3Spi>())
                .unwrap_or(false)
        };
        // The instance names: `spi2_s3` / `spi3_s3` on the programmatic
        // builder, `spi2` / `spi3` from a yaml. With neither SPI2 name, the
        // first GP-SPI on the bus is SPI2, so a hand-built test bus with one
        // controller still wires.
        let by_name = |names: [&str; 2]| {
            names
                .iter()
                .find_map(|n| self.find_peripheral_index_by_name(n))
                .filter(|&i| is_spi(i))
        };
        let spi2 = by_name(["spi2_s3", "spi2"])
            .or_else(|| (0..self.peripherals.len()).find(|&i| is_spi(i)));
        let spi3 = by_name(["spi3_s3", "spi3"]).filter(|&i| Some(i) != spi2);
        // ⚠️ Resolve BOTH first — `pad_lines_arc` CREATES the wire cell.
        let Some(gpio_idx) = gpio_idx else {
            return;
        };
        for (spi_idx, signals) in [(spi2, SPI2_SIGNALS), (spi3, SPI3_SIGNALS)] {
            let Some(lines) = spi_idx.and_then(|i| {
                self.peripherals[i]
                    .dev
                    .as_any_mut()
                    .and_then(|a| a.downcast_mut::<Esp32s3Spi>())
                    .map(Esp32s3Spi::pad_lines_arc)
            }) else {
                continue;
            };
            if let Some(gpio) = self.peripherals[gpio_idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<Esp32s3Gpio>())
            {
                gpio.bind_spi_lines(&lines, signals);
            }
        }
    }

    /// The ESP32-S3 counterpart of [`Self::wire_esp32c3_uart_pads`]. Same
    /// IO_MUX caveat: `U0TXD`'s default pad is GPIO43 at IO_MUX function 0, so
    /// the stock console route is not matrix-visible; UART2 has no IO_MUX pad at
    /// all and is matrix-only.
    ///
    /// The instance names differ from the C3's because the programmatic builder
    /// registers them as `uart0_s3`/`uart1_s3`/`uart2_s3`; a yaml-built bus
    /// spells them without the suffix, and both are accepted.
    pub(crate) fn wire_esp32s3_uart_pads(&mut self) {
        use crate::peripherals::esp32s3::gpio::Esp32s3Gpio;
        use crate::peripherals::esp_uart::EspUart;

        let Some(gpio_idx) = self.peripherals.iter().position(|p| {
            p.dev
                .as_any()
                .map(|a| a.is::<Esp32s3Gpio>())
                .unwrap_or(false)
        }) else {
            return;
        };
        for (instance, names) in ESP32S3_UART_INSTANCE_NAMES.iter().enumerate() {
            let Some(idx) = names
                .iter()
                .find_map(|n| self.find_peripheral_index_by_name(n))
            else {
                continue;
            };
            let Some(lines) = self.peripherals[idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<EspUart>())
                .map(EspUart::pad_lines_arc)
            else {
                continue;
            };
            if let Some(gpio) = self.peripherals[gpio_idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<Esp32s3Gpio>())
            {
                gpio.bind_uart_tx_lines(instance, &lines);
            }
        }
    }

    /// Wire S3 IO_MUX per-pad controls into S3 GPIO after both models have
    /// been constructed — the S3 counterpart of
    /// [`Self::wire_esp32c3_pad_controls`]. The IO_MUX owns the shared
    /// `IO_MUX_GPIOn_REG` bank; GPIO reads `FUN_WPU` from it to model Arduino
    /// `INPUT_PULLUP`. Without this the S3's per-pad words were write-only
    /// storage and a released `INPUT_PULLUP` pin read 0. No-op on any bus
    /// without both S3 peripherals.
    fn wire_esp_pad_controls<M: 'static, G: 'static, C>(
        &mut self,
        controls_of: fn(&mut M) -> C,
        bind: fn(&mut G, C),
    ) {
        let Some(controls) = self
            .peripherals
            .iter_mut()
            .find_map(|p| p.dev.as_any_mut()?.downcast_mut::<M>())
            .map(controls_of)
        else {
            return;
        };
        if let Some(gpio) = self
            .peripherals
            .iter_mut()
            .find_map(|p| p.dev.as_any_mut()?.downcast_mut::<G>())
        {
            bind(gpio, controls);
        }
    }

    pub(crate) fn wire_esp32s3_pad_controls(&mut self) {
        use crate::peripherals::esp32s3::gpio::Esp32s3Gpio;
        use crate::peripherals::esp32s3::io_mux::Esp32s3IoMux;

        self.wire_esp_pad_controls(
            |io_mux: &mut Esp32s3IoMux| io_mux.pad_controls(),
            Esp32s3Gpio::set_pad_controls,
        );
    }

    pub(crate) fn wire_esp32_pad_controls(&mut self) {
        use crate::peripherals::esp32::gpio::Esp32Gpio;
        use crate::peripherals::esp32::io_mux::Esp32IoMux;

        self.wire_esp_pad_controls(Esp32IoMux::pad_controls, Esp32Gpio::set_pad_controls);
    }

    /// Bind peer MMIO controllers that share physical analog input pads (e.g.
    /// ESP32-S3 RTC `sens_s3` at `0x6000_8800` and digital `sar_adc_s3` at
    /// `0x6004_0000` both sampling GPIO1..GPIO10) to a single
    /// [`crate::peripheral::SharedAdcChannelBank`].
    ///
    /// Board configs route GPIO1..10 analog stimuli to `sar_adc_s3`; binding
    /// peers via the generic [`Peripheral::shared_adc_bank_key`] capability
    /// eliminates the split-brain where `analogRead()` stayed pinned at
    /// mid-scale (2048) while stimuli were seeded on `sar_adc_s3`, with zero
    /// concrete peripheral downcasts. No-op on chips without shared banks.
    pub(crate) fn wire_shared_adc_banks(&mut self) {
        let mut banks: Vec<(
            &'static str,
            std::sync::Arc<crate::peripheral::SharedAdcChannelBank>,
        )> = Vec::new();
        for entry in &self.peripherals {
            let Some(key) = entry.dev.shared_adc_bank_key() else {
                continue;
            };
            if banks.iter().any(|(k, _)| *k == key) {
                continue;
            }
            if let Some(bank) = entry.dev.shared_adc_bank() {
                banks.push((key, bank));
            }
        }
        if banks.is_empty() {
            return;
        }
        for entry in &mut self.peripherals {
            let Some(key) = entry.dev.shared_adc_bank_key() else {
                continue;
            };
            if let Some((_, bank)) = banks.iter().find(|(k, _)| *k == key) {
                entry.dev.bind_shared_adc_bank(std::sync::Arc::clone(bank));
            }
        }
    }

    /// Wire C3 IO_MUX per-pad controls into C3 GPIO after both models have
    /// been constructed. The IO_MUX owns the shared register bank; GPIO reads
    /// `FUN_WPU` from it to model Arduino `INPUT_PULLUP`. No-op on any bus
    /// without both C3 peripherals.
    pub(crate) fn wire_esp32c3_pad_controls(&mut self) {
        use crate::peripherals::esp32c3::gpio::Esp32c3Gpio;
        use crate::peripherals::esp32c3::io_mux::Esp32c3IoMux;

        let io_mux_idx = self.peripherals.iter().position(|p| {
            p.dev
                .as_any()
                .map(|any| any.is::<Esp32c3IoMux>())
                .unwrap_or(false)
        });
        let gpio_idx = self.peripherals.iter().position(|p| {
            p.dev
                .as_any()
                .map(|any| any.is::<Esp32c3Gpio>())
                .unwrap_or(false)
        });
        let (Some(io_mux_idx), Some(gpio_idx)) = (io_mux_idx, gpio_idx) else {
            return;
        };

        let controls = self.peripherals[io_mux_idx]
            .dev
            .as_any()
            .and_then(|any| any.downcast_ref::<Esp32c3IoMux>())
            .map(Esp32c3IoMux::pad_controls);
        if let (Some(controls), Some(gpio)) = (
            controls,
            self.peripherals[gpio_idx]
                .dev
                .as_any_mut()
                .and_then(|any| any.downcast_mut::<Esp32c3Gpio>()),
        ) {
            gpio.set_pad_controls(controls);
        }
    }

    /// Does this bus have either peripheral the pad brackets exist for?
    ///
    /// The brackets run at the MMIO write choke, and before this they cost four
    /// CALLS per peripheral write on every board — two `begin_`, two `finish_` —
    /// each of which immediately answered "not mine". #46 removed the downcast
    /// inside them and the profile barely moved: `begin_esp32c3_io_mux_write`
    /// went 45.2M → 42.7M Ir and `finish_esp32c3_io_mux_write` was
    /// bit-identical. That residual is the call itself, ~4.3 Ir/step across 10M
    /// steps, which is why removing work *inside* a function called ten million
    /// times bought so little.
    ///
    /// So this gates the calls rather than their bodies. Both indices are
    /// resolved once in `rebuild_peripheral_ranges`, so the question is two
    /// `Option` tests, and on a bus with neither peripheral all four calls go.
    #[inline]
    pub(crate) fn pad_brackets_present(&self) -> bool {
        self.esp32c3_io_mux_idx.is_some()
            || self.rp2040_io_bank0_idx.is_some()
            || !self.pad_control_links.is_empty()
            || !self.pad_claim_links.owners.is_empty()
    }

    /// Resolve every pin port's [`pad_control`](crate::pins::PinPort::pad_control)
    /// block by name and hand each port the pulls its block holds now (the
    /// block's reset values on a fresh bus). Called from
    /// `rebuild_peripheral_ranges`, so the indices follow the peripheral list.
    pub(crate) fn rebuild_pad_control_links(&mut self) {
        let mut links = Vec::new();
        for (port, p) in self.peripherals.iter().enumerate() {
            let Some((name, control)) = p.dev.pins().and_then(|pins| pins.pad_control()) else {
                continue;
            };
            match self.peripherals.iter().position(|b| b.name == name) {
                Some(block) => links.push(PadControlLink {
                    block,
                    port,
                    control,
                }),
                None => tracing::warn!(
                    "GPIO port '{}' names pad-control block '{name}', which is not on the \
                     bus; its pulls stay off",
                    p.name
                ),
            }
        }
        self.pad_control_links = links;
        for k in 0..self.pad_control_links.len() {
            let link = self.pad_control_links[k];
            if let Some(port) = self
                .peripherals
                .get_mut(link.port)
                .and_then(|p| p.dev.pins_mut())
            {
                crate::pins::watch_begin(port);
            }
            self.apply_pad_control(link, None);
        }
    }

    /// Decode every pad's pull (and, on RA, its `PmnPFS` PMR/PSEL peripheral
    /// function) from `link`'s block and hand it to the port,
    /// plus, for a `written` (offset, width, value) store that set a pin's
    /// shared output flip-flops ([`crate::pins::PadControl::output_write`]),
    /// that pin's direction and level. A store the block refused (RA `PmnPFS`
    /// behind `PWPR`) leaves the word without the written PDR/PODR and moves
    /// nothing. Then close the push-capture bracket the caller opened.
    fn apply_pad_control(&mut self, link: PadControlLink, written: Option<(u64, u64, u32)>) {
        let mut output = None;
        let mut pulls = [crate::pins::Pull::None; 32];
        let mut functions = [None; 32];
        let count = {
            let (Some(block), Some(port)) = (
                self.peripherals.get(link.block),
                self.peripherals.get(link.port),
            ) else {
                return;
            };
            let Some(pins) = port.dev.pins() else {
                return;
            };
            let count = usize::from(pins.pin_count()).min(pulls.len());
            for (pin, pull) in pulls.iter_mut().enumerate().take(count) {
                *pull = link.control.pull(&*block.dev, pin as u8);
                functions[pin] = link.control.function(&*block.dev, pin as u8);
            }
            if let Some((off, width, value)) = written {
                if let Some(pin) = link.control.output_write(off, width) {
                    let stored = block.dev.read_u32(link.control.offset(pin)).ok();
                    let bits = link.control.decode_output(value);
                    if stored.map(|word| link.control.decode_output(word)) == Some(bits) {
                        output = Some((pin, bits));
                    }
                }
            }
            count
        };
        let Some(port) = self
            .peripherals
            .get_mut(link.port)
            .and_then(|p| p.dev.pins_mut())
        else {
            return;
        };
        for (pin, pull) in pulls.iter().enumerate().take(count) {
            port.set_config_pull(pin as u8, *pull);
            port.set_config_function(pin as u8, functions[pin]);
        }
        if let Some((pin, (pdr, podr))) = output {
            port.set_config_output(pin, pdr, podr);
        }
        crate::pins::watch_end(port);
    }

    /// Bracket a write to a pad-control block (Kinetis PORTx, RA PFS, i.MX RT
    /// IOMUXC): a PE/PCR/PUE write moves the linked port's pads without
    /// touching the GPIO block. Snapshots every linked port; `true` when
    /// `idx` is a linked block, for [`Self::finish_pad_control_write`].
    pub(crate) fn begin_pad_control_write(&mut self, idx: usize) -> bool {
        let mut hit = false;
        for k in 0..self.pad_control_links.len() {
            let link = self.pad_control_links[k];
            if link.block != idx {
                continue;
            }
            hit = true;
            if let Some(port) = self
                .peripherals
                .get_mut(link.port)
                .and_then(|p| p.dev.pins_mut())
            {
                crate::pins::watch_begin(port);
            }
        }
        hit
    }

    /// Complete a successful pad-control write started by
    /// [`Self::begin_pad_control_write`]: hand every linked port its pulls as
    /// the block now holds them (and, for an RA `PmnPFS` store, the written
    /// pin's PDR/PODR), and push what moved. `off`/`width`/`value` are the
    /// store's.
    pub(crate) fn finish_pad_control_write(
        &mut self,
        idx: usize,
        begun: bool,
        off: u64,
        width: u64,
        value: u32,
    ) {
        if !begun {
            return;
        }
        for k in 0..self.pad_control_links.len() {
            let link = self.pad_control_links[k];
            if link.block == idx {
                self.apply_pad_control(link, Some((off, width, value)));
            }
        }
    }

    /// Hand the RTC_IO block's pad state to the GPIO port of the same part
    /// and remember both indices for [`Self::begin_rtc_io_write`]. Called
    /// from `rebuild_peripheral_ranges`, so the link follows the peripheral
    /// list; with no RTC_IO block (every bus but the ESP32 / ESP32-S3 ones)
    /// it stays `None`. Capability calls, no downcast: the block names its
    /// pads ([`Peripheral::rtc_io_pads`](crate::Peripheral::rtc_io_pads)) and
    /// the port takes them only if they are its part's.
    pub(crate) fn rebuild_rtc_io_link(&mut self) {
        self.rtc_io_link = None;
        let Some((rtc, pads)) = self
            .peripherals
            .iter()
            .enumerate()
            .find_map(|(i, p)| p.dev.rtc_io_pads().map(|pads| (i, pads)))
        else {
            return;
        };
        let gpio = self
            .peripherals
            .iter_mut()
            .position(|p| p.dev.attach_rtc_io_pads(pads.clone()));
        if let Some(gpio) = gpio {
            self.rtc_io_link = Some(super::RtcIoLink { rtc, gpio });
        }
    }

    /// Bracket a write to the RTC_IO block: a `MUX_SEL`, `RTC_GPIO_OUT` /
    /// `ENABLE`, `PAD_DRIVER`, pull or `HOLD` write moves the GPIO port's pads
    /// without touching the GPIO block, so the port's push capture is
    /// snapshotted first. One compare on every other write. Returns the GPIO
    /// port's index for [`Self::finish_rtc_io_write`].
    #[inline]
    pub(crate) fn begin_rtc_io_write(&mut self, idx: usize) -> Option<usize> {
        let link = self.rtc_io_link?;
        if link.rtc != idx {
            return None;
        }
        crate::pins::watch_begin(self.peripherals.get_mut(link.gpio)?.dev.pins_mut()?);
        Some(link.gpio)
    }

    /// Complete a successful RTC_IO write started by
    /// [`Self::begin_rtc_io_write`]: the port re-derives its routing
    /// ([`Peripheral::rtc_io_written`](crate::Peripheral::rtc_io_written)),
    /// reports what moved, and on a world net hands the net's levels to
    /// lines a pad handed back to the matrix now carries.
    pub(crate) fn finish_rtc_io_write(&mut self, gpio: Option<usize>) {
        let Some(gpio) = gpio else {
            return;
        };
        let Some(p) = self.peripherals.get_mut(gpio) else {
            return;
        };
        p.dev.rtc_io_written();
        if let Some(port) = p.dev.pins_mut() {
            crate::pins::watch_end(port);
        }
        if self.wire_inputs_live {
            self.deliver_wire_input_edges(gpio);
        }
    }

    /// Bracket a C3 IO_MUX write with GPIO push-capture sampling. A `FUN_WPU`
    /// write changes an input pad electrically even though the GPIO register
    /// block itself is not written, so the usual GPIO-local write hooks would
    /// otherwise miss the edge. The returned GPIO index is passed to
    /// [`Self::finish_esp32c3_io_mux_write`] after the MMIO write succeeds.
    pub(crate) fn begin_esp32c3_io_mux_write(&mut self, io_mux_idx: usize) -> Option<usize> {
        // Called on EVERY peripheral write, so the "not my peripheral" answer
        // has to be a compare rather than a downcast — and on a bus with no
        // C3 IO_MUX at all, `esp32c3_io_mux_idx` is `None` and nothing can
        // match. Both indices are resolved once in `rebuild_peripheral_ranges`.
        if self.esp32c3_io_mux_idx != Some(io_mux_idx) {
            return None;
        }
        // The cache says this slot was the IO_MUX at the last rebuild. A test
        // that swaps the device without rebuilding used to fail the downcast
        // and skip the bracket. Keep that: a compare alone would snapshot the
        // GPIO tap for a write that did not touch the mux.
        let still_mux = self.peripherals.get(io_mux_idx).is_some_and(|p| {
            p.dev
                .as_any()
                .is_some_and(|any| any.is::<crate::peripherals::esp32c3::io_mux::Esp32c3IoMux>())
        });
        if !still_mux {
            return None;
        }
        let gpio_idx = self.esp32c3_gpio_idx?;
        // `get_mut`, not `[]`: the index is now a cache rather than a live
        // `position()`, so a stale one would panic here where the old code
        // simply found nothing. Degrading to "no bracket" matches what
        // `dport_cross_core_pending` does with its cached index.
        crate::pins::watch_begin(self.peripherals.get_mut(gpio_idx)?.dev.pins_mut()?);
        Some(gpio_idx)
    }

    /// Complete a successful C3 IO_MUX write started by
    /// [`Self::begin_esp32c3_io_mux_write`], pushing any changed pad level to
    /// the in-engine logic tap.
    pub(crate) fn finish_esp32c3_io_mux_write(&mut self, gpio_idx: Option<usize>) {
        let Some(gpio_idx) = gpio_idx else {
            return;
        };
        if let Some(port) = self
            .peripherals
            .get_mut(gpio_idx)
            .and_then(|p| p.dev.pins_mut())
        {
            crate::pins::watch_end(port);
        }
    }

    /// Bracket an RP2040 IO_BANK0 write with SIO push-capture re-sync.
    ///
    /// `GPIOn_CTRL.FUNCSEL` lives in IO_BANK0, not SIO. SIO owns the pad-route
    /// table and the logic tap, and its local write hooks only fire on
    /// `GPIO_OUT`/`GPIO_OE`. Without this bracket, a probe armed while FUNCSEL
    /// is still NULL stays bound to the pad latch forever after firmware muxes
    /// the pad to UART/SPI/I²C — the playground arms before firmware runs, so
    /// that is the normal order. Mirrors [`Self::begin_esp32c3_io_mux_write`].
    pub(crate) fn begin_rp2040_io_bank0_write(&mut self, io_bank0_idx: usize) -> Option<usize> {
        // See `begin_esp32c3_io_mux_write`: a compare, not a downcast.
        if self.rp2040_io_bank0_idx != Some(io_bank0_idx) {
            return None;
        }
        // Same stale-slot rule as `begin_esp32c3_io_mux_write`.
        let still_bank = self.peripherals.get(io_bank0_idx).is_some_and(|p| {
            p.dev
                .as_any()
                .is_some_and(|any| any.is::<crate::peripherals::rp2040::io_bank0::Rp2040IoBank0>())
        });
        if !still_bank {
            return None;
        }
        let sio_idx = self.rp2040_sio_idx?;
        // `get_mut`, not `[]`: the index is now a cache rather than a live
        // `position()`, so a stale one would panic here where the old code
        // simply found nothing. Degrading to "no bracket" matches what
        // `dport_cross_core_pending` does with its cached index.
        crate::pins::watch_begin(self.peripherals.get_mut(sio_idx)?.dev.pins_mut()?);
        Some(sio_idx)
    }

    /// Complete a successful RP2040 IO_BANK0 write started by
    /// [`Self::begin_rp2040_io_bank0_write`]: report any pad-level change and
    /// re-register watched channels with the wires the new FUNCSEL selects.
    pub(crate) fn finish_rp2040_io_bank0_write(&mut self, sio_idx: Option<usize>) {
        let Some(sio_idx) = sio_idx else {
            return;
        };
        if let Some(port) = self
            .peripherals
            .get_mut(sio_idx)
            .and_then(|p| p.dev.pins_mut())
        {
            crate::pins::watch_end(port);
        }
        // A pad on a world net that FUNCSEL just handed to a peripheral line
        // gives that line the level the net holds there.
        if self.wire_inputs_live {
            if let Some(port) = self
                .peripherals
                .get_mut(sio_idx)
                .and_then(|p| p.dev.pins_mut())
            {
                port.routes_changed();
            }
            self.deliver_wire_input_edges(sio_idx);
        }
    }

    /// Resolve the [`PadClaimLinks`](super::PadClaimLinks): every peripheral
    /// that names its own pads and every pin port that follows those names.
    /// Called when a world `gpio_net` joins a pad and when the logic analyzer
    /// arms or disarms a pad watch; empty while neither is live.
    pub(crate) fn rebuild_pad_claim_links(&mut self) {
        let mut links = super::PadClaimLinks::default();
        if self.wire_inputs_live || self.pad_watch_live {
            for (i, p) in self.peripherals.iter().enumerate() {
                if p.dev.claims_pads() {
                    links.owners.push(i);
                }
                if p.dev.reads_pad_claims() {
                    links.ports.push(i);
                }
            }
            if links.ports.is_empty() {
                links.owners.clear();
            }
        }
        self.pad_claim_links = links;
    }

    /// Bracket a write, event or bus tick of a peripheral that names its own
    /// pads (nRF `PSEL`, `ENABLE`): snapshot every claim-reading port. `true` when
    /// `idx` is such a peripheral, for [`Self::finish_pad_claim_write`].
    pub(crate) fn begin_pad_claim_write(&mut self, idx: usize) -> bool {
        if !self.pad_claim_links.owners.contains(&idx) {
            return false;
        }
        for k in 0..self.pad_claim_links.ports.len() {
            let port = self.pad_claim_links.ports[k];
            if let Some(pins) = self
                .peripherals
                .get_mut(port)
                .and_then(|p| p.dev.pins_mut())
            {
                crate::pins::watch_begin(pins);
            }
        }
        true
    }

    /// Complete a write started by [`Self::begin_pad_claim_write`]: report
    /// the pads whose drive moved, re-register line taps for the new routing
    /// and hand the net's levels to lines that just gained a pad.
    pub(crate) fn finish_pad_claim_write(&mut self, begun: bool) {
        if !begun {
            return;
        }
        for k in 0..self.pad_claim_links.ports.len() {
            let port = self.pad_claim_links.ports[k];
            if let Some(pins) = self
                .peripherals
                .get_mut(port)
                .and_then(|p| p.dev.pins_mut())
            {
                crate::pins::watch_end(pins);
                pins.routes_changed();
            }
        }
        for k in 0..self.pad_claim_links.ports.len() {
            let port = self.pad_claim_links.ports[k];
            self.deliver_wire_input_edges(port);
        }
        self.service_physical_pad_watchers();
    }

    /// Wire the STM32 SPI bit engines' live SCK/MOSI/MISO levels into the
    /// STM32 GPIO ports, so pads whose MODER/AFR (V2) or CRL/CRH CNF (F1)
    /// route an SPI alternate function read the real waveform through
    /// `read_gpio_pad` (which is what the in-engine logic analyzer samples).
    /// The SPI counterpart of [`Self::wire_esp32c3_i2c_pads`]; no-op on buses
    /// without a classic/FIFO STM32 SPI.
    ///
    /// Signal mapping comes from static per-family AF tables sourced from the
    /// datasheet alternate-function maps:
    /// * L4 (FIFO SPI + V2 GPIO): STM32L476 datasheet DS10198 Table 17 —
    ///   SPI1/SPI2 on AF5, SPI3 on AF6, NSS included.
    /// * G4, WB and L0: their own tables (`pad_map: stm32g4` / `stm32wb` /
    ///   `stm32l0`), read off ST's open pin data, NSS included — each
    ///   disagrees with the L4 or F4 table on some pad.
    /// * F4 (classic SPI + V2 GPIO): STM32F407 datasheet DS8626 Table 9 —
    ///   SPI1/SPI2 on AF5.
    /// * F1 (classic SPI + F1 GPIO): RM0008 §9.3 default pinout, no AFIO
    ///   remap (remap is not modeled). F1 MISO pads are input-mode on real
    ///   silicon and are intentionally not routed (see `GpioPort` docs).
    /// * H5-class "SPI v3" parts (H563/H735/WBA52/U575): one table per pinout,
    ///   selected by the chip yaml's `pad_map:` — the register file alone
    ///   cannot pick one (see [`SpiPadMap`]).
    pub(crate) fn wire_stm32_spi_pads(&mut self) {
        use crate::peripherals::gpio::{GpioPort, GpioRegisterLayout};
        use crate::peripherals::spi::{Spi, SpiPadMap, SpiSignal};
        use SpiSignal::{Miso, Mosi, Nss, Sck};

        // (spi, port, pin, AF, signal, func) — V2 ports, L4 parts (DS10198
        // Table 17: SPI1-3).
        const L4: &[(&str, char, u8, u8, SpiSignal, &str)] = &[
            ("spi1", 'a', 5, 5, Sck, "SPI1_SCK"),
            ("spi1", 'a', 6, 5, Miso, "SPI1_MISO"),
            ("spi1", 'a', 7, 5, Mosi, "SPI1_MOSI"),
            ("spi1", 'b', 3, 5, Sck, "SPI1_SCK"),
            ("spi1", 'b', 4, 5, Miso, "SPI1_MISO"),
            ("spi1", 'b', 5, 5, Mosi, "SPI1_MOSI"),
            ("spi1", 'e', 13, 5, Sck, "SPI1_SCK"),
            ("spi1", 'e', 14, 5, Miso, "SPI1_MISO"),
            ("spi1", 'e', 15, 5, Mosi, "SPI1_MOSI"),
            ("spi2", 'b', 10, 5, Sck, "SPI2_SCK"),
            ("spi2", 'b', 13, 5, Sck, "SPI2_SCK"),
            ("spi2", 'b', 14, 5, Miso, "SPI2_MISO"),
            ("spi2", 'b', 15, 5, Mosi, "SPI2_MOSI"),
            ("spi2", 'c', 2, 5, Miso, "SPI2_MISO"),
            ("spi2", 'c', 3, 5, Mosi, "SPI2_MOSI"),
            ("spi2", 'd', 1, 5, Sck, "SPI2_SCK"),
            ("spi2", 'd', 3, 5, Miso, "SPI2_MISO"),
            ("spi2", 'd', 4, 5, Mosi, "SPI2_MOSI"),
            ("spi3", 'b', 3, 6, Sck, "SPI3_SCK"),
            ("spi3", 'b', 4, 6, Miso, "SPI3_MISO"),
            ("spi3", 'b', 5, 6, Mosi, "SPI3_MOSI"),
            ("spi3", 'c', 10, 6, Sck, "SPI3_SCK"),
            ("spi3", 'c', 11, 6, Miso, "SPI3_MISO"),
            ("spi3", 'c', 12, 6, Mosi, "SPI3_MOSI"),
            // NSS (hardware slave select), read off ST's open pin data for the
            // L47x (`GPIO-STM32L47x_gpio_v1_0_Modes.xml`, which agrees with
            // every SCK/MISO/MOSI row above). PA4 and PA15 carry SPI1_NSS at
            // AF5 and SPI3_NSS at AF6: the AF nibble picks the controller.
            ("spi1", 'a', 4, 5, Nss, "SPI1_NSS"),
            ("spi1", 'a', 15, 5, Nss, "SPI1_NSS"),
            ("spi1", 'e', 12, 5, Nss, "SPI1_NSS"),
            ("spi2", 'b', 9, 5, Nss, "SPI2_NSS"),
            ("spi2", 'b', 12, 5, Nss, "SPI2_NSS"),
            ("spi2", 'd', 0, 5, Nss, "SPI2_NSS"),
            ("spi3", 'a', 4, 6, Nss, "SPI3_NSS"),
            ("spi3", 'a', 15, 6, Nss, "SPI3_NSS"),
        ];
        // ── STM32G4 parts ───────────────────────────────────────────────────
        //
        // STM32G47x (ST open pin data `GPIO-STM32G47x_gpio_v1_0_Modes.xml`,
        // the CubeMX source of DS12288's alternate-function table). Its own
        // table, not the L4 one, because the two disagree: PE12-PE15 at AF5
        // are SPI4 on a G4 but SPI1 NSS/SCK/MISO/MOSI on an L4, PB10/AF5 is
        // SPI2_SCK on an L4 and not SPI on a G4, and the G4 puts SPI2 on
        // PA10/PA11 and PF0/PF1/PF9/PF10. SPI4 is not modelled. Selected by
        // the chip yaml's `pad_map: stm32g4`.
        const G4: &[(&str, char, u8, u8, SpiSignal, &str)] = &[
            ("spi1", 'a', 4, 5, Nss, "SPI1_NSS"),
            ("spi1", 'a', 5, 5, Sck, "SPI1_SCK"),
            ("spi1", 'a', 6, 5, Miso, "SPI1_MISO"),
            ("spi1", 'a', 7, 5, Mosi, "SPI1_MOSI"),
            ("spi1", 'a', 15, 5, Nss, "SPI1_NSS"),
            ("spi1", 'b', 3, 5, Sck, "SPI1_SCK"),
            ("spi1", 'b', 4, 5, Miso, "SPI1_MISO"),
            ("spi1", 'b', 5, 5, Mosi, "SPI1_MOSI"),
            ("spi1", 'g', 2, 5, Sck, "SPI1_SCK"),
            ("spi1", 'g', 3, 5, Miso, "SPI1_MISO"),
            ("spi1", 'g', 4, 5, Mosi, "SPI1_MOSI"),
            ("spi1", 'g', 5, 5, Nss, "SPI1_NSS"),
            ("spi2", 'a', 10, 5, Miso, "SPI2_MISO"),
            ("spi2", 'a', 11, 5, Mosi, "SPI2_MOSI"),
            ("spi2", 'b', 12, 5, Nss, "SPI2_NSS"),
            ("spi2", 'b', 13, 5, Sck, "SPI2_SCK"),
            ("spi2", 'b', 14, 5, Miso, "SPI2_MISO"),
            ("spi2", 'b', 15, 5, Mosi, "SPI2_MOSI"),
            ("spi2", 'd', 15, 6, Nss, "SPI2_NSS"),
            ("spi2", 'f', 0, 5, Nss, "SPI2_NSS"),
            ("spi2", 'f', 1, 5, Sck, "SPI2_SCK"),
            ("spi2", 'f', 9, 5, Sck, "SPI2_SCK"),
            ("spi2", 'f', 10, 5, Sck, "SPI2_SCK"),
            ("spi3", 'a', 4, 6, Nss, "SPI3_NSS"),
            ("spi3", 'a', 15, 6, Nss, "SPI3_NSS"),
            ("spi3", 'b', 3, 6, Sck, "SPI3_SCK"),
            ("spi3", 'b', 4, 6, Miso, "SPI3_MISO"),
            ("spi3", 'b', 5, 6, Mosi, "SPI3_MOSI"),
            ("spi3", 'c', 10, 6, Sck, "SPI3_SCK"),
            ("spi3", 'c', 11, 6, Miso, "SPI3_MISO"),
            ("spi3", 'c', 12, 6, Mosi, "SPI3_MOSI"),
            ("spi3", 'g', 9, 6, Sck, "SPI3_SCK"),
        ];
        // ── STM32WB parts ───────────────────────────────────────────────────
        //
        // STM32WB55 (ST open pin data `GPIO-STM32WB55x_gpio_v1_0_Modes.xml`,
        // DS11929's alternate-function table). SPI1 and SPI2 on AF5 except
        // PC1/AF3 (SPI2_MOSI) and PD3/AF3 (SPI2_SCK, where AF5 is
        // SPI2_MISO). The WB has no SPI3 and no PE12-PE15, which is why it
        // does not share the L4 table. Selected by `pad_map: stm32wb`.
        const WB: &[(&str, char, u8, u8, SpiSignal, &str)] = &[
            ("spi1", 'a', 1, 5, Sck, "SPI1_SCK"),
            ("spi1", 'a', 4, 5, Nss, "SPI1_NSS"),
            ("spi1", 'a', 5, 5, Sck, "SPI1_SCK"),
            ("spi1", 'a', 6, 5, Miso, "SPI1_MISO"),
            ("spi1", 'a', 7, 5, Mosi, "SPI1_MOSI"),
            ("spi1", 'a', 11, 5, Miso, "SPI1_MISO"),
            ("spi1", 'a', 12, 5, Mosi, "SPI1_MOSI"),
            ("spi1", 'a', 15, 5, Nss, "SPI1_NSS"),
            ("spi1", 'b', 2, 5, Nss, "SPI1_NSS"),
            ("spi1", 'b', 3, 5, Sck, "SPI1_SCK"),
            ("spi1", 'b', 4, 5, Miso, "SPI1_MISO"),
            ("spi1", 'b', 5, 5, Mosi, "SPI1_MOSI"),
            ("spi2", 'a', 9, 5, Sck, "SPI2_SCK"),
            ("spi2", 'b', 9, 5, Nss, "SPI2_NSS"),
            ("spi2", 'b', 10, 5, Sck, "SPI2_SCK"),
            ("spi2", 'b', 12, 5, Nss, "SPI2_NSS"),
            ("spi2", 'b', 13, 5, Sck, "SPI2_SCK"),
            ("spi2", 'b', 14, 5, Miso, "SPI2_MISO"),
            ("spi2", 'b', 15, 5, Mosi, "SPI2_MOSI"),
            ("spi2", 'c', 1, 3, Mosi, "SPI2_MOSI"),
            ("spi2", 'c', 2, 5, Miso, "SPI2_MISO"),
            ("spi2", 'c', 3, 5, Mosi, "SPI2_MOSI"),
            ("spi2", 'd', 0, 5, Nss, "SPI2_NSS"),
            ("spi2", 'd', 1, 5, Sck, "SPI2_SCK"),
            ("spi2", 'd', 3, 3, Sck, "SPI2_SCK"),
            ("spi2", 'd', 3, 5, Miso, "SPI2_MISO"),
            ("spi2", 'd', 4, 5, Mosi, "SPI2_MOSI"),
        ];
        // ── STM32L0 parts ───────────────────────────────────────────────────
        //
        // STM32L07x (ST open pin data `GPIO-STM32L071_gpio_v1_0_Modes.xml`,
        // DS10685's alternate-function table). A classic-layout SPI on V2
        // ports, so before this table the L073 fell through to the F4 one —
        // AF5 rows on a part whose SPI1 sits on AF0. Selected by
        // `pad_map: stm32l0`.
        const L0: &[(&str, char, u8, u8, SpiSignal, &str)] = &[
            ("spi1", 'a', 4, 0, Nss, "SPI1_NSS"),
            ("spi1", 'a', 5, 0, Sck, "SPI1_SCK"),
            ("spi1", 'a', 6, 0, Miso, "SPI1_MISO"),
            ("spi1", 'a', 7, 0, Mosi, "SPI1_MOSI"),
            ("spi1", 'a', 11, 0, Miso, "SPI1_MISO"),
            ("spi1", 'a', 12, 0, Mosi, "SPI1_MOSI"),
            ("spi1", 'a', 15, 0, Nss, "SPI1_NSS"),
            ("spi1", 'b', 3, 0, Sck, "SPI1_SCK"),
            ("spi1", 'b', 4, 0, Miso, "SPI1_MISO"),
            ("spi1", 'b', 5, 0, Mosi, "SPI1_MOSI"),
            ("spi1", 'e', 12, 2, Nss, "SPI1_NSS"),
            ("spi1", 'e', 13, 2, Sck, "SPI1_SCK"),
            ("spi1", 'e', 14, 2, Miso, "SPI1_MISO"),
            ("spi1", 'e', 15, 2, Mosi, "SPI1_MOSI"),
            ("spi2", 'b', 9, 5, Nss, "SPI2_NSS"),
            ("spi2", 'b', 10, 5, Sck, "SPI2_SCK"),
            ("spi2", 'b', 12, 0, Nss, "SPI2_NSS"),
            ("spi2", 'b', 13, 0, Sck, "SPI2_SCK"),
            ("spi2", 'b', 14, 0, Miso, "SPI2_MISO"),
            ("spi2", 'b', 15, 0, Mosi, "SPI2_MOSI"),
            ("spi2", 'c', 2, 2, Miso, "SPI2_MISO"),
            ("spi2", 'c', 3, 2, Mosi, "SPI2_MOSI"),
            ("spi2", 'd', 0, 1, Nss, "SPI2_NSS"),
            ("spi2", 'd', 1, 1, Sck, "SPI2_SCK"),
            ("spi2", 'd', 3, 2, Miso, "SPI2_MISO"),
            ("spi2", 'd', 4, 1, Mosi, "SPI2_MOSI"),
        ];
        // V2 ports, F4 parts (DS8626 Table 9: SPI1-2; the F401's DS9716
        // Table 9 agrees on every row). NSS is routed as on the G0, so an F4
        // pair on a world `gpio_net` can use the hardware slave select:
        // SPI1_NSS on PA4/PA15, SPI2_NSS on PB9/PB12, all AF5.
        const F4: &[(&str, char, u8, u8, SpiSignal, &str)] = &[
            ("spi1", 'a', 4, 5, Nss, "SPI1_NSS"),
            ("spi1", 'a', 15, 5, Nss, "SPI1_NSS"),
            ("spi2", 'b', 9, 5, Nss, "SPI2_NSS"),
            ("spi2", 'b', 12, 5, Nss, "SPI2_NSS"),
            ("spi1", 'a', 5, 5, Sck, "SPI1_SCK"),
            ("spi1", 'a', 6, 5, Miso, "SPI1_MISO"),
            ("spi1", 'a', 7, 5, Mosi, "SPI1_MOSI"),
            ("spi1", 'b', 3, 5, Sck, "SPI1_SCK"),
            ("spi1", 'b', 4, 5, Miso, "SPI1_MISO"),
            ("spi1", 'b', 5, 5, Mosi, "SPI1_MOSI"),
            ("spi2", 'b', 10, 5, Sck, "SPI2_SCK"),
            ("spi2", 'b', 13, 5, Sck, "SPI2_SCK"),
            ("spi2", 'b', 14, 5, Miso, "SPI2_MISO"),
            ("spi2", 'b', 15, 5, Mosi, "SPI2_MOSI"),
            ("spi2", 'c', 2, 5, Miso, "SPI2_MISO"),
            ("spi2", 'c', 3, 5, Mosi, "SPI2_MOSI"),
        ];
        // F1 ports (RM0008 §9.3 default mapping, SPI1-2, SCK/MOSI only).
        const F1: &[(&str, char, u8, SpiSignal, &str)] = &[
            ("spi1", 'a', 5, Sck, "SPI1_SCK"),
            ("spi1", 'a', 7, Mosi, "SPI1_MOSI"),
            ("spi2", 'b', 13, Sck, "SPI2_SCK"),
            ("spi2", 'b', 15, Mosi, "SPI2_MOSI"),
        ];

        // ── H5/H7 "SPI v3" parts ────────────────────────────────────────────
        //
        // A SEPARATE table, not extra rows on L4/F4, because these parts put
        // SPI3_MOSI on AF7 where the L4 puts it on AF6 — and because the WBA
        // table below contradicts this one outright.
        //
        // STM32H563 (DS14258 Rev 6, Table 15 "Alternate functions AF0 to AF7",
        // page 106 port A, page 107 port B) and STM32H735 (DS13312 Rev 4,
        // Table 9 "pin alternate functions", page 96 port A start, page 97
        // ports A, pages 98-99 port B) were read independently and AGREE row
        // for row on every entry below, which is why one table serves both.
        //
        // Ports C-H are deliberately ABSENT: those pages cover ports A and B,
        // and a row for a port whose AF column was not read would be exactly
        // the unverified pin table this split exists to prevent.
        const H5: &[(&str, char, u8, u8, SpiSignal, &str)] = &[
            ("spi1", 'a', 5, 5, Sck, "SPI1_SCK"),
            ("spi1", 'a', 6, 5, Miso, "SPI1_MISO"),
            ("spi1", 'a', 7, 5, Mosi, "SPI1_MOSI"),
            ("spi1", 'b', 3, 5, Sck, "SPI1_SCK"),
            ("spi1", 'b', 4, 5, Miso, "SPI1_MISO"),
            ("spi1", 'b', 5, 5, Mosi, "SPI1_MOSI"),
            ("spi2", 'a', 9, 5, Sck, "SPI2_SCK"),
            ("spi2", 'a', 12, 5, Sck, "SPI2_SCK"),
            ("spi2", 'b', 10, 5, Sck, "SPI2_SCK"),
            ("spi2", 'b', 13, 5, Sck, "SPI2_SCK"),
            ("spi2", 'b', 14, 5, Miso, "SPI2_MISO"),
            ("spi2", 'b', 15, 5, Mosi, "SPI2_MOSI"),
            // SPI3 sits on AF6 for SCK/MISO but AF7 for MOSI on BOTH parts —
            // PB5/AF6 is I2C4_SMBA on the H563 and I2C4_SMBA on the H735, not
            // SPI3_MOSI. Reading AF6 across the row would put a bus waveform on
            // an SMBus alert pin.
            ("spi3", 'b', 3, 6, Sck, "SPI3_SCK"),
            ("spi3", 'b', 4, 6, Miso, "SPI3_MISO"),
            ("spi3", 'b', 2, 7, Mosi, "SPI3_MOSI"),
            ("spi3", 'b', 5, 7, Mosi, "SPI3_MOSI"),
        ];
        // ── STM32WBA parts ──────────────────────────────────────────────────
        //
        // STM32WBA52, DS14127 Rev 10, Table 25 "Alternate function AF0 to AF7",
        // page 76 (port A) and page 77 (port B). The AF5 column header on both
        // pages reads simply `SPI1`.
        //
        // ⚠️ THIS TABLE CONTRADICTS `H5` ABOVE AND THE TWO MUST NEVER MERGE:
        // PB3/AF5 is SPI1_MISO here and SPI1_SCK there; PB4/AF5 is SPI1_SCK
        // here and SPI1_MISO there. Both parts carry `profile: "stm32h5"`, so
        // only the declared `pad_map` tells them apart.
        //
        // The WBA52 has ONE SPI, and its MOSI is on port A while SCK/MISO are
        // on port B — not a typo.
        const WBA: &[(&str, char, u8, u8, SpiSignal, &str)] = &[
            ("spi1", 'b', 4, 5, Sck, "SPI1_SCK"),
            ("spi1", 'b', 3, 5, Miso, "SPI1_MISO"),
            ("spi1", 'a', 15, 5, Mosi, "SPI1_MOSI"),
        ];
        // ── STM32U5 parts ───────────────────────────────────────────────────
        //
        // STM32U575 (DS13737 Rev 5 — ST's current U575 datasheet, the number
        // the board docs call "DS13736" — Table 27 "Alternate function AF0 to
        // AF7", pages 125-133), read row for row for ports A-H and
        // cross-checked against the CubeMX-generated
        // `PeripheralPins_NUCLEO_U575ZI_Q.c` shipped with framework-
        // arduinoststm32: it agrees on every AF it lists (it omits PG11, whose
        // SPI3_MOSI/AF6 row comes from the datasheet table).
        //
        // The NUCLEO-U575ZI-Q Arduino SPI header is SPI1 on PA4 (NSS) / PA5
        // (SCK) / PA6 (MISO) / PA7 (MOSI), all AF5. PA4 is NOT routed: the
        // H5-class "SPI v3" model has no net slave to read an NSS pad (only
        // the classic/FIFO engine does, which is why only the G0/F4/L4/G4/WB/
        // L0 tables carry NSS rows) — the same gap the H5/WBA tables have.
        // The U575's AF map is a third pinout on the shared SPI-v3 register
        // file, which is why it is a `SpiPadMap` variant and not a wider H5
        // table.
        //
        // ⚠️ SPI3 on this part is NOT uniformly AF6: PD6/AF5 is SPI3_MOSI
        // (AF6 on PD6 is MDF1_SDI1), and PB3/PB4 carry SPI1 SCK/MISO at AF5
        // and SPI3 SCK/MISO at AF6. PD3 carries SPI2_SCK at AF3 AND
        // SPI2_MISO at AF5 — both rows are bound, selectable per AF nibble.
        //
        // Port I is absent on purpose: Table 27 lists PI1/PI2/PI3 AF5 as
        // SPI2 SCK/MISO/MOSI, but the router below walks ports A-H only, so
        // those rows would be dead code today. Second-pass gap, named rather
        // than silently dropped.
        const U5: &[(&str, char, u8, u8, SpiSignal, &str)] = &[
            // SPI1, Arduino-header row first.
            ("spi1", 'a', 5, 5, Sck, "SPI1_SCK"),
            ("spi1", 'a', 6, 5, Miso, "SPI1_MISO"),
            ("spi1", 'a', 7, 5, Mosi, "SPI1_MOSI"),
            ("spi1", 'a', 1, 5, Sck, "SPI1_SCK"),
            ("spi1", 'a', 11, 5, Miso, "SPI1_MISO"),
            ("spi1", 'a', 12, 5, Mosi, "SPI1_MOSI"),
            ("spi1", 'b', 3, 5, Sck, "SPI1_SCK"),
            ("spi1", 'b', 4, 5, Miso, "SPI1_MISO"),
            ("spi1", 'b', 5, 5, Mosi, "SPI1_MOSI"),
            ("spi1", 'e', 13, 5, Sck, "SPI1_SCK"),
            ("spi1", 'e', 14, 5, Miso, "SPI1_MISO"),
            ("spi1", 'e', 15, 5, Mosi, "SPI1_MOSI"),
            ("spi1", 'g', 2, 5, Sck, "SPI1_SCK"),
            ("spi1", 'g', 3, 5, Miso, "SPI1_MISO"),
            ("spi1", 'g', 4, 5, Mosi, "SPI1_MOSI"),
            // SPI2.
            ("spi2", 'a', 9, 3, Sck, "SPI2_SCK"),
            ("spi2", 'b', 10, 5, Sck, "SPI2_SCK"),
            ("spi2", 'b', 13, 5, Sck, "SPI2_SCK"),
            ("spi2", 'b', 14, 5, Miso, "SPI2_MISO"),
            ("spi2", 'b', 15, 5, Mosi, "SPI2_MOSI"),
            ("spi2", 'c', 1, 3, Mosi, "SPI2_MOSI"),
            ("spi2", 'c', 2, 5, Miso, "SPI2_MISO"),
            ("spi2", 'c', 3, 5, Mosi, "SPI2_MOSI"),
            ("spi2", 'd', 1, 5, Sck, "SPI2_SCK"),
            ("spi2", 'd', 3, 3, Sck, "SPI2_SCK"),
            ("spi2", 'd', 3, 5, Miso, "SPI2_MISO"),
            ("spi2", 'd', 4, 5, Mosi, "SPI2_MOSI"),
            // SPI3: PD6/AF5 MOSI is the one non-AF6 data row.
            ("spi3", 'b', 3, 6, Sck, "SPI3_SCK"),
            ("spi3", 'b', 4, 6, Miso, "SPI3_MISO"),
            ("spi3", 'b', 5, 6, Mosi, "SPI3_MOSI"),
            ("spi3", 'c', 10, 6, Sck, "SPI3_SCK"),
            ("spi3", 'c', 11, 6, Miso, "SPI3_MISO"),
            ("spi3", 'c', 12, 6, Mosi, "SPI3_MOSI"),
            ("spi3", 'd', 6, 5, Mosi, "SPI3_MOSI"),
            ("spi3", 'g', 9, 6, Sck, "SPI3_SCK"),
            ("spi3", 'g', 10, 6, Miso, "SPI3_MISO"),
            ("spi3", 'g', 11, 6, Mosi, "SPI3_MOSI"),
        ];

        // ── STM32G0 parts ───────────────────────────────────────────────────
        //
        // STM32G071 (DS12232, "Port A/Port B alternate function mapping"
        // tables, AF0 column). The FIFO register file behind a V2 port would
        // otherwise pick the L4 table, whose AF5 is not SPI on a G0.
        // Selected by the chip yaml's `pad_map: stm32g0`. NSS is routed (as
        // in the F4 table) because a pair on a world `gpio_net` uses it as the
        // hardware slave select.
        const G0: &[(&str, char, u8, u8, SpiSignal, &str)] = &[
            ("spi1", 'a', 4, 0, Nss, "SPI1_NSS"),
            ("spi1", 'a', 5, 0, Sck, "SPI1_SCK"),
            ("spi1", 'a', 6, 0, Miso, "SPI1_MISO"),
            ("spi1", 'a', 7, 0, Mosi, "SPI1_MOSI"),
            ("spi1", 'a', 15, 0, Nss, "SPI1_NSS"),
            ("spi1", 'b', 3, 0, Sck, "SPI1_SCK"),
            ("spi1", 'b', 4, 0, Miso, "SPI1_MISO"),
            ("spi1", 'b', 5, 0, Mosi, "SPI1_MOSI"),
            ("spi2", 'b', 12, 0, Nss, "SPI2_NSS"),
            ("spi2", 'b', 13, 0, Sck, "SPI2_SCK"),
            ("spi2", 'b', 14, 0, Miso, "SPI2_MISO"),
            ("spi2", 'b', 15, 0, Mosi, "SPI2_MOSI"),
        ];

        for spi_name in ["spi1", "spi2", "spi3"] {
            let Some(spi_idx) = self.find_peripheral_index_by_name(spi_name) else {
                continue;
            };
            // ⚠️ `publishes_stm32_pad_wire`, NOT `is_stm32_wire_layout`. The
            // latter asks "does this have a BIT ENGINE", which the H5 does not
            // and must not be claimed to — see the warning on that predicate
            // about the `feat/spi-edge-sampling` branch, which reuses it to
            // refuse edge-accurate slave sampling. Pad publication and bit-level
            // sampling are different capabilities and this is the pad one.
            let Some((fifo, h5, pad_map, lines)) = self.peripherals[spi_idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<Spi>())
                .filter(|s| s.publishes_stm32_pad_wire())
                .map(|s| {
                    (
                        s.is_fifo_layout(),
                        s.is_h5_wire_layout(),
                        s.pad_map(),
                        s.line_levels_arc(),
                    )
                })
            else {
                continue;
            };
            // An H5-layout controller whose chip yaml declared no `pad_map` is
            // routed NOWHERE. Fail closed: guessing between two tables that
            // disagree about SCK and MISO is worse than an honest gap.
            if h5 && pad_map == SpiPadMap::None {
                continue;
            }
            for port in ['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h'] {
                let Some(gpio_idx) = self.find_peripheral_index_by_name(&format!("gpio{port}"))
                else {
                    continue;
                };
                let Some(gpio) = self.peripherals[gpio_idx]
                    .dev
                    .as_any_mut()
                    .and_then(|a| a.downcast_mut::<GpioPort>())
                else {
                    continue;
                };
                match gpio.register_layout() {
                    GpioRegisterLayout::Stm32V2 => {
                        let table = match (h5, pad_map) {
                            (true, SpiPadMap::Stm32Wba) => WBA,
                            (true, SpiPadMap::Stm32U5) => U5,
                            (true, _) => H5,
                            (false, SpiPadMap::Stm32G0) => G0,
                            (false, SpiPadMap::Stm32F4) => F4,
                            (false, SpiPadMap::Stm32G4) => G4,
                            (false, SpiPadMap::Stm32Wb) => WB,
                            (false, SpiPadMap::Stm32L0) => L0,
                            (false, _) if fifo => L4,
                            (false, _) => F4,
                        };
                        for &(spi, p, pin, af, sig, func) in table {
                            if spi == spi_name && p == port {
                                gpio.add_pad_route(
                                    lines.pad_lines(),
                                    pin,
                                    Some(af),
                                    sig as usize,
                                    func,
                                );
                            }
                        }
                    }
                    GpioRegisterLayout::Stm32F1 => {
                        for &(spi, p, pin, sig, func) in F1 {
                            if spi == spi_name && p == port {
                                gpio.add_pad_route(
                                    lines.pad_lines(),
                                    pin,
                                    None,
                                    sig as usize,
                                    func,
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// Route each STM32 I²C controller's SCL/SDA onto the GPIO pads that can
    /// carry them, so `read_gpio_pad` — and the logic analyzer through it —
    /// sees the wire this controller drives rather than the idle GPIO latch.
    ///
    /// The SPI counterpart is [`Self::wire_stm32_spi_pads`]; both install
    /// routes through the one `add_pad_route` mechanism, differing only in
    /// their AF table.
    ///
    /// ⚠️ THREE tables, keyed on the PAIR (controller register generation, GPIO
    /// register layout) — neither half alone. "V2 GPIO registers" is not the
    /// same claim as "V2 alternate-function map" — the gap the USART table
    /// below still carries for the L0 — and on I²C the two families genuinely
    /// disagree: DS10198
    /// Table 17 puts I2C3 on PA7/PB4 at AF4 on the L476, while DS10086 Rev 5
    /// Table 9 (pages 45-47) leaves AF4 on both of those pads UNASSIGNED on the
    /// F401 and puts I2C3 on PA8/PC9 instead. Routing one table to both would
    /// publish a live I²C waveform onto a pad the F4 silicon does not connect.
    ///
    /// The third table is the STM32F103, which shares the F4's legacy
    /// CONTROLLER (`I2cRegisterLayout::Stm32F1`) but has F1 GPIO ports with no
    /// AF nibble at all, so the controller generation alone cannot pick a
    /// table. See the `F1` constant for the datasheet pages and for the two
    /// pad collisions it declines to route.
    pub(crate) fn wire_stm32_i2c_pads(&mut self) {
        use crate::peripherals::gpio::{GpioPort, GpioRegisterLayout};
        use crate::peripherals::i2c::{I2c, I2cRegisterLayout, LINE_SCL, LINE_SDA};

        /// `(i2c, port, pin, AF, line, func)`.
        type I2cPad = (&'static str, char, u8, u8, usize, &'static str);

        // Modern controller (L4/F7/G0/H5/G4/WB), V2 GPIO — STM32L476 datasheet
        // DS10198 Table 17: I2C1-3 on AF4 (I2C4 on AF5 where fitted, not
        // modelled here).
        const L4: &[I2cPad] = &[
            ("i2c1", 'b', 6, 4, LINE_SCL, "I2C1_SCL"),
            ("i2c1", 'b', 7, 4, LINE_SDA, "I2C1_SDA"),
            ("i2c1", 'b', 8, 4, LINE_SCL, "I2C1_SCL"),
            ("i2c1", 'b', 9, 4, LINE_SDA, "I2C1_SDA"),
            ("i2c2", 'b', 10, 4, LINE_SCL, "I2C2_SCL"),
            ("i2c2", 'b', 11, 4, LINE_SDA, "I2C2_SDA"),
            ("i2c2", 'b', 13, 4, LINE_SCL, "I2C2_SCL"),
            ("i2c2", 'b', 14, 4, LINE_SDA, "I2C2_SDA"),
            ("i2c2", 'f', 0, 4, LINE_SDA, "I2C2_SDA"),
            ("i2c2", 'f', 1, 4, LINE_SCL, "I2C2_SCL"),
            ("i2c3", 'a', 7, 4, LINE_SCL, "I2C3_SCL"),
            ("i2c3", 'b', 4, 4, LINE_SDA, "I2C3_SDA"),
            ("i2c3", 'c', 0, 4, LINE_SCL, "I2C3_SCL"),
            ("i2c3", 'c', 1, 4, LINE_SDA, "I2C3_SDA"),
            ("i2c3", 'c', 9, 4, LINE_SDA, "I2C3_SDA"),
        ];
        // Legacy controller (F1/F2/F4) on V2 GPIO, i.e. the F2/F4 parts — every
        // row read off STM32F401xD/xE datasheet DS10086 Rev 5, Table 9
        // "Alternate function mapping", column AF04 (`I2C1/I2C2/I2C3`):
        // page 45 (port A), page 46 (port B), page 47 (port C).
        //
        // DELIBERATELY ABSENT, and each absence is a fact from those pages:
        // * PB5/AF4 and PB12/AF4 are I2C1_SMBA and I2C2_SMBA — the SMBus alert
        //   line, not a data line, and nothing narrates it.
        // * PB3/AF4 and PB4/AF4 read `-`. Their I2C2_SDA / I2C3_SDA live on
        //   AF9 (`I2C2/I2C3`), a column no controller table here carries;
        //   adding them means adding AF9, not reusing AF4.
        // * PB13/PB14/AF4 and PC0/PC1/AF4 read `-` on the F4 and are I²C on the
        //   L4 — the exact rows that make the two tables non-mergeable.
        // * No port-F rows: the F401 has no port F, and the F405/F407 port-F
        //   assignment is not in this checkout's datasheet corpus, so it is
        //   unverified rather than absent.
        //
        // ⚠️ VERIFIED ON THE F401 ONLY. This one table also serves the F405,
        // F407 and F411 configs, whose datasheets (DS8626, DS8597, DS10314) are
        // NOT in this checkout's corpus — `labwired_datasheet` holds stm32f401,
        // stm32f103, stm32l476, stm32h563 and stm32h735 of the STM32s. Every
        // row here is the F4-series-wide AF4 assignment and the F401 pages are
        // the evidence for it; a row that turns out to differ on a larger part
        // belongs in a second table, not in this one. Adding pads only the
        // bigger parts have (PF0/PF1, PH4/PH5, PH7/PH8) requires reading those
        // documents first — the failure mode is silent, and it is the one
        // `wire_stm32_uart_pads` already carries for the L0.
        const F4: &[I2cPad] = &[
            ("i2c1", 'b', 6, 4, LINE_SCL, "I2C1_SCL"),
            ("i2c1", 'b', 7, 4, LINE_SDA, "I2C1_SDA"),
            ("i2c1", 'b', 8, 4, LINE_SCL, "I2C1_SCL"),
            ("i2c1", 'b', 9, 4, LINE_SDA, "I2C1_SDA"),
            ("i2c2", 'b', 10, 4, LINE_SCL, "I2C2_SCL"),
            ("i2c2", 'b', 11, 4, LINE_SDA, "I2C2_SDA"),
            ("i2c3", 'a', 8, 4, LINE_SCL, "I2C3_SCL"),
            ("i2c3", 'c', 9, 4, LINE_SDA, "I2C3_SDA"),
        ];

        // ── F1 GPIO (STM32F103) ─────────────────────────────────────────────
        //
        // `(i2c, port, pin, line, func)` — NO alternate-function column, and
        // that absence is the whole difference. An F1 pad has no AF nibble: its
        // CRL/CRH say "this pad is an alternate-function output" and the mapping
        // is fixed, so these bind with `selector: None`, exactly as the F1 rows
        // of `wire_stm32_spi_pads` do. See `GpioPort::selected_function`.
        //
        // Every row from STM32F103x8/xB datasheet DS5319 Rev 20, Table 5
        // "Medium-density STM32F103xx pin definitions", **Default** column of
        // the "Alternate functions" group:
        //   page 32: PB6 = `I2C1_SCL(9)/TIM4_CH1(9)`, PB7 = `I2C1_SDA(9)/TIM4_CH2(9)`
        //   page 30: PB10 = `I2C2_SCL/USART3_TX(9)`, PB11 = `I2C2_SDA/USART3_RX(9)`
        //
        // ⚠️ THE REMAP PADS ARE DELIBERATELY ABSENT. DS5319 page 33 puts
        // `I2C1_SCL/CANRX` on PB8 and `I2C1_SDA/CANTX` on PB9, in the **Remap**
        // column — live only while `AFIO_MAPR.I2C1_REMAP` is set. This engine
        // STORES `MAPR` (`peripherals/afio.rs` keeps bits [15:0]) but NOTHING
        // decodes it for pad routing: `selected_function` reads CRL/CRH and
        // nothing else, and `PadRoutes` resolves against that alone. A row on
        // PB8 would therefore be live the moment firmware made PB8 any
        // alternate-function output — including the TIM4_CH3 that is its
        // DEFAULT function — publishing an I²C waveform onto a timer pad.
        // Fail closed: a remapped-I2C1 lab stays dark and this comment says so.
        // Closing it means feeding AFIO's `MAPR` into the GPIO port as a second
        // selector input, not adding two rows here.
        //
        // ⚠️ PB6/PB7 ARE ALSO USART1's REMAP PADS (page 32, Remap column:
        // `USART1_TX` / `USART1_RX`), which is why `wire_stm32_uart_pads` binds
        // USART1 on PA9 ONLY. Two `selector: None` routes on one pad are
        // indistinguishable — `PadRoutes::active` returns whichever was bound
        // first — so binding both would hand PB6 to whichever wiring function
        // `from_config` happens to call first, silently.
        type I2cPadF1 = (&'static str, char, u8, usize, &'static str);
        const F1: &[I2cPadF1] = &[
            ("i2c1", 'b', 6, LINE_SCL, "I2C1_SCL"),
            ("i2c1", 'b', 7, LINE_SDA, "I2C1_SDA"),
            ("i2c2", 'b', 10, LINE_SCL, "I2C2_SCL"),
            ("i2c2", 'b', 11, LINE_SDA, "I2C2_SDA"),
        ];

        // WCH CH32V003 (GPIO `profile: wch`). CH32V003DS0 and the vendor
        // `ch32v00x.h`: I2C1's default, non-remapped function is SDA = PC1,
        // SCL = PC2, which the openwch core selects from `PIN_WIRE_SDA` /
        // `PIN_WIRE_SCL`. The pads have one CFGLR word and no AF nibble, so
        // the rows carry `selector: None` like the STM32F1 entries. The AFIO
        // partial/full remaps (SDA PD0 or PC6, SCL PD1 or PC5) are not
        // modelled and stay unbound rather than guessed.
        const WCH_V00X: &[I2cPadF1] = &[
            ("i2c1", 'c', 2, LINE_SCL, "I2C1_SCL"),
            ("i2c1", 'c', 1, LINE_SDA, "I2C1_SDA"),
        ];

        // Modern controller on an STM32G0 (`pad_map: stm32g0`): STM32G071
        // DS12232 port A/B alternate-function tables, AF6 column. The L4
        // table's AF4 is not I²C on a G0.
        const G0: &[I2cPad] = &[
            ("i2c1", 'a', 9, 6, LINE_SCL, "I2C1_SCL"),
            ("i2c1", 'a', 10, 6, LINE_SDA, "I2C1_SDA"),
            ("i2c1", 'b', 6, 6, LINE_SCL, "I2C1_SCL"),
            ("i2c1", 'b', 7, 6, LINE_SDA, "I2C1_SDA"),
            ("i2c1", 'b', 8, 6, LINE_SCL, "I2C1_SCL"),
            ("i2c1", 'b', 9, 6, LINE_SDA, "I2C1_SDA"),
            ("i2c2", 'b', 10, 6, LINE_SCL, "I2C2_SCL"),
            ("i2c2", 'b', 11, 6, LINE_SDA, "I2C2_SDA"),
            ("i2c2", 'b', 13, 6, LINE_SCL, "I2C2_SCL"),
            ("i2c2", 'b', 14, 6, LINE_SDA, "I2C2_SDA"),
        ];

        for i2c_name in ["i2c1", "i2c2", "i2c3"] {
            let Some(i2c_idx) = self.find_peripheral_index_by_name(i2c_name) else {
                continue;
            };
            let Some((layout, g0)) = self.peripherals[i2c_idx]
                .dev
                .as_any()
                .and_then(|a| a.downcast_ref::<I2c>())
                .map(|i2c| (i2c.register_layout(), i2c.is_g0_pad_map()))
            else {
                continue;
            };
            // Kinetis I²C has its own controller and pad model.
            if layout == I2cRegisterLayout::Kinetis {
                continue;
            }
            // ⚠️ Plan every binding BEFORE touching the controller:
            // `pad_lines_arc` CREATES the pad cell, and a controller owning a
            // cell no route reaches still buffers and narrates every
            // transaction into a wire nothing reads. Same hazard
            // `wire_stm32_uart_pads` documents.
            //
            // The table is chosen per PORT, from the pair (controller register
            // generation, GPIO register layout) — never from the controller
            // alone. The STM32F103 is why: it carries the SAME legacy
            // CR1/CR2/DR controller as the F4 (`I2cRegisterLayout::Stm32F1`)
            // behind F1-layout GPIO ports, whose pin map is a different
            // document entirely. Keying on the controller alone would apply the
            // F401's AF4 table to a chip that has no AF nibble at all.
            let mut plan: Vec<(char, u8, Option<u8>, usize, &'static str)> = Vec::new();
            for port in ['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h'] {
                let Some(gpio_layout) = self
                    .find_peripheral_index_by_name(&format!("gpio{port}"))
                    .and_then(|idx| self.peripherals[idx].dev.as_any())
                    .and_then(|a| a.downcast_ref::<GpioPort>())
                    .map(GpioPort::register_layout)
                else {
                    continue;
                };
                let v2_table = match (layout, gpio_layout) {
                    (I2cRegisterLayout::Stm32L4, GpioRegisterLayout::Stm32V2) if g0 => G0,
                    (I2cRegisterLayout::Stm32L4, GpioRegisterLayout::Stm32V2) => L4,
                    (I2cRegisterLayout::Stm32F1, GpioRegisterLayout::Stm32V2) => F4,
                    (I2cRegisterLayout::Stm32F1, GpioRegisterLayout::Stm32F1) => {
                        for &(i2c, p, pin, line, func) in F1 {
                            if i2c == i2c_name && p == port {
                                plan.push((port, pin, None, line, func));
                            }
                        }
                        continue;
                    }
                    (I2cRegisterLayout::Stm32F1, GpioRegisterLayout::Wch) => {
                        for &(i2c, p, pin, line, func) in WCH_V00X {
                            if i2c == i2c_name && p == port {
                                plan.push((port, pin, None, line, func));
                            }
                        }
                        continue;
                    }
                    // An L4-generation controller behind F1 GPIO exists in no
                    // silicon and no yaml declares it; nothing is guessed.
                    _ => continue,
                };
                for &(i2c, p, pin, af, line, func) in v2_table {
                    if i2c == i2c_name && p == port {
                        plan.push((port, pin, Some(af), line, func));
                    }
                }
            }
            if plan.is_empty() {
                continue;
            }
            let Some(lines) = self.peripherals[i2c_idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<I2c>())
                .and_then(|i2c| i2c.pad_lines_arc())
            else {
                continue;
            };
            for (port, pin, af, line, func) in plan {
                let Some(gpio_idx) = self.find_peripheral_index_by_name(&format!("gpio{port}"))
                else {
                    continue;
                };
                let Some(gpio) = self.peripherals[gpio_idx]
                    .dev
                    .as_any_mut()
                    .and_then(|a| a.downcast_mut::<GpioPort>())
                else {
                    continue;
                };
                gpio.add_pad_route(&lines, pin, af, line, func);
            }
        }
    }

    /// Route each STM32 USART's TX onto the GPIO pads that can carry it, so a
    /// probe shows the serial waveform rather than the idle GPIO latch.
    ///
    /// Same mechanism as [`Self::wire_stm32_i2c_pads`] and
    /// [`Self::wire_stm32_spi_pads`] — one `add_pad_route` per (pad, AF), and
    /// the AF nibble decides which is live. Only the table differs.
    ///
    /// TWO tables, chosen per port by GPIO register layout: `V2` for the AF-mux
    /// parts, `F1` for the STM32F103, whose pads have no AF nibble. The `F1`
    /// table binds USART1 and USART2 only — see the warning on that constant
    /// for the PB10 pad that I²C wins.
    ///
    /// TX ONLY, for the reason given on [`Self::wire_rp2040_uart_pads`]: nothing
    /// drives the RX line, so a routed RX pad would report an authoritative
    /// idle-high straight through incoming traffic.
    pub(crate) fn wire_stm32_uart_pads(&mut self) {
        use crate::peripherals::gpio::{GpioPort, GpioRegisterLayout};
        use crate::peripherals::uart::{Uart, LINE_TX};

        // (instance, port, pin, AF, line, func). USART1-3 on AF7.
        //
        // This ONE table is applied to every chip whose GPIO carries the V2
        // register layout — a dozen configs from the F4 through the H7 — so it
        // may hold only pads that mean the SAME thing on all of them. That is a
        // real constraint, not a cautious one: on the STM32H563 (DS14258) AF7
        // on PC4 is USART3_**RX**, while on the L476 (DS10198 Table 17) it is
        // USART3_TX, and PG9 is USART6_RX on the H5/H7 against USART1_TX on the
        // L4. Carrying those rows here would publish a controller's TX waveform
        // onto a pad the firmware correctly configured as somebody else's RX —
        // the wrong direction on the wrong peripheral, silently.
        //
        // So PC4/PC5 and PG9/PG10 are deliberately ABSENT. Every row below was
        // re-checked against DS10198 (L476), DS10086 (F401) and DS14258 (H563)
        // and means the same thing on all three.
        //
        // V2 AF7 map for F4/L4/H5-class parts. STM32L0 is NOT this map: it
        // carries V2 GPIO registers but puts USART on AF4 (see L0 table).
        const V2: &[(u8, char, u8, u8, usize, &str)] = &[
            (1, 'a', 9, 7, LINE_TX, "USART1_TX"),
            (1, 'b', 6, 7, LINE_TX, "USART1_TX"),
            (2, 'a', 2, 7, LINE_TX, "USART2_TX"),
            (2, 'd', 5, 7, LINE_TX, "USART2_TX"),
            (3, 'b', 10, 7, LINE_TX, "USART3_TX"),
            (3, 'c', 10, 7, LINE_TX, "USART3_TX"),
            (3, 'd', 8, 7, LINE_TX, "USART3_TX"),
        ];

        // STM32L0 (stm32l073.yaml): V2 GPIO registers at IOPORT `0x5000_0000`,
        // but USART alternate functions live on AF4, not AF7.
        //
        // Verified TX row (only — do not invent pads the datasheet was not
        // read for):
        //   PA2 = USART2_TX at AF4 — NUCLEO-L073RZ silicon AFRL=0x00004400
        //   after bring-up (examples/nucleo-l073rz/VALIDATION.md); REQUIRED_DOCS
        //   cites DS10685 "USART2 = AF4 on PA2/PA3". Hosted `labwired_datasheet`
        //   was unavailable this session (session expired / corpus list has no
        //   stm32l0 key in datasheet-sources.json), so further TX pads are
        //   deliberately absent rather than guessed.
        const L0: &[(u8, char, u8, u8, usize, &str)] = &[(2, 'a', 2, 4, LINE_TX, "USART2_TX")];

        // G0 shares the L0 GPIO window, but its USART pads use AF1.
        // ST STM32G0B1 datasheet alternate-function table: PA9/PA10 USART1,
        // PA2/PA3 USART2. Only TX rows are bound by this output-routing seam.
        const G0: &[(u8, char, u8, u8, usize, &str)] = &[
            (1, 'a', 9, 1, LINE_TX, "USART1_TX"),
            (2, 'a', 2, 1, LINE_TX, "USART2_TX"),
        ];
        let is_g0 = self
            .peripherals
            .iter()
            .any(|entry| entry.dev.stm32_uart_pad_af_override() == Some(1));

        // ── F1 GPIO (STM32F103) ─────────────────────────────────────────────
        //
        // `(instance, port, pin, line, func)` — no AF column, because an F1 pad
        // has no AF nibble; CRL/CRH say only "alternate-function output" and the
        // mapping is fixed, so these bind with `selector: None`. Same shape as
        // the F1 rows in `wire_stm32_i2c_pads` and `wire_stm32_spi_pads`.
        //
        // STM32F103x8/xB datasheet DS5319 Rev 20, Table 5, **Default** column:
        //   page 31: PA9  = `USART1_TX(9)/TIM1_CH2(9)`
        //   page 29: PA2  = `USART2_TX(9)/ADC12_IN2/TIM2_CH3(9)`
        //
        // ⚠️ USART3 IS DELIBERATELY UNBOUND, and this is the PB6/PB7-class
        // collision made concrete. DS5319 page 30 lists PB10 as
        // `I2C2_SCL/USART3_TX(9)` — BOTH in the Default column, one pad, two
        // peripherals, no remap involved. Table 5 note (4) (page 33) says the
        // silicon resolves it by convention, not by a mux: "If several
        // peripherals share the same I/O pin, to avoid conflict between these
        // alternate functions only one peripheral should be enabled at a time
        // through the peripheral clock enable bit". This engine has no such
        // discriminator at the pad — an F1 route matches on CRL/CRH alone, so
        // two `selector: None` routes on PB10 are indistinguishable and
        // `PadRoutes::active` silently returns whichever was bound first
        // (`from_config` calls the I²C wiring before the UART wiring, so I²C
        // would win by accident rather than by decision).
        //
        // I²C wins by DECISION instead: every bundled F103 sensor lab is an I²C
        // lab, and a wrong waveform is worse than an absent one. USART3's other
        // pads — PC10 (page 32) and PD8 (page 30) — are Remap-column entries
        // needing `AFIO_MAPR.USART3_REMAP`, which nothing decodes (see the
        // remap warning in `wire_stm32_i2c_pads`), so USART3 has no
        // collision-free pad on this part and stays dark. An F103 lab that
        // prints on USART3 must not trust a serial probe.
        //
        // USART1's Remap pads PB6/PB7 (page 32) are absent for the same reason
        // and a sharper one: they are I2C1's DEFAULT SCL/SDA.
        const F1: &[(u8, char, u8, usize, &str)] = &[
            (1, 'a', 9, LINE_TX, "USART1_TX"),
            (2, 'a', 2, LINE_TX, "USART2_TX"),
        ];
        // WCH CH32V003: USART1 default (no-remap) TX is PD5. Source: WCH
        // `Debug/debug.c` `USART_Printf_Init`, `DEBUG_UART1_NoRemap` branch
        // (GPIOD pin 5, GPIO_Mode_AF_PP). Same F1-style CFGLR, so no AF nibble.
        // The remap pads need AFIO_PCFR1, which nothing decodes, so they are
        // left unbound.
        const WCH: &[(u8, char, u8, usize, &str)] = &[(1, 'd', 5, LINE_TX, "USART1_TX")];
        // WCH CH32X035 (`pad_map: wch_x035` on the UART): F1-style CFGLR/CFGHR,
        // but the default TX pads differ from the STM32F1. CH32X035/X033
        // Datasheet V2.3 Table 2-1, "Default alternate function" column:
        // PB10 = `TX1/T1C2`, PA2 = `TX2/T2C3/O2O1/C3N0/A2`, PB3 = `TX3/C3O/O2P1`.
        // None of these pads carries an I2C or SPI default function. The
        // remap pads need AFIO_PCFR1, which nothing decodes, so they stay
        // unbound.
        const WCH_X035: &[(u8, char, u8, usize, &str)] = &[
            (1, 'b', 10, LINE_TX, "USART1_TX"),
            (2, 'a', 2, LINE_TX, "USART2_TX"),
            (3, 'b', 3, LINE_TX, "USART3_TX"),
        ];

        for instance in 1u8..=3 {
            // Chip configs name these both ways — `uart2` on the L4/F1 configs,
            // `usart2` on the G4. Looking up both is what stops a rename in one
            // yaml silently un-routing that chip's serial pads.
            let Some(uart_idx) = self
                .find_peripheral_index_by_name(&format!("uart{instance}"))
                .or_else(|| self.find_peripheral_index_by_name(&format!("usart{instance}")))
            else {
                continue;
            };
            // Plan every binding BEFORE touching the UART: `pad_lines_arc`
            // CREATES the pad cell, and a UART owning a cell no route reaches
            // still buffers and narrates on every transmitted byte into a wire
            // nothing reads. A chip with no row for this instance therefore
            // must not reach `pad_lines_arc` at all.
            let mut plan: Vec<(char, u8, Option<u8>, usize, &'static str)> = Vec::new();
            let wch_x035 = self.peripherals[uart_idx].dev.uart_pad_map_wch_x035();
            for port in ['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h'] {
                let Some(gpio_idx) = self.find_peripheral_index_by_name(&format!("gpio{port}"))
                else {
                    continue;
                };
                let Some(gpio_layout) = self.peripherals[gpio_idx]
                    .dev
                    .as_any()
                    .and_then(|a| a.downcast_ref::<GpioPort>())
                    .map(GpioPort::register_layout)
                else {
                    continue;
                };
                match gpio_layout {
                    GpioRegisterLayout::Stm32V2 => {
                        // AF map is per GPIO *window*, not a chip-wide flag.
                        // L0 IOPORT bank is 0x5000_xxxx (stm32l073.yaml);
                        // F4/L4/H5 AHB2 GPIO is 0x4800_xxxx. Matching the V2
                        // register layout alone would install AF7 on an L0 pad
                        // and the AF4 firmware nibble would never resolve.
                        let base = self.peripherals[gpio_idx].base;
                        let table = if is_g0 {
                            G0
                        } else if (0x5000_0000..0x5001_0000).contains(&base) {
                            L0
                        } else {
                            V2
                        };
                        for &(inst, p, pin, af, line, func) in table {
                            if inst == instance && p == port {
                                plan.push((port, pin, Some(af), line, func));
                            }
                        }
                    }
                    GpioRegisterLayout::Stm32F1 | GpioRegisterLayout::Wch => {
                        let table = if wch_x035 {
                            WCH_X035
                        } else if gpio_layout == GpioRegisterLayout::Wch {
                            WCH
                        } else {
                            F1
                        };
                        for &(inst, p, pin, line, func) in table {
                            if inst == instance && p == port {
                                plan.push((port, pin, None, line, func));
                            }
                        }
                    }
                    _ => {}
                }
            }
            if plan.is_empty() {
                continue;
            }
            // F1 (and WCH) rows carry no AF nibble (`None`). That is the only
            // layout whose console sink follows the pad: V2 keeps the permissive
            // byte sink the existing smokes transmit through.
            let console_gate = plan
                .iter()
                .any(|row| row.2.is_none())
                .then(|| std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)));
            let lines = {
                let Some(uart) = self.peripherals[uart_idx]
                    .dev
                    .as_any_mut()
                    .and_then(|a| a.downcast_mut::<Uart>())
                else {
                    continue;
                };
                if let Some(gate) = &console_gate {
                    uart.set_tx_console_af(gate.clone());
                }
                uart.pad_lines_arc()
            };
            for (port, pin, af, line, func) in plan {
                let Some(gpio_idx) = self.find_peripheral_index_by_name(&format!("gpio{port}"))
                else {
                    continue;
                };
                let Some(gpio) = self.peripherals[gpio_idx]
                    .dev
                    .as_any_mut()
                    .and_then(|a| a.downcast_mut::<GpioPort>())
                else {
                    continue;
                };
                gpio.add_pad_route(&lines, pin, af, line, func);
                if af.is_none() {
                    if let Some(gate) = &console_gate {
                        gpio.watch_console_af(pin, gate.clone());
                    }
                }
            }
        }
    }

    /// Route STM32 GPIO pads to general-purpose/advanced timer INPUTS, so a
    /// level an external device holds on a `TIMx_CHn` pad reaches the timer's
    /// input-capture stage and slave-mode controller.
    ///
    /// The opposite direction from [`Self::wire_stm32_spi_pads`]: there a
    /// peripheral drives the pad; here the pad drives the peripheral. The GPIO
    /// port records the edge at the moment the outside world moves the pad
    /// (`set_gpio_input`, or a store to the input register) and the bus hands
    /// it to the timer stamped with that engine cycle
    /// ([`Self::deliver_timer_input_edges`]).
    ///
    /// Two tables, and a timer is routed only when one of them provably
    /// applies:
    ///
    /// * **F1 ports** (fixed mapping, RM0008 Rev 21 §9.3.7 Tables 43-46, AFIO
    ///   remap NOT consulted — the same honest gap the SPI/I²C tables carry):
    ///   TIM1 CH1-4 = PA8-PA11, TIM2 CH1-4 = PA0-PA3, TIM3 CH1-4 =
    ///   PA6/PA7/PB0/PB1, TIM4 CH1-4 = PB6-PB9. The pad feeds the timer while
    ///   it is a digital input (RM0008 §9.1.11 Table 20: "input floating" for
    ///   TIMx_CHx input capture).
    /// * **F1-style WCH V00x ports** that name `pad_map: wch_v00x`: the
    ///   CH32V003 fixed default map ([`WCH_V00X_TIMER_PADS`]), no AF nibble.
    /// * **F4 AF map**, only for a timer whose chip yaml declares
    ///   `input_capture: stm32f4` (STM32F401 DS9716 / F411 DS10314 / F405-7
    ///   DS8626 "Alternate function mapping": AF1 = TIM1/TIM2, AF2 =
    ///   TIM3/TIM4/TIM5, AF3 = TIM9/TIM10/TIM11). V2 GPIO registers alone do
    ///   NOT imply this map — L4/G4/H5/U5 move several of these pads — so a
    ///   V2 part without the declaration is routed nowhere, fail-closed. A
    ///   timer that also names a `pad_map` captures through that family's
    ///   table instead ([`V2_TIMER_PAD_TABLES`]), the same rows its outputs use.
    pub(crate) fn wire_stm32_timer_capture_pads(&mut self) {
        // (timer, port, pin, channel 0-based, func)
        const F1: &[(&str, char, u8, u8, &str)] = &[
            ("tim1", 'a', 8, 0, "TIM1_CH1"),
            ("tim1", 'a', 9, 1, "TIM1_CH2"),
            ("tim1", 'a', 10, 2, "TIM1_CH3"),
            ("tim1", 'a', 11, 3, "TIM1_CH4"),
            ("tim2", 'a', 0, 0, "TIM2_CH1"),
            ("tim2", 'a', 1, 1, "TIM2_CH2"),
            ("tim2", 'a', 2, 2, "TIM2_CH3"),
            ("tim2", 'a', 3, 3, "TIM2_CH4"),
            ("tim3", 'a', 6, 0, "TIM3_CH1"),
            ("tim3", 'a', 7, 1, "TIM3_CH2"),
            ("tim3", 'b', 0, 2, "TIM3_CH3"),
            ("tim3", 'b', 1, 3, "TIM3_CH4"),
            ("tim4", 'b', 6, 0, "TIM4_CH1"),
            ("tim4", 'b', 7, 1, "TIM4_CH2"),
            ("tim4", 'b', 8, 2, "TIM4_CH3"),
            ("tim4", 'b', 9, 3, "TIM4_CH4"),
        ];

        use crate::peripherals::timer::TimerInputStage;
        // Timer by name (`tim1_pwm`: several chip yamls suffix the advanced
        // timer's id to declare its pwm class as well), with its input stage.
        let timer = |bus: &Self, name: &str| -> Option<(usize, TimerInputStage)> {
            let idx = bus
                .find_peripheral_index_by_name(name)
                .or_else(|| bus.find_peripheral_index_by_name(&format!("{name}_pwm")))?;
            Some((idx, bus.peripherals[idx].dev.timer_input_stage()?))
        };
        let mut wired = false;
        for port in ['a', 'b', 'c', 'd', 'e'] {
            let Some(gpio_idx) = self.find_peripheral_index_by_name(&format!("gpio{port}")) else {
                continue;
            };
            // (timer idx, pin, af, ti, func). The port itself refuses a row
            // whose shape is not its own: an F1 port takes only fixed-map
            // rows (no AF), a V2 port only AF rows.
            let mut routes: Vec<(usize, u8, Option<u8>, u8, &'static str)> = Vec::new();
            for &(tim, p, pin, ch, func) in F1 {
                if p == port {
                    if let Some((t_idx, TimerInputStage::F1)) = timer(self, tim) {
                        // A fixed-map timer that named a `pad_map` (WCH V00x)
                        // takes its rows from that table instead; the built-in
                        // F1 table belongs to the STM32 F1 pads.
                        if self.peripherals[t_idx].dev.timer_output_family().is_none() {
                            routes.push((t_idx, pin, None, ch, func));
                        }
                    }
                }
            }
            // An F4-stage timer takes its capture rows from the same AF table
            // its outputs use: the one its `pad_map` names, the F4 table when
            // it names none. A table for another family never applies.
            for &(table, family) in V2_TIMER_PAD_TABLES {
                for &(tim, p, pin, af, ch, func) in table {
                    if p == port {
                        if let Some((t_idx, TimerInputStage::F4)) = timer(self, tim) {
                            if self.peripherals[t_idx].dev.timer_output_family() == family {
                                routes.push((t_idx, pin, Some(af), ch, func));
                            }
                        }
                    }
                }
            }
            for (t_idx, pin, af, ti, func) in routes {
                if self.peripherals[gpio_idx]
                    .dev
                    .bind_timer_capture_pad(pin, af, t_idx, ti, func)
                {
                    wired = true;
                }
            }
        }
        // CH32V003 fixed-map capture pads (`pad_map: wch_v00x`): the same
        // rows as the outputs, with no AF selector for the F1-style port.
        for &(tim, port, pin, ch, func) in WCH_V00X_TIMER_PADS {
            let Some((t_idx, TimerInputStage::F1)) = timer(self, tim) else {
                continue;
            };
            if self.peripherals[t_idx].dev.timer_output_family() != Some("wch_v00x") {
                continue;
            }
            let Some(gpio_idx) = self.find_peripheral_index_by_name(&format!("gpio{port}")) else {
                continue;
            };
            if self.peripherals[gpio_idx]
                .dev
                .bind_timer_capture_pad(pin, None, t_idx, ch, func)
            {
                wired = true;
            }
        }
        // `|=`: an ESP32 PCNT wired by `wire_esp32_pcnt_inputs` uses the same
        // delivery path and must not be switched off by an STM32-less re-wire.
        self.timer_capture_wired |= wired;
    }

    /// Route each STM32 timer's channel OUTPUTS onto the GPIO pads
    /// that carry them, so a pad configured as an alternate-function output
    /// reads — and the logic analyzer records — the PWM / output-compare
    /// waveform the timer generates, instead of the idle output latch.
    ///
    /// * **F1 ports**: the fixed DEFAULT map (RM0008 Rev 21 §9.3.7 Tables
    ///   43-46, `AFIO_MAPR` remaps not decoded — the same honest gap the
    ///   SPI/I²C/USART/capture tables carry): TIM1 CH1-4 = PA8-PA11, TIM2
    ///   CH1-4 = PA0-PA3, TIM3 CH1-4 = PA6/PA7/PB0/PB1, TIM4 CH1-4 = PB6-PB9.
    ///   A pad carries a timer output only while it is an AF output (CRL/CRH
    ///   `MODE != 0`, `CNF >= 0b10`, RM0008 §9.1.11 Table 20 "TIMx_CHx output
    ///   compare: alternate function push-pull"). Several of these pads carry
    ///   another peripheral's DEFAULT function too (PA7 SPI1_MOSI, PA9
    ///   USART1_TX, PA2 USART2_TX, PB6/PB7 I2C1); DS5319 Rev 20 Table 5 note 4
    ///   leaves that to firmware ("only one peripheral should be enabled at a
    ///   time").
    /// * **V2 ports**: the pad's AFR nibble must select the timer. The table
    ///   is the F4 one for a timer declaring `input_capture: stm32f4` (as the
    ///   capture pass), or the one its `pad_map:` names (`stm32g0`,
    ///   `stm32g4`, `stm32l0`, `stm32l4`, `stm32wb`, `stm32wba`, `stm32u5`,
    ///   `stm32h5`). A V2 timer with neither is routed nowhere, fail-closed.
    /// * **F1-style ports that name `pad_map: wch_v00x`**: the CH32V003 fixed
    ///   default map ([`WCH_V00X_TIMER_PADS`]), with no AF nibble because the
    ///   WCH port has one config word.
    ///
    /// Every route is CONDITIONAL
    /// ([`crate::Peripheral::bind_timer_output_pad`]): a channel whose output
    /// is enabled owns the pad, and one that is not (or is capturing) leaves it
    /// to the other peripheral, the capture route, or nothing.
    pub(crate) fn wire_stm32_timer_output_pads(&mut self) {
        // (timer, port, pin, channel 0-based, func)
        const F1: &[(&str, char, u8, u8, &str)] = &[
            ("tim1", 'a', 8, 0, "TIM1_CH1"),
            ("tim1", 'a', 9, 1, "TIM1_CH2"),
            ("tim1", 'a', 10, 2, "TIM1_CH3"),
            ("tim1", 'a', 11, 3, "TIM1_CH4"),
            ("tim2", 'a', 0, 0, "TIM2_CH1"),
            ("tim2", 'a', 1, 1, "TIM2_CH2"),
            ("tim2", 'a', 2, 2, "TIM2_CH3"),
            ("tim2", 'a', 3, 3, "TIM2_CH4"),
            ("tim3", 'a', 6, 0, "TIM3_CH1"),
            ("tim3", 'a', 7, 1, "TIM3_CH2"),
            ("tim3", 'b', 0, 2, "TIM3_CH3"),
            ("tim3", 'b', 1, 3, "TIM3_CH4"),
            ("tim4", 'b', 6, 0, "TIM4_CH1"),
            ("tim4", 'b', 7, 1, "TIM4_CH2"),
            ("tim4", 'b', 8, 2, "TIM4_CH3"),
            ("tim4", 'b', 9, 3, "TIM4_CH4"),
        ];
        use crate::peripherals::timer::TimerInputStage;
        let timer = |bus: &Self, name: &str| {
            bus.find_peripheral_index_by_name(name)
                .or_else(|| bus.find_peripheral_index_by_name(&format!("{name}_pwm")))
        };
        for &(tim, port, pin, ch, func) in F1 {
            let Some(t_idx) = timer(self, tim) else {
                continue;
            };
            // Only an F1-generation timer with no declared V2 pad map.
            let dev = &self.peripherals[t_idx].dev;
            if dev.timer_input_stage() == Some(TimerInputStage::F1)
                && dev.timer_output_family().is_none()
            {
                self.bind_stm32_timer_output_row(t_idx, port, pin, None, ch, func);
            }
        }
        for &(table, family) in V2_TIMER_PAD_TABLES {
            for &(tim, port, pin, af, ch, func) in table {
                let Some(t_idx) = timer(self, tim) else {
                    continue;
                };
                let dev = &self.peripherals[t_idx].dev;
                // The F4 table rides on `input_capture: stm32f4` with no
                // `pad_map`; the G0/G4 tables on their own `pad_map`.
                let owns = dev.timer_output_family() == family
                    && (family.is_some() || dev.timer_input_stage() == Some(TimerInputStage::F4));
                if owns {
                    self.bind_stm32_timer_output_row(t_idx, port, pin, Some(af), ch, func);
                }
            }
        }
        // CH32V003 fixed-map outputs (`pad_map: wch_v00x`).
        for &(tim, port, pin, ch, func) in WCH_V00X_TIMER_PADS {
            let Some(t_idx) = timer(self, tim) else {
                continue;
            };
            if self.peripherals[t_idx].dev.timer_output_family() == Some("wch_v00x")
                && self.peripherals[t_idx].dev.timer_input_stage() == Some(TimerInputStage::F1)
            {
                self.bind_stm32_timer_output_row(t_idx, port, pin, None, ch, func);
            }
        }
    }

    /// One row of [`Self::wire_stm32_timer_output_pads`]. The port refuses a
    /// row whose shape is not its own: an F1 port takes only fixed-map rows
    /// (`af: None`), a V2 port only AF rows.
    fn bind_stm32_timer_output_row(
        &mut self,
        t_idx: usize,
        port: char,
        pin: u8,
        af: Option<u8>,
        ch: u8,
        func: &'static str,
    ) {
        let Some(gpio_idx) = self.find_peripheral_index_by_name(&format!("gpio{port}")) else {
            return;
        };
        let Some(lines) = self.peripherals[t_idx].dev.timer_output_lines(false) else {
            return;
        };
        if self.peripherals[gpio_idx].dev.bind_timer_output_pad(
            &lines,
            pin,
            af,
            usize::from(ch),
            func,
        ) {
            // A pad can carry it: the timer starts generating its outputs.
            self.peripherals[t_idx].dev.timer_output_lines(true);
        }
    }

    /// Route each opt-in SAMD51 TC's waveform outputs (WO0, WO1) onto the
    /// pads that carry them on PMUX function E, so a pad handed to the TC reads
    /// the PWM it generates. Pads from the ATSAMD51J19A ATDF (Microchip SAMD51
    /// DFP 3.9.276, Apache-2.0). Only `samd51_tc` instances are wired; the
    /// route is live only while the pad's PINCFG.PMUXEN selects function E.
    pub(crate) fn wire_samd51_tc_output_pads(&mut self) {
        // (TC, WO, port, pin)
        const PADS: &[(u8, usize, char, u8)] = &[
            (0, 0, 'a', 4),
            (0, 0, 'a', 8),
            (0, 0, 'b', 30),
            (0, 1, 'a', 5),
            (0, 1, 'a', 9),
            (0, 1, 'b', 31),
            (1, 0, 'a', 6),
            (1, 0, 'a', 10),
            (1, 1, 'a', 7),
            (1, 1, 'a', 11),
            (2, 0, 'a', 0),
            (2, 0, 'a', 12),
            (2, 0, 'a', 16),
            (2, 1, 'a', 1),
            (2, 1, 'a', 13),
            (2, 1, 'a', 17),
            (3, 0, 'a', 14),
            (3, 0, 'a', 18),
            (3, 1, 'a', 15),
            (3, 1, 'a', 19),
            (4, 0, 'a', 22),
            (4, 0, 'b', 8),
            (4, 0, 'b', 12),
            (4, 1, 'a', 23),
            (4, 1, 'b', 9),
            (4, 1, 'b', 13),
            (5, 0, 'a', 24),
            (5, 0, 'b', 10),
            (5, 0, 'b', 14),
            (5, 1, 'a', 25),
            (5, 1, 'b', 11),
            (5, 1, 'b', 15),
        ];
        const FUNCS: [[&str; 2]; 6] = [
            ["TC0_WO0", "TC0_WO1"],
            ["TC1_WO0", "TC1_WO1"],
            ["TC2_WO0", "TC2_WO1"],
            ["TC3_WO0", "TC3_WO1"],
            ["TC4_WO0", "TC4_WO1"],
            ["TC5_WO0", "TC5_WO1"],
        ];
        for &(tc, wo, port, pin) in PADS {
            let Some(t_idx) = self.find_peripheral_index_by_name(&format!("tc{tc}")) else {
                continue;
            };
            if self.peripherals[t_idx].dev.timer_output_family() != Some("samd51_tc") {
                continue;
            }
            let Some(gpio_idx) = self.find_peripheral_index_by_name(&format!("port{port}")) else {
                continue;
            };
            let Some(lines) = self.peripherals[t_idx].dev.timer_output_lines(false) else {
                continue;
            };
            if self.peripherals[gpio_idx].dev.bind_timer_output_pad(
                &lines,
                pin,
                None,
                wo,
                FUNCS[usize::from(tc)][wo],
            ) {
                self.peripherals[t_idx].dev.timer_output_lines(true);
            }
        }
    }

    /// Route each SAMD21 TCC's waveform outputs WO[x] onto the pads that carry
    /// them on PMUX function E or F, so `analogWrite` on a TCC pin is a
    /// waveform on the pad rather than the PORT latch. Pads from CMSIS
    /// `pio/samd21g18a.h` (`PIN_PxyyE/F_TCCn_WOx`); the route is live only
    /// while the pad's PINCFG.PMUXEN selects that function. Only `samd21_tcc`
    /// instances on a chip with `gpio_a`/`gpio_b` SAM ports are wired.
    pub(crate) fn wire_samd21_tcc_output_pads(&mut self) {
        const E: u32 = 4;
        const F: u32 = 5;
        // (TCC, WO, port, pin, PMUX function)
        const PADS: &[(u8, usize, char, u8, u32)] = &[
            (0, 0, 'a', 4, E),
            (0, 0, 'a', 8, E),
            (0, 1, 'a', 5, E),
            (0, 1, 'a', 9, E),
            (0, 2, 'a', 10, F),
            (0, 2, 'a', 18, F),
            (0, 3, 'a', 11, F),
            (0, 3, 'a', 19, F),
            (0, 4, 'a', 14, F),
            (0, 4, 'a', 22, F),
            (0, 4, 'b', 10, F),
            (0, 5, 'a', 15, F),
            (0, 5, 'a', 23, F),
            (0, 5, 'b', 11, F),
            (0, 6, 'a', 12, F),
            (0, 6, 'a', 20, F),
            (0, 6, 'a', 16, F),
            (0, 7, 'a', 13, F),
            (0, 7, 'a', 21, F),
            (0, 7, 'a', 17, F),
            (1, 0, 'a', 6, E),
            (1, 0, 'a', 10, E),
            (1, 0, 'a', 30, E),
            (1, 1, 'a', 7, E),
            (1, 1, 'a', 11, E),
            (1, 1, 'a', 31, E),
            (1, 2, 'a', 8, F),
            (1, 2, 'a', 24, F),
            (1, 3, 'a', 9, F),
            (1, 3, 'a', 25, F),
            (2, 0, 'a', 12, E),
            (2, 0, 'a', 16, E),
            (2, 0, 'a', 0, E),
            (2, 1, 'a', 13, E),
            (2, 1, 'a', 17, E),
            (2, 1, 'a', 1, E),
        ];
        const FUNCS: [[&str; 8]; 3] = [
            [
                "TCC0_WO0", "TCC0_WO1", "TCC0_WO2", "TCC0_WO3", "TCC0_WO4", "TCC0_WO5", "TCC0_WO6",
                "TCC0_WO7",
            ],
            [
                "TCC1_WO0", "TCC1_WO1", "TCC1_WO2", "TCC1_WO3", "", "", "", "",
            ],
            ["TCC2_WO0", "TCC2_WO1", "", "", "", "", "", ""],
        ];
        for &(tcc, wo, port, pin, function) in PADS {
            let Some(t_idx) = self.find_peripheral_index_by_name(&format!("tcc{tcc}")) else {
                continue;
            };
            if self.peripherals[t_idx].dev.timer_output_family() != Some("samd21_tcc") {
                continue;
            }
            let Some(gpio_idx) = self.find_peripheral_index_by_name(&format!("gpio_{port}")) else {
                continue;
            };
            let Some(lines) = self.peripherals[t_idx].dev.timer_output_lines(false) else {
                continue;
            };
            if self.peripherals[gpio_idx]
                .dev
                .bind_timer_output_pad_function(
                    &lines,
                    pin,
                    function,
                    wo,
                    FUNCS[usize::from(tcc)][wo],
                )
            {
                self.peripherals[t_idx].dev.timer_output_lines(true);
            }
        }
    }

    /// Route each Renesas RA GPT's GTIOCnA/B wires onto the pads its chip
    /// YAML names (`gtioc_pads`), so a pad whose `PmnPFS` hands it to the GPT
    /// (PMR = 1, PSEL = 00011) reads, and the logic analyzer records, the PWM
    /// the channel generates instead of the port's PODR.
    pub(crate) fn wire_ra_gpt_output_pads(&mut self) {
        use crate::peripherals::ra_gpt::LINE_NAMES;
        for t_idx in 0..self.peripherals.len() {
            if self.peripherals[t_idx].dev.timer_output_family() != Some("ra_gpt") {
                continue;
            }
            let pads = self.peripherals[t_idx].dev.timer_output_pads();
            for (line, port, pin) in pads {
                let Some(gpio_idx) = self.find_peripheral_index_by_name(&port) else {
                    tracing::warn!(
                        "ra_gpt '{}': {} names pad {port}:{pin}, but '{port}' is not on the bus",
                        self.peripherals[t_idx].name,
                        LINE_NAMES[line]
                    );
                    continue;
                };
                let Some(lines) = self.peripherals[t_idx].dev.timer_output_lines(false) else {
                    continue;
                };
                if self.peripherals[gpio_idx].dev.bind_timer_output_pad(
                    &lines,
                    pin,
                    None,
                    line,
                    LINE_NAMES[line],
                ) {
                    self.peripherals[t_idx].dev.timer_output_lines(true);
                }
            }
        }
    }

    /// Bind the `analog_links` a manifest declares on its `peripherals:`
    /// entries (`config: { analog_links: { <ch>: "<peripheral>:<output>" } }`)
    /// on a bus the Xtensa builders made in Rust. Those never run
    /// `from_config`'s per-type factory, which is where
    /// [`Self::wire_analog_links`] gets its links from on every other part.
    /// A link that cannot be bound is an error, not a warning: a jumper that
    /// silently is not there reads as a model fault.
    pub(crate) fn wire_manifest_analog_links(
        &mut self,
        manifest: &labwired_config::SystemManifest,
    ) -> anyhow::Result<()> {
        for p in &manifest.peripherals {
            let Some(links) = p.config.get("analog_links") else {
                continue;
            };
            let links = links.as_mapping().ok_or_else(|| {
                anyhow::anyhow!(
                    "'{}': analog_links must be a map of <channel>: \"<peripheral>:<output>\"",
                    p.id
                )
            })?;
            let adc_idx = self.find_peripheral_index_by_name(&p.id).ok_or_else(|| {
                anyhow::anyhow!("analog_links on '{}', which is not on the bus", p.id)
            })?;
            for (k, v) in links {
                let parsed = k.as_u64().zip(
                    v.as_str()
                        .and_then(|s| s.rsplit_once(':'))
                        .and_then(|(src, out)| Some((src, out.parse::<u8>().ok()?))),
                );
                let Some((channel, (source, output))) = parsed else {
                    anyhow::bail!(
                        "'{}': analog_links entry {k:?}: {v:?} not understood \
                         (expected <channel>: \"<peripheral>:<output>\")",
                        p.id
                    );
                };
                let src_idx = self.find_peripheral_index_by_name(source).ok_or_else(|| {
                    anyhow::anyhow!("'{}': analog_links channel {channel} names '{source}', which is not on the bus", p.id)
                })?;
                let probe = self.peripherals[src_idx]
                    .dev
                    .analog_output_probe(output)
                    .ok_or_else(|| {
                        anyhow::anyhow!("'{}': analog_links channel {channel} names {source}:{output}, which is not an analog output", p.id)
                    })?;
                let channel = u8::try_from(channel).ok().filter(|&ch| {
                    self.peripherals[adc_idx]
                        .dev
                        .bind_adc_channel_probe(ch, probe)
                });
                if channel.is_none() {
                    anyhow::bail!(
                        "'{}': analog_links channel {k:?} is not an input it has",
                        p.id
                    );
                }
            }
        }
        Ok(())
    }

    /// Bind each ADC channel a board wires to an analog output (the ADC's
    /// `analog_links`, e.g. a jumper from a DAC pin to an ADC input) to a
    /// live probe of that output, so a conversion reads what the source
    /// drives at that moment.
    pub(crate) fn wire_analog_links(&mut self) {
        for adc_idx in 0..self.peripherals.len() {
            let links = self.peripherals[adc_idx].dev.analog_input_links();
            for (channel, source, output) in links {
                let adc = &self.peripherals[adc_idx].name;
                let Some(src_idx) = self.find_peripheral_index_by_name(&source) else {
                    tracing::warn!(
                        "'{adc}': analog_links channel {channel} names '{source}', \
                         which is not on the bus"
                    );
                    continue;
                };
                let Some(probe) = self.peripherals[src_idx].dev.analog_output_probe(output) else {
                    tracing::warn!(
                        "'{adc}': analog_links channel {channel} names {source}:{output}, \
                         which is not an analog output"
                    );
                    continue;
                };
                if !self.peripherals[adc_idx]
                    .dev
                    .bind_adc_channel_probe(channel, probe)
                {
                    tracing::warn!(
                        "'{}': analog_links channel {channel} is not an input it has",
                        self.peripherals[adc_idx].name
                    );
                }
            }
        }
    }

    /// Bind every nRF52 bus controller's wire to every pad its `PSEL` can name,
    /// so a probe shows the bus instead of the GPIO output latch.
    ///
    /// # Why this one looks nothing like the other four
    ///
    /// The other families mux at the PAD, so their wiring is a datasheet TABLE:
    /// "PB6 at AF4 is I2C1_SCL". A pad not in the table can never carry that
    /// signal, and [`PadRoutes`](crate::peripherals::pad_routing) matches a
    /// bound route against the pad's own function register.
    ///
    /// Nordic has no such register and no such table. `PSEL.SCL` is five bits
    /// of pin plus one of port: ANY pad can carry ANY signal, chosen at runtime
    /// (nRF52840 PS v1.11 §6.31.7.19, p798). So the "table" here is the full
    /// cross product — every pad × every signal — and which single route is
    /// live at each instant comes from the shared claim table the peripherals
    /// publish their `PSEL` into
    /// ([`crate::peripherals::nrf52::pin_select`]). Same seam, opposite
    /// direction, and re-pointing a `PSEL` mid-run follows immediately because
    /// the answer is read live rather than baked in here.
    ///
    /// # Which chips this touches, and which it deliberately does not
    ///
    /// THREE independent gates, all structural rather than a chip-name list.
    /// They overlap, and that overlap is measured, not assumed: a mutation that
    /// deletes the `window_offset` gate alone SURVIVES the bus-visibility board
    /// because the instance-address table below already excludes the nRF5340
    /// (its UARTE0 is at 0x5000_8000, not 0x4000_2000). Deleting BOTH is what
    /// the board catches. So the address table is the load-bearing exclusion
    /// today and the `window_offset` check is the belt to its braces — which is
    /// worth keeping, because a future nRF53 yaml that happened to map a
    /// peripheral at an nRF52 address would otherwise be wired on a `PSEL`
    /// encoding nothing in this repo has verified.
    ///
    /// * The GPIO port must carry the nRF52 register layout AND start its MMIO
    ///   window at the block base (`window_offset == 0`). From the nRF5340 on,
    ///   Nordic re-bases a port at `OUT` and the chip yaml says
    ///   `reg_offset: 0x500` — see [`GpioPort::window_offset`]. That is the
    ///   marker of the nRF53/nRF54 generation, whose `PSEL` field layout is NOT
    ///   verified here: no nRF5340 datasheet is in this checkout's corpus
    ///   (`labwired_datasheet` holds nrf52840 and nrf54l15 of the Nordics), so
    ///   nrf5340.yaml is left unwired rather than routed on the assumption that
    ///   a part with a different GPIO base kept the same pin-select encoding.
    ///   Closing that gap needs the nRF5340 PS, not a sibling's.
    /// * The controller must be one of the nRF52 models. The nRF54L15 carries
    ///   dedicated `Nrf54lUarte` / `Nrf54lTwim` models (EasyDMA moved into a
    ///   `DMA.{RX,TX}` cluster), so it falls out of every arm below without
    ///   needing to be named.
    ///
    /// * The instance must sit at an address the PS instance tables name.
    ///   Instance NAMES come from the base address, not the chip yaml's `id`:
    ///   `TWIM0` is "the instance at 0x40003000" per PS §6.31.7, and calling it
    ///   that regardless of whether a yaml spells the id `i2c0`, `twim0` or
    ///   `arduino_i2c` is what stops a rename from silently relabelling a
    ///   waveform. It is also what keeps a part with an nRF52 peripheral MODEL
    ///   at a different address — the nRF5340's UARTE0 — out of the table.
    ///
    /// TX / SCL / SDA / SCK / MOSI, plus the SPIM's `PSEL.MISO` and the
    /// SPIS/TWIS slave personalities of the shared serial-instance window.
    /// `PSEL.MISO` is routed as an INPUT line (it drives nothing; a pad on it
    /// reads the outside level, and on a world `gpio_net` the bit engine
    /// samples it), and the slave lines are driven only by their bit engines
    /// on a net. SPIM3's `PSEL.CSN` and `PSELDCX` are routed too: its net
    /// engine drives them (`spi_nrf_net`). `PSEL.RXD`, `PSEL.CTS`, `PSEL.RTS`
    /// and SPIM0-2's `PSEL.CSN` are tracked registers that nothing in this
    /// engine DRIVES, so a pad
    /// routed to one would report a confident constant idle level straight
    /// through real traffic — worse than the GPIO-latch fallback it replaced,
    /// because it looks authoritative. Same call as
    /// [`Self::wire_rp2040_uart_pads`].
    pub(crate) fn wire_nrf52_pads(&mut self) {
        use crate::peripherals::gpio::{GpioPort, GpioRegisterLayout};
        use crate::peripherals::nrf52::serial_instance::Nrf52SerialInstance;
        use crate::peripherals::nrf52::twim::{LINE_SCL, LINE_SDA};
        use crate::peripherals::nrf52::uarte::{Nrf52Uarte, LINE_TXD};
        use crate::peripherals::spi::{Spi, SpiSignal};
        use std::sync::Arc;

        /// UARTE instances by base address (PS v1.11 §6.34.9, p836).
        const UARTE: &[(u64, &str)] = &[(0x4000_2000, "UARTE0_TX"), (0x4002_8000, "UARTE1_TX")];
        /// TWIM instances by base address (PS v1.11 §6.31.7, p790).
        const TWIM: &[(u64, &str, &str)] = &[
            (0x4000_3000, "TWIM0_SCL", "TWIM0_SDA"),
            (0x4000_4000, "TWIM1_SCL", "TWIM1_SDA"),
        ];
        /// SPIM instances by base address (PS v1.11 §6.25.6, p727). SPIM3
        /// (0x4002_F000, the nRF52833/nRF52840 `spi3`) also drives its own
        /// chip select and D/CX: [`SPIM_HW_SELECT`].
        const SPIM: &[(u64, &str, &str, &str)] = &[
            (0x4000_3000, "SPIM0_SCK", "SPIM0_MOSI", "SPIM0_MISO"),
            (0x4000_4000, "SPIM1_SCK", "SPIM1_MOSI", "SPIM1_MISO"),
            (0x4002_3000, "SPIM2_SCK", "SPIM2_MOSI", "SPIM2_MISO"),
            (0x4002_F000, "SPIM3_SCK", "SPIM3_MOSI", "SPIM3_MISO"),
        ];
        /// SPIM instances with a hardware chip select (`PSEL.CSN`, `CSNPOL`,
        /// `IFTIMING.CSNDUR`) and D/CX (`PSELDCX`, `DCXCNT`): SPIM3 only
        /// (nRF52840 PS v1.x §6.25). Both lines are driven by the net engine
        /// (`spi_nrf_net`), so on a world `gpio_net` they are real wires.
        const SPIM_HW_SELECT: &[(u64, &str, &str)] = &[(0x4002_F000, "SPIM3_CSN", "SPIM3_DCX")];
        /// SPIS instances by base address (PS v1.11 §6.26.7), signals in
        /// SCK, MOSI, MISO, CSN order. Only the shared serial-instance window
        /// carries this personality in the chip yamls.
        const SPIS: &[(u64, [&str; 4])] = &[
            (
                0x4000_3000,
                ["SPIS0_SCK", "SPIS0_MOSI", "SPIS0_MISO", "SPIS0_CSN"],
            ),
            (
                0x4000_4000,
                ["SPIS1_SCK", "SPIS1_MOSI", "SPIS1_MISO", "SPIS1_CSN"],
            ),
            (
                0x4002_3000,
                ["SPIS2_SCK", "SPIS2_MOSI", "SPIS2_MISO", "SPIS2_CSN"],
            ),
        ];
        /// TWIS instances by base address (PS v1.11 §6.32.7).
        const TWIS: &[(u64, &str, &str)] = &[
            (0x4000_3000, "TWIS0_SCL", "TWIS0_SDA"),
            (0x4000_4000, "TWIS1_SCL", "TWIS1_SDA"),
        ];

        /// PWM instances by base address, as the nRF52833/nRF52840 chip yamls map them.
        const PWM: &[(u64, [&str; 4])] = &[
            (
                0x4001_C000,
                ["PWM0_OUT0", "PWM0_OUT1", "PWM0_OUT2", "PWM0_OUT3"],
            ),
            (
                0x4002_1000,
                ["PWM1_OUT0", "PWM1_OUT1", "PWM1_OUT2", "PWM1_OUT3"],
            ),
            (
                0x4002_2000,
                ["PWM2_OUT0", "PWM2_OUT1", "PWM2_OUT2", "PWM2_OUT3"],
            ),
            (
                0x4002_D000,
                ["PWM3_OUT0", "PWM3_OUT1", "PWM3_OUT2", "PWM3_OUT3"],
            ),
        ];

        // ⚠️ Resolve the GPIO ports FIRST and bail if there are none.
        // `pad_lines_arc` CREATES the wire cell, and a controller that owns a
        // cell no route reaches still buffers every byte of every transfer and
        // narrates it into something nothing reads — the ordering hazard
        // `wire_rp2040_uart_pads` documents, and the reason nothing below
        // touches a controller until this vector is known non-empty.
        let ports: Vec<(usize, u8)> = (0u8..2)
            .filter_map(|port| {
                let idx = self.find_peripheral_index_by_name(&format!("gpio{port}"))?;
                let gpio = self.peripherals[idx]
                    .dev
                    .as_any()
                    .and_then(|a| a.downcast_ref::<GpioPort>())?;
                // nRF52833/nRF52840 P1 uses a compact window at its first
                // implemented registers. It still has the nRF52 PSEL encoding;
                // an offset alone does not make that port an nRF53/nRF54
                // peripheral.
                let nrf52_p1 = port == 1
                    && self.peripherals[idx].base == 0x5000_0800
                    && gpio.window_offset() == 0x500;
                (gpio.register_layout() == GpioRegisterLayout::Nrf52
                    && (gpio.window_offset() == 0 || nrf52_p1))
                    .then_some((idx, port))
            })
            .collect();
        if ports.is_empty() {
            return;
        }

        let claims = Arc::new(crate::peripherals::nrf52::pin_select::nrf_pin_claims());
        for &(idx, port) in &ports {
            if let Some(gpio) = self.peripherals[idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<GpioPort>())
            {
                gpio.set_pad_claims(claims.clone(), port);
            }
        }

        // Claim tokens are handed out from 0 and are unique per (instance,
        // signal) across the whole chip. The SAME value is installed in the
        // controller and bound into every port's routing table — that identity
        // IS the routing, so it is minted in one place and never derived twice.
        let mut next_token: u32 = 0;
        // `(pad-line cell, [(claim token, line index, signal name)])` for every
        // controller found, collected before any binding so the borrow of
        // `self.peripherals` is over.
        type Bindings = (
            std::sync::Arc<crate::peripherals::pad_lines::PadLines>,
            Vec<(u32, usize, &'static str)>,
        );
        let mut wired: Vec<Bindings> = Vec::new();

        for entry_idx in 0..self.peripherals.len() {
            let base = self.peripherals[entry_idx].base;
            let Some(any) = self.peripherals[entry_idx].dev.as_any_mut() else {
                continue;
            };

            if let Some(uarte) = any.downcast_mut::<Nrf52Uarte>() {
                let Some(&(_, func)) = UARTE.iter().find(|&&(addr, _)| addr == base) else {
                    // A UARTE at an address the PS instance table does not name
                    // is not one this engine can label, and an unlabelled
                    // binding would land on the bus-visibility board as an
                    // unclassified name — a hard failure there, by design.
                    continue;
                };
                let token = next_token;
                next_token += 1;
                let lines = uarte.pad_lines_arc();
                uarte.install_pin_claims(&claims, token);
                wired.push((lines, vec![(token, LINE_TXD, func)]));
                continue;
            }

            if let Some(mux) = any.downcast_mut::<Nrf52SerialInstance>() {
                // One MMIO window, two personalities, two independent wires:
                // ENABLE picks which is driving, and each half claims its pads
                // only while it is the selected one.
                if let Some(&(_, scl, sda)) = TWIM.iter().find(|&&(addr, ..)| addr == base) {
                    let (scl_token, sda_token) = (next_token, next_token + 1);
                    next_token += 2;
                    let lines = mux.twim_pad_lines_arc();
                    mux.install_twim_pin_claims(&claims, scl_token, sda_token);
                    wired.push((
                        lines,
                        vec![(scl_token, LINE_SCL, scl), (sda_token, LINE_SDA, sda)],
                    ));
                }
                if let Some(&(_, sck, mosi, miso)) = SPIM.iter().find(|&&(addr, ..)| addr == base) {
                    let (sck_token, mosi_token, miso_token) =
                        (next_token, next_token + 1, next_token + 2);
                    next_token += 3;
                    let lines = mux.spim_pad_lines_arc();
                    mux.install_spim_pin_claims(&claims, sck_token, mosi_token, miso_token);
                    wired.push((
                        lines,
                        vec![
                            (sck_token, SpiSignal::Sck as usize, sck),
                            (mosi_token, SpiSignal::Mosi as usize, mosi),
                            (miso_token, SpiSignal::Miso as usize, miso),
                        ],
                    ));
                }
                if let Some(&(_, funcs)) = SPIS.iter().find(|&&(addr, _)| addr == base) {
                    let first = next_token;
                    next_token += 4;
                    let tokens = [first, first + 1, first + 2, first + 3];
                    let lines = mux.spis_pad_lines_arc();
                    mux.install_spis_pin_claims(&claims, tokens);
                    wired.push((
                        lines,
                        funcs
                            .iter()
                            .enumerate()
                            .map(|(line, &func)| (first + line as u32, line, func))
                            .collect(),
                    ));
                }
                if let Some(&(_, scl, sda)) = TWIS.iter().find(|&&(addr, ..)| addr == base) {
                    let (scl_token, sda_token) = (next_token, next_token + 1);
                    next_token += 2;
                    let lines = mux.twis_pad_lines_arc();
                    mux.install_twis_pin_claims(&claims, scl_token, sda_token);
                    wired.push((
                        lines,
                        vec![
                            (scl_token, crate::peripherals::nrf52::twis::LINE_SCL, scl),
                            (sda_token, crate::peripherals::nrf52::twis::LINE_SDA, sda),
                        ],
                    ));
                }
                continue;
            }

            if let Some(twim) = any.downcast_mut::<crate::peripherals::nrf52::twim::Nrf52Twim>() {
                let Some(&(_, scl, sda)) = TWIM.iter().find(|&&(addr, ..)| addr == base) else {
                    continue;
                };
                let (scl_token, sda_token) = (next_token, next_token + 1);
                next_token += 2;
                let lines = twim.pad_lines_arc();
                twim.install_pin_claims(&claims, scl_token, sda_token);
                wired.push((
                    lines,
                    vec![(scl_token, LINE_SCL, scl), (sda_token, LINE_SDA, sda)],
                ));
                continue;
            }

            if let Some(gpiote) =
                any.downcast_mut::<crate::peripherals::nrf52::gpiote::Nrf52Gpiote>()
            {
                // One claim per channel: a Task-mode channel owns the pad its
                // CONFIG names, whatever the port's own registers say.
                const GPIOTE_FUNCS: [&str; 8] = [
                    "GPIOTE_OUT0",
                    "GPIOTE_OUT1",
                    "GPIOTE_OUT2",
                    "GPIOTE_OUT3",
                    "GPIOTE_OUT4",
                    "GPIOTE_OUT5",
                    "GPIOTE_OUT6",
                    "GPIOTE_OUT7",
                ];
                let first = next_token;
                next_token += GPIOTE_FUNCS.len() as u32;
                let lines = gpiote.pad_lines_arc();
                gpiote.install_pin_claims(&claims, first);
                wired.push((
                    lines,
                    GPIOTE_FUNCS
                        .iter()
                        .enumerate()
                        .map(|(ch, &func)| (first + ch as u32, ch, func))
                        .collect(),
                ));
                continue;
            }

            if let Some(pwm) = any.downcast_mut::<crate::peripherals::nrf52::pwm::Nrf52Pwm>() {
                let Some(&(_, funcs)) = PWM.iter().find(|&&(addr, _)| addr == base) else {
                    continue;
                };
                // One claim per output channel: a playing channel owns the pad
                // its PSEL.OUT names.
                let first = next_token;
                next_token += funcs.len() as u32;
                let lines = pwm.pad_lines_arc();
                pwm.install_pin_claims(&claims, first);
                wired.push((
                    lines,
                    funcs
                        .iter()
                        .enumerate()
                        .map(|(ch, &func)| (first + ch as u32, ch, func))
                        .collect(),
                ));
                continue;
            }

            if let Some(spi) = any.downcast_mut::<Spi>() {
                if !spi.is_nrf_wire_layout() {
                    continue;
                }
                let Some(&(_, sck, mosi, miso)) = SPIM.iter().find(|&&(addr, ..)| addr == base)
                else {
                    continue;
                };
                let (sck_token, mosi_token, miso_token) =
                    (next_token, next_token + 1, next_token + 2);
                next_token += 3;
                let lines = spi.line_levels_arc().pad_lines().clone();
                spi.install_nrf_pin_claims(&claims, sck_token, mosi_token, miso_token);
                let mut bindings = vec![
                    (sck_token, SpiSignal::Sck as usize, sck),
                    (mosi_token, SpiSignal::Mosi as usize, mosi),
                    (miso_token, SpiSignal::Miso as usize, miso),
                ];
                if let Some(&(_, csn, dcx)) =
                    SPIM_HW_SELECT.iter().find(|&&(addr, ..)| addr == base)
                {
                    let (csn_token, dcx_token) = (next_token, next_token + 1);
                    next_token += 2;
                    spi.install_nrf_hw_select_claims(&claims, csn_token, dcx_token);
                    bindings.push((csn_token, SpiSignal::Nss as usize, csn));
                    bindings.push((dcx_token, crate::peripherals::spi::NRF_SPIM_LINE_DCX, dcx));
                }
                wired.push((lines, bindings));
            }
        }

        // Every pad × every signal. `PSEL.PIN` is five bits wide on both ports,
        // so 32 routes per port is the exact span the register can name — a
        // port that physically bonds out fewer (P1 has 16 on the nRF52840) is
        // simply never claimed above its pin count, and `read_gpio_pad` already
        // refuses pins ≥ 32.
        for &(gpio_idx, _) in &ports {
            let Some(gpio) = self.peripherals[gpio_idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<GpioPort>())
            else {
                continue;
            };
            for (lines, signals) in &wired {
                for &(token, line, func) in signals {
                    for pin in 0..32u8 {
                        gpio.add_pad_route_selector(lines, pin, Some(token), line, func);
                    }
                }
            }
        }
    }

    /// Route EFR32 Series-2 TIMER compare outputs to the pads
    /// `GPIO_TIMERROUTE` names.
    ///
    /// # Why a wiring pass at all
    ///
    /// `analogWrite` on BRD2709A programmed the right duty into real `CC_OC`
    /// registers and lit nothing: on Series 2 an output reaches a pin only
    /// through the GPIO block's ROUTE registers, and nothing modelled them. The
    /// duty was never the problem.
    ///
    /// # Shape
    ///
    /// The same shape as [`Self::wire_nrf52_pads`], because the silicon has the
    /// same shape: the PERIPHERAL names the pad, so a claim token minted here
    /// is installed in the route block and bound into every port's routing
    /// table, and that identity IS the routing.
    ///
    /// ⚠️ The token comes from
    /// [`gpio_route::cc_token`](crate::peripherals::efr32::gpio_route::cc_token),
    /// NOT from a counter of its own. The route block mints the same value when
    /// firmware writes a route; deriving it twice is how the two halves would
    /// disagree about which signal a pad carries.
    pub(crate) fn wire_efr32_timer_pads(&mut self) {
        use crate::peripherals::efr32::gpio_route::{cc_token, Efr32s2TimerRoute, CC_PER_TIMER};
        use crate::peripherals::efr32::timer::Efr32s2Timer;
        use crate::peripherals::efr32::usart_route::{
            i2c_token, usart_token, Efr32s2I2cRoute, Efr32s2UsartRoute, I2CROUTE_COUNT,
            SIGNALS_PER_USART, USARTROUTE_COUNT,
        };
        use crate::peripherals::gpio::{GpioPort, GpioRegisterLayout};
        use crate::peripherals::pad_claims::PadClaims;
        use crate::peripherals::spi::Spi;
        use std::sync::Arc;

        /// TIMER instances by base address — `TIMER0_S_BASE` + n * 0x4000
        /// (efr32mg26b510f3200im48.h). The index is what `GPIO_TIMERROUTE[n]`
        /// is indexed by, so it has to match the silicon's numbering and not
        /// the order a chip yaml happens to declare them in.
        const TIMER_BASE: u64 = 0x4004_8000;
        const TIMER_STRIDE: u64 = 0x4000;
        const TIMER_COUNT: u64 = 10;

        /// ⚠️ FOUR ports of SIXTEEN pads (`GPIO_PORT_x_WIDTH` = 0x10 on the
        /// IM48), which is not the Nordic 2 x 32. The claim index is computed
        /// from these, so a wrong pair puts claims on real pads that are not
        /// the ones firmware named.
        const PORTS: usize = 4;
        const PINS_PER_PORT: usize = 16;

        // Port index in `CCnROUTE.PORT` order: A=0, B=1, C=2, D=3.
        //
        // Found and handed the table in ONE mutable pass rather than an
        // immutable filter followed by a mutable loop. Not style:
        // `downcast_ratchet` counts type-erasure call sites and refuses a rise,
        // and the two-pass shape spends one for nothing.
        //
        // ⚠️ That ratchet counts literal SUBSTRINGS across every source file,
        // so prose naming either method counts too and a comment alone can red
        // it. It excludes only its own file, which is why this note talks
        // around the names rather than quoting them.
        let claims = Arc::new(PadClaims::new(PORTS, PINS_PER_PORT));
        let mut ports: Vec<usize> = Vec::new();
        for idx in 0..self.peripherals.len() {
            let port = match self.peripherals[idx].name.as_str() {
                "gpioa" => 0u8,
                "gpiob" => 1,
                "gpioc" => 2,
                "gpiod" => 3,
                _ => continue,
            };
            let Some(gpio) = self.peripherals[idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<GpioPort>())
            else {
                continue;
            };
            if gpio.register_layout() != GpioRegisterLayout::Efr32s2 {
                continue;
            }
            gpio.set_pad_claims(claims.clone(), port);
            ports.push(idx);
        }
        if ports.is_empty() {
            return;
        }

        // The route block publishes claims; without it a route write stores and
        // moves nothing, which is what this whole pass exists to change.
        let mut route_installed = false;
        for entry_idx in 0..self.peripherals.len() {
            if let Some(route) = self.peripherals[entry_idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<Efr32s2TimerRoute>())
            {
                route.install_claims(claims.clone());
                route_installed = true;
            }
            // ⚠️ THE SAME TABLE, DELIBERATELY. USART routes and TIMER routes
            // claim pads on one bus, and a GPIO port holds exactly one claims
            // table — a second one here would make every USART claim invisible
            // to the ports that were given the timer's.
            if let Some(route) = self.peripherals[entry_idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<Efr32s2UsartRoute>())
            {
                route.install_claims(claims.clone());
                route_installed = true;
            }
        }
        if !route_installed {
            return;
        }

        type Bindings = (
            std::sync::Arc<crate::peripherals::pad_lines::PadLines>,
            Vec<(u32, usize, &'static str)>,
        );
        let mut wired: Vec<Bindings> = Vec::new();
        // Signal names, one per (timer, channel), so a pad table reads
        // "TIMER1_CC0" rather than a token.
        const FUNCS: [[&str; CC_PER_TIMER]; 10] = [
            ["TIMER0_CC0", "TIMER0_CC1", "TIMER0_CC2"],
            ["TIMER1_CC0", "TIMER1_CC1", "TIMER1_CC2"],
            ["TIMER2_CC0", "TIMER2_CC1", "TIMER2_CC2"],
            ["TIMER3_CC0", "TIMER3_CC1", "TIMER3_CC2"],
            ["TIMER4_CC0", "TIMER4_CC1", "TIMER4_CC2"],
            ["TIMER5_CC0", "TIMER5_CC1", "TIMER5_CC2"],
            ["TIMER6_CC0", "TIMER6_CC1", "TIMER6_CC2"],
            ["TIMER7_CC0", "TIMER7_CC1", "TIMER7_CC2"],
            ["TIMER8_CC0", "TIMER8_CC1", "TIMER8_CC2"],
            ["TIMER9_CC0", "TIMER9_CC1", "TIMER9_CC2"],
        ];

        for entry_idx in 0..self.peripherals.len() {
            let base = self.peripherals[entry_idx].base;
            let in_block = (TIMER_BASE..TIMER_BASE + TIMER_STRIDE * TIMER_COUNT).contains(&base);
            let Some(index) = (in_block && (base - TIMER_BASE) % TIMER_STRIDE == 0)
                .then(|| ((base - TIMER_BASE) / TIMER_STRIDE) as usize)
            else {
                continue;
            };
            let Some(timer) = self.peripherals[entry_idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<Efr32s2Timer>())
            else {
                continue;
            };
            let lines = timer.pad_lines_arc();
            let signals = (0..CC_PER_TIMER)
                .map(|ch| (cc_token(index, ch), ch, FUNCS[index][ch]))
                .collect();
            wired.push((lines, signals));
        }
        // ── USART clock and data ─────────────────────────────────────────
        // The same identity trick as the timer above, for the block that made
        // the twin lie: a USART's CLK/TX/RX reach a pad only through
        // GPIO_USARTROUTE, so the SPI model's pad lines are bound under the
        // token the route block mints. An unrouted USART claims nothing, so no
        // route matches, so the pad keeps its GPIO level — which is exactly
        // what a real board does and exactly what the twin used to hide.
        //
        // USART0_S_BASE 0x400A0000, +0x4000 per instance. The index is what
        // GPIO_USARTROUTE[n] is indexed by, so it has to match the silicon's
        // numbering rather than the order peripherals happen to appear.
        let mut usart_gates: Vec<(usize, crate::peripherals::efr32::usart_route::RouteGate)> =
            Vec::new();
        const USART_BASE: u64 = 0x400A_0000;
        const USART_STRIDE: u64 = 0x4000;
        /// Line order is `SpiLineLevels`: SCK, MOSI, MISO.
        const USART_FUNCS: [[&str; SIGNALS_PER_USART]; USARTROUTE_COUNT] = [
            ["USART0_CLK", "USART0_TX", "USART0_RX"],
            ["USART1_CLK", "USART1_TX", "USART1_RX"],
            ["USART2_CLK", "USART2_TX", "USART2_RX"],
        ];
        for entry_idx in 0..self.peripherals.len() {
            let base = self.peripherals[entry_idx].base;
            let in_block =
                (USART_BASE..USART_BASE + USART_STRIDE * USARTROUTE_COUNT as u64).contains(&base);
            let Some(index) = (in_block && (base - USART_BASE) % USART_STRIDE == 0)
                .then(|| ((base - USART_BASE) / USART_STRIDE) as usize)
            else {
                continue;
            };
            // ⚠️ A USART IS ONE BLOCK WITH THREE PERSONALITIES, so the same
            // route gates whichever model was built at that base: SPI/I2S here,
            // the async UART just below. Gating only one of them would leave
            // the other free to print into a sink from a pin that does not
            // exist.
            if let Some(uart) = self.peripherals[entry_idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<crate::peripherals::uart::Uart>())
            {
                let gate: crate::peripherals::efr32::usart_route::RouteGate =
                    std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                uart.set_route_gate(gate.clone());
                usart_gates.push((index, gate));
                continue;
            }
            let Some(spi) = self.peripherals[entry_idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<Spi>())
            else {
                continue;
            };
            let lines = spi.line_levels_arc().pad_lines().clone();
            // The gate the route block flips and this USART reads before it
            // drives anything. Both halves must hold the SAME Arc or the
            // enforcement is a flag nobody sets.
            let gate: crate::peripherals::efr32::usart_route::RouteGate =
                std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            spi.set_route_gate(gate.clone());
            usart_gates.push((index, gate));
            let signals = (0..SIGNALS_PER_USART)
                .map(|sig| (usart_token(index, sig), sig, USART_FUNCS[index][sig]))
                .collect();
            wired.push((lines, signals));
        }
        // ── I2C ──────────────────────────────────────────────────────────
        // Same rule, same block, second window: I2C0_S_BASE 0x4B000000 for
        // instance 0 and 0x400B0000 + n*0x4000 for the rest, per the chip
        // descriptor. The route block is GPIO_I2Cn_ROUTEEN.
        let mut i2c_gates: Vec<(usize, crate::peripherals::efr32::usart_route::RouteGate)> =
            Vec::new();
        for entry_idx in 0..self.peripherals.len() {
            let base = self.peripherals[entry_idx].base;
            let index = match base {
                0x4B00_0000 => 0usize,
                b if (0x400B_0000..0x400B_C000).contains(&b) && (b - 0x400B_0000) % 0x4000 == 0 => {
                    1 + ((b - 0x400B_0000) / 0x4000) as usize
                }
                _ => continue,
            };
            if index >= I2CROUTE_COUNT {
                continue;
            }
            let Some(i2c) = self.peripherals[entry_idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<crate::peripherals::i2c::I2c>())
            else {
                continue;
            };
            let gate: crate::peripherals::efr32::usart_route::RouteGate =
                std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            i2c.set_route_gate(gate.clone());
            i2c.set_pad_check(claims.clone(), [i2c_token(index, 0), i2c_token(index, 1)]);
            i2c_gates.push((index, gate));
        }
        if !i2c_gates.is_empty() {
            for entry_idx in 0..self.peripherals.len() {
                if let Some(route) = self.peripherals[entry_idx]
                    .dev
                    .as_any_mut()
                    .and_then(|a| a.downcast_mut::<Efr32s2I2cRoute>())
                {
                    for (index, gate) in &i2c_gates {
                        route.install_claims(claims.clone());
                        route.install_gate(*index, gate.clone());
                    }
                }
            }
        }

        // Hand every gate to the route block now that they all exist.
        if !usart_gates.is_empty() {
            for entry_idx in 0..self.peripherals.len() {
                if let Some(route) = self.peripherals[entry_idx]
                    .dev
                    .as_any_mut()
                    .and_then(|a| a.downcast_mut::<Efr32s2UsartRoute>())
                {
                    for (index, gate) in &usart_gates {
                        route.install_gate(*index, gate.clone());
                    }
                }
            }
        }

        if wired.is_empty() {
            return;
        }

        for &idx in &ports {
            let Some(gpio) = self.peripherals[idx]
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<GpioPort>())
            else {
                continue;
            };
            for (lines, signals) in &wired {
                for &(token, line, func) in signals {
                    for pin in 0..PINS_PER_PORT as u8 {
                        gpio.add_pad_route_selector(lines, pin, Some(token), line, func);
                    }
                }
            }
        }
    }

    /// Every peripheral signal name that any pad on this bus is BOUND to carry,
    /// deduplicated and sorted — `["I2C1_SCL", "I2C1_SDA", "USART2_TX", …]`.
    ///
    /// This is the ONE read-only window onto what the `wire_*_pads` functions
    /// above actually achieved, and it exists for exactly one caller:
    /// `crates/core/tests/bus_visibility.rs`, which builds every chip in
    /// `configs/chips/` and derives the bus-visibility scoreboard from this
    /// list. Nothing in the engine reads it.
    ///
    /// Why it lives here and not in the test: the routes are held privately by
    /// five different GPIO-ish models (STM32 `GpioPort`, RP2040 `Sio`, and the
    /// C3/S3/classic ESP32 GPIO ports), each reached by a different downcast.
    /// Publishing five downcasts to make the scoreboard derivable would be a
    /// far larger surface than publishing the one question it asks.
    ///
    /// ⚠️ The names are the DERIVED truth. A `wire_*_pads` function that
    /// silently stops binding — a renamed peripheral in a chip yaml, a family
    /// whose GPIO model changed, an early `return` on a missing model — empties
    /// this list for that chip, and the scoreboard ratchet fails. Do not add a
    /// fallback that synthesises names from anything other than live bindings:
    /// that is precisely the guarantee being sold.
    pub fn bound_pad_functions(&self) -> Vec<&'static str> {
        use crate::peripherals::esp32::gpio::Esp32Gpio;
        use crate::peripherals::esp32c3::gpio::Esp32c3Gpio;
        use crate::peripherals::esp32s3::gpio::Esp32s3Gpio;
        use crate::peripherals::gpio::GpioPort;
        use crate::peripherals::rp2040::sio::Rp2040Sio;

        let mut out: Vec<&'static str> = Vec::new();
        for entry in &self.peripherals {
            let Some(any) = entry.dev.as_any() else {
                continue;
            };
            let funcs = if let Some(g) = any.downcast_ref::<GpioPort>() {
                g.bound_pad_functions()
            } else if let Some(g) = any.downcast_ref::<Rp2040Sio>() {
                g.bound_pad_functions()
            } else if let Some(g) = any.downcast_ref::<Esp32c3Gpio>() {
                g.bound_pad_functions()
            } else if let Some(g) = any.downcast_ref::<Esp32s3Gpio>() {
                g.bound_pad_functions()
            } else if let Some(g) = any.downcast_ref::<Esp32Gpio>() {
                g.bound_pad_functions()
            } else {
                continue;
            };
            for f in funcs {
                if !out.contains(&f) {
                    out.push(f);
                }
            }
        }
        out.sort_unstable();
        out
    }

    /// The single funnel through which every SPI device reaches a controller —
    /// the SPI counterpart of [`Self::attach_i2c_slave`]. Wraps then dispatches.
    pub fn attach_spi_device(
        &mut self,
        controller: &str,
        dev: Box<dyn crate::peripherals::spi::SpiDevice>,
    ) -> anyhow::Result<()> {
        // A device that opted into edge-accurate sampling only gets it from a
        // controller with a bit-level engine. Everywhere else the request is
        // REFUSED here, at config time, naming the controller — never accepted
        // and quietly ignored, which would leave a lab author watching a
        // mode-mismatch lesson fail to reproduce with nothing to read.
        let edge_sampled = !matches!(dev.sampling(), crate::peripherals::spi::SpiSampling::Byte);
        let wrapped = bus_trace::wrap_spi(controller, &self.bus_trace, dev);
        // S3 programmatic bank uses spi2_s3/spi3_s3; chip yaml / matrix may say spi2/spi3.
        let candidates: &[&str] = match controller {
            "spi2" => &["spi2", "spi2_s3"],
            "spi3" => &["spi3", "spi3_s3"],
            "spi2_s3" => &["spi2_s3", "spi2"],
            "spi3_s3" => &["spi3_s3", "spi3"],
            other => {
                // Single name — resolve below.
                let idx = self
                    .find_peripheral_index_by_name(other)
                    .ok_or_else(|| anyhow::anyhow!("attach_spi_device: no peripheral '{other}'"))?;
                return self.attach_spi_device_at(idx, wrapped, other, edge_sampled);
            }
        };
        for name in candidates {
            if let Some(idx) = self.find_peripheral_index_by_name(name) {
                return self.attach_spi_device_at(idx, wrapped, controller, edge_sampled);
            }
        }
        anyhow::bail!("attach_spi_device: no peripheral '{controller}' (tried {candidates:?})")
    }

    fn attach_spi_device_at(
        &mut self,
        idx: usize,
        wrapped: Box<dyn crate::peripherals::spi::SpiDevice>,
        controller: &str,
        edge_sampled: bool,
    ) -> anyhow::Result<()> {
        let name = self.peripherals[idx].name.clone();
        let any = self.peripherals[idx]
            .dev
            .as_any_mut()
            .ok_or_else(|| anyhow::anyhow!("attach_spi_device: '{name}' is not downcastable"))?;
        if let Some(c) = any.downcast_mut::<crate::peripherals::spi::Spi>() {
            // The classic/FIFO STM32 register file is the one with the bit
            // engine; the H5 "SPI v3" and Kinetis DSPI layouts share this Rust
            // type but complete a frame as a whole byte.
            if edge_sampled && !c.is_stm32_wire_layout() {
                return Err(edge_sampling_unsupported(
                    controller,
                    "STM32H5 SPIv3 / Kinetis DSPI",
                ));
            }
            c.push_device(wrapped);
        } else if let Some(c) = any.downcast_mut::<crate::peripherals::esp32c3::spi::Esp32c3Spi>() {
            // The C3 GP-SPI honours edge sampling through the same shared edge
            // model as the STM32 bit engine.
            c.push_device(wrapped);
        } else if let Some(c) = any.downcast_mut::<crate::peripherals::esp32::spi::Esp32Spi>() {
            if edge_sampled {
                return Err(edge_sampling_unsupported(controller, "ESP32 classic SPI"));
            }
            c.push_device(wrapped);
        } else if let Some(c) = any.downcast_mut::<crate::peripherals::esp32s3::gpspi::Esp32s3Spi>()
        {
            if edge_sampled {
                return Err(edge_sampling_unsupported(controller, "ESP32-S3 GP-SPI"));
            }
            c.push_device(wrapped);
        } else if let Some(c) =
            any.downcast_mut::<crate::peripherals::nrf52::serial_instance::Nrf52SerialInstance>()
        {
            if edge_sampled {
                return Err(edge_sampling_unsupported(
                    controller,
                    "nRF52 SPIM (EasyDMA)",
                ));
            }
            // The SPIM half of the shared SPIM0/TWIM0 window.
            c.attach_spi(wrapped);
        } else if let Some(c) = any.downcast_mut::<crate::peripherals::rp2040::spi::Rp2040Spi>() {
            c.push_device(wrapped);
        } else {
            // New byte-level controllers join through the existing capability,
            // without growing this concrete-type dispatch or its downcast debt.
            let Some(devices) = self.peripherals[idx].dev.spi_attached_devices_mut() else {
                anyhow::bail!("attach_spi_device: '{name}' is not a SPI controller");
            };
            if edge_sampled {
                return Err(edge_sampling_unsupported(
                    controller,
                    "byte-level SPI capability",
                ));
            }
            devices.push(wrapped);
        }
        self.note_spi_cs_watch(idx);
        Ok(())
    }

    /// Clock one SPI byte through every parking SPI controller that still
    /// holds attached kits, latching each device's D/C line first.
    ///
    /// AVR hardware SPI lives in the CPU data-space model (SPCR/SPSR/SPDR),
    /// not as bus MMIO. Kits therefore stay on the bus parking `spi`
    /// peripheral so [`SystemBus::inspect_devices`] / [`SystemBus::display_artifact`]
    /// can see them; the AVR SPDR write path calls this to move bytes.
    /// Same D/C semantics as [`Self::maybe_latch_dc`] — generic for any SPI
    /// device that declares a `dc_source`, not panel-specific.
    pub fn clock_parking_spi(&mut self, mosi: u8) -> u8 {
        self.clock_parking_spi_where(None, mosi)
    }

    /// [`Self::clock_parking_spi`] limited to the parking controller named
    /// `controller` (a CPU with two SPI units keeps each unit's kits apart).
    /// Returns 0 when no such controller exists.
    pub fn clock_parking_spi_on(&mut self, controller: &str, mosi: u8) -> u8 {
        match self.find_peripheral_index_by_name(controller) {
            Some(idx) => self.clock_parking_spi_where(Some(idx), mosi),
            None => 0,
        }
    }

    fn clock_parking_spi_where(&mut self, only: Option<usize>, mosi: u8) -> u8 {
        let indices: Vec<usize> = self
            .peripherals
            .iter()
            .enumerate()
            .filter(|(i, entry)| {
                only.is_none_or(|o| o == *i)
                    && entry
                        .dev
                        .spi_attached_devices()
                        .is_some_and(|devs| !devs.is_empty())
            })
            .map(|(i, _)| i)
            .collect();
        // Ordinary selected slaves each receive the controller's MOSI.
        // Continuous shift registers (MAX7219) also clock while LOAD is high,
        // and their explicitly ordered shared-LOAD chain feeds DOUT→DIN.
        let mut chains: Vec<(usize, usize, u32, String, bool)> = Vec::new();
        let mut miso = 0u8;
        for idx in &indices {
            self.maybe_latch_dc(*idx);
            if let Some(devs) = self.peripherals[*idx].dev.spi_attached_devices_mut() {
                for (di, device) in devs.iter_mut().enumerate() {
                    if device.clocks_when_deselected() {
                        chains.push((
                            *idx,
                            di,
                            device.chain_index(),
                            device.cs_pin().to_string(),
                            device.is_selected(),
                        ));
                    } else if device.is_selected() {
                        let resp = device.transfer(mosi);
                        if resp != 0 {
                            miso = resp;
                        }
                    }
                }
            }
        }
        // Group shift registers by LOAD; sort each chain by chain_index ascending
        // (closest to MOSI first) and fold DOUT into the next DIN.
        chains.sort_by(|a, b| a.3.cmp(&b.3).then(a.2.cmp(&b.2)));
        let mut i = 0;
        while i < chains.len() {
            let cs = chains[i].3.clone();
            let mut j = i + 1;
            while j < chains.len() && chains[j].3 == cs {
                j += 1;
            }
            let drives_miso = chains[i..j].iter().any(|entry| entry.4);
            let mut byte = mosi;
            for &(pidx, di, _, _, _) in &chains[i..j] {
                if let Some(devs) = self.peripherals[pidx].dev.spi_attached_devices_mut() {
                    byte = devs[di].transfer(byte);
                }
            }
            // LOAD-high shift registers still propagate DOUT down their
            // chain, but cannot overwrite the selected slave's MISO response.
            if drives_miso && byte != 0 {
                miso = byte;
            }
            i = j;
        }
        miso
    }

    /// Sync parking-SPI chip-selects from live GPIO levels, honouring each
    /// device's CS polarity (active-low unless it declares otherwise).
    ///
    /// Soft-SPI and bit-banged CS on AVR never touch a controller's NSS, so the
    /// parking kits only see CS through this walk, after every PORT mirror
    /// write even with hardware SPI enabled. Returns whether any device was released.
    pub fn sync_parking_spi_cs(&mut self) -> bool {
        let mut released = false;
        let indices: Vec<usize> = self
            .peripherals
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                entry
                    .dev
                    .spi_attached_devices()
                    .is_some_and(|devs| !devs.is_empty())
            })
            .map(|(i, _)| i)
            .collect();
        for idx in indices {
            // Levels first (immutable borrow of bus), then mutate devices.
            let levels: Vec<Option<bool>> = {
                let Some(devs) = self.peripherals[idx].dev.spi_attached_devices() else {
                    continue;
                };
                devs.iter()
                    .map(|d| {
                        let pin = d.cs_pin();
                        if pin.is_empty() {
                            None
                        } else {
                            self.read_gpio_output_by_label(pin)
                        }
                    })
                    .collect()
            };
            if let Some(devs) = self.peripherals[idx].dev.spi_attached_devices_mut() {
                for (device, level) in devs.iter_mut().zip(levels) {
                    if device.cs_pin().is_empty() {
                        continue;
                    }
                    // Losing GPIO output ownership deasserts either polarity.
                    let selected = level.is_some_and(|high| device.cs_selected_at(high));
                    match (device.is_selected(), selected) {
                        (false, true) => device.cs_select(),
                        (true, false) => {
                            device.cs_release();
                            released = true;
                        }
                        _ => {}
                    }
                }
            }
        }
        released
    }

    /// Take every slave off a SPI controller (by peripheral id).
    ///
    /// Historically used by the AVR path. Prefer leaving kits on the parking
    /// controller and clocking them via [`Self::clock_parking_spi`] so inspect
    /// / display readout still see the panel. Kept for callers that still move
    /// devices onto a CPU-owned list.
    pub fn take_spi_devices(
        &mut self,
        controller: &str,
    ) -> Vec<Box<dyn crate::peripherals::spi::SpiDevice>> {
        let Some(idx) = self.find_peripheral_index_by_name(controller) else {
            return Vec::new();
        };
        let Some(any) = self.peripherals[idx].dev.as_any_mut() else {
            return Vec::new();
        };
        if let Some(c) = any.downcast_mut::<crate::peripherals::spi::Spi>() {
            return std::mem::take(&mut c.attached_devices);
        }
        if let Some(c) = any.downcast_mut::<crate::peripherals::esp32c3::spi::Esp32c3Spi>() {
            return std::mem::take(&mut c.attached_devices);
        }
        if let Some(c) = any.downcast_mut::<crate::peripherals::esp32::spi::Esp32Spi>() {
            return std::mem::take(&mut c.attached_devices);
        }
        if let Some(c) = any.downcast_mut::<crate::peripherals::esp32s3::gpspi::Esp32s3Spi>() {
            return std::mem::take(&mut c.attached_devices);
        }
        if let Some(c) = any.downcast_mut::<crate::peripherals::rp2040::spi::Rp2040Spi>() {
            return std::mem::take(&mut c.attached_devices);
        }
        Vec::new()
    }

    /// Take every I²C slave off a controller (by peripheral id).
    ///
    /// AVR parks kits on bus `i2c` during `from_config`, then moves them onto
    /// the CPU TWI model (TWCR/TWDR) — same pattern as [`Self::take_spi_devices`].
    pub fn take_i2c_slaves(
        &mut self,
        controller: &str,
    ) -> Vec<Box<dyn crate::peripherals::i2c::I2cDevice>> {
        let Some(idx) = self.find_peripheral_index_by_name(controller) else {
            return Vec::new();
        };
        let Some(any) = self.peripherals[idx].dev.as_any_mut() else {
            return Vec::new();
        };
        if let Some(c) = any.downcast_mut::<crate::peripherals::i2c::I2c>() {
            return c.take_slaves();
        }
        Vec::new()
    }
}

/// The refusal a byte-level controller returns when a device asks for
/// edge-accurate sampling. Named, actionable, and raised at config time — the
/// alternative (accepting the device and ignoring the request) is the silent
/// failure this exists to prevent.
fn edge_sampling_unsupported(controller: &str, engine: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "attach_spi_device: '{controller}' is a {engine} controller. It exchanges whole \
         bytes and has no bit-level engine, so it cannot honour this device's \
         edge-accurate sampling request (`spi_mode`). Drop `spi_mode` from the device's \
         config to use the byte-level model, or wire the lab to a controller that \
         implements it (STM32 classic/FIFO SPI)."
    )
}
