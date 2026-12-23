use labwired_config::{BoardIoBinding, BoardIoKind, BoardIoSignal, ChipDescriptor, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::console::{ConsoleCapture, HostConsole};

// #124 Phase 4: browser-side JIT prototype. Runs the dominant
// `0x400829cc` hot block through `js_sys::WebAssembly` instead of the
// interpreter when `jit_enabled()` has been toggled on from JS.
/// Co-simulation models: the session and the one advance path. See `cosim.rs`.
mod can_bridge;
mod cosim;
mod flex;
pub use flex::WasmFlexRuntime;
#[cfg(test)]
mod cosim_tests;
mod debug_writes;
/// Ratchet: the wasm boundary must return errors, not `null`.
#[cfg(test)]
mod error_boundary_ratchet;
mod fidelity_surface;
#[cfg(test)]
mod flex_tests;
mod inputs;
mod inspect;
mod install;
mod jit_browser;
mod lab_tools;
mod mechanical;
mod ngspice;
#[cfg(test)]
mod pic24_wasm_tests;
#[cfg(test)]
mod playground_repro;
#[cfg(test)]
mod rtt_arch_tests;
mod softdevice;
mod source_debug;
mod traces;
mod world;
// CortexM and XtensaLx7 are used via Box<dyn Cpu>; the concrete types are
// only constructed inside the configure_* fns and immediately boxed.
use cosim::AdvanceFailure;
use labwired_core::decoder::arm::{decode_thumb_16, decode_thumb_32};
use labwired_core::decoder::riscv::{decode_rv32, decode_rv32c};
use labwired_core::decoder::xtensa;
use labwired_core::decoder::xtensa_length;
use labwired_core::decoder::xtensa_narrow;
use labwired_core::memory::{LinearMemory, ProgramImage};
use labwired_core::peripherals::adc::Adc;
use labwired_core::system::arch_policy::{machine_family, MachineFamily};
use labwired_core::system::cortex_m::configure_cortex_m;
use labwired_core::system::xtensa::configure_xtensa_esp32;
use labwired_core::Arch as CoreArch;
use labwired_core::Bus;
use labwired_core::{AdvanceRequest, AdvanceStop, Cpu, Machine};
use labwired_loader::load_elf_bytes;
use wasm_bindgen::prelude::*;

// GDB-over-WASM scaffolding (`WasmGdbConn`, `WasmGdbEventLoop`, etc.) was
// removed when `WasmSimulator` switched to `Machine<Box<dyn Cpu>>` — the
// `gdbstub::target::Target` impl in `labwired-gdbstub` is concrete per arch.
// Restore once a dyn-aware Target wrapper exists.
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// A bounded host call may yield useful progress without reaching its virtual
/// budget. Keep that normal yield distinct from a breakpoint or partial error.
#[derive(Debug, PartialEq, serde::Serialize)]
struct WorkLimitedStep {
    executed_cycles: u32,
    work_limit_reached: bool,
}

/// Per-instance state for the ESP32-classic cross-core IPI bridge that lets
/// dual-core ESP-IDF firmware run on our single-CPU sim. Real silicon routes
/// FROM_CPU_INTR0/1 through DPORT's intmatrix to a CPU internal interrupt
/// bit; we sample the mapping each step and synthesise the edge on PRO_CPU.
#[derive(Default)]
struct Esp32IpiBridge {
    from_cpu_bit0: Option<u8>,
    from_cpu_bit1: Option<u8>,
    last_from_cpu0_val: u32,
    last_from_cpu1_val: u32,
    /// Per-firmware dual-core handshake byte addresses, resolved from the
    /// firmware ELF's symbol table by `install_arduino_esp32_quirks`. The
    /// keep-alive in `step_with_esp32_aids` re-writes 0x01 to each of these
    /// every 10 000 cycles so the firmware's `.bss` zero-init can't wipe
    /// them between the install and the spin-wait check. Empty when the
    /// hardcoded reference-firmware keep-alive is in use (the old
    /// `install_esp32_arduino_quirks` path).
    handshake_bytes: Vec<u32>,
}

/// A run's console capture plus the sink for the USB-Serial-JTAG block that the
/// shared C3 ROM builder installs after the bus is handed over.
type C3FlashConsole = (ConsoleCapture, Arc<Mutex<Vec<u8>>>);

#[wasm_bindgen]
pub struct WasmSimulator {
    machine: Option<Machine<Box<dyn Cpu>>>,
    board_io: Vec<BoardIoBinding>,
    uart_sink: Arc<Mutex<Vec<u8>>>,
    /// Both of the board's consoles, one of them shown. `uart_sink` above IS
    /// this capture's heard sink — the console the board's USB socket is wired
    /// to. See [`labwired_core::console`]: the twin taps one console because a
    /// real board gives you one, and records the other so that firmware
    /// printing into a disconnected console is diagnosable instead of silent.
    console: ConsoleCapture,
    uart_rx_bufs: Vec<Arc<Mutex<VecDeque<u8>>>>,
    #[allow(dead_code)]
    /// Which decoder the Trace panel uses. Typed as `MachineFamily`, not
    /// `Arch`, so `Unknown` is unrepresentable: the disassembler used to
    /// fold it in with Arm and print Thumb for an architecture nobody had
    /// established — the same guess that let an unknown chip boot as a
    /// Cortex-M.
    arch: MachineFamily,
    /// Set by `install_esp32_arduino_quirks` / `enable_esp32_dual_core_emulation`.
    /// When `Some`, `step_with_esp32_aids` runs the IPI bridge + dual-core
    /// handshake keep-alives each cycle.
    esp32_ipi: Option<Esp32IpiBridge>,
    firmware_exit_code: Option<u32>,
    /// #124 Phase 4: browser-side JIT cache. Off by default — flip via
    /// `set_jit_enabled(true)` from JS. We deliberately don't auto-enable
    /// until benchmarks confirm a net win, so production playground
    /// behaviour is unchanged unless the operator opts in.
    jit_browser_enabled: bool,
    /// Lazy-init at first JIT-able step. Boxed so the typical "JIT off"
    /// path pays no per-instance allocation.
    jit_browser_cache: Option<Box<jit_browser::BrowserJitCache>>,
    /// The manifest's `cosim_models:`, bound to this machine. `None` when the
    /// manifest declares none — and then nothing about stepping changes. See
    /// `cosim.rs`.
    cosim: Option<labwired_core::cosim::CosimSession>,
    /// Snapshot/restore journal, fault experiments and coverage. See
    /// `lab_tools.rs`.
    tools: std::cell::RefCell<lab_tools::SimTools>,
}

/// Inject the JSON body the virtual WiFi AP serves for
/// `GET /v1/public-stats` (LBC3.1 stats lab). The browser playground should
/// `fetch('https://api.labwired.com/v1/public-stats')` and pass the text here
/// **before** constructing the simulator so the device twin receives live
/// product numbers. Pass an empty string to clear the override (baked
/// fallback). Wasm has no sockets; native CLI fetches live itself.
#[wasm_bindgen]
pub fn set_wifi_ap_public_stats_json(json: &str) {
    if json.is_empty() {
        labwired_core::peripherals::esp32c3::virtual_wifi::set_public_stats_body(None);
    } else {
        labwired_core::peripherals::esp32c3::virtual_wifi::set_public_stats_body(Some(
            json.as_bytes().to_vec(),
        ));
    }
}

/// Enable browser host-network bridge so the virtual AP grants stations
/// internet via JS (DoH + `fetch`). Call once after loading the wasm module.
#[wasm_bindgen]
pub fn wifi_host_net_set_active(active: bool) {
    labwired_core::peripherals::esp32c3::virtual_wifi_host_net::set_bridge_active(active);
}

/// Pending DNS names the host must resolve (DoH). JSON array of
/// `{ "id": number, "name": string }`.
#[wasm_bindgen]
pub fn wifi_host_poll_dns_requests() -> String {
    let reqs = labwired_core::peripherals::esp32c3::virtual_wifi_host_net::poll_dns_requests();
    let v: Vec<serde_json::Value> = reqs
        .into_iter()
        .map(|r| serde_json::json!({ "id": r.id, "name": r.name }))
        .collect();
    serde_json::to_string(&v).unwrap_or_else(|_| "[]".into())
}

/// Fulfill a DNS request with A records. `ips_json` is a JSON array of
/// dotted-quads, e.g. `["93.184.216.34"]`.
#[wasm_bindgen]
pub fn wifi_host_fulfill_dns(id: u32, ips_json: &str) {
    let ips: Vec<[u8; 4]> = serde_json::from_str::<Vec<String>>(ips_json)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|s| {
            let parts: Vec<u8> = s.split('.').filter_map(|p| p.parse().ok()).collect();
            (parts.len() == 4).then(|| [parts[0], parts[1], parts[2], parts[3]])
        })
        .collect();
    labwired_core::peripherals::esp32c3::virtual_wifi_host_net::fulfill_dns(id, ips);
}

/// Pending HTTP proxy requests. JSON array of
/// `{ "id", "url", "method", "body_b64" }` — any host URL; body is the
/// request entity after headers (client-side `fetch` uses the user's network).
#[wasm_bindgen]
pub fn wifi_host_poll_http_requests() -> String {
    let reqs = labwired_core::peripherals::esp32c3::virtual_wifi_host_net::poll_http_requests();
    let v: Vec<serde_json::Value> = reqs
        .into_iter()
        .map(|r| {
            let body = r
                .raw_request
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .map(|i| r.raw_request[i + 4..].to_vec())
                .unwrap_or_default();
            serde_json::json!({
                "id": r.id,
                "url": r.url,
                "method": r.method,
                "body_b64": b64_encode(&body),
            })
        })
        .collect();
    serde_json::to_string(&v).unwrap_or_else(|_| "[]".into())
}

