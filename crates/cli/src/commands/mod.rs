//! CLI subcommand handlers, split out of `main.rs`.

pub mod asset;
pub mod codegen;
pub mod cosim;
pub mod coverage;
pub mod debug_probe;
pub mod environment_test;
pub mod esp32_boot_state;
pub mod fault_inject;
pub mod flex_host;
pub mod flex_test;
pub mod fuzz;
pub mod machine;
pub mod run;
pub mod run_system;
pub mod snapshot;
pub mod svd;
pub mod test;
pub mod tier1;
mod world_evidence;

#[cfg(any(feature = "qemu-arm-system", test))]
mod basket_evidence;
pub mod rv1103_basket;
pub mod rv1103_linux;
