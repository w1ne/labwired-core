// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT
//! Silicon Labs EFM32 **Series 0** (Gecko G/GG/LG/WG/TG/ZG/HG) peripheral
//! models. The Series-0 register maps are not the Series-2 ones in
//! [`super::efr32`]; the GPIO port lives in [`super::gpio`] as the
//! `Efm32s0` layout. The Series-1 TIMER/WTIMER layouts share [`timer`];
//! the Series-1 RTCC is [`rtcc`]; the Series-0 ADC0 is [`adc`] and the
//! Series-1 ADC0 is [`adc_s1`].
pub mod adc;
pub mod adc_s1;
pub mod rtcc;
pub mod timer;