fn b64_encode(data: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            T[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Fulfill an HTTP proxy request with a raw HTTP/1.1 response body (status
/// line + headers + body), as UTF-8 or binary string via byte array from JS.
#[wasm_bindgen]
pub fn wifi_host_fulfill_http(id: u32, response: &[u8]) {
    labwired_core::peripherals::esp32c3::virtual_wifi_host_net::fulfill_http(id, response.to_vec());
}

/// Public shape returned by `step_batch_profile`.
///
/// The six execution counters intentionally mirror `StepProfile` exactly.
/// `executed_cycles` is the batch boundary observable; workload-specific
/// markers such as ESP32-S3 OLED first-paint and completion remain outside
/// this generic API and are measured by the workload harness in the same
/// simulation pass.
#[derive(serde::Serialize)]
struct WasmStepBatchProfile {
    requested_cycles: u32,
    executed_cycles: u32,
    wall_ms: f64,
    cycles_per_second: f64,
    cpu_instructions: u64,
    cpu_batches: u64,
    peripheral_ticks: u64,
    peripheral_ticked_entries: u64,
    bus_tick_entries: u64,
    legacy_tick_entries: u64,
}

#[cfg(test)]
const ESP32C3_APP_IMAGE_OFFSET: usize = 0x1_0000;
const ESP_IMAGE_HEADER_LEN: usize = 24;
const ESP_IMAGE_MAGIC: u8 = 0xE9;
const ESP32C3_FLASH_FAST_START_BLOB: &str = "labwired_esp32c3_flash_fast_start";

fn esp32c3_program_image_from_flash_offset(
    flash: &[u8],
    offset: usize,
    label: &str,
) -> Result<ProgramImage, String> {
    let image = flash.get(offset..).ok_or_else(|| {
        format!("ESP32-C3 flash image is smaller than {label} offset {offset:#x}")
    })?;
    if image.len() < ESP_IMAGE_HEADER_LEN {
        return Err(format!("ESP32-C3 {label} image header is truncated"));
    }
    if image[0] != ESP_IMAGE_MAGIC {
        return Err(format!(
            "ESP32-C3 {label} image has bad magic 0x{:02x} at flash offset {offset:#x}",
            image[0],
        ));
    }

    let segment_count = image[1] as usize;
    let entry = u32::from_le_bytes(image[4..8].try_into().unwrap()) as u64;
    let mut program = ProgramImage::new(entry, CoreArch::RiscV);
    let mut cursor = ESP_IMAGE_HEADER_LEN;

    for index in 0..segment_count {
        let header = image
            .get(cursor..cursor + 8)
            .ok_or_else(|| format!("ESP32-C3 {label} segment {index} header is truncated"))?;
        let load_addr = u32::from_le_bytes(header[0..4].try_into().unwrap()) as u64;
        let len = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
        cursor += 8;
        let data = image
            .get(cursor..cursor + len)
            .ok_or_else(|| format!("ESP32-C3 {label} segment {index} data is truncated"))?;
        program.add_segment(load_addr, data.to_vec());
        cursor += len;
    }

    if program.segments.is_empty() {
        return Err(format!("ESP32-C3 {label} image has no loadable segments"));
    }

    Ok(program)
}

#[cfg(test)]
fn esp32c3_app_program_image_from_merged_flash(flash: &[u8]) -> Result<ProgramImage, String> {
    esp32c3_program_image_from_flash_offset(flash, ESP32C3_APP_IMAGE_OFFSET, "app")
}

fn esp32c3_bootloader_program_image_from_merged_flash(
    flash: &[u8],
) -> Result<ProgramImage, String> {
    esp32c3_program_image_from_flash_offset(flash, 0, "bootloader")
}

fn load_program_segments_without_reset(
    machine: &mut labwired_core::Machine<Box<dyn Cpu>>,
    program_image: &ProgramImage,
) -> Result<(), String> {
    for segment in &program_image.segments {
        if machine.bus.flash.load_from_segment(segment)
            || machine.bus.ram.load_from_segment(segment)
            || machine
                .bus
                .extra_mem
                .iter_mut()
                .any(|m| m.load_from_segment(segment))
        {
            continue;
        }

        for (i, byte) in segment.data.iter().enumerate() {
            let addr = segment.start_addr + i as u64;
            machine
                .bus
                .write_u8(addr, *byte)
                .map_err(|e| format!("load segment at {addr:#x}: {e}"))?;
        }
    }

    Ok(())
}

impl WasmSimulator {
    /// The machine, or a JS error if this simulator has none.
    ///
    /// Prefer this over `self.machine.as_ref().unwrap()` in anything reachable
    /// from JS. A panic unwinds straight out of the wasm frame as a JS
    /// exception, and JS exceptions do NOT run Rust destructors — the
    /// wasm-bindgen borrow guard never drops and every later call fails with
    /// "recursive use of an object". An `Err` return is an ordinary Rust
    /// return: the guard drops, the glue throws afterwards, and the caller sees
    /// one honest failure instead of a permanently bricked simulator.
    fn machine_or_err(&self) -> Result<&Machine<Box<dyn Cpu>>, JsValue> {
        self.machine
            .as_ref()
            .ok_or_else(|| JsValue::from_str("simulator has no machine"))
    }

    /// [`Self::machine_or_err`] for a call that stores into guest RAM. Same
    /// error: a missing machine is not an empty write.
    fn machine_mut_or_err(&mut self) -> Result<&mut Machine<Box<dyn Cpu>>, JsValue> {
        self.machine
            .as_mut()
            .ok_or_else(|| JsValue::from_str("simulator has no machine"))
    }
}

#[wasm_bindgen]
impl WasmSimulator {
    /// Legacy constructor: hardcoded STM32F107 Cortex-M3 with 128KB flash + 20KB RAM.
    /// Kept for backward compatibility with the existing landing page sandbox.
    #[wasm_bindgen(constructor)]
    pub fn new(firmware: &[u8]) -> Result<WasmSimulator, JsValue> {
        // The fidelity log is THREAD-LOCAL, and the browser builds one machine
        // after another on the same thread — open a second lab and it would
        // inherit the first one's undecoded instructions. Scope it here so
        // `fidelity_gaps()` always describes the machine you are looking at.
        labwired_core::fidelity::reset();
        let mut bus = SystemBus::new();
        bus.flash = LinearMemory::new(128 * 1024, 0x0800_0000);
        bus.ram = LinearMemory::new(20 * 1024, 0x2000_0000);
        bus.refresh_peripheral_index();

        let console = ConsoleCapture::new(HostConsole::Undeclared, HostConsole::UsbSerialJtag);
        let uart_sink = console.heard_sink();
        bus.attach_uart_tx_sink(uart_sink.clone(), false);
        let uart_rx_bufs = bus.attach_uart_rx_source();

        let (cpu, _nvic) = configure_cortex_m(&mut bus);
        let boxed: Box<dyn Cpu> = Box::new(cpu);
        let mut machine = Machine::new(boxed, bus);

        let program_image = load_elf_bytes(firmware)
            .map_err(|e| JsValue::from_str(&format!("Loader Error: {}", e)))?;
        machine
            .load_firmware(&program_image)
            .map_err(|e| JsValue::from_str(&format!("Simulation Error: {}", e)))?;

        Ok(WasmSimulator {
            machine: Some(machine),
            board_io: Vec::new(),
            uart_sink,
            console,
            uart_rx_bufs,
            arch: MachineFamily::CortexM,
            esp32_ipi: None,
            firmware_exit_code: None,
            jit_browser_enabled: false,
            jit_browser_cache: None,
            cosim: None,
            tools: Default::default(),
        })
    }

    /// Config-driven constructor: initialize from system YAML, chip YAML, and firmware ELF.
    ///
    /// Dispatches on `chip.arch`:
    ///   * `Arm` → `SystemBus::from_config` + `configure_cortex_m` (existing path).
    ///   * `Xtensa` → `configure_xtensa_esp32` + inline external-device attach.
    ///     ESP32 chip YAMLs declare RAM banks (IRAM/DRAM/flash XIP/ROM) via
    ///     `peripherals: [{type: ram, ...}]`, which `from_config` doesn't
    ///     understand — it'd stub them out and break instruction fetch. So
    ///     ESP32 takes the dedicated path that explicitly registers those
    ///     banks before attaching SPI / I²C external devices.
    #[wasm_bindgen]
    pub fn new_from_config(
        system_yaml: &str,
        chip_yaml: &str,
        firmware: &[u8],
        blobs: JsValue,
    ) -> Result<WasmSimulator, JsValue> {
        Self::new_from_config_parts(std::rc::Rc::new(lab_tools::CtorInputs {
            system_yaml: system_yaml.to_string(),
            chip_yaml: chip_yaml.to_string(),
            firmware: firmware.to_vec(),
            blobs: parse_named_blobs(&blobs),
        }))
    }

    /// Construct a browser simulator with a host-owned persistent ngspice solver.
    #[wasm_bindgen]
    pub fn new_from_config_with_ngspice_callback(
        system_yaml: &str,
        chip_yaml: &str,
        firmware: &[u8],
        blobs: JsValue,
        callback: JsValue,
    ) -> Result<WasmSimulator, JsValue> {
        use wasm_bindgen::JsCast;
        let callback = callback
            .dyn_into::<js_sys::Function>()
            .map_err(|_| JsValue::from_str("ngspice callback must be a function"))?;
        let inputs = std::rc::Rc::new(lab_tools::CtorInputs {
            system_yaml: system_yaml.to_string(),
            chip_yaml: chip_yaml.to_string(),
            firmware: firmware.to_vec(),
            blobs: parse_named_blobs(&blobs),
        });
        let mut sim = Self::build_from_config(
            &inputs.system_yaml,
            &inputs.chip_yaml,
            &inputs.firmware,
            &inputs.blobs,
            Some(&callback),
        )?;
        sim.tools.get_mut().ctor = Some(inputs);
        sim.untracked("connected to an external ngspice solver");
        Ok(sim)
    }
}

/// PIC24 UART1 is implemented inside the CPU, so it cannot be attached as a
/// named `SystemBus` UART. Keep the browser constructor's console contract
/// explicit rather than asking the generic bus resolver to find it.
fn validate_pic24_console(console: &HostConsole) -> Result<(), String> {
    match console {
        HostConsole::Undeclared => Ok(()),
        HostConsole::Uart(name) if name.eq_ignore_ascii_case("uart1") => Ok(()),
        HostConsole::Uart(name) => Err(format!(
            "PIC24 browser support only models CPU-internal UART1, not bus UART '{name}'; declare `debug_uart: uart1`"
        )),
        HostConsole::UsbSerialJtag => Err(
            "PIC24 browser support does not model USB-Serial-JTAG; declare `debug_uart: uart1` for the CPU-internal UART1 console"
                .to_string(),
        ),
    }
}

impl WasmSimulator {
    /// [`Self::new_from_config`] from inputs already owned, kept on the
    /// simulator so it can be built again (snapshot restore, fault
    /// experiments). See `lab_tools.rs`.
    pub(crate) fn new_from_config_parts(
        inputs: std::rc::Rc<lab_tools::CtorInputs>,
    ) -> Result<WasmSimulator, JsValue> {
        let mut sim = Self::build_from_config(
            &inputs.system_yaml,
            &inputs.chip_yaml,
            &inputs.firmware,
            &inputs.blobs,
            None,
        )?;
        sim.tools.get_mut().ctor = Some(inputs);
        Ok(sim)
    }

    fn build_from_config(
        system_yaml: &str,
        chip_yaml: &str,
        firmware: &[u8],
        blob_map: &std::collections::HashMap<String, Vec<u8>>,
        ngspice_callback: Option<&js_sys::Function>,
    ) -> Result<WasmSimulator, JsValue> {
        // Same reason as `new()`: the fidelity log is thread-local and outlives
        // the machine, so scope it to this one.
        labwired_core::fidelity::reset();
        let manifest: SystemManifest = serde_yaml::from_str(system_yaml)
            .map_err(|e| JsValue::from_str(&format!("System YAML error: {}", e)))?;
        let chip: ChipDescriptor = serde_yaml::from_str(chip_yaml)
            .map_err(|e| JsValue::from_str(&format!("Chip YAML error: {}", e)))?;

        // The dispatch is `arch_policy`'s, not this crate's. It used to be a
        // local match that folded `Unknown` in with `Arm`, so a chip declaring
        // no architecture ran here as a Cortex-M while the CLI refused it.
        let family = machine_family(&chip)
            .map_err(|e| JsValue::from_str(&format!("Chip architecture error: {e:#}")))?;
        let mut sim = match family {
            MachineFamily::CortexA => return Err(JsValue::from_str(
                "Cortex-A7 requires the native qemu-arm backend; browser execution is unavailable",
            )),
            MachineFamily::CortexR => return Err(JsValue::from_str(
                "Cortex-R5F requires the native qemu-arm-system backend; browser execution is unavailable",
            )),
            MachineFamily::Arm7Tdmi => return Err(JsValue::from_str(
                "ARM7TDMI requires the native qemu-arm-system backend; browser execution is unavailable",
            )),
            MachineFamily::CortexM => {
                Self::new_from_config_arm(&chip, &manifest, firmware, blob_map)
            }
            MachineFamily::RiscV => {
                // A board opts into faithful ROM boot by supplying the merged
                // flash image (`bootloader@0x0 + partition-table@0x8000 +
                // app@0x10000`) as the `esp32c3_flash` blob — the same on-demand
                // named-blob idiom the ROM images already use. Its presence is
                // the trigger (no schema flag needed): with it, the browser boots
                // the real mask ROM from the reset vector exactly like the native
                // `--rom-boot` CLI; without it, the pre-existing fast-boot path
                // runs, treating `firmware` as a bare esp-hal ELF.
                if blob_map.contains_key("esp32c3_flash")
                    && blob_map.contains_key(ESP32C3_FLASH_FAST_START_BLOB)
                {
                    Self::new_from_config_riscv_flash_fastboot(&chip, &manifest, blob_map)
                } else if blob_map.contains_key("esp32c3_flash") {
                    Self::new_from_config_riscv_romboot(&chip, &manifest, blob_map)
                } else {
                    Self::new_from_config_riscv(&chip, &manifest, firmware, blob_map)
                }
            }
            MachineFamily::Xtensa if chip.is_esp8266() => {
                let (mut bus, cpu) = labwired_core::boot::esp8266_arduino::boot_elf(&chip, &manifest, firmware)
                    .map_err(|e| JsValue::from_str(&format!("ESP8266 ELF boot: {e:#}")))?;
                let console = ConsoleCapture::for_manifest(&manifest);
                let uart_sink = console.heard_sink();
                bus.attach_host_console(console.tapped(), uart_sink.clone())
                    .map_err(|e| JsValue::from_str(&e))?;
                let uart_rx_bufs = bus.attach_uart_rx_source();
                Self::attach_symbol_only_rtt(&mut bus, firmware);
                let cpu: Box<dyn Cpu> = Box::new(cpu);
                Ok(WasmSimulator {
                    machine: Some(Machine::new(cpu, bus)),
                    board_io: manifest.board_io.clone(),
                    uart_sink,
                    console,
                    uart_rx_bufs,
                    arch: MachineFamily::Xtensa,
                    esp32_ipi: None,
                    jit_browser_enabled: false,
                    jit_browser_cache: None,
                    cosim: None,
                    firmware_exit_code: None,
                    tools: Default::default(),
                })
            }
            MachineFamily::Xtensa if chip.is_esp32s3() => {
                // Same trigger as the C3: the merged flash image
                // (`bootloader@0x0 + partition-table@0x8000 + app@0x10000`)
                // arriving as a named blob means boot the real mask ROM from
                // the reset vector. Without it, `firmware` is a bare esp-hal
                // ELF and the pre-existing fast-boot path runs.
                //
                // The hosted compiler ships flash images and NO ELF, so before
                // this branch existed every hosted S3 run fell into fast_boot
                // with nothing to load: the mask ROM printed its banner, jumped
                // to the 2nd-stage bootloader, and the app never ran.
                if blob_map.contains_key("esp32s3_flash") {
                    Self::new_from_config_xtensa_esp32s3_flash(&chip, &manifest, blob_map)
                } else {
                    Self::new_from_config_xtensa_esp32s3(&chip, &manifest, firmware, blob_map)
                }
            }
            MachineFamily::Xtensa => Self::new_from_config_xtensa_esp32(&chip, &manifest, firmware),
            // Classic Arduino Nano / ATmega328P — same shape as `build_avr_node`.
            MachineFamily::Avr => Self::new_from_config_avr(&chip, &manifest, firmware),
            MachineFamily::Pic24 => Self::new_from_config_pic24(&chip, &manifest, firmware),
            MachineFamily::Pic18 => Err(JsValue::from_str(
                "PIC18 (M0) is not available in the browser build yet",
            )),
            MachineFamily::Pic16 => Err(JsValue::from_str(
                "PIC16 is not available in the browser build yet",
            )),
            MachineFamily::Aarch64 => Err(JsValue::from_str(
                "AArch64 is not available in the browser build yet",
            )),
            MachineFamily::Rx => Err(JsValue::from_str(
                "RX is not available in the browser build yet",
            )),
            MachineFamily::Mips => Err(JsValue::from_str(
                "MIPS is not available in the browser build yet",
            )),
            MachineFamily::Msp430 => Err(JsValue::from_str(
                "MSP430 is not available in the browser build yet",
            )),
        }?;
        // Every architecture's machine is built by now, so co-simulation binds
        // here once rather than in each constructor above.
        sim.attach_cosim_with_ngspice(&manifest, ngspice_callback)
            .map_err(|e| JsValue::from_str(&e))?;
        Ok(sim)
    }
}

#[wasm_bindgen]
impl WasmSimulator {
    fn new_from_config_arm(
        chip: &ChipDescriptor,
        manifest: &SystemManifest,
        firmware: &[u8],
        blob_map: &std::collections::HashMap<String, Vec<u8>>,
    ) -> Result<WasmSimulator, JsValue> {
        // A named blob fills the chip's `image_env` region of that name. The
        // RP2040 mask ROM is also compiled into the core crate, so a browser
        // that does not pass a `bootrom` blob still maps it at 0 (pico-sdk
        // `rom_func_lookup` would otherwise read stage-2 through the flash
        // alias). A supplied blob still wins over that default.
        let mut bus = SystemBus::from_config_with_region_images(chip, manifest, &[], blob_map)
            .map_err(|e| JsValue::from_str(&format!("Bus config error: {:#}", e)))?;

        let console = ConsoleCapture::for_manifest(manifest);
        let uart_sink = console.heard_sink();
        bus.attach_host_console(console.tapped(), uart_sink.clone())
            .map_err(|e| JsValue::from_str(&e))?;
        // SEGGER RTT: attach only when the firmware actually links the vendor
        // library (`_SEGGER_RTT` symbol). A lab without RTT pays nothing, and
        // the model is never dead-stripped from the shipped wasm.
        // Symbol-only discovery: unlike `labwired test`, there is no RAM
        // magic-scan fallback here — a stripped ELF gets no RTT model (and no
        // per-frame scan cost on every other ARM lab).
        if let Some(control_block) = labwired_loader::resolve_symbol_in_elf(firmware, "_SEGGER_RTT")
        {
            bus.attach_segger_rtt(Some(control_block));
            bus.attach_rtt_sink(Some(Arc::new(Mutex::new(Vec::new()))), false);
        }
        let uart_rx_bufs = bus.attach_uart_rx_source();

        let (cpu, _nvic) = configure_cortex_m(&mut bus);
        let boxed: Box<dyn Cpu> = Box::new(cpu);
        let mut machine = Machine::new(boxed, bus);

        let program_image = load_elf_bytes(firmware)
            .map_err(|e| JsValue::from_str(&format!("Loader Error: {}", e)))?;
        machine
            .load_firmware(&program_image)
            .map_err(|e| JsValue::from_str(&format!("Simulation Error: {}", e)))?;

        let board_io = manifest.board_io.clone();

        Ok(WasmSimulator {
            machine: Some(machine),
            board_io,
            uart_sink,
            console,
            uart_rx_bufs,
            arch: MachineFamily::CortexM,
            esp32_ipi: None,
            firmware_exit_code: None,
            jit_browser_enabled: false,
            jit_browser_cache: None,
            cosim: None,
            tools: Default::default(),
        })
    }

    /// AVR8 (ATmega328P / classic Arduino Nano) constructor for the browser.
    /// Mirrors `labwired_core::system::node::build_avr_node`: parse ELF into
    /// the Avr program image, attach the host console, box the CPU.
    fn new_from_config_avr(
        chip: &ChipDescriptor,
        manifest: &SystemManifest,
        firmware: &[u8],
    ) -> Result<WasmSimulator, JsValue> {
        let mut bus = SystemBus::from_config(chip, manifest)
            .map_err(|e| JsValue::from_str(&format!("Bus config error: {:#}", e)))?;

        let console = ConsoleCapture::for_manifest(manifest);
        let uart_sink = console.heard_sink();
        bus.attach_host_console(console.tapped(), uart_sink.clone())
            .map_err(|e| JsValue::from_str(&e))?;
        let uart_rx_bufs = bus.attach_uart_rx_source();

        let program_image = load_elf_bytes(firmware)
            .map_err(|e| JsValue::from_str(&format!("Loader Error: {}", e)))?;
        let mut cpu = labwired_core::cpu::Avr::for_chip_name(&chip.name);
        cpu.load_program_image(&program_image);
        // USART0 is modelled on the CPU, not as a bus UART, so the host
        // console above reaches nothing on this part: the Serial pane only
        // hears the Nano if the CPU writes UDR0 bytes into the same sink
        // (the CLI does the same with its capture buffer).
        cpu.set_serial_sink(uart_sink.clone());
        // SPI kits stay on the bus parking controller (SPDR clocks via
        // SystemBus::clock_parking_spi) so inspect can see the panel.
        // I²C slaves still move onto the CPU TWI model.
        cpu.take_bus_i2c_slaves(&mut bus);
        let boxed: Box<dyn Cpu> = Box::new(cpu);
        let machine = Machine::new(boxed, bus);

        let board_io = manifest.board_io.clone();

        Ok(WasmSimulator {
            machine: Some(machine),
            board_io,
            uart_sink,
            console,
            uart_rx_bufs,
            arch: MachineFamily::Avr,
            esp32_ipi: None,
            firmware_exit_code: None,
            jit_browser_enabled: false,
            jit_browser_cache: None,
            cosim: None,
            tools: Default::default(),
        })
    }

    /// PIC24 M0 (ELF boot, CPU UART1 TX, and the declared GPIO pad models).
    ///
    /// Like the core's PIC24 builder, the UART is part of the CPU rather than
    /// a bus UART, so it writes directly to the same sink the Serial pane
    /// drains. M0 browser support deliberately rejects external devices: the
    /// PIC24 I2C1/SPI1 controllers are CPU-internal and need the later M3
    /// attachment path, while the current browser constructor only promises
    /// firmware boot, UART1, and GPIO.
    fn new_from_config_pic24(
        chip: &ChipDescriptor,
        manifest: &SystemManifest,
        firmware: &[u8],
    ) -> Result<WasmSimulator, JsValue> {
        if !manifest.external_devices.is_empty() {
            return Err(JsValue::from_str(
                "PIC24 browser support currently accepts no external devices (M0: CPU UART1 and GPIO only)",
            ));
        }

        let bus = SystemBus::from_config(chip, manifest)
            .map_err(|e| JsValue::from_str(&format!("Bus config error: {e:#}")))?;

        let console = ConsoleCapture::for_manifest(manifest);
        validate_pic24_console(console.tapped()).map_err(|e| JsValue::from_str(&e))?;
        let uart_sink = console.heard_sink();
        // PIC24 UART1 is CPU-internal and writes directly to this sink below.
        // There is no bus UART or USB-Serial-JTAG console to attach here.
        let uart_rx_bufs = bus.attach_uart_rx_source();

        let program_image = load_elf_bytes(firmware)
            .map_err(|e| JsValue::from_str(&format!("Loader Error: {e}")))?;
        if program_image.arch != CoreArch::Pic24 {
            return Err(JsValue::from_str(&format!(
                "firmware architecture {:?} is incompatible with PIC24 chip '{}'",
                program_image.arch, chip.name
            )));
        }

        let mut cpu = labwired_core::cpu::Pic24::new();
        cpu.set_port_masks(labwired_core::system::builder::pic24_port_masks(chip));
        cpu.load_program_image(&program_image);
        cpu.set_serial_sink(uart_sink.clone());

        let boxed: Box<dyn Cpu> = Box::new(cpu);
        let machine = Machine::new(boxed, bus);

        Ok(WasmSimulator {
            machine: Some(machine),
            board_io: manifest.board_io.clone(),
            uart_sink,
            console,
            uart_rx_bufs,
            arch: MachineFamily::Pic24,
            esp32_ipi: None,
            firmware_exit_code: None,
            jit_browser_enabled: false,
            jit_browser_cache: None,
            cosim: None,
            tools: Default::default(),
        })
    }

    /// ONE home for the console decision on the two ESP32-C3 merged-flash paths
    /// (rom-boot and flash fast-start) — the paths a hosted Arduino/ESP-IDF
    /// build actually takes.
    ///
    /// These are the only paths where a real mask ROM runs, and the C3 BROM
    /// prints its banner to UART0 AND USB-Serial-JTAG. Wiring both into one
    /// buffer would render every ROM character twice, so exactly one console is
    /// shown — which is also what a real board gives you, since the socket is
    /// soldered to one of them. The other console is recorded but not shown, so
    /// [`WasmSimulator::console_mismatch`] can explain a pane that stays empty
    /// because the firmware printed to the console this board has no cable on.
    ///
    /// Returns the capture (its `heard_sink` is the Serial pane) plus the sink
    /// to hand `RomBootOpts::usb_serial_sink` — the USB-Serial-JTAG model is
    /// added by the shared core builder AFTER the bus is handed over, so it is
    /// the one console that cannot be attached through the bus here.
    fn attach_c3_flash_console(
        bus: &mut SystemBus,
        manifest: &SystemManifest,
    ) -> Result<C3FlashConsole, JsValue> {
        let console = ConsoleCapture::for_manifest(manifest);
        if console.tapped().is_usb_serial_jtag() {
            // `deploy.usb: native` board (ESP32-C3 SuperMini): the USB-C socket
            // IS the C3's USB-Serial-JTAG. UART0 exists and the ROM still writes
            // to it, but on this board it comes out on GPIO20/21 header pins with
            // nothing attached — record it as the console nobody can hear.
            bus.attach_uart_tx_sink(console.unheard_sink(), false);
            let usb = console.heard_sink();
            Ok((console, usb))
        } else {
            // Bridge-chip board, or an undeclared manifest (historical default:
            // UART0, where every Arduino/IDF lab shipped so far prints).
            bus.attach_host_console(console.tapped(), console.heard_sink())
                .map_err(|e| JsValue::from_str(&e))?;
            let usb = console.unheard_sink();
            Ok((console, usb))
        }
    }

    /// RISC-V (esp32c3) bus setup. Mirrors `new_from_config_arm` but builds a
    /// RISC-V core via `configure_riscv` and seeds the stack pointer at the top
    /// of DRAM — fast-boot skips the ROM/2nd-stage bootloader that would
    /// normally set SP, so the app's first prologue store would otherwise fault.
    ///
    /// The ESP32-C3 boot ROM is injected on demand via `blobs` under
    /// `esp32c3_irom`/`esp32c3_drom` — the RISC-V analogue of the S3 path's
    /// `Esp32s3Opts.rom_images`. The chip YAML declares zero-filled `rom` /
    /// `rom_data` regions (IROM 0x4000_0000, DROM 0x3FF0_0000) that native
    /// builds fill from env pins or the vendored images; on wasm the vendored
    /// images are excluded from the bundle, so the browser fetches the two ROM
    /// bins and passes them here. With the ROM present, esp-hal's ROM function
    /// calls during init resolve for real (zero thunks) instead of dispatching
    /// through zeros.
    fn new_from_config_riscv(
        chip: &ChipDescriptor,
        manifest: &SystemManifest,
        firmware: &[u8],
        blobs: &std::collections::HashMap<String, Vec<u8>>,
    ) -> Result<WasmSimulator, JsValue> {
        // Symbol only, from the ELF bytes, before the image is built.
        // `new_from_config_riscv_program_image` has no ELF and must stay
        // fail-closed, including when a test calls it directly. There is no
        // bus until that call returns, so the model is attached on the
        // machine it builds — still `Some` only, never a RAM scan.
        let control_block = labwired_loader::resolve_symbol_in_elf(firmware, "_SEGGER_RTT");
        let program_image = load_elf_bytes(firmware)
            .map_err(|e| JsValue::from_str(&format!("Loader Error: {}", e)))?;
        let mut sim =
            Self::new_from_config_riscv_program_image(chip, manifest, &program_image, blobs)?;
        // C6: ROM `.data` re-seed, the bootloader's factory map and the app
        // stack top — the post-load half `labwired test` and the native
        // builder run. It needs the ELF's section table, so it lives here and
        // not in the program-image body. No-op on every other chip.
        if let Some(machine) = sim.machine.as_mut() {
            if let Some(sp_top) = labwired_core::boot::esp32c6_rom::finish_elf_fast_boot(
                &mut machine.bus,
                chip,
                firmware,
            ) {
                machine.cpu.set_sp(sp_top & !0xF);
            }
        }
        if let Some(addr) = control_block {
            if let Some(machine) = sim.machine.as_mut() {
                machine.bus.attach_segger_rtt(Some(addr));
                machine
                    .bus
                    .attach_rtt_sink(Some(Arc::new(Mutex::new(Vec::new()))), false);
            }
        }
        Ok(sim)
    }

    /// Wasm RTT is symbol-only. A stripped ELF gets no model and pays no scan.
    fn attach_symbol_only_rtt(bus: &mut SystemBus, firmware: &[u8]) {
        if let Some(control_block) = labwired_loader::resolve_symbol_in_elf(firmware, "_SEGGER_RTT")
        {
            bus.attach_segger_rtt(Some(control_block));
            bus.attach_rtt_sink(Some(Arc::new(Mutex::new(Vec::new()))), false);
        }
    }

    /// Attach every real WiFi MAC to a per-lab virtual-WiFi medium built from the
    /// manifest's `wifi_ap`. Delegates to the shared, CPU-generic core helper so
    /// the browser ctors and the CLI `test`/`run` paths attach identically — the
    /// universal-WiFi-adapter plumbing lives in exactly one place.
    fn attach_wifi_ap(machine: &mut Machine<Box<dyn Cpu>>, manifest: &SystemManifest) {
        labwired_core::system::wifi::attach_configured_wifi_ap(&mut machine.bus, manifest);
    }

    fn new_from_config_riscv_flash_fastboot(
        chip: &ChipDescriptor,
        manifest: &SystemManifest,
        blobs: &std::collections::HashMap<String, Vec<u8>>,
    ) -> Result<WasmSimulator, JsValue> {
        use labwired_core::boot::esp32c3_rom::{
            build_rom_boot_machine, c3_rom_data_init_writes, inject_rom_regions, RomBootOpts,
        };
        use labwired_core::boot::esp32s3_rom::RomImages;

        let mut bus = SystemBus::from_config(chip, manifest)
            .map_err(|e| JsValue::from_str(&format!("Bus config error: {:#}", e)))?;

        let (Some(irom), Some(drom)) = (blobs.get("esp32c3_irom"), blobs.get("esp32c3_drom"))
        else {
            return Err(JsValue::from_str(
                "C3 flash fast-start needs ESP32-C3 ROM blobs: pass esp32c3_irom + esp32c3_drom",
            ));
        };
        let images = RomImages {
            irom: irom.clone(),
            drom: drom.clone(),
        };
        if !inject_rom_regions(&mut bus, &images) {
            return Err(JsValue::from_str(
                "C3 flash fast-start: chip YAML declares no IROM region at 0x40000000",
            ));
        }
        // The bootloader calls ROM helpers through DRAM tables initialized by
        // the mask ROM reset code. Because this path skips that reset code, copy
        // those ROM `.data` records before entering the second-stage bootloader.
        for (dst, bytes) in c3_rom_data_init_writes(irom) {
            for (i, b) in bytes.iter().enumerate() {
                let _ = bus.write_u8(dst as u64 + i as u64, *b);
            }
        }

        let flash = blobs
            .get("esp32c3_flash")
            .ok_or_else(|| JsValue::from_str("fast-start needs esp32c3_flash"))?;
        let bootloader_image = esp32c3_bootloader_program_image_from_merged_flash(flash)
            .map_err(|e| JsValue::from_str(&format!("ESP32-C3 flash fast-start: {e}")))?;

        let (console, usb_serial_sink) = Self::attach_c3_flash_console(&mut bus, manifest)?;
        let uart_sink = console.heard_sink();
        let uart_rx_bufs = bus.attach_uart_rx_source();

        let mut machine = build_rom_boot_machine(
            bus,
            flash.clone(),
            RomBootOpts {
                // A new die per bridge. Two MCUs on one canvas are two dies, and
                // the browser builds one bridge each, so leaving this unpinned is
                // what gives them distinct WiFi station MACs and BLE addresses.
                pinned_efuse_mac: None,
                usb_serial_sink: Some(usb_serial_sink),
            },
            |c| Box::new(c) as Box<dyn Cpu>,
        );
        load_program_segments_without_reset(&mut machine, &bootloader_image)
            .map_err(|e| JsValue::from_str(&format!("C3 flash fast-start load: {e}")))?;

        // This path skips ROM reset: reproduce the ESP32-C3 rev3 ROM's SP
        // initialization at 0x4000_1edc. The chip descriptor's full RAM top
        // includes ROM-reserved memory and can lie outside ESP-IDF's valid
        // stack range. IDF reserves the area above app DRAM for ROM data/stack;
        // arbitrary custom ROM or bootloader layouts are not qualified here.
        machine.cpu.set_sp(0x3fcd_e710);
        machine.cpu.set_pc(bootloader_image.entry_point as u32);

        // Attach the per-lab virtual-WiFi AP if the diagram declares one. This is
        // the fix for the fast-start path silently lacking WiFi (the browser's
        // default C3 path) while rom-boot had it.
        Self::attach_wifi_ap(&mut machine, manifest);

        let board_io = manifest.board_io.clone();

        Ok(WasmSimulator {
            machine: Some(machine),
            board_io,
            uart_sink,
            console,
            uart_rx_bufs,
            arch: MachineFamily::RiscV,
            esp32_ipi: None,
            firmware_exit_code: None,
            jit_browser_enabled: false,
            jit_browser_cache: None,
            cosim: None,
            tools: Default::default(),
        })
    }

    fn new_from_config_riscv_program_image(
        chip: &ChipDescriptor,
        manifest: &SystemManifest,
        program_image: &ProgramImage,
        blobs: &std::collections::HashMap<String, Vec<u8>>,
    ) -> Result<WasmSimulator, JsValue> {
        // A blob named after an `image_env` region fills it. The ESP32-C6
        // mask ROM is `rom`: it is not compiled into the bundle, and stock
        // Arduino-ESP32 3.x calls it from its first instructions (ROM
        // `rtc_get_reset_reason` at step 21), so a zero window wedges there.
        let mut bus = SystemBus::from_config_with_region_images(chip, manifest, &[], blobs)
            .map_err(|e| JsValue::from_str(&format!("Bus config error: {:#}", e)))?;

        // Inject the on-demand ESP32-C3 boot ROM blobs into the chip's still
        // zero-filled `rom`/`rom_data` regions, matching how the native
        // `--rom-boot` path (`build_c3_rom_boot_machine`) provisions them.
        // Absent blobs (non-C3 RISC-V chips, or the browser not supplying them)
        // leave the regions zero, preserving the pre-existing fast-boot path.
        let faithful_c3_rom = {
            use labwired_core::boot::esp32c3_rom::{c3_rom_data_init_writes, DROM_BASE, IROM_BASE};
            let mut injected_irom: Option<Vec<u8>> = None;
            for mem in bus.extra_mem.iter_mut() {
                let src = if mem.base_addr == IROM_BASE as u64 {
                    blobs.get("esp32c3_irom")
                } else if mem.base_addr == DROM_BASE as u64 {
                    blobs.get("esp32c3_drom")
                } else {
                    None
                };
                if let Some(src) = src {
                    let n = src.len().min(mem.data.len());
                    mem.data[..n].copy_from_slice(&src[..n]);
                    if mem.base_addr == IROM_BASE as u64 {
                        injected_irom = Some(src.clone());
                    }
                }
            }
            // Fast-boot skips the ROM reset's own `.data` copy, so replicate it:
            // land the ROM's DRAM globals (ROM function tables esp-hal calls
            // dispatch through) exactly as silicon does — otherwise those calls
            // jump through a null/garbage pointer. Mirrors the S3 path's
            // `s3_rom_data_init_writes` in `configure_xtensa_esp32s3`.
            if let Some(irom) = injected_irom {
                for (dst, bytes) in c3_rom_data_init_writes(&irom) {
                    for (i, b) in bytes.iter().enumerate() {
                        let _ = bus.write_u8(dst as u64 + i as u64, *b);
                    }
                }
                // The ROM's `g_uart_print`, set by its print init and not
                // by the copy above: esp-println's `uart` path prints
                // through ROM `uart_tx_one_char`, which drops every byte
                // while it is zero.
                labwired_core::boot::esp32c3_rom::seed_rom_console(&mut bus);
                // With the real ROM present, esp-hal's clock bring-up runs the
                // genuine `rom_i2c_*Reg` helpers, which drive the analog I²C
                // master / ANA_CONFIG block (0x6000_E000) for the PLL. That
                // block is not in the chip YAML (it's the same custom model the
                // native `--rom-boot` builder wires), so add it here on the
                // faithful path — otherwise the first ROM PLL transaction faults
                // on an unmapped access. Its FSM-status model lets the ROM's
                // transaction busy-poll complete.
                bus.add_peripheral(
                    "rtc_i2c_ana",
                    0x6000_E000,
                    0x400,
                    None,
                    Box::new(labwired_core::peripherals::esp32c3::ana_i2c::Esp32c3AnaI2c::new()),
                );
                bus.refresh_peripheral_index();
                // A peripheral added AFTER bus assembly changes the input to
                // `derive_walk_deletable`, which the boot path already ran. It
                // is correct today only because this model happens to be inert
                // — the walk-deletion flag would silently disagree with the
                // live peripheral set the moment it stopped being. Re-derive
                // rather than rely on that. (Cheap: one pass over the roster,
                // once per simulator construction.)
                bus.recompute_walk_deletable();
                // Interrupts route through the matrix, as on the native
                // fast boot (`install_fast_boot_rom`).
                bus.irq_fabric.esp32c3.routing = true;
                bus.refresh_peripheral_index();
                true
            } else {
                false
            }
        };

        // C6 Arduino Preferences/NVS: MSPI SPI_MEM + partition table @ 0x8000.
        // No-op on non-C6 chips. See `boot::esp32c6_rom`.
        labwired_core::boot::esp32c6_rom::maybe_install_arduino_flash(&mut bus, chip);

        let console = ConsoleCapture::for_manifest(manifest);
        let uart_sink = console.heard_sink();
        // On the faithful C3 ROM path, esp-println's `jtag-serial` feature (used
        // by esp-hal apps) prints through USB_SERIAL_JTAG (0x6004_3000), not
        // UART0. The chip YAML only has a declarative register stub there, which
        // never drains bytes, so install the real behavioral model (same IP as
        // the S3, reused unchanged). A narrower, later-registered window
        // overrides the declarative stub.
        if faithful_c3_rom {
            use labwired_core::peripherals::esp32s3::usb_serial_jtag::UsbSerialJtag;
            // `new_esp32c3()`, not `new()`: the latter leaves irq_source None, so
            // the CDC interrupt never reaches the matrix and a CDC-on-boot build
            // prints nothing. The sink is NOT attached here any more — the
            // console-selection path below routes it via
            // `attach_usb_serial_jtag_sink` so the tap follows the board's real
            // USB socket instead of being hard-wired at construction.
            bus.add_peripheral(
                "usb_serial_jtag",
                0x6004_3000,
                0x100,
                None,
                Box::new(UsbSerialJtag::new_esp32c3()),
            );
            bus.refresh_peripheral_index();
            // Same reason as the `rtc_i2c_ana` addition above: re-derive
            // walk-deletion over the peripheral set that actually exists, not
            // the one the boot path saw.
            bus.recompute_walk_deletable();
        }
        // No mask ROM executes on this bare-ELF path, so nothing writes the same
        // bytes to both consoles: an undeclared manifest can keep capturing both
        // into one pane, exactly as before. A manifest that DOES declare the
        // board's console is authoritative and selects it — same rule, same
        // parser, as the merged-flash paths.
        match console.tapped() {
            HostConsole::Undeclared => {
                if faithful_c3_rom {
                    bus.attach_usb_serial_jtag_sink(uart_sink.clone());
                }
                bus.attach_uart_tx_sink(uart_sink.clone(), false);
            }
            tapped => {
                // Record the console with no connector FIRST, then tap the one
                // the Serial pane shows. Every console model holds ONE sink slot
                // (`set_sink` is an assignment), so the LAST writer wins: taking
                // the unheard sink last re-points the shown console at a buffer
                // nothing renders and the pane stays empty forever. Same order
                // as `attach_c3_flash_console`, which is why that path was never
                // affected.
                if tapped.is_usb_serial_jtag() {
                    // `deploy.usb: native` board: UART0 exists and the firmware
                    // may still print to it, but its pins reach no connector.
                    // The generic walk also hits USB-Serial-JTAG here; the
                    // `attach_host_console` below overwrites that with the sink
                    // the pane reads.
                    bus.attach_uart_tx_sink(console.unheard_sink(), false);
                } else if faithful_c3_rom {
                    bus.attach_usb_serial_jtag_sink(console.unheard_sink());
                }
                bus.attach_host_console(tapped, uart_sink.clone())
                    .map_err(|e| JsValue::from_str(&e))?;
            }
        }
        let uart_rx_bufs = bus.attach_uart_rx_source();

        let mut cpu = labwired_core::system::riscv::configure_riscv(&mut bus);
        if faithful_c3_rom {
            labwired_core::boot::esp32c3_rom::prepare_fast_boot_cpu(&mut cpu);
        }
        let boxed: Box<dyn Cpu> = Box::new(cpu);
        let mut machine = Machine::new(boxed, bus);

        machine
            .load_firmware(program_image)
            .map_err(|e| JsValue::from_str(&format!("Simulation Error: {}", e)))?;

        let sp_top = (chip.ram.base + chip.ram.size) as u32;
        machine.cpu.set_sp(sp_top & !0xF);
        machine.cpu.set_pc(program_image.entry_point as u32);

        let board_io = manifest.board_io.clone();

        Ok(WasmSimulator {
            machine: Some(machine),
            board_io,
            uart_sink,
            console,
            uart_rx_bufs,
            arch: MachineFamily::RiscV,
            esp32_ipi: None,
            firmware_exit_code: None,
            jit_browser_enabled: false,
            jit_browser_cache: None,
            cosim: None,
            tools: Default::default(),
        })
    }

    /// RISC-V (ESP32-C3) FAITHFUL ROM-boot path — the browser analogue of the
    /// native CLI `--rom-boot`. Unlike fast-boot (which jumps straight to an ELF
    /// app entry), this resets to the BROM vector `0x4000_0000` and runs the
    /// genuine mask ROM → 2nd-stage bootloader → `app_main()`, loading from a
    /// merged flash image. Arduino/ESP-IDF images are flash images that run from
    /// flash via cache/XIP, so they REQUIRE this sequence.
    ///
    /// Blobs (all fetched on demand, none baked into the wasm bundle):
    ///   * `esp32c3_irom` / `esp32c3_drom` — the boot ROM images, injected into
    ///     the chip's zero-filled `rom`/`rom_data` regions.
    ///   * `esp32c3_flash` — the merged flash image; this is the actual program.
    ///
    /// All peripheral wiring + reset-vector boot is the shared core builder
    /// [`labwired_core::boot::esp32c3_rom::build_rom_boot_machine`], byte-for-byte
    /// the same machine the native CLI assembles. Zero thunks.
    fn new_from_config_riscv_romboot(
        chip: &ChipDescriptor,
        manifest: &SystemManifest,
        blobs: &std::collections::HashMap<String, Vec<u8>>,
    ) -> Result<WasmSimulator, JsValue> {
        use labwired_core::boot::esp32c3_rom::{
            build_rom_boot_machine, inject_rom_regions, RomBootOpts,
        };
        use labwired_core::boot::esp32s3_rom::RomImages;

        let mut bus = SystemBus::from_config(chip, manifest)
            .map_err(|e| JsValue::from_str(&format!("Bus config error: {:#}", e)))?;

        // Provision the boot ROM into the chip's zero-filled rom/rom_data
        // regions (the native path fills them from env pins / vendored images;
        // on wasm the browser fetches and passes the two bins). ROM-boot cannot
        // proceed without the real ROM — the reset vector executes it directly.
        let (Some(irom), Some(drom)) = (blobs.get("esp32c3_irom"), blobs.get("esp32c3_drom"))
        else {
            return Err(JsValue::from_str(
                "rom-boot needs the ESP32-C3 boot ROM: pass esp32c3_irom + esp32c3_drom blobs",
            ));
        };
        let images = RomImages {
            irom: irom.clone(),
            drom: drom.clone(),
        };
        if !inject_rom_regions(&mut bus, &images) {
            return Err(JsValue::from_str(
                "rom-boot: chip YAML declares no IROM region at 0x40000000 to load the boot ROM",
            ));
        }

        let flash_bytes = blobs
            .get("esp32c3_flash")
            .expect("esp32c3_flash presence checked by caller")
            .clone();

        let (console, usb_serial_sink) = Self::attach_c3_flash_console(&mut bus, manifest)?;
        let uart_sink = console.heard_sink();
        let uart_rx_bufs = bus.attach_uart_rx_source();

        let mut machine = build_rom_boot_machine(
            bus,
            flash_bytes,
            RomBootOpts {
                // A new die per bridge — see the fast-start path above.
                pinned_efuse_mac: None,
                usb_serial_sink: Some(usb_serial_sink),
            },
            // WasmSimulator holds Machine<Box<dyn Cpu>>; box the concrete RiscV.
            |c| Box::new(c) as Box<dyn Cpu>,
        );

        // Attach the per-lab virtual-WiFi AP if the diagram declares one (shared
        // with the flash-fast-start path — ONE source of truth).
        Self::attach_wifi_ap(&mut machine, manifest);

        let board_io = manifest.board_io.clone();

        Ok(WasmSimulator {
            machine: Some(machine),
            board_io,
            uart_sink,
            console,
            uart_rx_bufs,
            arch: MachineFamily::RiscV,
            esp32_ipi: None,
            firmware_exit_code: None,
            jit_browser_enabled: false,
            jit_browser_cache: None,
            cosim: None,
            tools: Default::default(),
        })
    }

    /// ESP32-classic (Xtensa LX6) bus setup. `configure_xtensa_esp32` adds
    /// IRAM / DRAM / flash XIP / ROM / UART0; external device attach
    /// (SSD1680 e-paper etc) is handled by the core helper since this code
    /// path doesn't go through `SystemBus::from_config`.
    fn new_from_config_xtensa_esp32(
        chip: &ChipDescriptor,
        manifest: &SystemManifest,
        firmware: &[u8],
    ) -> Result<WasmSimulator, JsValue> {
        // Drop any leftover process/thread-local aids state from a prior
        // WasmSimulator in this worker (re-run / lab switch). See
        // `rom_thunks::reset_esp32_session_state`.
        labwired_core::peripherals::esp_xtensa_common::rom_thunks::reset_esp32_session_state();

        let mut bus = SystemBus::new();
        // Match from_config before registering peripherals or external motors:
        // the manifest operating clock overrides the chip's declared clock.
        bus.cpu_hz = manifest.cpu_hz.unwrap_or(chip.cpu_hz);
        let cpu = configure_xtensa_esp32(&mut bus);
        // Programmatic peripherals still need the resolved descriptor's GPIO
        // supply and input thresholds before co-simulation binds voltage routes.
        bus.attach_chip_io_levels(chip);
        bus.attach_chip_analog_pins(chip);

        // A classic ESP32 has NO USB peripheral: its devkit's CP210x sits on
        // UART0 and IS the USB device the host enumerates. So `debug_uart:
        // usb_serial_jtag` here is a board-mapping error, and `attach_host_console`
        // says so instead of quietly showing UART0 under a USB label.
        let console = ConsoleCapture::for_manifest(manifest);
        let uart_sink = console.heard_sink();
        bus.attach_host_console(console.tapped(), uart_sink.clone())
            .map_err(|e| JsValue::from_str(&e))?;
        let uart_rx_bufs = bus.attach_uart_rx_source();

        labwired_core::system::xtensa::attach_esp32_external_devices(&mut bus, manifest)
            .map_err(|e| JsValue::from_str(&format!("ESP32 external_devices: {:#}", e)))?;
        bus.refresh_peripheral_index();
        Self::attach_symbol_only_rtt(&mut bus, firmware);

        let boxed: Box<dyn Cpu> = Box::new(cpu);
        // Real dual-core: attach a second LX6 as APP_CPU (PRID 0xABAB → core 1,
        // starts halted until PRO_CPU releases it via ets_set_appcpu_boot_addr).
        // This replaces the old single-core handshake-forging stub: loopTask
        // (pinned to CONFIG_ARDUINO_RUNNING_CORE=1) now runs on a genuine
        // second core, and the cross-core yield IPI is delivered by the core's
        // DPORT through Machine::step — see crates/core/tests/e2e_labwired_ereader.rs.
        let app_cpu: Box<dyn Cpu> = Box::new(labwired_core::cpu::XtensaLx7::new_app_cpu());
        let mut machine = Machine::new(boxed, bus).with_secondary_cpu(app_cpu);

        let program_image = load_elf_bytes(firmware)
            .map_err(|e| JsValue::from_str(&format!("Loader Error: {}", e)))?;
        machine
            .load_firmware(&program_image)
            .map_err(|e| JsValue::from_str(&format!("Simulation Error: {}", e)))?;
        // XtensaLx7::reset() defaults PC to 0x40000400 (BROM reset vector).
        // We skip BROM emulation and jump straight to the ELF's app entry,
        // matching where a 2nd-stage bootloader would land.
        machine.cpu.set_pc(program_image.entry_point as u32);
        // BROM seeds SP near top of DRAM before call_start_cpu0; we skip BROM,
        // so seed both cores' stacks (APP_CPU in a separate DRAM region below
        // PRO_CPU's), matching the native dual-core bring-up.
        machine.cpu.set_sp(0x3FFE_0000);
        if let Some(cpu1) = machine.cpu_secondary.as_mut() {
            cpu1.set_sp(0x3FFD_8000);
        }

        let board_io = manifest.board_io.clone();

        Ok(WasmSimulator {
            machine: Some(machine),
            board_io,
            uart_sink,
            console,
            uart_rx_bufs,
            arch: MachineFamily::Xtensa,
            esp32_ipi: None,
            firmware_exit_code: None,
            jit_browser_enabled: false,
            jit_browser_cache: None,
            cosim: None,
            tools: Default::default(),
        })
    }

    /// ESP32-S3 (Xtensa LX7) bus setup — the FAITHFUL fast-boot path.
    ///
    /// `configure_xtensa_esp32s3` installs IRAM/DRAM/RTC/flash-XIP plus the
    /// real boot ROM (zero thunks; the ROM `.data` init lands
    /// `rom_cache_internal_table_ptr` so esp-hal's ROM cache calls run for
    /// real). The ROM is NOT baked into the wasm bundle — it is fetched on
    /// demand and passed in `blobs` under `esp32s3_irom`/`esp32s3_drom`, then
    /// injected via `Esp32s3Opts.rom_images`. `fast_boot` then loads the app
    /// ELF's segments (identity XIP) and synthesises post-bootloader CPU state.
    /// Serial output on the S3 esp-hal apps goes through USB_SERIAL_JTAG, so we
    /// route that peripheral's sink into the `uart_sink` the widget reads.
    /// Faithful ESP32-S3 boot from a merged flash image, with **no ELF**.
    ///
    /// The Xtensa counterpart of `new_from_config_riscv_flash_fastboot`, and
    /// the path every hosted S3 run needs: the hosted compiler produces flash
    /// images (bootloader + partition table + app) and no ELF, so a
    /// constructor that can only `fast_boot(elf)` has nothing to boot. What
    /// that produced looked exactly like a hang — the mask ROM printed its
    /// banner, jumped to the 2nd-stage bootloader, and stopped.
    ///
    /// The assembly is the native `--rom-boot` sequence, already proven on this
    /// chip: `real_reset_boot` selects the MMU XIP model (both cache windows
    /// alias one physical flash backing and translate through the table the
    /// bootloader programs — identity XIP reads the wrong page and returns
    /// zeros), the flash image is passed as bytes rather than through
    /// `LABWIRED_ESP32S3_FLASH` (there is no env on wasm), and the CPU is left
    /// at the BROM reset vector so the chip's own ROM loads the app and jumps
    /// to it. No `fast_boot`, no synthesised post-bootloader state, no thunks.
    fn new_from_config_xtensa_esp32s3_flash(
        chip: &ChipDescriptor,
        manifest: &SystemManifest,
        blobs: &std::collections::HashMap<String, Vec<u8>>,
    ) -> Result<WasmSimulator, JsValue> {
        use labwired_core::boot::esp32s3_rom::RomImages;
        use labwired_core::system::xtensa::{
            configure_xtensa_esp32s3, Esp32s3BootMode, Esp32s3Opts,
        };

        let flash = blobs.get("esp32s3_flash").ok_or_else(|| {
            JsValue::from_str("ESP32-S3 flash boot needs the merged flash image blob esp32s3_flash")
        })?;

        // The real ROM is not optional here. Fast-boot may fall back to the
        // thunk harness because it jumps straight into the app; this path IS
        // the ROM, so a missing blob has to say so rather than boot nothing.
        let (Some(irom), Some(drom)) = (blobs.get("esp32s3_irom"), blobs.get("esp32s3_drom"))
        else {
            return Err(JsValue::from_str(
                "ESP32-S3 flash boot needs the boot ROM blobs: pass esp32s3_irom + esp32s3_drom",
            ));
        };

        let mut bus = SystemBus::new();
        let opts = Esp32s3Opts {
            real_reset_boot: true,
            rom_images: Some(RomImages {
                irom: irom.clone(),
                drom: drom.clone(),
            }),
            flash_image: Some(flash.clone()),
            // Size the backing from the CHIP descriptor, exactly like the
            // native `--rom-boot` CLI (`commands/run.rs`) — never from the
            // image's own byte count. The part's capacity is a property of the
            // module, not of how much of it this build happens to fill, and the
            // model publishes it as the JEDEC capacity byte
            // (`spi_mem_flash.rs` CMD_RDID: `log2(backing.len())`). Sizing to
            // the image made an 8,455,860-byte N16R8 image report an 8 MiB part
            // while its own header declares 16 MB, and esp_flash refuses to
            // boot on the mismatch:
            //   E spi_flash: Detected size(8192k) smaller than the size in the
            //   binary image header(16384k). Probe failed.
            // The `.max(image len)` floor stays so a chip YAML that understates
            // the part still cannot truncate the image itself.
            flash_size: labwired_core::system::builder::esp32s3_flash_backing_size(
                chip.flash.size,
                flash.len(),
            ),
            // Core clock from the manifest override or chip descriptor: both the
            // SYSTIMER divider and `bus.cpu_hz` derive from this.
            ..Esp32s3Opts::try_for_system(chip, manifest)
                .map_err(|e| JsValue::from_str(&format!("{e:#}")))?
        };
        let wiring = configure_xtensa_esp32s3(&mut bus, &opts);
        bus.attach_chip_io_levels(chip);
        if wiring.boot_mode != Esp32s3BootMode::Faithful {
            return Err(JsValue::from_str(
                "ESP32-S3 flash boot needs the real boot ROM, but the injected images did not resolve",
            ));
        }
        // The bank is programmatic, so load the descriptor's ADC pad map here
        // (from_config does it for every other chip).
        bus.attach_chip_analog_pins(chip);
        let mut cpu = wiring.cpu;
        // Same reason the native `--rom-boot` CLI and `build_esp32s3_node` set
        // it: the ROM and the app install the window overflow/underflow vectors
        // and build a genuine stack save chain, so the CPU must use the real
        // per-access spill/fill path rather than the simulator's shadow stack.
        // This constructor was the only rom-boot entry point that left it off —
        // an ESP-IDF app with deep call chains then faulted on a garbage
        // address restored from the shadow stack.
        cpu.faithful_windows = true;
        // Read it back rather than re-typing `true` below: the APP core must
        // use the SAME window-handling mode as the PRO core, and the only way
        // that stays true through a later edit is to derive it from one place.
        let primary_faithful_windows = cpu.faithful_windows;

        // Console selection is the rule every other ESP path uses: an
        // undeclared manifest hears both consoles in one pane, a declared one
        // is authoritative. Both taps matter here — the mask ROM prints on
        // UART0 while an Arduino sketch built CDC-on-boot prints on
        // USB-Serial-JTAG, so the boot banner and the sketch arrive on
        // different peripherals of the same run.
        let console = ConsoleCapture::for_manifest(manifest);
        let uart_sink = console.heard_sink();
        match console.tapped() {
            HostConsole::Undeclared => {
                bus.attach_usb_serial_jtag_sink(uart_sink.clone());
                bus.attach_uart_tx_sink(uart_sink.clone(), false);
            }
            tapped => {
                // Record the console with no connector FIRST, then tap the one
                // the Serial pane shows. Every console model holds ONE sink slot
                // (`set_sink` is an assignment), so the LAST writer wins: taking
                // the unheard sink last re-points the shown console at a buffer
                // nothing renders and the pane stays empty forever. Same order
                // as `attach_c3_flash_console`, which is why that path was never
                // affected.
                if tapped.is_usb_serial_jtag() {
                    // `deploy.usb: native` board: UART0 exists and the firmware
                    // may still print to it, but its pins reach no connector.
                    // The generic walk also hits USB-Serial-JTAG here; the
                    // `attach_host_console` below overwrites that with the sink
                    // the pane reads.
                    bus.attach_uart_tx_sink(console.unheard_sink(), false);
                } else {
                    bus.attach_usb_serial_jtag_sink(console.unheard_sink());
                }
                bus.attach_host_console(tapped, uart_sink.clone())
                    .map_err(|e| JsValue::from_str(&e))?;
            }
        }
        let uart_rx_bufs = bus.attach_uart_rx_source();

        labwired_core::system::xtensa::attach_esp32_external_devices(&mut bus, manifest)
            .map_err(|e| JsValue::from_str(&format!("ESP32-S3 external_devices: {:#}", e)))?;
        bus.refresh_peripheral_index();

        let boxed: Box<dyn Cpu> = Box::new(cpu);
        // Real second core. An ESP-IDF image built dual-core (the default)
        // stops dead at `cpu_start: Multicore app` without one: PRO_CPU spins in
        // `main_task` on `s_other_cpu_startup_done`, which only the APP_CPU idle
        // hook can set. The core starts halted and is released by the hardware
        // edge the firmware drives (`SYSTEM_CORE_1_CONTROL_0.RESETING` 1->0),
        // exactly as the native runner and `system::node::build_esp32s3_node`
        // do — no forged handshake flags.
        let mut app_cpu_lx7 = labwired_core::cpu::xtensa_lx7::XtensaLx7::new_app_cpu();
        // ⚠️ The APP core needs `faithful_windows` for exactly the same reason
        // the PRO core does, and this constructor set it on only one of them.
        // Core 1 boots the real ROM from its own reset vector and then runs the
        // same ESP-IDF image, so it spills and fills register windows through
        // the firmware's own OF/UF vectors; left on the simulator shadow stack
        // it restored a garbage SP and every window overflow stored near
        // address 0 (`Memory access violation at 0xffffffe0`).
        //
        // That fault was INVISIBLE from the browser: `Sim::step_batch` reports
        // `Ok(elapsed)` whenever the primary retired at least one cycle, so a
        // secondary faulting on EVERY machine boundary looked like steady
        // forward progress while core 1 never executed a single instruction of
        // firmware. PRO_CPU then spins forever in
        // `spi_flash_disable_interrupts_caches_and_other_cpu` waiting for a
        // `spi_flash_op_block_func` on core 1 that can never run. The native
        // `--rom-boot` runner has always set both (`commands/run.rs`), which is
        // why this was a browser-only hang.
        app_cpu_lx7.faithful_windows = primary_faithful_windows;
        let app_cpu: Box<dyn Cpu> = Box::new(app_cpu_lx7);
        let mut machine = Machine::new(boxed, bus).with_secondary_cpu(app_cpu);
        Self::attach_wifi_ap(&mut machine, manifest);

        Ok(WasmSimulator {
            machine: Some(machine),
            board_io: manifest.board_io.clone(),
            uart_sink,
            console,
            uart_rx_bufs,
            arch: MachineFamily::Xtensa,
            esp32_ipi: None,
            firmware_exit_code: None,
            jit_browser_enabled: false,
            jit_browser_cache: None,
            cosim: None,
            tools: Default::default(),
        })
    }

    fn new_from_config_xtensa_esp32s3(
        chip: &ChipDescriptor,
        manifest: &SystemManifest,
        firmware: &[u8],
        blobs: &std::collections::HashMap<String, Vec<u8>>,
    ) -> Result<WasmSimulator, JsValue> {
        use labwired_core::boot::esp32s3::{fast_boot, BootOpts};
        use labwired_core::boot::esp32s3_rom::RomImages;
        use labwired_core::system::xtensa::{configure_xtensa_esp32s3, Esp32s3Opts};

        // Inject the on-demand ROM blobs (None → configure falls back to the
        // native provision chain, which is None on wasm → thunk harness).
        let rom_images = match (blobs.get("esp32s3_irom"), blobs.get("esp32s3_drom")) {
            (Some(irom), Some(drom)) => Some(RomImages {
                irom: irom.clone(),
                drom: drom.clone(),
            }),
            _ => None,
        };

        let mut bus = SystemBus::new();
        // Default XIP model (fast-boot identity; --rom-boot's MMU model is
        // native-CLI only) + the injected faithful ROM.
        let opts = Esp32s3Opts {
            rom_images,
            // Core clock from the manifest override or chip descriptor, same as
            // the flash-boot sibling above: both SYSTIMER and `bus.cpu_hz`
            // derive from this.
            ..Esp32s3Opts::try_for_system(chip, manifest)
                .map_err(|e| JsValue::from_str(&format!("{e:#}")))?
        };
        let wiring = configure_xtensa_esp32s3(&mut bus, &opts);
        bus.attach_chip_io_levels(chip);
        bus.attach_chip_analog_pins(chip);
        let mut cpu = wiring.cpu;

        // S3 fast-boot runs no mask ROM, so nothing writes the same bytes to
        // both consoles: an undeclared manifest keeps capturing both into one
        // pane, exactly as before (esp-hal's `esp_println` targets
        // USB_SERIAL_JTAG; an Arduino sketch may use UART0). A manifest that
        // declares the board's console is authoritative and selects it — the
        // same rule and the same parser as the C3 merged-flash paths.
        let console = ConsoleCapture::for_manifest(manifest);
        let uart_sink = console.heard_sink();
        match console.tapped() {
            HostConsole::Undeclared => {
                bus.attach_usb_serial_jtag_sink(uart_sink.clone());
                bus.attach_uart_tx_sink(uart_sink.clone(), false);
            }
            tapped => {
                // Record the console with no connector FIRST, then tap the one
                // the Serial pane shows. Every console model holds ONE sink slot
                // (`set_sink` is an assignment), so the LAST writer wins: taking
                // the unheard sink last re-points the shown console at a buffer
                // nothing renders and the pane stays empty forever. Same order
                // as `attach_c3_flash_console`, which is why that path was never
                // affected.
                if tapped.is_usb_serial_jtag() {
                    // `deploy.usb: native` board: UART0 exists and the firmware
                    // may still print to it, but its pins reach no connector.
                    // The generic walk also hits USB-Serial-JTAG here; the
                    // `attach_host_console` below overwrites that with the sink
                    // the pane reads.
                    bus.attach_uart_tx_sink(console.unheard_sink(), false);
                } else {
                    bus.attach_usb_serial_jtag_sink(console.unheard_sink());
                }
                bus.attach_host_console(tapped, uart_sink.clone())
                    .map_err(|e| JsValue::from_str(&e))?;
            }
        }
        let uart_rx_bufs = bus.attach_uart_rx_source();

        // Wire any devices the manifest declares (e.g. an SH1107 OLED on i2c0) —
        // the same factory the classic-ESP32 and native builder paths use. Without
        // this, an S3 board's `external_devices` were silently dropped and the
        // panel never rendered. Connect the blocks the manifest says are wired.
        labwired_core::system::xtensa::attach_esp32_external_devices(&mut bus, manifest)
            .map_err(|e| JsValue::from_str(&format!("ESP32-S3 external_devices: {:#}", e)))?;
        bus.refresh_peripheral_index();
        Self::attach_symbol_only_rtt(&mut bus, firmware);

        fast_boot(
            firmware,
            &mut bus,
            &mut cpu,
            &BootOpts {
                stack_top_fallback: 0x3FCD_FFF0,
                icache_backing: Some(wiring.icache_backing),
                dcache_backing: Some(wiring.dcache_backing),
                factory_flash_base: None,
            },
        )
        .map_err(|e| JsValue::from_str(&format!("ESP32-S3 fast_boot: {e}")))?;

        let boxed: Box<dyn Cpu> = Box::new(cpu);
        let mut machine = Machine::new(boxed, bus);
        Self::attach_wifi_ap(&mut machine, manifest);

        Ok(WasmSimulator {
            machine: Some(machine),
            board_io: manifest.board_io.clone(),
            uart_sink,
            console,
            uart_rx_bufs,
            arch: MachineFamily::Xtensa,
            esp32_ipi: None,
            firmware_exit_code: None,
            jit_browser_enabled: false,
            jit_browser_cache: None,
            cosim: None,
            tools: Default::default(),
        })
    }

    fn machine(&mut self) -> &mut Machine<Box<dyn Cpu>> {
        self.machine.as_mut().unwrap()
    }

    /// Read the output state of a board_io binding using peripheral snapshot.
    fn read_board_io_state(
        &self,
        machine: &Machine<Box<dyn Cpu>>,
        binding: &BoardIoBinding,
    ) -> bool {
        let idx = match machine
            .bus
            .find_peripheral_index_by_name(&binding.peripheral)
        {
            Some(i) => i,
            None => return false,
        };

        let pin_high = match binding.kind {
            BoardIoKind::Led | BoardIoKind::PwmOutput => machine.bus.peripherals[idx]
                .dev
                .read_gpio_output(binding.pin)
                .unwrap_or(false),
            BoardIoKind::Button => machine.bus.peripherals[idx]
                .dev
                .read_gpio_input(binding.pin)
                .unwrap_or(false),
            // Analog/bus kinds are not boolean and are exposed through typed state accessors.
            BoardIoKind::AdcInput
            | BoardIoKind::I2cDevice
            | BoardIoKind::SpiDevice
            | BoardIoKind::UartDevice => {
                return false;
            }
        };

        if binding.active_high {
            pin_high
        } else {
            !pin_high
        }
    }

    /// Browser-side GDB stub entry point.
    ///
    /// Disabled in this build: the GdbStub `Target` impl in `labwired-gdbstub`
    /// is concrete on `LabwiredTarget<CortexM>` / `LabwiredTarget<RiscV>`,
    /// but `WasmSimulator` now holds `Machine<Box<dyn Cpu>>` so the bound
    /// isn't satisfied. The playground has no JS caller for this method,
    /// so we return an empty packet rather than refactor `labwired-gdbstub`
    /// to be dyn-aware. Track via the v0.6 plan.
    #[wasm_bindgen]
    pub fn gdb_process_packet(&mut self, _packet: &[u8]) -> Vec<u8> {
        Vec::new()
    }

    #[wasm_bindgen]
    pub fn step(&mut self, cycles: u32) -> Result<(), JsValue> {
        self.record(lab_tools::Op::Step(cycles));
        for _ in 0..cycles {
            if self.firmware_exit_code.is_some() {
                break;
            }
            self.advance_machine(AdvanceRequest::single())
                .map_err(AdvanceFailure::into_js)?;
        }
        Ok(())
    }

    #[wasm_bindgen]
    pub fn step_single(&mut self) -> Result<(), JsValue> {
        self.record(lab_tools::Op::StepSingle);
        self.advance_machine(AdvanceRequest::single())
            .map(|_| ())
            .map_err(AdvanceFailure::into_js)
    }

    /// Connect this chip's UART (`uart_id`, e.g. "uart2") to a shared cross-link
    /// `bus`, so it exchanges bytes with the other chip on the same `link_id`.
    /// The two chips of a point-to-point IO-Link use opposite `side`s (0 and 1)
    /// of the SAME `WireBus`. Bytes flow through the bus with no per-byte host
    /// round-trip, so both chips can keep stepping in batches. Chips wired to
    /// different `WireBus` instances are fully isolated.
    #[wasm_bindgen]
    pub fn attach_uart_wire(
        &mut self,
        uart_id: &str,
        link_id: u32,
        side: u8,
        bus: &WireBus,
    ) -> Result<(), JsValue> {
        self.untracked("wired to another MCU over a UART link");
        let endpoint = Box::new(bus.inner.endpoint(link_id, side));
        self.machine()
            .bus
            .attach_uart_stream_by_id(uart_id, endpoint)
            .map_err(|e| JsValue::from_str(&format!("attach_uart_wire: {e:#}")))?;
        // Keep the cross-link's raw protocol octets out of the human serial
        // monitor — they're decoded by the protocol analyzer (uart_trace), and
        // dumping them into the console floods both peers with identical-looking
        // binary. The debug UART (USART1) still feeds the console normally.
        self.machine()
            .bus
            .detach_uart_sink_by_id(uart_id)
            .map_err(|e| JsValue::from_str(&format!("attach_uart_wire(sink): {e:#}")))
    }

    /// Bind this chip's nRF RADIO + ESP32-C3 BT + cellular modem to a shared
    /// multi-chip [`AirBus`] (browser lab-group). `node_id` is the MCU part id
    /// for path-loss layout and UE identity.
    #[wasm_bindgen]
    pub fn attach_lab_air(&mut self, node_id: &str, air: &AirBus) {
        let joined = self.machine().bus.attach_lab_air(
            node_id,
            air.nrf.clone(),
            air.ble.clone(),
            air.cellular.clone(),
        );
        if joined {
            self.untracked("on the shared radio air bus with other MCUs");
        }
    }

    /// The pc of the core a debugger follows: core 0, or the second core of a
    /// dual-core chip after a breakpoint stopped it (see
    /// [`source_debug::focused_cpu`]).
    #[wasm_bindgen]
    pub fn get_pc(&self) -> Result<u32, JsValue> {
        Ok(source_debug::focused_cpu(self.machine_or_err()?).get_pc())
    }

    /// A register of the core `get_pc` reads.
    #[wasm_bindgen]
    pub fn get_register(&self, id: u8) -> Result<u32, JsValue> {
        Ok(source_debug::focused_cpu(self.machine_or_err()?).get_register(id))
    }

    #[wasm_bindgen]
    pub fn get_register_names(&self) -> Result<JsValue, JsValue> {
        let names = self.machine_or_err()?.cpu.get_register_names();
        serde_wasm_bindgen::to_value(&names)
            .map_err(|error| JsValue::from_str(&format!("register names: {error}")))
    }

    /// Everything this machine failed to model so far, as a flat list of
    /// [`labwired_core::fidelity::FidelityGap`].
    ///
    /// Phases 3.1-3.3 built the census — `record_undecoded` / `record_unmapped`
    /// on the silent paths, `to_gaps()` to flatten it — and then only the CLI
    /// ever read it. `to_gaps` had exactly three callers, all under `crates/cli`,
    /// and the word "fidelity" appeared in this crate only inside comments. So
    /// the engine knew precisely which instructions it had skipped and which
    /// addresses nothing claimed, and the browser — where nearly every user
    /// actually runs a lab — was never told. An undecoded instruction is a
    /// silent no-op that leaves registers stale; it looks exactly like firmware
    /// running correctly.
    ///
    /// Non-draining ON PURPOSE: this reads `report()`, not `take()`. A UI polls,
    /// and `take()` would hand the gaps to whichever poll happened to land first
    /// and show nothing to the next — a warning that blinks out is worse than no
    /// warning. Scoping is done by resetting at construction instead, so the
    /// list always means "gaps for the machine you are looking at".
    #[wasm_bindgen]
    pub fn fidelity_gaps(&self) -> Result<JsValue, JsValue> {
        let gaps = labwired_core::fidelity::report().to_gaps();
        serde_wasm_bindgen::to_value(&gaps)
            .map_err(|error| JsValue::from_str(&format!("fidelity gaps: {error}")))
    }

    /// The MCU's supply, as its supervisor sees it: whether a circuit drives
    /// VDD (`routed`), the last VDD it delivered, whether the core is held in
    /// reset right now, the power-on and brown-out resets it has come out of,
    /// the last cause (`"power_on"` / `"brown_out"`), and the thresholds. See
    /// [`labwired_core::power::SupplyStatus`].
    ///
    /// This is what the canvas shows as "brown-out" / "held in reset" and the
    /// reset cause. An unrouted board reports `routed: false` — the ideal rail
    /// — and `fidelity_gaps()` carries the matching `unpowered_rail_assumed`.
    #[wasm_bindgen]
    pub fn supply_status(&self) -> Result<JsValue, JsValue> {
        let status = self.machine_or_err()?.supply_status();
        serde_wasm_bindgen::to_value(&status)
            .map_err(|error| JsValue::from_str(&format!("supply status: {error}")))
    }

    // A `fidelity_total_hits() -> u64` companion was written and then removed:
    // it is a bare return type, so `error_boundary_ratchet` counted it as a new
    // failure-blind boundary and went red (77 against a ceiling of 76). That
    // ratchet is correct to complain and the ceiling only shrinks, so raising it
    // for a convenience accessor would be the exact move its doc comment warns
    // against. The count is `gaps.length` / a `reduce` over `count` on the JS
    // side, from data `fidelity_gaps()` already returns.

    /// Read `len` bytes at `addr` through the real bus read path.
    ///
    /// Errors rather than substituting `0` for a byte the bus refused. The old
    /// `unwrap_or(0)` made a failed read byte-identical to a register or memory
    /// cell that genuinely reads zero, and `null`/`0` is exactly the answer a
    /// verdict cannot tell apart from data. `WasmWorld::read_memory` has always
    /// returned `Result`; this brings the single-machine path to the same
    /// contract.
    ///
    /// Note this fires read side effects (it is a bus read, not a peek) — see
    /// [`labwired_core::MachineTrait::read_memory`]. Use `peek`/`inspect` for
    /// anything a human is merely looking at.
    #[wasm_bindgen]
    pub fn read_memory(&self, addr: u32, len: u32) -> Result<Vec<u8>, JsValue> {
        let machine = self.machine_or_err()?;
        (0..len)
            .map(|i| {
                let at = addr as u64 + i as u64;
                machine.bus.read_u8(at).map_err(|error| {
                    JsValue::from_str(&format!("memory read failed at {at:#010x}: {error:?}"))
                })
            })
            .collect()
    }

    #[wasm_bindgen]
    pub fn get_disassembly(&self) -> String {
        let machine = self.machine.as_ref().unwrap();
        let pc = machine.cpu.get_pc();
        debug_writes::decode_at(self, pc)
    }

    /// Guest exit status after a firmware stop. Stepping stays stopped until the
    /// simulator is rebuilt or restored to an earlier state. `undefined` while the
    /// firmware has not exited; throws if the simulator has no machine.
    #[wasm_bindgen]
    pub fn firmware_exit_code(&self) -> Result<Option<u32>, JsValue> {
        if self.machine.is_none() {
            return Err(JsValue::from_str("the simulator has no machine"));
        }
        Ok(self.firmware_exit_code)
    }

    /// Execute up to max_cycles steps, returning the number actually executed.
    #[wasm_bindgen]
    pub fn step_batch(&mut self, max_cycles: u32) -> Result<u32, JsValue> {
        self.record(lab_tools::Op::StepBatch(max_cycles));
        self.step_batch_unrecorded(max_cycles)
    }

    /// Advance under separate virtual-time and host-work limits. CPU quanta
    /// consume work; an idle skip consumes one work unit, not one per skipped
    /// cycle. Returns `{ executed_cycles, work_limit_reached }` so a caller
    /// can continue a budget yield without continuing past a debugger stop.
    #[wasm_bindgen]
    pub fn step_batch_with_work_limit(
        &mut self,
        max_cycles: u32,
        max_work: u32,
    ) -> Result<JsValue, JsValue> {
        let result = self
            .step_batch_with_work_limit_recorded(max_cycles, max_work)
            .map_err(AdvanceFailure::into_js)?;
        serde_wasm_bindgen::to_value(&result)
            .map_err(|error| JsValue::from_str(&format!("Step report: {error}")))
    }

    fn step_batch_with_work_limit_recorded(
        &mut self,
        max_cycles: u32,
        max_work: u32,
    ) -> Result<WorkLimitedStep, AdvanceFailure> {
        self.record(lab_tools::Op::StepBatchWithWorkLimit(max_cycles, max_work));
        self.ensure_uncoupled_stepping()?;
        let before = self.machine().total_cycles;
        // Use the authoritative interpreter also when browser JIT is enabled;
        // that optional runner has not yet adopted this bounded-call API.
        // Co-simulation conservatively bounds total fuel in advance_budget.
        let result = self.advance_machine(
            AdvanceRequest::run(Some(u64::from(max_cycles))).with_work_limit(u64::from(max_work)),
        );
        let elapsed = self.machine().total_cycles.saturating_sub(before);
        let executed_cycles = elapsed.min(u64::from(u32::MAX)) as u32;
        match result {
            Ok(report) => Ok(WorkLimitedStep {
                executed_cycles,
                work_limit_reached: report.stop == AdvanceStop::WorkLimit,
            }),
            Err(AdvanceFailure::Machine(_)) if executed_cycles > 0 => Ok(WorkLimitedStep {
                executed_cycles,
                work_limit_reached: false,
            }),
            Err(error) => Err(error),
        }
    }

    /// [`Self::step_batch`] without a journal entry, for callers that already
    /// recorded their own step.
    fn step_batch_unrecorded(&mut self, max_cycles: u32) -> Result<u32, JsValue> {
        self.ensure_uncoupled_stepping()
            .map_err(AdvanceFailure::into_js)?;
        if self.jit_browser_enabled && self.arch == MachineFamily::CortexM && self.cosim.is_none() {
            let before = self.machine().total_cycles;
            return match self.step_batch_cortex_m_jit(max_cycles) {
                Ok(executed) => Ok(executed),
                Err(AdvanceFailure::Machine(e)) => {
                    let elapsed = self.machine().total_cycles.saturating_sub(before);
                    let executed = elapsed.min(u64::from(u32::MAX)) as u32;
                    if executed > 0 {
                        Ok(executed)
                    } else {
                        Err(JsValue::from_str(&format!("Step Error: {}", e)))
                    }
                }
                Err(failure) => Err(failure.into_js()),
            };
        }
        let before = self.machine().total_cycles;
        let result = self.advance_machine(AdvanceRequest::run(Some(u64::from(max_cycles))));
        let elapsed = self.machine().total_cycles.saturating_sub(before);
        match result {
            Ok(report) => {
                debug_assert_eq!(elapsed, report.elapsed_cycles);
                Ok(elapsed.min(u64::from(u32::MAX)) as u32)
            }
            Err(AdvanceFailure::Machine(e)) => {
                let executed = elapsed.min(u64::from(u32::MAX)) as u32;
                if executed > 0 {
                    Ok(executed)
                } else {
                    Err(JsValue::from_str(&format!("Step Error: {}", e)))
                }
            }
            // A model that stopped answering is not a partial batch to report
            // as progress: the firmware would run on against nothing.
            Err(failure) => Err(failure.into_js()),
        }
    }

    /// Cortex-M browser JIT fast path, opt-in via `set_jit_enabled`.
    ///
    /// Runs core-planned windows through the browser cache using
    /// `Machine::advance_with_window_runner`, so the window plan, tick
    /// cadence, reset drains, idle fast forward, breakpoints and work
    /// accounting are the authoritative `Machine::advance` contract. This
    /// backend only chooses the instruction stream inside a window; it is not
    /// a second dispatcher. Suspended while a co-simulation session is
    /// attached: model boundaries are part of the contract and only the
    /// interpreter path carries them.
    fn step_batch_cortex_m_jit(&mut self, max_cycles: u32) -> Result<u32, AdvanceFailure> {
        if self.firmware_exit_code.is_some() {
            return Ok(0);
        }
        let report = {
            let Self {
                machine,
                jit_browser_cache,
                ..
            } = self;
            let machine = machine
                .as_mut()
                .expect("a constructed simulator always has a machine");
            if jit_browser_cache.is_none() {
                *jit_browser_cache = Some(Box::new(jit_browser::BrowserJitCache::new()));
            }
            let cache = jit_browser_cache.as_mut().unwrap();
            machine
                .advance_with_window_runner(
                    AdvanceRequest::run(Some(u64::from(max_cycles))),
                    |cpu, bus, observers, config, count| {
                        if let Some(cpu) = cpu
                            .as_any_mut()
                            .and_then(|a| a.downcast_mut::<labwired_core::cpu::CortexM>())
                        {
                            jit_browser::run_browser_cortex_m_jit_window(
                                cpu, bus, observers, config, cache, count,
                            )
                        } else {
                            cpu.step(bus, observers, config).map(|()| 1)
                        }
                    },
                )
                .map_err(AdvanceFailure::Machine)?
        };
        if let labwired_core::AdvanceStop::FirmwareExit { code } = report.stop {
            self.firmware_exit_code = Some(code);
        }
        Ok(report.elapsed_cycles.min(u64::from(u32::MAX)) as u32)
    }

    /// Execute one measured batch and return both wall-clock timing and core
    /// run-loop counters. Intended for worker/Playwright profiling; normal
    /// animation still calls `step_batch`.
    ///
    /// Routes through the same path `step_batch` uses — including the opt-in
    /// browser JIT — so a profile describes the run the page actually
    /// animates.
    #[wasm_bindgen]
    pub fn step_batch_profile(&mut self, max_cycles: u32) -> Result<JsValue, JsValue> {
        self.untracked("advanced by a profiling run");
        let t0 = perf_now();
        let machine = self.machine();
        let before = machine.total_cycles;
        machine.reset_step_profile();
        let advance_result: Result<u32, AdvanceFailure> = if self.jit_browser_enabled
            && self.arch == MachineFamily::CortexM
            && self.cosim.is_none()
        {
            self.step_batch_cortex_m_jit(max_cycles)
        } else {
            self.advance_machine(AdvanceRequest::run(Some(u64::from(max_cycles))))
                .map(|report| report.elapsed_cycles.min(u64::from(u32::MAX)) as u32)
        };
        let machine = self.machine();
        let elapsed = machine.total_cycles.saturating_sub(before);
        let executed = match advance_result {
            Ok(executed) => {
                debug_assert_eq!(elapsed, u64::from(executed));
                executed
            }
            Err(AdvanceFailure::Machine(e)) => {
                let partial = elapsed.min(u64::from(u32::MAX)) as u32;
                if partial == 0 {
                    return Err(JsValue::from_str(&format!("Step Error: {}", e)));
                }
                partial
            }
            Err(failure) => return Err(failure.into_js()),
        };
        let profile = machine.step_profile();
        let t1 = perf_now();

        serde_wasm_bindgen::to_value(&WasmStepBatchProfile {
            requested_cycles: max_cycles,
            executed_cycles: executed,
            wall_ms: t1 - t0,
            cycles_per_second: if t1 > t0 {
                (executed as f64) * 1000.0 / (t1 - t0)
            } else {
                0.0
            },
            cpu_instructions: profile.cpu_instructions,
            cpu_batches: profile.cpu_batches,
            peripheral_ticks: profile.peripheral_ticks,
            peripheral_ticked_entries: profile.peripheral_ticked_entries,
            bus_tick_entries: profile.bus_tick_entries,
            legacy_tick_entries: profile.legacy_tick_entries,
        })
        .map_err(|e| JsValue::from_str(&format!("profile serialize: {e}")))
    }

    // ──────────────────────────────────────────────────────────────────────
    //  IO-Link DI demo: 74HC165 input toggling + IO-Link master readout.
    //  These find the device by iterating the bus (the shifter/master are
    //  `external_devices`, not `board_io` bindings), which suits the single
    //  shifter + single master of the IO-Link DI/DO demo.
    // ──────────────────────────────────────────────────────────────────────

    // DEPRECATED: renamed to install_esp32_arduino_quirks for clarity.
    // The concern is Arduino-ESP32 firmware bootstrap (heap-caps thunks,
    // dual-core handshake fakery, sendHello stub, WifiWsLink::loop stub,
    // esp_crc8 thunk, etc.), not a specific customer product. Kept as a
    // thin wrapper so the standalone /playground page (and any other
    // pre-rename caller) keeps working.
    #[wasm_bindgen]
    #[allow(deprecated)]
    #[deprecated(
        note = "Renamed to install_esp32_arduino_quirks — the bootstrap is generic Arduino-ESP32 glue, not firmware-specific."
    )]
    /// #124 Phase 4: enable/disable the browser-side JIT fast-path. When
    /// on, `step_with_esp32_aids` short-circuits any pre-fetch step
    /// whose PC matches the JIT'd hot block (`0x400829cc`) into a wasm
    /// call constructed via `js_sys::WebAssembly`. Off by default —
    /// callers opt in from JS once they've benchmarked.
    #[wasm_bindgen]
    /// Wall-clock attribution for the open profiling window, as text, with this
    /// chip's peripheral names resolved.
    ///
    /// The window is per-THREAD, not per-simulator: on a multi-chip lab every
    /// chip in this worker records into it, and the report says so.
    pub fn profile_report(&mut self) -> String {
        self.machine().profile_report().render()
    }

    /// The same attribution as JSON, for a HUD to render.
    pub fn profile_report_json(&mut self) -> String {
        let report = self.machine().profile_report();
        let rows: Vec<serde_json::Value> = report
            .rows
            .iter()
            .map(|r| {
                serde_json::json!({
                    "name": r.name,
                    "ns": r.ns,
                    "calls": r.calls,
                    "percent": r.percent,
                })
            })
            .collect();
        serde_json::json!({
            "clock": format!("{:?}", report.clock),
            "windowNs": report.window_ns,
            "machines": report.machines,
            "unattributedNs": report.unattributed_ns,
            "rows": rows,
        })
        .to_string()
    }

    pub fn set_jit_enabled(&mut self, enabled: bool) {
        self.record(lab_tools::Op::SetJit(enabled));
        // Coverage needs every instruction reported; compiled blocks do not.
        self.jit_browser_enabled = enabled && !self.coverage_recording();
        if !enabled {
            // Cleanly drop the cached module + closures so the next
            // enable rebuilds from scratch.
            self.jit_browser_cache = None;
        }
    }

    /// Enable/disable Cortex-M loop TRACES on top of the browser JIT.
    ///
    /// When on, a counted pure-ALU loop whose conditional backedge targets
    /// its own entry compiles to a single wasm `loop` that runs many
    /// iterations per dispatch, instead of one dispatch per iteration (see
    /// `labwired_core`'s `emit_loop_trace`). Only meaningful with
    /// `set_jit_enabled(true)`. Off by default; the RP2040 demo opts in.
    ///
    /// Toggling drops the compiled-block cache: a block keeps the mode it
    /// was compiled under, so a cached untraced block would otherwise
    /// survive the switch.
    #[wasm_bindgen]
    pub fn set_jit_loop_traces_enabled(&mut self, on: bool) -> Result<(), JsValue> {
        self.record(lab_tools::Op::SetJitLoopTraces(on));
        let machine = self.machine();
        machine.config.cortex_m_jit_loop_traces = on;
        // The window runner reads the bus copy for IRQ decisions and the
        // machine copy for the span; keep them in step like the tick
        // interval setter does.
        machine.bus.config.cortex_m_jit_loop_traces = on;
        self.jit_browser_cache = None;
        Ok(())
    }

    /// Enable/disable scheduler-safe CPU idle fast-forwarding. Off by default;
    /// browser callers opt in explicitly after comparing accelerated and
    /// non-accelerated traces for the target firmware.
    #[wasm_bindgen]
    pub fn set_idle_fast_forward_enabled(&mut self, enabled: bool) {
        self.record(lab_tools::Op::SetIdleFastForward(enabled));
        self.machine().config.idle_fast_forward_enabled = enabled;
    }

    /// Cumulative cycles advanced by idle fast-forward (WFI skip), not
    /// interpreted. Browser `?perf=1` uses this to prove FF is firing; stays
    /// 0 when FF is off or firmware never parks in a skippable idle.
    #[wasm_bindgen]
    pub fn idle_fast_forward_cycles_skipped(&self) -> u64 {
        self.machine
            .as_ref()
            .map(|m| m.idle_fast_forward_cycles_skipped)
            .unwrap_or(0)
    }

    /// Set the peripheral tick interval used by `Machine::run`.
    ///
    /// `1` is the exact default: tick orchestration runs after every executed
    /// instruction. Larger values are a bounded browser acceleration knob for
    /// firmware bring-up paths whose active peripherals are scheduler-driven or
    /// inactive.
    ///
    /// The machine and bus each hold a `SimulationConfig`; both are updated —
    /// the run loop paces ticks off the machine's copy while the legacy-walk
    /// quantum (`tick_elapsed(interval)`) and the HC-SR04 event-scheduling
    /// gate read the bus's, and they must agree or walked peripherals run
    /// `interval`× slow.
    #[wasm_bindgen]
    pub fn set_peripheral_tick_interval(&mut self, interval: u32) {
        self.record(lab_tools::Op::SetTickInterval(interval));
        let machine = self.machine();
        machine.set_peripheral_tick_interval(interval);
    }

    /// The largest `peripheral_tick_interval` this machine's bus can run at
    /// without losing fidelity (see `SystemBus::max_safe_tick_interval`): a
    /// batching interval when every peripheral is scheduler-driven, `1` when
    /// anything non-relaxable (IO-Link master, a live legacy walk, forced
    /// HC-SR04 legacy path) is present. H5 op-modeling FLASH still clamps
    /// CPU quantum via `requires_cycle_accurate` but does not pin this
    /// interval. The TS side calls this once at engine init and feeds the
    /// answer straight into `set_peripheral_tick_interval`.
    #[wasm_bindgen]
    pub fn recommended_tick_interval(&mut self) -> u32 {
        // Machine-level, not bus-level: a dual-core machine must stay at 1 no
        // matter how relaxable its peripherals are (see
        // `Machine::max_safe_tick_interval` for the SMP deadlock this prevents).
        self.machine().max_safe_tick_interval()
    }

    /// Total number of times the browser JIT has dispatched a
    /// compiled block. Useful for confirming the JIT path actually
    /// fired during a benchmark.
    #[wasm_bindgen]
    pub fn jit_hits(&self) -> u64 {
        self.jit_browser_cache
            .as_ref()
            .map(|c| c.total_hits())
            .unwrap_or(0)
    }

    /// Number of compiled blocks the browser JIT has installed.
    ///
    /// `jit_hits()` proves a compiled block RAN; this proves one was BUILT.
    /// An end-to-end gate needs both: a run where the emit walk refuses
    /// every block has zero hits too, so a hit-only check cannot tell "the
    /// JIT is off" from "the JIT compiled nothing". Zero after a batch that
    /// went through the opt-in path fails the gate.
    ///
    /// Returns `Result` even though the answer is always available: every
    /// other accessor at this boundary hands back `Result<T, JsValue>` so a
    /// caller can never read a fabricated value as data (see
    /// `error_boundary_ratchet.rs`).
    #[wasm_bindgen]
    pub fn jit_compiled_blocks(&self) -> Result<u64, JsValue> {
        Ok(self
            .jit_browser_cache
            .as_ref()
            .map(|c| c.compiled_blocks())
            .unwrap_or(0))
    }

    /// Total number of JIT refusals (host bus errors, JS-side
    /// dispatch failures). Surfaced for the bench harness so it can
    /// distinguish "JIT was tried and rejected" from "JIT was never
    /// hit because PC never reached the block".
    #[wasm_bindgen]
    pub fn jit_refusals(&self) -> u64 {
        self.jit_browser_cache
            .as_ref()
            .map(|c| c.refusals)
            .unwrap_or(0)
    }

    /// Loop-trace iterations the browser JIT retired inside traced runs.
    ///
    /// Zero after a batch through the loop-trace path means either no trace
    /// was compiled or every trace dispatch retired nothing; non-zero is the
    /// non-vacuity proof for the browser-layer gate and the bench.
    #[wasm_bindgen]
    pub fn jit_trace_iters(&self) -> Result<u64, JsValue> {
        Ok(self
            .jit_browser_cache
            .as_ref()
            .map(|c| c.trace_iters())
            .unwrap_or(0))
    }

    /// Number of loop-trace dispatches (one per entry of a counted-loop
    /// trace), the companion of [`Self::jit_trace_iters`].
    #[wasm_bindgen]
    pub fn jit_trace_runs(&self) -> Result<u64, JsValue> {
        Ok(self
            .jit_browser_cache
            .as_ref()
            .map(|c| c.trace_runs())
            .unwrap_or(0))
    }

    /// Bench runner: execute `cycles` `step_with_esp32_aids` iterations
    /// and return elapsed milliseconds (measured via
    /// `performance.now()`). The caller drives this twice — once with
    /// `set_jit_enabled(false)`, once with `set_jit_enabled(true)` —
    /// and compares the two numbers to quantify JIT speedup.
    ///
    /// Returns a `Result<f64, JsValue>`: the `Err` path bubbles step
    /// errors so the bench harness can show a useful message.
    #[wasm_bindgen]
    pub fn bench_jit(&mut self, cycles: u32) -> Result<f64, JsValue> {
        self.untracked("advanced by a JIT benchmark");
        let t0 = perf_now();
        self.step_with_esp32_aids(cycles)?;
        let t1 = perf_now();
        Ok(t1 - t0)
    }

    /// Step `cycles` cycles with the ESP32-classic IPI bridge active. Each
    /// cycle samples the DPORT FROM_CPU intmatrix mapping and trigger
    /// registers, raises the corresponding INTERRUPT bit, and clears the
    /// trigger so the next write re-edges. The dual-core handshake bytes
    /// are re-applied every 10k cycles (matching the e2e test cadence).
    /// Falls back to plain `step` if `install_esp32_arduino_quirks` hasn't
    /// been called yet.
    ///
    /// Dual-core machines use batched [`AdvanceRequest::run`] (same as
    /// [`Self::step_batch`]) so idle fast-forward can engage while PRO_CPU is
    /// WAITI-parked. The old N× `AdvanceRequest::single` path forced quantum-1
    /// and permanently disabled idle FF for the classic-aids playground path.
    #[wasm_bindgen]
    pub fn step_with_esp32_aids(&mut self, cycles: u32) -> Result<(), JsValue> {
        self.ensure_uncoupled_stepping()
            .map_err(AdvanceFailure::into_js)?;
        self.ensure_cosim_healthy()
            .map_err(AdvanceFailure::into_js)?;
        self.record(lab_tools::Op::StepEsp32Aids(cycles));
        // Real dual-core: a genuine APP_CPU is attached, so the handshake
        // keep-alive and the FROM_CPU IPI bridge below are unnecessary — the
        // firmware drives the rendezvous itself and Machine::advance delivers
        // the cross-core IPI via the DPORT. Use the batched run path so idle
        // FF / WAITI coalesce work (see PR-I).
        if self
            .machine
            .as_ref()
            .is_some_and(|m| m.cpu_secondary.is_some())
            || self.esp32_ipi.is_none()
        {
            // Batched run (idle FF enabled when configured). Always surface
            // CPU errors — unlike `step_batch`, which can return Ok(partial)
            // after a mid-batch fault.
            self.advance_machine(AdvanceRequest::run(Some(u64::from(cycles))))
                .map(|_| ())
                .map_err(AdvanceFailure::into_js)
        } else {
            self.step_with_esp32_aids_singlecore_ipi(cycles)
        }
    }

    fn service_esp32_singlecore_ipi(&mut self, refresh_handshake: bool) {
        let machine = self.machine.as_mut().unwrap();
        let bridge = self.esp32_ipi.as_mut().unwrap();
        if let Ok(v) = machine.bus.read_u32(0x3FF0_0164) {
            let bit = (v & 0x1F) as u8;
            if v != 0 && bit < 32 {
                bridge.from_cpu_bit0 = Some(bit);
            }
        }
        if let Ok(v) = machine.bus.read_u32(0x3FF0_0168) {
            let bit = (v & 0x1F) as u8;
            if v != 0 && bit < 32 {
                bridge.from_cpu_bit1 = Some(bit);
            }
        }
        if let Ok(v0) = machine.bus.read_u32(0x3FF0_00DC) {
            if v0 != 0 && v0 != bridge.last_from_cpu0_val {
                if let Some(bit) = bridge.from_cpu_bit0 {
                    machine.cpu.raise_interrupt_bits(1u32 << bit);
                }
                let _ = machine.bus.write_u32(0x3FF0_00DC, 0);
            }
            bridge.last_from_cpu0_val = 0;
        }
        if let Ok(v1) = machine.bus.read_u32(0x3FF0_00E0) {
            if v1 != 0 && v1 != bridge.last_from_cpu1_val {
                if let Some(bit) = bridge.from_cpu_bit1 {
                    machine.cpu.raise_interrupt_bits(1u32 << bit);
                }
                let _ = machine.bus.write_u32(0x3FF0_00E0, 0);
            }
            bridge.last_from_cpu1_val = 0;
        }
        // Dual-core handshake keep-alive. Re-asserts the handshake
        // bytes every 10k cycles so .bss zero-init can't wipe them
        // before the spin-wait check in call_start_cpu0. Uses the
        // per-firmware addresses resolved by autodiscover when
        // available; falls back to the hardcoded reference-firmware
        // addresses for the legacy install_esp32_arduino_quirks
        // path.
        if refresh_handshake {
            if !bridge.handshake_bytes.is_empty() {
                for &addr in &bridge.handshake_bytes {
                    let _ = machine.bus.write_u8(addr as u64, 0x01);
                }
            } else {
                let _ = machine.bus.write_u8(0x3FFC_6F04, 0x01);
                let _ = machine.bus.write_u8(0x3FFC_6F01, 0x01);
                let _ = machine.bus.write_u8(0x3FFC_6F02, 0x01);
                let _ = machine.bus.write_u8(0x3FFC_6FFD, 0x01);
                let _ = machine.bus.write_u8(0x3FFC_6FFE, 0x01);
                let _ = machine.bus.write_u8(0x3FFC_7190, 0x01);
            }
        }
    }

    fn step_with_esp32_aids_singlecore_ipi(&mut self, cycles: u32) -> Result<(), JsValue> {
        if self.esp32_ipi.is_none() {
            return self.step_batch_unrecorded(cycles).map(|_| ());
        }
        for i in 0..cycles {
            self.service_esp32_singlecore_ipi(i % 10_000 == 0);

            // #124 Phase 4: browser-side JIT fast-path. Runs BEFORE
            // `machine.step()` so a successful JIT call advances PC
            // past the hot block (0x400829cc -> 0x400829e4) and the
            // regular step picks up at the post-block callx8.
            // CCOUNT advance happens inside the JIT helper to keep
            // CCOMPARE0 edge detection honest.
            if self.jit_browser_enabled && self.cosim.is_none() {
                let machine = self.machine.as_mut().unwrap();
                if self.jit_browser_cache.is_none() {
                    self.jit_browser_cache = Some(Box::new(jit_browser::BrowserJitCache::new()));
                }
                let cache = self.jit_browser_cache.as_mut().unwrap();
                if let Some(any) = machine.cpu.as_any_mut() {
                    if let Some(xt) = any.downcast_mut::<labwired_core::cpu::XtensaLx7>() {
                        jit_browser::try_browser_jit_step(xt, &mut machine.bus, cache);
                    }
                }
            }

            // `Machine::step` is `advance(AdvanceRequest::single())`; issued
            // through the shared path so a co-simulation stays in lockstep.
            self.advance_machine(AdvanceRequest::single())
                .map_err(AdvanceFailure::into_js)?;
        }
        Ok(())
    }
}

// ── Browser-side performance.now() shim ────────────────────────────────
//
// `web-sys` would bring in a large generated binding tree just to call
// `performance.now()`. We use an explicit `wasm-bindgen` import instead.
// Same ABI; ~zero overhead. The matching console.warn shim lives in
// `jit_browser.rs` to keep its module self-contained.

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = performance, js_name = now)]
    fn perf_now() -> f64;
}

