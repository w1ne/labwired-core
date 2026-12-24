// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! The sandbox a [`super::declarative_wasm_block`] module runs in: its limits,
//! the check of its hash, and the three functions it may import.

use std::collections::VecDeque;

use anyhow::{anyhow, ensure, Result};
use labwired_config::WasmBlockSpec;
use sha2::{Digest, Sha256};
use wasmi::{
    Caller, Config, Engine, Extern, Instance, Linker, Module, Store, StoreLimits,
    StoreLimitsBuilder, TrapCode, TypedFunc, WasmParams, WasmResults,
};

const MAX_MODULE_BYTES: usize = 256 * 1024;
const MAX_MEMORY_BYTES: usize = 4 * 1024 * 1024;
const MAX_TABLE_ELEMENTS: usize = 10_000;
/// Interpreter fuel of one call: about one unit for each simple instruction.
pub(super) const FUEL_PER_CALL: u64 = 1_000_000;
const MAX_QUEUED_TX_BYTES: usize = 4096;
const MAX_LOG_LINES: usize = 16;
const MAX_LOG_LINE_BYTES: usize = 256;

/// What the module's imports act on.
pub(super) struct Host {
    pub(super) outputs: Vec<i64>,
    /// Bytes waiting for the UART line. `None`: the part is not on a UART.
    pub(super) tx: Option<VecDeque<u8>>,
    pub(super) log: VecDeque<String>,
    limits: StoreLimits,
}

fn linker(engine: &Engine) -> Result<Linker<Host>> {
    let mut linker = <Linker<Host>>::new(engine);
    linker.func_wrap(
        "lw",
        "uart_tx",
        |mut caller: Caller<'_, Host>, byte: i32| {
            let byte = u8::try_from(byte)
                .map_err(|_| wasmi::Error::new(format!("lw.uart_tx: {byte} is not a byte")))?;
            match &mut caller.data_mut().tx {
                None => Err(wasmi::Error::new("lw.uart_tx: the part is not on a UART")),
                Some(tx) if tx.len() == MAX_QUEUED_TX_BYTES => {
                    Err(wasmi::Error::new("lw.uart_tx: the transmit queue is full"))
                }
                Some(tx) => {
                    tx.push_back(byte);
                    Ok(())
                }
            }
        },
    )?;
    linker.func_wrap(
        "lw",
        "output",
        |mut caller: Caller<'_, Host>, channel: i32, value: i64| {
            let outputs = &mut caller.data_mut().outputs;
            let slot = usize::try_from(channel)
                .ok()
                .and_then(|index| outputs.get_mut(index))
                .ok_or_else(|| {
                    wasmi::Error::new(format!("lw.output: the part has no output {channel}"))
                })?;
            *slot = value;
            Ok::<_, wasmi::Error>(())
        },
    )?;
    linker.func_wrap(
        "lw",
        "log",
        |mut caller: Caller<'_, Host>, pointer: i32, length: i32| {
            let length = (length as u32 as usize).min(MAX_LOG_LINE_BYTES);
            let start = pointer as u32 as usize;
            let line = caller
                .get_export("memory")
                .and_then(Extern::into_memory)
                .and_then(|memory| memory.data(&caller).get(start..start + length))
                .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
                .ok_or_else(|| wasmi::Error::new("lw.log: the text is outside memory"))?;
            let log = &mut caller.data_mut().log;
            if log.len() == MAX_LOG_LINES {
                log.pop_front();
            }
            log.push_back(line);
            Ok::<_, wasmi::Error>(())
        },
    )?;
    Ok(linker)
}

/// The export `name`, or `None` when the module does not have it.
pub(super) fn export<P: WasmParams, R: WasmResults>(
    instance: &Instance,
    store: &Store<Host>,
    name: &str,
) -> Result<Option<TypedFunc<P, R>>> {
    if instance.get_export(store, name).is_none() {
        return Ok(None);
    }
    instance
        .get_typed_func(store, name)
        .map(Some)
        .map_err(|_| anyhow!("export {name} does not have the documented parameters and result"))
}

pub(super) fn describe(cause: &wasmi::Error) -> String {
    match cause.as_trap_code() {
        Some(TrapCode::OutOfFuel) => format!(
            "it did not finish within the work limit of one call ({FUEL_PER_CALL} instructions)"
        ),
        _ => cause.to_string(),
    }
}

/// The pack's module, when it has the size and the hash the pack declares.
pub(super) fn decode(spec: &WasmBlockSpec) -> Result<Vec<u8>> {
    // Four characters carry three bytes: refuse before decoding.
    ensure!(
        spec.module.len() / 4 * 3 <= MAX_MODULE_BYTES + 2,
        "the module is larger than {MAX_MODULE_BYTES} bytes"
    );
    let bytes = labwired_config::base64::decode(&spec.module)
        .map_err(|cause| anyhow!("behavior.wasm.module: {cause}"))?;
    ensure!(
        bytes.len() <= MAX_MODULE_BYTES,
        "the module is larger than {MAX_MODULE_BYTES} bytes"
    );
    let actual = format!("{:x}", Sha256::digest(&bytes));
    ensure!(
        actual == spec.sha256,
        "the module's sha256 is {actual}, but the pack declares '{}'",
        spec.sha256
    );
    Ok(bytes)
}

/// Start a module in its own sandbox. The last result: it can send on a UART.
pub(super) fn start(
    bytes: &[u8],
    outputs: usize,
    on_uart: bool,
) -> Result<(Store<Host>, Instance, bool)> {
    let mut config = Config::default();
    config.consume_fuel(true);
    let engine = Engine::new(&config);
    let module =
        Module::new(&engine, bytes).map_err(|cause| anyhow!("the module is not valid: {cause}"))?;
    let host = Host {
        outputs: vec![0; outputs],
        tx: on_uart.then(VecDeque::new),
        log: VecDeque::new(),
        limits: StoreLimitsBuilder::new()
            .memory_size(MAX_MEMORY_BYTES)
            .table_elements(MAX_TABLE_ELEMENTS)
            .build(),
    };
    let mut store = Store::new(&engine, host);
    store.limiter(|host| &mut host.limits);
    store.set_fuel(FUEL_PER_CALL)?;
    let instance = linker(&engine)?
        .instantiate_and_start(&mut store, &module)
        .map_err(|cause| anyhow!("the module does not start: {}", describe(&cause)))?;
    ensure!(
        instance.get_memory(&store, "memory").is_some(),
        "the module does not export memory"
    );
    let sends = module.imports().any(|import| import.name() == "uart_tx");
    Ok((store, instance, sends))
}