/// Nanosecond clock for [`labwired_core::profile`], from the same
/// `performance.now()` import above.
///
/// ⚠️ **Resolution is much coarser than the spans being timed.** Chrome clamps
/// `performance.now()` to 100 µs outside a cross-origin-isolated context (5 µs
/// inside one), while a single peripheral event handler runs in ~100 ns. Any
/// INDIVIDUAL event therefore measures 0 or one whole clamp step — the per-call
/// numbers are noise.
///
/// The SUMS are still sound: truncation against a clock whose phase is
/// uncorrelated with the work is unbiased, so over the millions of events in a
/// real window the totals converge on the truth. Read the browser report as
/// subsystem shares over a long window, never as the cost of one call, and
/// sanity-check it against the `unattributed` row.
fn profile_now_ns() -> u64 {
    (perf_now() * 1_000_000.0) as u64
}

/// Start an engine profiling window in the browser, installing the
/// `performance.now()` clock. Without this the wasm build has no clock at all
/// and every duration would read zero — see `labwired_core::profile`.
#[wasm_bindgen]
pub fn profile_start() {
    labwired_core::profile::set_clock(profile_now_ns);
    labwired_core::profile::start();
}

/// Close the profiling window. The report survives until the next
/// [`profile_start`].
#[wasm_bindgen]
pub fn profile_stop() {
    labwired_core::profile::stop();
}

/// Is the engine profiler recording?
#[wasm_bindgen]
pub fn profile_enabled() -> bool {
    labwired_core::profile::enabled()
}

/// A shared UART cross-link medium, owned by the host. Create one per multi-chip
/// lab-group and pass it to every chip's `attach_uart_wire`; chips sharing a bus
/// exchange bytes, chips on different buses are isolated. A fresh `WireBus` per
/// lab (re)load replaces the former module-global reset — a new bus starts empty,
/// so no stale link buffers can leak into the new station.
#[wasm_bindgen]
pub struct WireBus {
    inner: labwired_core::network::virtual_uart_wire::VirtualWireBus,
}

#[wasm_bindgen]
impl WireBus {
    #[wasm_bindgen(constructor)]
    #[allow(clippy::new_without_default)]
    pub fn new() -> WireBus {
        WireBus {
            inner: labwired_core::network::virtual_uart_wire::VirtualWireBus::new(),
        }
    }

    /// Drop every link's buffered bytes on this bus. Rarely needed — prefer a
    /// fresh `WireBus` per lab load — but exposed for in-place resets.
    #[wasm_bindgen]
    pub fn clear(&self) {
        self.inner.clear();
    }
}

/// Shared lab air: nRF `VirtualAirBus` + ESP `BleAirBus` +
/// [`SimMqttFabric`] + optional path-loss [`RfMedium`]. Create ONE per
/// lab-group and pass it to every chip via `attach_lab_air` — same pattern as
/// [`WireBus`]. Path-loss CSQ and MQTT fabric share this air.
#[wasm_bindgen]
pub struct AirBus {
    nrf: labwired_core::peripherals::nrf52::radio::VirtualAirBus,
    ble: labwired_core::peripherals::ble_air::BleAirBus,
    cellular: labwired_core::network::SimMqttFabric,
}

#[wasm_bindgen]
impl AirBus {
    #[wasm_bindgen(constructor)]
    #[allow(clippy::new_without_default)]
    pub fn new() -> AirBus {
        AirBus {
            nrf: labwired_core::peripherals::nrf52::radio::VirtualAirBus::new(),
            ble: labwired_core::peripherals::ble_air::BleAirBus::new(),
            cellular: labwired_core::network::SimMqttFabric::new(),
        }
    }

    /// Enable path-loss medium (seeded). Positions via `set_node_position`.
    /// Co-located nodes stay lossless until placed apart.
    #[wasm_bindgen]
    pub fn enable_path_loss(&self, seed: f64, rssi_floor_dbm: f64) {
        use labwired_core::peripherals::rf_medium::{PathLossParams, RfMedium};
        let mut params = PathLossParams::default();
        if rssi_floor_dbm.is_finite() {
            params.rssi_floor_dbm = rssi_floor_dbm;
        }
        let seed_u = if seed.is_finite() && seed >= 0.0 {
            seed as u64
        } else {
            0
        };
        self.nrf
            .attach_medium(RfMedium::new(seed_u).with_params(params));
    }

    /// Place a node (MCU part id) in metres for path-loss.
    #[wasm_bindgen]
    pub fn set_node_position(&self, node_id: &str, x: f64, y: f64) {
        use labwired_core::peripherals::rf_medium::NodePosition;
        self.nrf.set_node_position(node_id, NodePosition { x, y });
    }

    #[wasm_bindgen]
    pub fn clear_nrf(&self) {
        self.nrf.clear();
    }

    #[wasm_bindgen]
    pub fn clear_ble(&self) {
        self.ble.clear();
    }

    /// Drop SimMqttFabric state (publish log + subscriptions).
    #[wasm_bindgen]
    pub fn mqtt_fabric_clear(&self) {
        self.cellular.clear();
    }

    /// True if any modem on this air published to `topic` (exact match).
    #[wasm_bindgen]
    pub fn mqtt_fabric_has_publish(&self, topic: &str) -> bool {
        self.cellular.has_publish_on(topic)
    }

    /// Latest payload bytes for an exact topic, or empty if none.
    #[wasm_bindgen]
    pub fn mqtt_fabric_last_payload(&self, topic: &str) -> Vec<u8> {
        self.cellular.last_payload_on(topic).unwrap_or_default()
    }

    /// Inspect fabric: up to `limit` lines of `topic\\tpayload` (most recent first).
    #[wasm_bindgen]
    pub fn mqtt_fabric_inspect(&self, limit: f64) -> String {
        let n = if limit.is_finite() && limit > 0.0 {
            limit as usize
        } else {
            16
        };
        self.cellular.inspect_lines(n.min(64)).join("\n")
    }

    // --- deprecated aliases (wasm keeps old names working one release) ---
    #[wasm_bindgen]
    pub fn clear_cellular(&self) {
        self.mqtt_fabric_clear();
    }
    #[wasm_bindgen]
    pub fn cellular_has_publish(&self, topic: &str) -> bool {
        self.mqtt_fabric_has_publish(topic)
    }
    #[wasm_bindgen]
    pub fn cellular_last_payload(&self, topic: &str) -> Vec<u8> {
        self.mqtt_fabric_last_payload(topic)
    }
    #[wasm_bindgen]
    pub fn cellular_inspect(&self, limit: f64) -> String {
        self.mqtt_fabric_inspect(limit)
    }
}

/// Parse a JS `{ name: Uint8Array }` object into a `name → bytes` map. Values
/// that aren't `Uint8Array` are skipped; `null`/`undefined` → empty map.
///
/// This is the generic on-demand binary-blob channel: a board fetches only the
/// assets it needs (e.g. the ESP32-S3 boot ROM) and passes them through
/// `new_from_config`, so no per-board blob is baked into the shared wasm bundle.
///
/// Off wasm32 a `JsValue` cannot be inspected at all (every call panics), and
/// native callers pass `JsValue::NULL`: there are no blobs to read.
#[cfg(not(target_arch = "wasm32"))]
fn parse_named_blobs(_blobs: &JsValue) -> std::collections::HashMap<String, Vec<u8>> {
    std::collections::HashMap::new()
}

#[cfg(target_arch = "wasm32")]
fn parse_named_blobs(blobs: &JsValue) -> std::collections::HashMap<String, Vec<u8>> {
    use wasm_bindgen::JsCast;
    let mut map = std::collections::HashMap::new();
    if blobs.is_undefined() || blobs.is_null() {
        return map;
    }
    if let Ok(obj) = blobs.clone().dyn_into::<js_sys::Object>() {
        for entry in js_sys::Object::entries(&obj).iter() {
            if let Ok(pair) = entry.dyn_into::<js_sys::Array>() {
                if let (Some(key), Ok(arr)) = (
                    pair.get(0).as_string(),
                    pair.get(1).dyn_into::<js_sys::Uint8Array>(),
                ) {
                    map.insert(key, arr.to_vec());
                }
            }
        }
    }
    map
}

// WasmGdbEventLoop removed — see `gdb_process_packet` above for the rationale.
// Restoring this requires `LabwiredTarget` to be implemented for an arch-erased
// CPU type, which is the follow-up tracked alongside Phase 1.

#[cfg(all(test, not(target_arch = "wasm32")))]
mod esp32s3_flash_backing_tests {
    use labwired_core::system::builder::esp32s3_flash_backing_size;

    /// The regression this guards: an ESP-IDF N16R8 image that does not fill
    /// its 16 MiB part. Sizing the backing from the image made RDID report an
    /// 8 MiB chip and the app aborted with
    /// "Detected size(8192k) smaller than the size in the binary image
    /// header(16384k). Probe failed." — before `app_main` ever ran.
    #[test]
    fn n16r8_image_smaller_than_the_part_still_gets_the_parts_capacity() {
        // configs/chips/esp32s3.yaml declares 16384KB.
        let chip = 16 * 1024 * 1024;
        // The Doom merged image: bootloader + partition table + app + a 4 MB
        // WAD at 0x410000 = 8,455,860 bytes.
        assert_eq!(
            esp32s3_flash_backing_size(chip, 8_455_860),
            16 * 1024 * 1024
        );
    }

    /// A chip YAML that understates the part must not truncate a bigger image.
    #[test]
    fn image_longer_than_the_declared_part_is_never_truncated() {
        assert_eq!(
            esp32s3_flash_backing_size(4 * 1024 * 1024, 8_455_860),
            8_455_860
        );
    }

    /// A chip descriptor with no usable flash size still gets the 4 MiB floor.
    #[test]
    fn missing_chip_flash_size_falls_back_to_the_four_mib_floor() {
        assert_eq!(esp32s3_flash_backing_size(0, 0), 4 * 1024 * 1024);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod machine_advance_tests {
    use super::*;
    use std::collections::BTreeSet;

    fn wrap_test_machine<C: Cpu + 'static>(
        cpu: C,
        mut bus: SystemBus,
        arch: MachineFamily,
    ) -> WasmSimulator {
        let uart_sink = Arc::new(Mutex::new(Vec::new()));
        bus.attach_uart_tx_sink(uart_sink.clone(), false);
        let uart_rx_bufs = bus.attach_uart_rx_source();
        let cpu: Box<dyn Cpu> = Box::new(cpu);
        let mut machine = Machine::new(cpu, bus);
        machine.config.peripheral_tick_interval = 64;
        machine.bus.config.peripheral_tick_interval = 64;

        WasmSimulator {
            machine: Some(machine),
            board_io: Vec::new(),
            uart_sink,
            console: ConsoleCapture::new(HostConsole::Undeclared, HostConsole::UsbSerialJtag),
            uart_rx_bufs,
            arch,
            esp32_ipi: None,
            firmware_exit_code: None,
            jit_browser_enabled: false,
            jit_browser_cache: None,
            cosim: None,
            tools: Default::default(),
        }
    }

    fn arm_simulator() -> WasmSimulator {
        let mut bus = SystemBus::new();
        let mut cpu = labwired_core::cpu::CortexM::new();
        for index in 0..64_u64 {
            bus.write_u16(index * 2, 0xBF00).unwrap();
        }
        cpu.set_pc(0);
        wrap_test_machine(cpu, bus, MachineFamily::CortexM)
    }

    fn configured_arm_simulator() -> WasmSimulator {
        let mut bus = SystemBus::new();
        let (mut cpu, _) = configure_cortex_m(&mut bus);
        for index in 0..64_u64 {
            bus.write_u16(index * 2, 0xBF00).unwrap();
        }
        cpu.set_pc(0);
        wrap_test_machine(cpu, bus, MachineFamily::CortexM)
    }

    fn riscv_simulator() -> WasmSimulator {
        let mut bus = SystemBus::new();
        let mut cpu = labwired_core::system::riscv::configure_riscv(&mut bus);
        for index in 0..64_u64 {
            bus.write_u32(index * 4, 0x0000_0013).unwrap();
        }
        cpu.set_pc(0);
        wrap_test_machine(cpu, bus, MachineFamily::RiscV)
    }

    fn xtensa_simulator() -> WasmSimulator {
        let mut bus = SystemBus::new();
        let mut cpu = labwired_core::cpu::XtensaLx7::new();
        for index in 0..64_u64 {
            bus.write_u8(index * 2, 0x3d).unwrap();
            bus.write_u8(index * 2 + 1, 0xf0).unwrap();
        }
        cpu.set_pc(0);
        wrap_test_machine(cpu, bus, MachineFamily::Xtensa)
    }

    fn assert_batch_matches_32_singles(
        build: impl Fn() -> WasmSimulator,
        expected_batch_count: u64,
        expect_peripherals: bool,
    ) {
        let mut singles = build();
        let mut batch = build();

        for _ in 0..32 {
            singles.step_single().expect("single step");
        }
        assert_eq!(batch.step_batch(32).expect("batch step"), 32);

        let singles = singles.machine.as_ref().unwrap();
        let batch = batch.machine.as_ref().unwrap();
        let singles_snapshot = singles.snapshot();
        let batch_snapshot = batch.snapshot();

        assert_eq!(
            serde_json::to_value(&singles_snapshot).unwrap(),
            serde_json::to_value(&batch_snapshot).unwrap()
        );
        assert_eq!(
            serde_json::to_value(singles.cpu.snapshot()).unwrap(),
            serde_json::to_value(batch.cpu.snapshot()).unwrap()
        );
        assert_eq!(singles_snapshot.peripherals, batch_snapshot.peripherals);
        if expect_peripherals {
            assert!(!singles_snapshot.peripherals.is_empty());
            assert!(!batch_snapshot.peripherals.is_empty());
        }
        assert_eq!(singles.total_cycles, batch.total_cycles);
        assert_eq!(singles.bus.current_cycle, batch.bus.current_cycle);
        assert_eq!(singles.cpu.get_pc(), batch.cpu.get_pc());
        assert_ne!(singles.cpu.get_pc(), 0);
        assert_eq!((singles.total_cycles, batch.total_cycles), (32, 32));

        let singles_profile = singles.step_profile();
        let batch_profile = batch.step_profile();
        assert_eq!(singles_profile.cpu_instructions, 32);
        assert_eq!(batch_profile.cpu_instructions, 32);
        assert_eq!(singles_profile.cpu_batches, 32);
        assert_eq!(batch_profile.cpu_batches, expected_batch_count);
        if expected_batch_count == 1 {
            assert!(batch_profile.cpu_batches < batch_profile.cpu_instructions);
        }

        // CPU batch count is intentionally execution-path dependent. Every
        // peripheral-work counter must remain identical across the two paths.
        assert_eq!(
            singles_profile.peripheral_ticks,
            batch_profile.peripheral_ticks
        );
        assert_eq!(
            singles_profile.peripheral_ticked_entries,
            batch_profile.peripheral_ticked_entries
        );
        assert_eq!(
            singles_profile.bus_tick_entries,
            batch_profile.bus_tick_entries
        );
        assert_eq!(
            singles_profile.legacy_tick_entries,
            batch_profile.legacy_tick_entries
        );
    }

    #[test]
    fn arm_batch_matches_32_single_boundaries() {
        assert_batch_matches_32_singles(arm_simulator, 1, false);
    }

    #[test]
    fn configured_arm_batch_matches_32_single_boundaries() {
        // A real Cortex-M topology contains an SCB, and its reset-fidelity rail
        // used to commit one instruction per CPU batch for the life of the bus
        // — so this case expected 32 batches where every other arch expected 1.
        // The rail is now the latch the SCB shares with the core, which cuts
        // the batch only on the instruction that actually writes AIRCR, so a
        // configured Cortex-M batches like everything else.
        //
        // The 32-vs-1 batch count is the ONLY thing that changed. Everything
        // this helper asserts before reaching the count — full machine
        // snapshot, CPU snapshot, peripheral list, total_cycles,
        // bus.current_cycle, PC, and every peripheral-work counter — is still
        // identical between 32 single boundaries and one 32-instruction batch,
        // on a real topology WITH peripherals attached (`expect_peripherals`).
        // That equivalence is the fidelity claim behind the whole change.
        assert_batch_matches_32_singles(configured_arm_simulator, 1, true);
    }

    #[test]
    fn riscv_batch_matches_32_single_boundaries() {
        assert_batch_matches_32_singles(riscv_simulator, 1, false);
    }

    #[test]
    fn xtensa_batch_matches_32_single_boundaries() {
        assert_batch_matches_32_singles(xtensa_simulator, 1, false);
    }

    #[test]
    fn step_batch_profile_schema_is_exact() {
        let value = serde_json::to_value(WasmStepBatchProfile {
            requested_cycles: 1,
            executed_cycles: 2,
            wall_ms: 3.0,
            cycles_per_second: 4.0,
            cpu_instructions: 5,
            cpu_batches: 6,
            peripheral_ticks: 7,
            peripheral_ticked_entries: 8,
            bus_tick_entries: 9,
            legacy_tick_entries: 10,
        })
        .unwrap();
        let actual = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        let expected = [
            "bus_tick_entries",
            "cpu_batches",
            "cpu_instructions",
            "cycles_per_second",
            "executed_cycles",
            "legacy_tick_entries",
            "peripheral_ticked_entries",
            "peripheral_ticks",
            "requested_cycles",
            "wall_ms",
        ]
        .into_iter()
        .collect::<BTreeSet<_>>();

        assert_eq!(actual, expected);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod romboot_tests {
    //! Regression guard for the ESP32-C3 wasm faithful ROM-boot path.
    //!
    //! Exercises the exact browser entry [`WasmSimulator::new_from_config_riscv_romboot`]
    //! on the native test target (a real headless browser isn't available): it
    //! provisions the boot ROM from the two ROM blobs, injects them into the
    //! chip's `rom`/`rom_data` regions, hands the merged flash image to the
    //! shared core builder, resets to `0x4000_0000`, and runs the genuine mask
    //! ROM → 2nd-stage bootloader → `app_main()`. Asserts it reaches the IDF
    //! `Calling app_main()` / "Hello world!" banner. Zero thunks.
    //!
    //! `#[ignore]` because the faithful path spends ~150M steps in the real ROM
    //! before `app_main`; run it in release:
    //!   `cargo test -p labwired-wasm --release romboot -- --ignored --nocapture`
    use super::*;
    use labwired_config::{ChipDescriptor, SystemManifest};
    use std::collections::HashMap;
    use std::path::PathBuf;

    fn root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }

    #[test]
    fn parses_esp32c3_app_segments_from_merged_flash() {
        let mut flash = vec![0xff; ESP32C3_APP_IMAGE_OFFSET + 256];
        let app = ESP32C3_APP_IMAGE_OFFSET;
        flash[app] = ESP_IMAGE_MAGIC;
        flash[app + 1] = 2;
        flash[app + 4..app + 8].copy_from_slice(&0x4200_1234u32.to_le_bytes());

        let mut cursor = app + ESP_IMAGE_HEADER_LEN;
        flash[cursor..cursor + 4].copy_from_slice(&0x3FC8_0010u32.to_le_bytes());
        flash[cursor + 4..cursor + 8].copy_from_slice(&3u32.to_le_bytes());
        cursor += 8;
        flash[cursor..cursor + 3].copy_from_slice(&[1, 2, 3]);
        cursor += 3;

        flash[cursor..cursor + 4].copy_from_slice(&0x4200_2000u32.to_le_bytes());
        flash[cursor + 4..cursor + 8].copy_from_slice(&4u32.to_le_bytes());
        cursor += 8;
        flash[cursor..cursor + 4].copy_from_slice(&[4, 5, 6, 7]);

        let image = esp32c3_app_program_image_from_merged_flash(&flash).expect("parse app image");

        assert_eq!(image.entry_point, 0x4200_1234);
        assert_eq!(image.arch, CoreArch::RiscV);
        assert_eq!(image.segments.len(), 2);
        assert_eq!(image.segments[0].start_addr, 0x3FC8_0010);
        assert_eq!(image.segments[0].data, vec![1, 2, 3]);
        assert_eq!(image.segments[1].start_addr, 0x4200_2000);
        assert_eq!(image.segments[1].data, vec![4, 5, 6, 7]);
    }

    #[test]
    fn rejects_flash_without_esp_app_magic_at_app_offset() {
        let flash = vec![0xff; ESP32C3_APP_IMAGE_OFFSET + ESP_IMAGE_HEADER_LEN];

        let err = esp32c3_app_program_image_from_merged_flash(&flash).unwrap_err();

        assert!(err.contains("bad magic"), "{err}");
    }

    #[test]
    fn parses_esp32c3_bootloader_segments_from_merged_flash() {
        let mut flash = vec![0xff; 128];
        flash[0] = ESP_IMAGE_MAGIC;
        flash[1] = 1;
        flash[4..8].copy_from_slice(&0x4038_0100u32.to_le_bytes());

        let cursor = ESP_IMAGE_HEADER_LEN;
        flash[cursor..cursor + 4].copy_from_slice(&0x4038_0100u32.to_le_bytes());
        flash[cursor + 4..cursor + 8].copy_from_slice(&4u32.to_le_bytes());
        flash[cursor + 8..cursor + 12].copy_from_slice(&[0x13, 0x00, 0x00, 0x00]);

        let image =
            esp32c3_bootloader_program_image_from_merged_flash(&flash).expect("parse bootloader");

        assert_eq!(image.entry_point, 0x4038_0100);
        assert_eq!(image.segments.len(), 1);
        assert_eq!(image.segments[0].start_addr, 0x4038_0100);
        assert_eq!(image.segments[0].data, vec![0x13, 0x00, 0x00, 0x00]);
    }

    #[test]
    #[ignore = "boots the real C3 mask ROM (~150M steps); run with --release --ignored"]
    fn wasm_romboot_reaches_app_main() {
        let manifest_dir = root();
        let chip_yaml =
            std::fs::read_to_string(manifest_dir.join("../../configs/chips/esp32c3.yaml"))
                .expect("read esp32c3 chip yaml");
        let system_yaml =
            std::fs::read_to_string(manifest_dir.join("../../configs/systems/esp32c3-devkit.yaml"))
                .expect("read esp32c3-devkit system yaml");
        let chip: ChipDescriptor = serde_yaml::from_str(&chip_yaml).expect("parse chip yaml");
        let manifest: SystemManifest =
            serde_yaml::from_str(&system_yaml).expect("parse system yaml");

        // The browser fetches these on demand; here we read the vendored ROM
        // bins + the committed IDF hello_world flash image directly.
        let irom = std::fs::read(manifest_dir.join("../core/roms/esp32c3/esp32c3_rom.bin"))
            .expect("read vendored C3 IROM");
        let drom = std::fs::read(manifest_dir.join("../core/roms/esp32c3/esp32c3_drom.bin"))
            .expect("read vendored C3 DROM");
        let flash =
            std::fs::read(manifest_dir.join("tests/fixtures/esp32c3-hello-world-flash.bin"))
                .expect("read C3 hello_world flash image");

        let mut blobs: HashMap<String, Vec<u8>> = HashMap::new();
        blobs.insert("esp32c3_irom".into(), irom);
        blobs.insert("esp32c3_drom".into(), drom);
        blobs.insert("esp32c3_flash".into(), flash);

        let mut sim = WasmSimulator::new_from_config_riscv_romboot(&chip, &manifest, &blobs)
            .expect("construct C3 rom-boot WasmSimulator");

        // Step in batches; stop as soon as the app_main banner appears.
        const BATCH: u32 = 1_000_000;
        const MAX_STEPS: u64 = 300_000_000;
        let mut steps: u64 = 0;
        let mut reached = false;
        while steps < MAX_STEPS {
            sim.step(BATCH).expect("step");
            steps += BATCH as u64;
            let out = String::from_utf8_lossy(&sim.uart_sink.lock().unwrap()).into_owned();
            if out.contains("Hello world!") {
                reached = true;
                eprintln!("reached app_main at ~{steps} steps");
                break;
            }
        }
        let out = String::from_utf8_lossy(&sim.uart_sink.lock().unwrap()).into_owned();
        assert!(
            reached,
            "C3 wasm rom-boot did not reach app_main within {MAX_STEPS} steps.\n\
             --- captured serial ---\n{out}"
        );
        assert!(
            out.contains("Calling app_main()"),
            "expected IDF 'Calling app_main()' banner; got:\n{out}"
        );
    }

    /// Stock Arduino-ESP32 3.x on the ESP32-C6 through the browser entry
    /// (`new_from_config_riscv`), with the mask ROM passed as the `rom` blob;
    /// see `tests/fixtures/esp32c6-stock-arduino-gpio2.md`. The sketch calls
    /// ROM `rtc_get_reset_reason` at step 21 and drives GPIO2 high near cycle
    /// 554,514. Returns whether GPIO2 read high inside the budget.
    fn c6_stock_arduino_gpio2_high(rom: Vec<u8>) -> bool {
        use labwired_core::machine::AdvanceRequest;
        use labwired_core::Bus as _;
        use std::collections::HashMap;
        use std::path::Path;

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let chip: ChipDescriptor = serde_yaml::from_str(
            &std::fs::read_to_string(root.join("configs/chips/esp32c6.yaml")).unwrap(),
        )
        .unwrap();
        let manifest: SystemManifest = serde_yaml::from_str(
            &std::fs::read_to_string(root.join("configs/systems/esp32c6-devkitc.yaml")).unwrap(),
        )
        .unwrap();
        let fw = std::fs::read(root.join("tests/fixtures/esp32c6-stock-arduino-gpio2.elf"))
            .expect("read stock Arduino C6 ELF");
        let mut blobs: HashMap<String, Vec<u8>> = HashMap::new();
        blobs.insert("rom".into(), rom);

        let mut sim = WasmSimulator::new_from_config_riscv(&chip, &manifest, &fw, &blobs)
            .expect("construct C6 WasmSimulator");
        let m = sim.machine.as_mut().unwrap();
        // GPIO_OUT_REG (GPIO base 0x6009_1000 + 0x04), bit 2.
        const GPIO_OUT: u64 = 0x6009_1004;
        for _ in 0..40 {
            // Machine-level advance: a fault is a core error here, and a
            // `JsValue` cannot be built off wasm32.
            if m.advance(AdvanceRequest::run(Some(50_000))).is_err() {
                return false;
            }
            if m.bus.read_u32(GPIO_OUT).unwrap() & (1 << 2) != 0 {
                return true;
            }
        }
        false
    }

    #[test]
    fn esp32c6_stock_arduino_elf_boots_with_rom_blob() {
        let rom = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../core/roms/esp32c6/esp32c6_rom.bin"),
        )
        .expect("read vendored C6 ROM");
        assert!(
            c6_stock_arduino_gpio2_high(rom),
            "GPIO2 stayed low for 2,000,000 cycles"
        );
    }

    /// Negative control: a zero ROM window never reaches `setup()`.
    #[test]
    fn esp32c6_stock_arduino_elf_needs_the_rom_blob() {
        assert!(
            !c6_stock_arduino_gpio2_high(vec![0; 16]),
            "GPIO2 went high with a zero ROM window"
        );
    }

    /// Decisive proof the browser OLED lab paints: boot the curated
    /// `esp32c3-oled-demo` IDF flash image FAITHFULLY through the real mask ROM
    /// (the exact browser entry `new_from_config_riscv_romboot`), let the
    /// firmware's register-level SSD1306 driver run, then read the panel's
    /// GDDRAM back through the same `get_ssd1306_framebuffer` accessor the
    /// playground/embed uses and assert a non-trivial number of pixels are lit.
    ///
    /// Zero thunks: every lit pixel is a byte the firmware pushed via a genuine
    /// I²C transaction the simulated C3 command-list controller executed against
    /// the attached SSD1306 model. No hardcoded PCs, no faked framebuffer.
    ///
    /// `#[ignore]` for the same reason as the app_main guard (~150M ROM steps);
    /// run with:
    ///   `cargo test -p labwired-wasm --release romboot_oled -- --ignored --nocapture`
    #[test]
    #[ignore = "boots the real C3 mask ROM then paints the OLED; run with --release --ignored"]
    fn wasm_romboot_oled_paints() {
        let manifest_dir = root();
        let chip_yaml =
            std::fs::read_to_string(manifest_dir.join("../../configs/chips/esp32c3.yaml"))
                .expect("read esp32c3 chip yaml");
        let system_yaml = std::fs::read_to_string(
            manifest_dir.join("../../configs/systems/esp32c3-oled-demo.yaml"),
        )
        .expect("read esp32c3-oled-demo system yaml");
        let chip: ChipDescriptor = serde_yaml::from_str(&chip_yaml).expect("parse chip yaml");
        let manifest: SystemManifest =
            serde_yaml::from_str(&system_yaml).expect("parse system yaml");

        let irom = std::fs::read(manifest_dir.join("../core/roms/esp32c3/esp32c3_rom.bin"))
            .expect("read vendored C3 IROM");
        let drom = std::fs::read(manifest_dir.join("../core/roms/esp32c3/esp32c3_drom.bin"))
            .expect("read vendored C3 DROM");
        let flash = std::fs::read(manifest_dir.join("tests/fixtures/esp32c3-oled-demo-flash.bin"))
            .expect("read C3 OLED demo flash image");

        let mut blobs: HashMap<String, Vec<u8>> = HashMap::new();
        blobs.insert("esp32c3_irom".into(), irom);
        blobs.insert("esp32c3_drom".into(), drom);
        blobs.insert("esp32c3_flash".into(), flash);

        let mut sim = WasmSimulator::new_from_config_riscv_romboot(&chip, &manifest, &blobs)
            .expect("construct C3 rom-boot WasmSimulator");

        // Step until the OLED framebuffer holds a non-trivial picture. The
        // firmware paints once shortly after app_main; poll the same accessor
        // the playground uses.
        const BATCH: u32 = 1_000_000;
        const MAX_STEPS: u64 = 300_000_000;
        // "LabWired" + "OLED LAB C3" + frame + bar lights well over this many.
        const MIN_LIT: usize = 400;
        let mut steps: u64 = 0;
        let mut lit = 0usize;
        let mut painted = false;
        while steps < MAX_STEPS {
            sim.step(BATCH).expect("step");
            steps += BATCH as u64;
            if let Ok(fb) = sim.get_ssd1306_framebuffer("oled") {
                lit = fb.iter().map(|b| b.count_ones() as usize).sum();
                if lit >= MIN_LIT {
                    painted = true;
                    eprintln!("OLED painted: {lit} lit pixels at ~{steps} steps");
                    break;
                }
            }
        }
        let out = String::from_utf8_lossy(&sim.uart_sink.lock().unwrap()).into_owned();
        assert!(
            painted,
            "C3 OLED lab did not paint (>= {MIN_LIT} lit pixels) within {MAX_STEPS} steps; \
             last count = {lit}.\n--- captured serial ---\n{out}"
        );
    }

    /// Accelerated C3 flash shares must still run the real app image and paint
    /// attached devices. This skips the mask-ROM replay, but does not fake the
    /// OLED: pixels must come from firmware I2C writes into the SSD1306 model.
    ///
    /// Uses `step_batch` (browser worker path via `Machine::run`), not per-insn
    /// `step`, and applies the same tick + idle-FF policy the playground sets
    /// after `recommended_tick_interval()`.
    #[test]
    #[ignore = "browser-path C3 fast-start paint; run with --release --ignored --nocapture"]
    fn wasm_c3_flash_fast_start_oled_paints_quickly() {
        let (mut sim, rec_tick) = c3_browser_fast_start_sim();
        apply_browser_c3_policy(&mut sim, rec_tick);

        const BATCH: u32 = 2_000_000;
        const MAX_STEPS: u64 = 80_000_000;
        const MIN_LIT: usize = 400;
        let mut steps: u64 = 0;
        let mut lit = 0usize;
        let t0 = std::time::Instant::now();
        while steps < MAX_STEPS {
            let n = sim.step_batch(BATCH).expect("step_batch");
            assert!(n > 0, "step_batch returned 0 executed cycles (MCU stuck?)");
            steps += n as u64;
            if let Ok(fb) = sim.get_ssd1306_framebuffer("oled") {
                lit = fb.iter().map(|b| b.count_ones() as usize).sum();
                if lit >= MIN_LIT {
                    // Framebuffer path is the browser OLED door
                    // (`display_artifact` → external_devices id "oled"). Serial
                    // can lag one idle-FF window behind the I²C paint on the
                    // fast-start path — drain a few more batches so the app's
                    // "OLED painted" log reaches the UART sink before we assert.
                    let mut out =
                        String::from_utf8_lossy(&sim.uart_sink.lock().unwrap()).into_owned();
                    for _ in 0..8 {
                        if out.contains("oled-lab") || out.contains("OLED painted") {
                            break;
                        }
                        let n = sim.step_batch(BATCH).expect("step_batch drain");
                        steps += n as u64;
                        out = String::from_utf8_lossy(&sim.uart_sink.lock().unwrap()).into_owned();
                    }
                    assert!(
                        out.contains("oled-lab") || out.contains("OLED painted"),
                        "C3 flash fast-start painted (lit={lit}) but did not capture app serial; \
                         captured serial:\n{out}"
                    );
                    eprintln!(
                        "browser-path OLED painted: lit={lit} device_cycles={steps} \
                         rec_tick={rec_tick} wall={:.2}s",
                        t0.elapsed().as_secs_f64()
                    );
                    return;
                }
            }
        }

        let out = String::from_utf8_lossy(&sim.uart_sink.lock().unwrap()).into_owned();
        panic!(
            "C3 flash fast-start did not paint OLED (>= {MIN_LIT} lit pixels) within \
             {MAX_STEPS} steps; last count = {lit}.\n--- captured serial ---\n{out}"
        );
    }

    /// Pre-deploy gate: browser C3 path must stay healthy for **several
    /// device-seconds** after paint (no hang, cycles advance, framebuffer
    /// stays lit, serial remains readable). Mirrors worker `step_batch` +
    /// tick-512 + idle FF — not the slow per-instruction `step` API.
    #[test]
    #[ignore = "multi-second browser-path smoke; run with --release --ignored --nocapture"]
    fn wasm_c3_browser_path_runs_few_device_seconds() {
        let (mut sim, rec_tick) = c3_browser_fast_start_sim();
        apply_browser_c3_policy(&mut sim, rec_tick);
        assert!(
            rec_tick >= 64,
            "walk-free C3 should recommend a batched tick interval, got {rec_tick}"
        );

        // 160 MHz silicon: 3 device-seconds ≈ 480e6 cycles. With idle FF the
        // host wall is much shorter; without it this is still a hard progress
        // + stability gate.
        const DEVICE_SECONDS: f64 = 3.0;
        const CPU_HZ: f64 = 160_000_000.0;
        const TARGET_CYCLES: u64 = (DEVICE_SECONDS * CPU_HZ) as u64;
        const BATCH: u32 = 4_000_000;
        const MIN_LIT: usize = 400;

        let t0 = std::time::Instant::now();
        let mut total: u64 = 0;
        let mut lit_at_paint = 0usize;
        let mut painted = false;

        while total < TARGET_CYCLES {
            let n = sim
                .step_batch(BATCH)
                .unwrap_or_else(|e| panic!("step_batch failed at cycle {total}: {e:?}"));
            assert!(
                n > 0,
                "step_batch executed 0 cycles at total={total} — MCU not advancing"
            );
            total += n as u64;

            if let Ok(fb) = sim.get_ssd1306_framebuffer("oled") {
                let lit = fb.iter().map(|b| b.count_ones() as usize).sum::<usize>();
                if !painted && lit >= MIN_LIT {
                    painted = true;
                    lit_at_paint = lit;
                    eprintln!(
                        "paint @ device_cycles={total} lit={lit} wall={:.2}s",
                        t0.elapsed().as_secs_f64()
                    );
                }
                // After paint, framebuffer must not collapse to empty.
                if painted {
                    assert!(
                        lit >= MIN_LIT / 4,
                        "framebuffer collapsed after paint: lit={lit} at cycle {total}"
                    );
                }
            }
        }

        let wall = t0.elapsed().as_secs_f64();
        let out = String::from_utf8_lossy(&sim.uart_sink.lock().unwrap()).into_owned();
        let skipped = sim.idle_fast_forward_cycles_skipped();
        let mips = total as f64 / wall / 1.0e6;
        eprintln!(
            "browser-path multi-second: device_cycles={total} (~{DEVICE_SECONDS}s @ 160MHz) \
             wall={wall:.2}s host_MIPS={mips:.1} rec_tick={rec_tick} idle_ff_skipped={skipped} \
             painted={painted} lit_at_paint={lit_at_paint}"
        );
        eprintln!(
            "serial tail (last 800 chars):\n{}",
            out.chars()
                .rev()
                .take(800)
                .collect::<String>()
                .chars()
                .rev()
                .collect::<String>()
        );

        assert!(
            painted,
            "must paint OLED within {DEVICE_SECONDS} device-seconds; serial:\n{out}"
        );
        assert!(
            total >= TARGET_CYCLES,
            "must advance at least {TARGET_CYCLES} device cycles"
        );
        // Sanity: host must make progress (not deadlocked / near-zero MIPS).
        assert!(
            mips > 1.0,
            "host throughput too low ({mips:.3} MIPS) — web MCU effectively not running"
        );
    }

    // Regression guard for the prod bug where the browser's C3 flash-fast-start
    // boot path never attached the WiFi medium (only the slow rom-boot path did),
    // so `WiFi.begin()` timed out on app.labwired.com while the CLI (rom-boot)
    // associated. Drives the EXACT browser path — fast-start ctor + wifi_ap
    // manifest + recommended (512) tick interval + idle fast-forward — against a
    // real Arduino WiFi flash (esp32c3-wifi-stats-flash.bin, the LBC3.1 sketch
    // built with pio). Must reach STA CONNECTED, exercising the real 802.11 →
    // DHCP association through the modeled AP (no thunks).
    #[test]
    fn browser_c3_fast_start_wifi_associates() {
        // Hermetic body: live API numbers move; this gate pins the long JSON
        // that exercises the UART TX-FIFO path (165-byte body → PANEL UPDATED).
        labwired_core::peripherals::esp32c3::virtual_wifi::set_public_stats_body(Some(
            br#"{"generated_at":"2026-07-24T19:39:15.804Z","window_days":90,"boards_supported":9,"parts_supported":82,"labs_opened":69,"simulations_run":3200,"active_sessions":4900}"#
                .to_vec(),
        ));
        struct ClearStats;
        impl Drop for ClearStats {
            fn drop(&mut self) {
                labwired_core::peripherals::esp32c3::virtual_wifi::set_public_stats_body(None);
            }
        }
        let _clear = ClearStats;

        let manifest_dir = root();
        let flash_path = manifest_dir.join("tests/fixtures/esp32c3-wifi-stats-flash.bin");
        let chip: ChipDescriptor = serde_yaml::from_str(
            &std::fs::read_to_string(manifest_dir.join("../../configs/chips/esp32c3.yaml"))
                .expect("chip yaml"),
        )
        .expect("parse chip");
        // A system manifest WITH a wifi_ap block — exactly what the playground
        // emits for a diagram carrying a `wifi-ap` component.
        let manifest: SystemManifest = serde_yaml::from_str(
            "name: \"lbc31-wifi\"\nchip: \"esp32c3.yaml\"\nwifi_ap:\n  ssid: \"labwired-ap\"\n  ip: \"192.168.4.1\"\n  serves: \"labwired-stats\"\nexternal_devices: []\nboard_io: []\n",
        )
        .expect("parse system with wifi_ap");

        let mut blobs: HashMap<String, Vec<u8>> = HashMap::new();
        blobs.insert(
            "esp32c3_irom".into(),
            std::fs::read(manifest_dir.join("../core/roms/esp32c3/esp32c3_rom.bin")).expect("irom"),
        );
        blobs.insert(
            "esp32c3_drom".into(),
            std::fs::read(manifest_dir.join("../core/roms/esp32c3/esp32c3_drom.bin"))
                .expect("drom"),
        );
        blobs.insert(
            "esp32c3_flash".into(),
            std::fs::read(&flash_path).expect("wifi flash"),
        );
        // The marker the playground injects → dispatcher picks the fast-start
        // ctor (the browser default, the path that lacked WiFi attach).
        blobs.insert(crate::ESP32C3_FLASH_FAST_START_BLOB.to_string(), Vec::new());

        let mut sim = WasmSimulator::new_from_config_riscv_flash_fastboot(&chip, &manifest, &blobs)
            .expect("build fast-start C3 sim");
        let rec = sim.recommended_tick_interval();
        eprintln!("recommended_tick_interval = {rec}");
        apply_browser_c3_policy(&mut sim, rec);

        // Run the whole device pipeline: associate → DHCP → TCP → HTTP fetch of
        // the AP's /v1/public-stats → parse → repaint the e-paper panel. The
        // success line is `PANEL UPDATED` AFTER `PARSED`, not the arrival of
        // the body: stopping at the body is what let the UART-wedge bug ship.
        // The sketch's `HTTP BODY:` line is 165 bytes, longer than the C3's
        // 128-byte TX FIFO, so this only completes if the UART model reports
        // real FIFO occupancy and raises TXFIFO_EMPTY (see
        // `peripherals::esp32c3::uart`). Without that the device wedges here
        // forever with the panel still reading "FETCHING STATS".
        let mut total: u64 = 0;
        let mut fetched = false;
        let mut painted = false;
        while total < 24_000_000_000 {
            let n = sim.step_batch(2_000_000).expect("step");
            if n == 0 {
                break;
            }
            total += u64::from(n);
            let out = String::from_utf8_lossy(&sim.uart_sink.lock().unwrap()).into_owned();
            // The AP serves the stats snapshot (boards_supported:9); the LBC3.1
            // sketch logs the fetched JSON body verbatim.
            fetched |= out.contains("boards_supported");
            // The sketch prints PARSED once the body is decoded, then repaints
            // the panel and prints PANEL UPDATED — the third one is the stats
            // paint (boot splash and "FETCHING STATS" are the first two).
            if let Some(parsed_at) = out.find("PARSED boards=") {
                if out[parsed_at..].contains("PANEL UPDATED") {
                    painted = true;
                    break;
                }
            }
            if out.contains("WiFi connect timeout")
                || out.contains("stats fetch failed")
                || out.contains("STATS FETCH FAILED")
            {
                break;
            }
        }
        let out = String::from_utf8_lossy(&sim.uart_sink.lock().unwrap()).into_owned();
        eprintln!("--- serial ---\n{out}\n--- end ({total} cycles) ---");
        assert!(
            out.contains("STA CONNECTED"),
            "C3 must associate to the wifi-ap on the fast-start (browser) path"
        );
        assert!(
            fetched,
            "C3 must fetch /v1/public-stats over the modeled AP (full pipeline) on fast-start"
        );
        // The whole 165-byte body must make it out of the UART, not just the
        // first FIFO-full of it.
        assert!(
            out.contains("\"active_sessions\":4900}"),
            "the full stats body must reach the console — a truncated line means \
             the TX FIFO never drained; serial:\n{out}"
        );
        assert!(
            painted,
            "C3 must parse the stats and repaint the panel — the device is only \
             'working' once the panel shows the numbers; serial:\n{out}"
        );
    }

    #[test]
    fn c3_flash_fast_start_uses_rom_reset_stack() {
        // Reset ROM at 0x4000_1edc: auipc sp, 0xffcdd; addi sp, sp, -0x7cc.
        // Lock the provenance to the actual vendored ROM, not a guessed RAM top.
        let rom = std::fs::read(root().join("../core/roms/esp32c3/esp32c3_rom.bin"))
            .expect("read vendored C3 ROM");
        assert_eq!(
            &rom[0x1edc..0x1ee4],
            &[0x17, 0xd1, 0xcd, 0xff, 0x13, 0x01, 0x41, 0x83]
        );
        let (mut sim, _) = c3_browser_fast_start_sim();
        assert_eq!(sim.get_register(2).unwrap(), 0x3fcd_e710);
        let cache_ptr = sim.read_memory(0x3fcd_ffd4, 4).unwrap();
        let ops_ptr = sim.read_memory(0x3fcd_fffc, 4).unwrap();
        assert_ne!(
            cache_ptr,
            vec![0; 4],
            "ROM cache pointer must be initialized"
        );
        assert_ne!(ops_ptr, vec![0; 4], "ROM ops pointer must be initialized");
        // A machine error after partial progress is returned as the elapsed
        // count; require the entire budget, allowing cycle-count overshoot.
        assert!(sim.step_batch(100_000).expect("bootloader executes") >= 100_000);
        assert_eq!(sim.read_memory(0x3fcd_ffd4, 4).unwrap(), cache_ptr);
        assert_eq!(sim.read_memory(0x3fcd_fffc, 4).unwrap(), ops_ptr);
    }

    fn c3_browser_fast_start_sim() -> (WasmSimulator, u32) {
        let manifest_dir = root();
        let chip_yaml =
            std::fs::read_to_string(manifest_dir.join("../../configs/chips/esp32c3.yaml"))
                .expect("read esp32c3 chip yaml");
        let system_yaml = std::fs::read_to_string(
            manifest_dir.join("../../configs/systems/esp32c3-oled-demo.yaml"),
        )
        .expect("read esp32c3-oled-demo system yaml");
        let chip: ChipDescriptor = serde_yaml::from_str(&chip_yaml).expect("parse chip yaml");
        let manifest: SystemManifest =
            serde_yaml::from_str(&system_yaml).expect("parse system yaml");

        let irom = std::fs::read(manifest_dir.join("../core/roms/esp32c3/esp32c3_rom.bin"))
            .expect("read vendored C3 IROM");
        let drom = std::fs::read(manifest_dir.join("../core/roms/esp32c3/esp32c3_drom.bin"))
            .expect("read vendored C3 DROM");
        let flash = std::fs::read(manifest_dir.join("tests/fixtures/esp32c3-oled-demo-flash.bin"))
            .expect("read C3 OLED demo flash image");

        let mut blobs: HashMap<String, Vec<u8>> = HashMap::new();
        blobs.insert("esp32c3_irom".into(), irom);
        blobs.insert("esp32c3_drom".into(), drom);
        blobs.insert("esp32c3_flash".into(), flash);
        // Same marker blob playground injects for fast-start selection.
        blobs.insert(crate::ESP32C3_FLASH_FAST_START_BLOB.to_string(), Vec::new());

        let mut sim = WasmSimulator::new_from_config_riscv_flash_fastboot(&chip, &manifest, &blobs)
            .expect("construct C3 flash fast-start WasmSimulator (browser path)");
        let rec = sim.recommended_tick_interval();
        (sim, rec)
    }

    fn apply_browser_c3_policy(sim: &mut WasmSimulator, rec_tick: u32) {
        sim.set_peripheral_tick_interval(rec_tick);
        sim.set_idle_fast_forward_enabled(true);
    }
}

/// Browser-path speed and timing harness for a CCOUNT-timed ESP32 sketch
/// (the four-servo drawing-robot trajectory, share d26Wk2eXNiFS). Runs the
/// same `WasmSimulator` calls the playground makes, natively, and prints wall
/// time per simulated second plus the servo pulse widths. Needs the ELF:
/// `LABWIRED_SERVO_TRAJECTORY_ELF=... cargo test --release -p labwired-wasm
/// servo_trajectory_browser_path -- --ignored --nocapture`.
#[cfg(all(test, not(target_arch = "wasm32")))]
mod esp32_servo_trajectory_harness {
    use super::*;
    use labwired_core::logic_capture::LogicSource;
    use std::time::Instant;

    pub(crate) struct Run {
        pub wall_s: f64,
        pub sim_s: f64,
        pub skipped: u64,
        pub poll_skipped: u64,
        pub poll_skips: u64,
        pub deferred: u64,
        /// Per channel: (rise cycle, fall cycle) pairs.
        pub pulses: Vec<Vec<(u64, u64)>>,
        pub done_cycle: Option<u64>,
    }

    pub(crate) fn run(fw: &[u8], ff: bool, sim_cycles: u64) -> Run {
        let sys = std::fs::read_to_string("../../configs/systems/esp32-wroom-32.yaml").unwrap();
        let chip = std::fs::read_to_string("../../configs/chips/esp32.yaml").unwrap();
        let mut sim = WasmSimulator::new_from_config(&sys, &chip, fw, JsValue::NULL)
            .expect("new_from_config");
        sim.install_arduino_esp32_quirks(fw).expect("quirks");
        sim.set_idle_fast_forward_enabled(ff);
        let rec = sim.recommended_tick_interval();
        sim.set_peripheral_tick_interval(rec);
        let pins = [25u8, 26, 27, 33, 23];
        {
            let m = sim.machine.as_mut().unwrap();
            let gpio = m.bus.find_peripheral_index_by_name("gpio").expect("gpio");
            let refs: Vec<_> = pins
                .iter()
                .map(|p| Some(LogicSource::pad(gpio, *p)))
                .collect();
            m.logic_watch(&refs);
        }
        let start = Instant::now();
        let mut edges = Vec::new();
        let mut cursor = 0;
        loop {
            sim.step_with_esp32_aids(2_000_000).expect("step");
            let m = sim.machine.as_mut().unwrap();
            let batch = m.logic_read_edges(cursor);
            cursor = batch.cursor;
            edges.extend(batch.edges);
            if m.total_cycles >= sim_cycles {
                break;
            }
        }
        let wall_s = start.elapsed().as_secs_f64();
        let m = sim.machine.as_ref().unwrap();
        let mut pulses = vec![Vec::new(); 4];
        let mut rise = [None; 4];
        let mut done_cycle = None;
        for e in &edges {
            let ch = e.ch as usize;
            if ch == 4 {
                if e.value && done_cycle.is_none() {
                    done_cycle = Some(e.cycle);
                }
                continue;
            }
            if e.value {
                rise[ch] = Some(e.cycle);
            } else if let Some(r) = rise[ch].take() {
                pulses[ch].push((r, e.cycle));
            }
        }
        Run {
            wall_s,
            sim_s: m.total_cycles as f64 / 240e6,
            skipped: m.idle_fast_forward_cycles_skipped,
            poll_skipped: m.poll_loop_cycles_skipped,
            poll_skips: m.poll_loop_skips,
            deferred: m.poll_loop_cycles_deferred,
            pulses,
            done_cycle,
        }
    }

    #[test]
    #[ignore = "needs LABWIRED_SERVO_TRAJECTORY_ELF; a measurement harness, not a gate"]
    fn servo_trajectory_browser_path() {
        let path = std::env::var("LABWIRED_SERVO_TRAJECTORY_ELF")
            .expect("set LABWIRED_SERVO_TRAJECTORY_ELF");
        let fw = std::fs::read(path).unwrap();
        let cycles: u64 = std::env::var("LABWIRED_SERVO_SIM_CYCLES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(240_000_000);
        let ff = std::env::var("LABWIRED_SERVO_FF").as_deref() != Ok("0");
        let r = run(&fw, ff, cycles);
        eprintln!(
            "SERVO ff={ff} wall={:.2}s sim={:.3}s ratio={:.3}x skipped={} poll_skipped={} poll_skips={} deferred={} done_cycle={:?}",
            r.wall_s,
            r.sim_s,
            r.sim_s / r.wall_s,
            r.skipped,
            r.poll_skipped,
            r.poll_skips,
            r.deferred,
            r.done_cycle
        );
        for (ch, p) in r.pulses.iter().enumerate() {
            let widths: Vec<f64> = p.iter().map(|(a, b)| (b - a) as f64 / 240.0).collect();
            let periods: Vec<f64> = p
                .windows(2)
                .map(|w| (w[1].0 - w[0].0) as f64 / 240.0)
                .collect();
            eprintln!(
                "SERVO ch{ch} n={} widths_us={:?} periods_us(first 5)={:?}",
                p.len(),
                widths,
                &periods[..periods.len().min(5)]
            );
        }
        if let Ok(out) = std::env::var("LABWIRED_SERVO_OUT") {
            let json: Vec<Vec<(u64, u64)>> = r.pulses.clone();
            std::fs::write(out, format!("{:?}\n{:?}", json, r.done_cycle)).unwrap();
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod esp32_classic_aids_stability_tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Instant;

    fn ereader_elf_bytes() -> Option<Vec<u8>> {
        let mut candidates = Vec::new();
        if let Ok(p) = std::env::var("LABWIRED_EREADER_ELF") {
            candidates.push(PathBuf::from(p));
        }
        // cargo test -p labwired-wasm CWD is crates/wasm
        candidates.push(PathBuf::from(
            "../../../packages/playground/public/wasm/demo-labwired-ereader.elf",
        ));
        candidates.push(PathBuf::from(
            "../../packages/playground/public/wasm/demo-labwired-ereader.elf",
        ));
        candidates
            .into_iter()
            .find(|p| p.exists())
            .and_then(|p| std::fs::read(p).ok())
    }

    fn system_yaml() -> String {
        // Prefer monorepo config; fall back to minimal inline.
        let paths = [
            PathBuf::from("../../../core/configs/systems/esp32-wroom-epaper.yaml"),
            PathBuf::from("../../configs/systems/esp32-wroom-epaper.yaml"),
            PathBuf::from("../configs/systems/esp32-wroom-epaper.yaml"),
        ];
        for p in paths {
            if let Ok(s) = std::fs::read_to_string(&p) {
                return s;
            }
        }
        // Must stay byte-compatible with configs/systems/esp32-wroom-epaper.yaml
        // — the ereader ELF is a GxEPD2_290_C90c build, which emits SSD1680
        // opcodes. epaper_twin_single_source.rs fails if this copy drifts.
        r#"
name: "esp32-wroom-epaper"
chip: "esp32"
external_devices:
  - id: "epaper"
    type: "ssd1680_tricolor_290"
    connection: "spi3"
    config:
      cs_pin: "GPIO5"
      dc_pin: "GPIO17"
"#
        .to_string()
    }

    fn chip_yaml() -> String {
        let paths = [
            PathBuf::from("../../../core/configs/chips/esp32.yaml"),
            PathBuf::from("../../configs/chips/esp32.yaml"),
            PathBuf::from("../configs/chips/esp32.yaml"),
        ];
        for p in paths {
            if let Ok(s) = std::fs::read_to_string(&p) {
                return s;
            }
        }
        panic!("esp32.yaml not found for wasm aids stability test");
    }

    fn dump(sim: &WasmSimulator, label: &str) {
        let pc0 = sim.get_pc().expect("machine present");
        let sec_pc = sim
            .machine
            .as_ref()
            .and_then(|m| m.cpu_secondary.as_ref())
            .map(|c| c.get_pc())
            .unwrap_or(0);
        let parked0 = sim
            .machine
            .as_ref()
            .map(|m| m.cpu.is_parked_idle())
            .unwrap_or(false);
        let parked1 = sim
            .machine
            .as_ref()
            .and_then(|m| m.cpu_secondary.as_ref())
            .map(|c| c.is_parked_idle())
            .unwrap_or(false);
        let skipped = sim.idle_fast_forward_cycles_skipped();
        eprintln!(
            "{label}: pc0={pc0:#010x} parked0={parked0} pc1={sec_pc:#010x} parked1={parked1} skipped={skipped}"
        );
    }

    /// Exact browser entry: new_from_config + install_arduino_esp32_quirks +
    /// step_with_esp32_aids (currently dual-core → N× single).
    #[test]
    fn wasm_simulator_ereader_aids_idle_ff_does_not_fault() {
        let Some(fw) = ereader_elf_bytes() else {
            eprintln!("[skip] no ereader elf");
            return;
        };
        let mut sim =
            WasmSimulator::new_from_config(&system_yaml(), &chip_yaml(), &fw, JsValue::NULL)
                .expect("new_from_config esp32");
        sim.install_arduino_esp32_quirks(&fw)
            .expect("install quirks");
        sim.set_idle_fast_forward_enabled(true);
        let rec = sim.recommended_tick_interval();
        sim.set_peripheral_tick_interval(rec);

        let target_batches = 40u32; // 40 * 50k = 2M single-steps via aids
        let batch = 50_000u32;
        let t0 = Instant::now();
        for i in 0..target_batches {
            match sim.step_with_esp32_aids(batch) {
                Ok(()) => {}
                Err(e) => {
                    let msg = e.as_string().unwrap_or_else(|| format!("{e:?}"));
                    dump(&sim, &format!("FAIL batch={i} err={msg}"));
                    // Dispose safety: free/drop after error must not panic.
                    drop(sim);
                    panic!("step_with_esp32_aids fault at batch {i}: {msg}");
                }
            }
            if i % 5 == 0 {
                dump(&sim, &format!("progress batch={i}"));
            }
        }
        let wall = t0.elapsed().as_secs_f64();
        let cycles = u64::from(target_batches) * u64::from(batch);
        eprintln!(
            "OK aids: cycles={cycles} wall={wall:.3}s mips={:.3} skipped={}",
            (cycles as f64 / wall) / 1e6,
            sim.idle_fast_forward_cycles_skipped()
        );
        dump(&sim, "final");
        drop(sim);
    }

    /// Preferred path after the PR-I fix: dual-core aids should use batched
    /// AdvanceRequest::run so idle FF can engage.
    #[test]
    fn wasm_simulator_ereader_batch_run_idle_ff() {
        let Some(fw) = ereader_elf_bytes() else {
            eprintln!("[skip] no ereader elf");
            return;
        };
        let mut sim =
            WasmSimulator::new_from_config(&system_yaml(), &chip_yaml(), &fw, JsValue::NULL)
                .expect("new_from_config");
        sim.install_arduino_esp32_quirks(&fw).expect("quirks");
        sim.set_idle_fast_forward_enabled(true);
        let rec = sim.recommended_tick_interval();
        sim.set_peripheral_tick_interval(rec);

        // Drive Machine::advance(run) directly through step_batch — once aids
        // routes dual-core here, this is the browser path.
        let t0 = Instant::now();
        let mut done = 0u32;
        let target = 5_000_000u32;
        while done < target {
            let n = 200_000u32.min(target - done);
            match sim.step_batch(n) {
                Ok(e) => {
                    done = done.saturating_add(e.max(1));
                }
                Err(e) => {
                    let msg = e.as_string().unwrap_or_else(|| format!("{e:?}"));
                    dump(&sim, &format!("FAIL step_batch done={done} err={msg}"));
                    drop(sim);
                    panic!("step_batch fault: {msg}");
                }
            }
        }
        let wall = t0.elapsed().as_secs_f64();
        eprintln!(
            "OK step_batch: done={done} wall={wall:.3}s mips={:.3} skipped={}",
            (done as f64 / wall) / 1e6,
            sim.idle_fast_forward_cycles_skipped()
        );
        dump(&sim, "final");
        assert!(
            sim.idle_fast_forward_cycles_skipped() > 0,
            "idle FF should engage on waiti while primary parks"
        );
        drop(sim);
    }

    /// The browser boot path must read the partition table and bring up NVS,
    /// as the CLI path does (`crates/core/tests/e2e_labwired_ereader.rs`).
    /// Before the browser ran the real esp_flash driver and seeded
    /// `g_rom_flashchip`, every classic-ESP32 lab printed these two lines.
    #[test]
    fn wasm_simulator_ereader_boot_finds_nvs_and_coredump_partitions() {
        let Some(fw) = ereader_elf_bytes() else {
            eprintln!("[skip] no ereader elf");
            return;
        };
        let mut sim =
            WasmSimulator::new_from_config(&system_yaml(), &chip_yaml(), &fw, JsValue::NULL)
                .expect("new_from_config");
        sim.install_arduino_esp32_quirks(&fw).expect("quirks");
        sim.set_idle_fast_forward_enabled(true);
        let rec = sim.recommended_tick_interval();
        sim.set_peripheral_tick_interval(rec);
        let mut uart = Vec::new();
        for _ in 0..20 {
            sim.step_with_esp32_aids(1_000_000).expect("step");
            uart.extend(sim.drain_uart_output());
        }
        let text = String::from_utf8_lossy(&uart);
        assert!(
            !text.is_empty(),
            "the ereader prints its own markers; empty serial means the boot did not run"
        );
        for bad in ["Failed to initialize NVS", "No core dump partition found"] {
            assert!(
                !text.contains(bad),
                "browser boot printed {bad:?}. Serial:\n{text}"
            );
        }
    }

    /// PR-I: sequential WasmSimulator sessions in one process must not inherit
    /// the prior session's fake timer / APPCPU TLS and fault at ~0x33xxxx.
    #[test]
    fn wasm_simulator_ereader_sequential_rerun_does_not_fault() {
        let Some(fw) = ereader_elf_bytes() else {
            eprintln!("[skip] no ereader elf");
            return;
        };
        for label in ["A", "B", "C"] {
            let mut sim =
                WasmSimulator::new_from_config(&system_yaml(), &chip_yaml(), &fw, JsValue::NULL)
                    .expect("new_from_config");
            sim.install_arduino_esp32_quirks(&fw).expect("quirks");
            sim.set_idle_fast_forward_enabled(true);
            let rec = sim.recommended_tick_interval();
            sim.set_peripheral_tick_interval(rec);
            match sim.step_with_esp32_aids(2_000_000) {
                Ok(()) => {
                    eprintln!(
                        "OK session {label}: skipped={}",
                        sim.idle_fast_forward_cycles_skipped()
                    );
                }
                Err(e) => {
                    let msg = e.as_string().unwrap_or_else(|| format!("{e:?}"));
                    dump(&sim, &format!("FAIL session={label} err={msg}"));
                    drop(sim);
                    panic!("session {label} fault: {msg}");
                }
            }
            drop(sim);
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod console_tap_tests {
    //! THE TWIN MUST TAP THE CONSOLE THE BOARD'S CABLE IS ON.
    //!
    //! An ESP32-C3 has two consoles: UART0 and its own USB-Serial-JTAG. Which
    //! one carries `Serial` to the host is a BOARD fact — `deploy.usb` in the
    //! board contract:
    //!
    //!   * `native` (esp32-c3-supermini, esp32-s3-zero) — USB-C lands on the
    //!     MCU's USB-Serial-JTAG. UART0 goes to GPIO20/21 header pins with
    //!     nothing on them.
    //!   * bridge chip (classic esp32, adafruit-feather-esp32-v2) — a CP210x on
    //!     UART0 IS the USB device the host enumerates.
    //!
    //! The build side derives `ARDUINO_USB_CDC_ON_BOOT` from exactly that field.
    //! These tests are the twin's half: the run manifest declares the board's
    //! console and the Serial pane shows that console and only that console.
    //!
    //! ## The fixture
    //!
    //! One image driving BOTH consoles, so a single boot proves both directions:
    //!
    //! ```ino
    //! HWCDC UsbCdc;
    //! void setup() { Serial.begin(115200); UsbCdc.begin(); }
    //! void loop() {
    //!   Serial.println("LW_UART0_TICK");     // UART0
    //!   UsbCdc.println("LW_USBCDC_TICK");    // USB-Serial-JTAG
    //!   delay(100);
    //! }
    //! ```
    //!
    //! Built on the hosted PlatformIO toolchain for board `esp32-c3-supermini`,
    //! language `arduino`, merged at its flash offsets into
    //! `fixtures/esp32c3-usb-cdc-console-flash.bin`. It boots through the real
    //! mask ROM, so both consoles carry genuine traffic: the C3 BROM prints its
    //! banner to UART0 AND USB-Serial-JTAG. The shared USB-Serial-JTAG model
    //! supplies SOF, IN_EMPTY and the matrix IRQ needed by Arduino's HWCDC
    //! driver, so the sketch then emits a different marker on each console.
    //!
    //! Wait for BOTH firmware markers before checking the browser-facing
    //! streams. A USB tap must not pass on the ROM banner alone, and a shared
    //! character prefix must not truncate either distinct application message.
    use super::*;
    use labwired_config::{ChipDescriptor, SystemManifest};
    use std::collections::HashMap;
    use std::path::PathBuf;

    /// The C3 mask ROM banner. Printed to BOTH consoles, which is why the twin
    /// cannot simply merge the two taps.
    const ROM_BANNER: &str = "ESP-ROM:esp32c3";
    /// The sketch's UART0 marker — app output, after the ROM is done.
    const UART0_MARKER: &str = "LW_UART0_TICK";
    /// The sketch's interrupt-driven USB-Serial-JTAG marker.
    const USB_MARKER: &str = "LW_USBCDC_TICK";

    fn root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }

    fn c3_chip() -> ChipDescriptor {
        serde_yaml::from_str(
            &std::fs::read_to_string(root().join("../../configs/chips/esp32c3.yaml"))
                .expect("read esp32c3 chip yaml"),
        )
        .expect("parse chip yaml")
    }

    /// The C3 devkit manifest, optionally declaring the board's console.
    fn c3_manifest(console: Option<&str>) -> SystemManifest {
        let mut yaml =
            std::fs::read_to_string(root().join("../../configs/systems/esp32c3-devkit.yaml"))
                .expect("read esp32c3-devkit system yaml");
        if let Some(console) = console {
            yaml.push_str(&format!("\ndebug_uart: \"{console}\"\n"));
        }
        serde_yaml::from_str(&yaml).expect("parse system yaml")
    }

    fn c3_blobs() -> HashMap<String, Vec<u8>> {
        let mut blobs: HashMap<String, Vec<u8>> = HashMap::new();
        blobs.insert(
            "esp32c3_irom".into(),
            std::fs::read(root().join("../core/roms/esp32c3/esp32c3_rom.bin"))
                .expect("read vendored C3 IROM"),
        );
        blobs.insert(
            "esp32c3_drom".into(),
            std::fs::read(root().join("../core/roms/esp32c3/esp32c3_drom.bin"))
                .expect("read vendored C3 DROM"),
        );
        blobs.insert(
            "esp32c3_flash".into(),
            std::fs::read(root().join("tests/fixtures/esp32c3-usb-cdc-console-flash.bin"))
                .expect("read C3 two-console flash image"),
        );
        blobs
    }

    /// What the Serial pane shows, and what the twin reports from the untapped
    /// console. Raw captures determine only when both firmware markers have
    /// arrived; the assertions use the same diagnostic output the browser sees.
    fn run_two_console_fixture(console: Option<&str>) -> (String, String) {
        let chip = c3_chip();
        let manifest = c3_manifest(console);
        let mut sim = WasmSimulator::new_from_config_riscv_romboot(&chip, &manifest, &c3_blobs())
            .expect("construct C3 rom-boot WasmSimulator");
        let other_sink = sim.console.unheard_sink();

        const BATCH: u32 = 1_000_000;
        const MAX_STEPS: u64 = 400_000_000;
        let mut steps: u64 = 0;
        let shown = loop {
            let shown = String::from_utf8_lossy(&sim.uart_sink.lock().unwrap()).into_owned();
            let other = String::from_utf8_lossy(&other_sink.lock().unwrap()).into_owned();
            if [UART0_MARKER, USB_MARKER]
                .into_iter()
                .all(|marker| shown.contains(marker) || other.contains(marker))
            {
                break shown;
            }
            assert!(
                steps < MAX_STEPS,
                "both sketch consoles did not print within {MAX_STEPS} steps.\n\
                 --- pane ---\n{shown}\n--- raw untapped ---\n{other}"
            );
            sim.step(BATCH).expect("step");
            steps += BATCH as u64;
        };
        let unheard = String::from_utf8_lossy(&sim.unheard_console_output()).into_owned();
        (shown, unheard)
    }

    /// DIRECTION 1 — the new case. A native-USB board declares its console, and
    /// the pane shows what the USB-C cable carries: the ROM's USB-Serial-JTAG
    /// traffic, and NOT the UART0 stream, which on a SuperMini goes to bare
    /// header pins. Before this change the tap could only be UART0 unless a lab
    /// hand-authored `debug_uart`, and nothing derived it from the board.
    #[test]
    #[ignore = "boots the real C3 mask ROM (~150M steps); run with --release --ignored"]
    fn native_usb_board_shows_the_usb_console() {
        let (shown, unheard) = run_two_console_fixture(Some("usb_serial_jtag"));

        assert!(
            shown.contains(USB_MARKER),
            "the USB-Serial-JTAG application output is missing from the pane:\n{shown}"
        );
        assert_eq!(
            shown.matches(ROM_BANNER).count(),
            1,
            "ROM banner is not printed exactly once:\n{shown}"
        );
        assert!(
            unheard.contains(UART0_MARKER),
            "UART0 application output was lost or truncated:\n{unheard}"
        );
        assert!(
            !shown.contains(UART0_MARKER),
            "UART0 app output leaked into a native-USB board's pane — GPIO20/21 \
             have nothing on them on a SuperMini:\n{shown}"
        );
        assert!(
            !unheard.contains(USB_MARKER),
            "the selected USB console was also reported as unheard:\n{unheard}"
        );
    }

    /// DIRECTION 2 — no regression. An undeclared manifest (every lab shipped so
    /// far) still shows UART0, and still shows the ROM banner exactly once.
    /// That count is the load-bearing part: the ROM prints the same banner to
    /// both consoles, so a twin that merged the two taps to make the new case
    /// "work" would double every ROM character here.
    #[test]
    #[ignore = "boots the real C3 mask ROM (~150M steps); run with --release --ignored"]
    fn bridge_console_board_still_shows_uart0() {
        let (shown, unheard) = run_two_console_fixture(None);

        assert!(
            shown.contains(UART0_MARKER),
            "UART0 console regressed out of the Serial pane:\n{shown}"
        );
        assert_eq!(
            shown.matches(ROM_BANNER).count(),
            1,
            "ROM banner is not printed exactly once — the two taps got merged:\n{shown}"
        );
        assert!(
            !shown.contains(USB_MARKER),
            "USB application output leaked into the UART0 pane:\n{shown}"
        );
        assert!(
            unheard.contains(USB_MARKER),
            "USB application output was lost or truncated:\n{unheard}"
        );
        assert!(
            !unheard.contains(UART0_MARKER) && !unheard.contains(ROM_BANNER),
            "output already delivered to UART0 was reported as unheard:\n{unheard}"
        );
    }

    /// The failure this change exists to stop being SILENT. With the board's
    /// cable on USB, the sketch's UART0 output reaches no connector — a real
    /// SuperMini shows nothing, and so does the twin. But the twin can SAY so,
    /// which is the difference between "empty pane" and "empty pane for a
    /// reason". The ROM banner both consoles received is not counted.
    #[test]
    #[ignore = "boots the real C3 mask ROM (~150M steps); run with --release --ignored"]
    fn output_on_the_untapped_console_is_reported_not_lost() {
        let (shown, unheard) = run_two_console_fixture(Some("usb_serial_jtag"));

        assert!(
            unheard.contains(UART0_MARKER),
            "firmware printed to a console with no connector and the twin could \
             not say so.\n--- pane ---\n{shown}\n--- unheard ---\n{unheard}"
        );
        assert!(
            !unheard.contains(ROM_BANNER),
            "the banner BOTH consoles received was counted as unheard output, \
             which would raise the alarm on every single run:\n{unheard}"
        );
    }
}

#[cfg(test)]
mod cpu_inspector_boundary_tests {
    use super::*;

    /// The exact ELF the motor-parity test already boots, loaded through the
    /// legacy Cortex-M constructor: flash at 0x0800_0000, RAM at 0x2000_0000.
    fn sim() -> WasmSimulator {
        let fw = include_bytes!("../tests/fixtures/firmware-l476-bldc-six-step.elf");
        WasmSimulator::new(fw).expect("fixture ELF loads on the legacy Cortex-M bus")
    }

    /// Converting the CPU-inspector accessors to `Result` must not change what a
    /// working board reports — only what an unanswerable read reports.
    ///
    /// Cross-checked against `peek`, which reaches the same bytes by a different
    /// route (`Machine::peek`, side-effect free) than `read_memory` (the real
    /// bus read path). Two independent paths agreeing on the flash image is a
    /// byte-identity check, not a restatement of the implementation.
    #[test]
    fn a_working_board_still_reads_the_same_bytes() {
        let sim = sim();

        let via_bus = sim
            .read_memory(0x0800_0000, 64)
            .expect("mapped flash reads");
        let via_peek = sim.peek(0x0800_0000, 64).expect("mapped flash peeks");
        assert_eq!(
            via_bus,
            via_peek.to_vec(),
            "read_memory and peek disagree on mapped flash"
        );

        // The reset vector: a real value, and specifically not the zeros the old
        // `unwrap_or(0)` would have been indistinguishable from.
        assert_ne!(&via_bus[..8], &[0u8; 8], "flash read came back all zeros");
        assert_eq!(
            sim.read_memory(0x2000_0000, 16)
                .expect("mapped RAM reads")
                .len(),
            16
        );
    }

    /// The register accessors used to `.unwrap()` on `self.machine`, which
    /// panics out through the wasm frame and permanently poisons the
    /// wasm-bindgen borrow guard. On a live machine they must simply answer.
    #[test]
    fn the_register_path_answers_on_a_live_machine() {
        let sim = sim();
        let pc = sim.get_pc().expect("live machine has a PC");
        assert_ne!(pc, 0, "PC read back as 0");
        sim.get_register(0).expect("live machine has r0");
        // `get_register_names` is deliberately not called: it serializes through
        // `serde_wasm_bindgen`, which is `unreachable!()` off wasm32. That was
        // already true of the `.unwrap()` it used to do.
    }

    // The failure half of this contract — that an unmapped `read_memory` now
    // returns `Err` instead of a page of fabricated zeros — cannot be asserted
    // here. Building the error value calls `JsValue::from_str`, and `JsValue`
    // is `unreachable!()` off the wasm32 target, so a native test panics inside
    // wasm-bindgen before it can observe the `Err`. It is covered by the
    // signature itself (`Result<Vec<u8>, JsValue>` has no way to express the
    // old zero-fill) and by the `error_boundary_ratchet` scan.
}

/// The console the Serial pane reads must be the LAST sink attached — on every
/// construction path that serves a board whose USB-C socket IS the chip's
/// USB-Serial-JTAG (`deploy.usb: native`: ESP32-S3-Zero, ESP32-C3 SuperMini,
/// and every board the compiler emits `debug_uart: "usb_serial_jtag"` for).
///
/// The regression these guard shipped in #1020. That change taught the GENERIC
/// `SystemBus::attach_uart_tx_sink` walk to find the USB-Serial-JTAG block, so
/// an Arduino sketch on an undeclared manifest would finally be heard. But
/// `UsbSerialJtag::set_sink` is a single slot — `self.sink = sink`, last writer
/// wins — and the three constructors below took the UNHEARD sink through that
/// same generic walk AFTER `attach_host_console` had pointed the block at the
/// pane's sink. Every console byte then went into a buffer nothing renders, so
/// the Serial pane read "No output yet…" forever at any cycle count.
///
/// Nothing caught it: `attach_c3_flash_console` (the C3 merged-flash path) taps
/// unheard first and was unaffected, the native CLI's bundled manifests declare
/// no `debug_uart` at all and so take the Undeclared arm, and the only
/// end-to-end console tests in this file are `#[ignore]`d mask-ROM boots. These
/// tests need no boot: they construct the simulator and emit one byte straight
/// at the modelled console block, which is exactly the wiring under test.
#[cfg(all(test, not(target_arch = "wasm32")))]
mod native_usb_console_tap_order_tests {
    use super::*;
    use labwired_config::{ChipDescriptor, SystemManifest};
    use labwired_core::memory::ProgramImage;
    use labwired_core::Arch;
    use std::collections::HashMap;
    use std::path::PathBuf;

    /// `peripherals::esp32s3::usb_serial_jtag` register table: EP1 `0x00`
    /// (write: the low byte is a TX FIFO byte), EP1_CONF `0x04` (write:
    /// `WR_DONE`, bit 0, commits the packet). Identical on the C3 and the S3.
    const OFF_EP1: u64 = 0x00;
    const OFF_EP1_CONF: u64 = 0x04;
    const EP1_CONF_WR_DONE: u32 = 1 << 0;

    fn root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }

    fn read_repo(rel: &str) -> Vec<u8> {
        std::fs::read(root().join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"))
    }

    fn chip(rel: &str) -> ChipDescriptor {
        serde_yaml::from_str(&String::from_utf8(read_repo(rel)).expect("utf8 chip yaml"))
            .unwrap_or_else(|e| panic!("parse {rel}: {e}"))
    }

    /// A system manifest, optionally carrying the console declaration the board
    /// compiler emits for `deploy.protocol: esp-serial` + `deploy.usb: native`.
    /// None of the in-repo system YAMLs declares `debug_uart`, so appending is
    /// never a duplicate key.
    fn manifest(rel: &str, console: Option<&str>) -> SystemManifest {
        let mut yaml = String::from_utf8(read_repo(rel)).expect("utf8 system yaml");
        if let Some(console) = console {
            yaml.push_str(&format!("\ndebug_uart: \"{console}\"\n"));
        }
        serde_yaml::from_str(&yaml).unwrap_or_else(|e| panic!("parse {rel}: {e}"))
    }

    fn s3_blobs() -> HashMap<String, Vec<u8>> {
        let mut blobs: HashMap<String, Vec<u8>> = HashMap::new();
        blobs.insert(
            "esp32s3_irom".into(),
            read_repo("../core/roms/esp32s3/esp32s3_rom.bin"),
        );
        blobs.insert(
            "esp32s3_drom".into(),
            read_repo("../core/roms/esp32s3/esp32s3_drom.bin"),
        );
        // The image is never parsed at construction time (the mask ROM reads it
        // when the CPU runs, and these tests never step), so an erased part is
        // enough to select the flash-boot constructor.
        blobs.insert("esp32s3_flash".into(), vec![0xFF; 64 * 1024]);
        blobs
    }

    fn c3_blobs() -> HashMap<String, Vec<u8>> {
        let mut blobs: HashMap<String, Vec<u8>> = HashMap::new();
        blobs.insert(
            "esp32c3_irom".into(),
            read_repo("../core/roms/esp32c3/esp32c3_rom.bin"),
        );
        blobs.insert(
            "esp32c3_drom".into(),
            read_repo("../core/roms/esp32c3/esp32c3_drom.bin"),
        );
        blobs
    }

    /// Emit one byte on the modelled USB-Serial-JTAG block and report where it
    /// landed: `(heard, unheard)` — the Serial pane's buffer, and the buffer the
    /// twin records but never displays.
    fn emit_on_usb_console(sim: &mut WasmSimulator, byte: u8) -> (Vec<u8>, Vec<u8>) {
        let base = {
            let bus = &sim.machine.as_ref().expect("machine").bus;
            let idx = bus
                .find_peripheral_index_by_name(labwired_core::console::USB_SERIAL_JTAG)
                .expect("this bus carries no usb_serial_jtag block");
            bus.peripherals[idx].base
        };
        {
            let bus = &mut sim.machine.as_mut().expect("machine").bus;
            bus.write_u32(base + OFF_EP1, byte as u32)
                .expect("EP1 write");
            bus.write_u32(base + OFF_EP1_CONF, EP1_CONF_WR_DONE)
                .expect("EP1_CONF WR_DONE");
        }
        let heard = sim.uart_sink.lock().unwrap().clone();
        let unheard = sim.console.unheard_sink().lock().unwrap().clone();
        (heard, unheard)
    }

    /// THE assertion. A board that declares its console is one whose USB-C
    /// socket is soldered to USB-Serial-JTAG, so a byte the firmware puts there
    /// is a byte a real developer sees.
    fn assert_usb_byte_is_heard(sim: &mut WasmSimulator, path: &str) {
        let (heard, unheard) = emit_on_usb_console(sim, b'Z');
        assert_eq!(
            heard.as_slice(),
            b"Z",
            "{path}: the console this board's USB-C socket IS did not reach the Serial pane. \
             heard={heard:?} unheard={unheard:?} — the unheard sink was attached AFTER the \
             pane's sink, and `set_sink` keeps only the last one."
        );
        assert!(
            unheard.is_empty(),
            "{path}: the shown console's bytes were also filed as unheard: {unheard:?}"
        );
    }

    // ---- ESP32-S3, hosted merged-flash images (the Doom lab) ----------------

    #[test]
    fn s3_flash_native_usb_board_is_heard() {
        let mut sim = WasmSimulator::new_from_config_xtensa_esp32s3_flash(
            &chip("../../configs/chips/esp32s3.yaml"),
            &manifest(
                "../../configs/systems/esp32s3-zero.yaml",
                Some("usb_serial_jtag"),
            ),
            &s3_blobs(),
        )
        .expect("construct S3 flash-boot WasmSimulator");
        assert_usb_byte_is_heard(&mut sim, "esp32s3 flash boot");
    }

    /// The other half of #1020, which must not regress while fixing this one:
    /// an UNDECLARED manifest (every native-CLI lab, and every Arduino sketch
    /// compiled before the board compiler emitted a console) still hears the
    /// USB-Serial-JTAG block.
    #[test]
    fn s3_flash_undeclared_manifest_still_hears_the_usb_console() {
        let mut sim = WasmSimulator::new_from_config_xtensa_esp32s3_flash(
            &chip("../../configs/chips/esp32s3.yaml"),
            &manifest("../../configs/systems/esp32s3-zero.yaml", None),
            &s3_blobs(),
        )
        .expect("construct S3 flash-boot WasmSimulator");
        let (heard, _) = emit_on_usb_console(&mut sim, b'Z');
        assert_eq!(
            heard.as_slice(),
            b"Z",
            "an undeclared manifest lost the USB-Serial-JTAG tap #1020 added"
        );
    }

    // ---- ESP32-S3, fast boot (OpenAI Deck, doomlike lab, S3 OLED) -----------

    #[test]
    fn s3_fast_boot_native_usb_board_is_heard() {
        let mut sim = WasmSimulator::new_from_config_xtensa_esp32s3(
            &chip("../../configs/chips/esp32s3.yaml"),
            &manifest(
                "../../configs/systems/esp32s3-zero.yaml",
                Some("usb_serial_jtag"),
            ),
            &read_repo("../../fixtures/xtensa-asm/fibonacci.elf"),
            &HashMap::new(),
        )
        .expect("construct S3 fast-boot WasmSimulator");
        assert_usb_byte_is_heard(&mut sim, "esp32s3 fast boot");
    }

    // ---- ESP32-C3, bare program image --------------------------------------

    #[test]
    fn c3_program_image_native_usb_board_is_heard() {
        // A single `nop`; nothing is ever stepped, the image only has to load.
        let mut image = ProgramImage::new(0x4038_0000, Arch::RiscV);
        image.add_segment(0x4038_0000, 0x0000_0013u32.to_le_bytes().to_vec());
        let mut sim = WasmSimulator::new_from_config_riscv_program_image(
            &chip("../../configs/chips/esp32c3.yaml"),
            &manifest(
                "../../configs/systems/esp32c3-devkit.yaml",
                Some("usb_serial_jtag"),
            ),
            &image,
            &c3_blobs(),
        )
        .expect("construct C3 program-image WasmSimulator");
        assert_usb_byte_is_heard(&mut sim, "esp32c3 program image");
    }
}
