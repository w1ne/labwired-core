//! Browser host of `adapter: ngspice`: each boundary goes to a JavaScript
//! callback that owns the ngspice WASM instance. The exchange frames, output
//! checks and scope trace are shared with the native host in
//! `labwired_core::cosim::ngspice`.

use js_sys::Function;
pub(crate) use labwired_core::cosim::ngspice::{
    parse_response, request_json, require_outputs, validate_browser_config, NgspiceInputLatch,
    NgspiceTrace,
};
use labwired_core::cosim::{
    analog_ngspice, CosimAdapter, CosimSourcePin, CosimStep, CosimStepResult,
};
use labwired_core::{SimResult, SimulationError};
use serde::Deserialize;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use wasm_bindgen::JsValue;

/// JSON metadata on the existing host callback, supplied by the browser's
/// ngspice exchange. The host already owns each exact netlist string; this
/// carries it to the run report without adding another runtime/tool surface.
const SOURCE_PINS_CALLBACK_PROPERTY: &str = "labwiredSourcePinsJson";

#[derive(Deserialize)]
struct BrowserNgspiceSource {
    model_id: String,
    model_path: String,
    netlist: String,
}

#[derive(Deserialize)]
struct BrowserNgspiceSourcePins {
    schema_version: u32,
    sources: Vec<BrowserNgspiceSource>,
}

fn source_pin_from_json(
    config: &labwired_config::CosimModelConfig,
    json: &str,
) -> Result<Option<CosimSourcePin>, String> {
    let source_pins: BrowserNgspiceSourcePins = serde_json::from_str(json).map_err(|error| {
        format!(
            "co-sim model '{}' ngspice callback source pins are invalid JSON: {error}",
            config.id
        )
    })?;
    if source_pins.schema_version != 1 {
        return Err(format!(
            "co-sim model '{}' ngspice callback source pins use unsupported schema version {}",
            config.id, source_pins.schema_version
        ));
    }
    let mut matches = source_pins
        .sources
        .iter()
        .filter(|source| source.model_id == config.id);
    let source = matches.next().ok_or_else(|| {
        format!(
            "co-sim model '{}' ngspice callback source pins do not include this model",
            config.id
        )
    })?;
    if matches.next().is_some() {
        return Err(format!(
            "co-sim model '{}' ngspice callback has duplicate source pins",
            config.id
        ));
    }
    let expected_path = config
        .model
        .as_deref()
        .filter(|path| !path.trim().is_empty());
    if expected_path != Some(source.model_path.as_str()) {
        return Err(format!(
            "co-sim model '{}' ngspice callback source path {:?} does not match manifest path {:?}",
            config.id, source.model_path, config.model
        ));
    }
    if source.netlist.is_empty() {
        return Err(format!(
            "co-sim model '{}' ngspice callback source netlist is empty",
            config.id
        ));
    }
    Ok(Some(CosimSourcePin::spice_netlist_file(
        source.model_path.clone(),
        &source.netlist,
    )))
}

fn source_pin_from_callback(
    config: &labwired_config::CosimModelConfig,
    callback: &Function,
) -> Result<Option<CosimSourcePin>, String> {
    let property = js_sys::Reflect::get(
        callback.as_ref(),
        &JsValue::from_str(SOURCE_PINS_CALLBACK_PROPERTY),
    )
    .map_err(|error| {
        format!(
            "co-sim model '{}' could not read ngspice callback source pins: {}",
            config.id,
            js_error_message(&error)
        )
    })?;
    if property.is_undefined() || property.is_null() {
        return Ok(None);
    }
    let json = property.as_string().ok_or_else(|| {
        format!(
            "co-sim model '{}' ngspice callback property '{SOURCE_PINS_CALLBACK_PROPERTY}' must be a JSON string",
            config.id
        )
    })?;
    source_pin_from_json(config, &json)
}

thread_local! {
    static NGSPICE_CALLBACKS: RefCell<HashMap<u64, Function>> = RefCell::new(HashMap::new());
}

static NEXT_NGSPICE_CALLBACK_ID: AtomicU64 = AtomicU64::new(1);

struct NgspiceCallbackAdapter {
    callback_id: u64,
    source_pin: Option<CosimSourcePin>,
    latch: NgspiceInputLatch,
    model_id: String,
    expected_outputs: Vec<String>,
    trace: NgspiceTrace,
}

impl CosimAdapter for NgspiceCallbackAdapter {
    fn source_pin(&self) -> Option<CosimSourcePin> {
        self.source_pin.clone()
    }

    fn step(&mut self, step: CosimStep) -> SimResult<CosimStepResult> {
        let step = self.latch.sample(step).map_err(SimulationError::Other)?;
        let request = request_json(&self.model_id, &step).map_err(SimulationError::Other)?;
        let callback =
            NGSPICE_CALLBACKS.with(|callbacks| callbacks.borrow().get(&self.callback_id).cloned());
        let callback = callback.ok_or_else(|| {
            SimulationError::Other(format!(
                "co-sim model '{}' ngspice callback is no longer registered",
                self.model_id
            ))
        })?;
        let response = callback
            .call1(&JsValue::NULL, &JsValue::from_str(&request))
            .map_err(|error| {
                SimulationError::Other(format!(
                    "co-sim model '{}' ngspice callback threw: {}",
                    self.model_id,
                    js_error_message(&error)
                ))
            })?;
        let response = response.as_string().ok_or_else(|| {
            SimulationError::Other(format!(
                "co-sim model '{}' ngspice callback must return a JSON string",
                self.model_id
            ))
        })?;
        let result = parse_response(&self.model_id, &response).map_err(SimulationError::Other)?;
        require_outputs(&self.model_id, &result, &self.expected_outputs)
            .map_err(SimulationError::Other)?;
        self.trace
            .record(step.time_ns, &result.outputs)
            .map_err(SimulationError::Other)?;
        Ok(result)
    }

    fn attach_analog_trace(
        &mut self,
        handle: &labwired_core::cosim::AnalogTraceHandle,
        prefix: &str,
    ) {
        self.trace.attach(handle, prefix);
    }
}

fn register_ngspice_callback(callback: Function) -> u64 {
    let id = NEXT_NGSPICE_CALLBACK_ID.fetch_add(1, Ordering::Relaxed);
    NGSPICE_CALLBACKS.with(|callbacks| callbacks.borrow_mut().insert(id, callback));
    id
}

fn unregister_ngspice_callback(id: u64) {
    NGSPICE_CALLBACKS.with(|callbacks| callbacks.borrow_mut().remove(&id));
}

impl Drop for NgspiceCallbackAdapter {
    fn drop(&mut self) {
        unregister_ngspice_callback(self.callback_id);
    }
}

pub(crate) fn adapter(
    config: &labwired_config::CosimModelConfig,
    callback: &Function,
) -> SimResult<Box<dyn CosimAdapter>> {
    let expected_outputs = validate_browser_config(config).map_err(SimulationError::Other)?;
    let latch = NgspiceInputLatch::new(config).map_err(SimulationError::Other)?;
    let source_pin = source_pin_from_callback(config, callback).map_err(SimulationError::Other)?;
    Ok(Box::new(NgspiceCallbackAdapter {
        callback_id: register_ngspice_callback(callback.clone()),
        source_pin,
        latch,
        model_id: config.id.clone(),
        expected_outputs,
        trace: NgspiceTrace::new(config),
    }))
}

/// The browser adapter factory shared by `WasmSimulator` and the Flex entry
/// points (`WasmFlexRuntime`, `WasmFlexTestRun`): `adapter: ngspice`, and
/// `adapter: analog` with `config.solver: ngspice` (translated as on the
/// native host), go to the host callback; every other adapter goes to the
/// generic core factory.
/// `WasmSimulator` checks its models with [`crate::cosim::check_browser_models`]
/// first; the Flex entry points do not call it and have only the Flex
/// manifest checks. The ngspice callback reads no path: the host page
/// supplies the netlist text.
pub(crate) fn browser_adapter(
    config: &labwired_config::CosimModelConfig,
    callback: Option<&Function>,
) -> SimResult<Box<dyn CosimAdapter>> {
    let needs_callback = || {
        callback.ok_or_else(|| {
            SimulationError::Other(format!(
                "co-sim model {} needs an ngspice callback",
                config.id
            ))
        })
    };
    match config.adapter {
        labwired_config::CosimAdapter::Ngspice => adapter(config, needs_callback()?),
        labwired_config::CosimAdapter::Analog
            if analog_ngspice::selects_ngspice(config).map_err(SimulationError::Other)? =>
        {
            let callback = needs_callback()?;
            let translation = browser_translation(config).map_err(SimulationError::Other)?;
            let host = adapter(&translation.config, callback)?;
            Ok(analog_ngspice::analog_on_ngspice_host(
                config,
                translation,
                host,
            ))
        }
        _ => labwired_core::cosim::build_cosim_adapter_with_base(config, Path::new(".")),
    }
}

/// The translation the browser runs: the native deck, stopped after
/// [`analog_ngspice::MAX_BROWSER_OUTPUT_STEPS`] output steps so the page's
/// heap budget admits it.
fn browser_translation(
    config: &labwired_config::CosimModelConfig,
) -> Result<analog_ngspice::NgspiceTranslation, String> {
    let mut translation = analog_ngspice::translate_analog_model(config, Path::new("."))?;
    translation.limit_output_steps(analog_ngspice::MAX_BROWSER_OUTPUT_STEPS);
    Ok(translation)
}

/// What the host page feeds its ngspice exchange for `system_yaml`: the
/// manifest with each `adapter: analog`, `config.solver: ngspice` model
/// replaced by its `adapter: ngspice` translation, and the translated decks
/// keyed by model path. Other models are returned unchanged.
pub(crate) fn analog_ngspice_decks_json(system_yaml: &str) -> Result<String, String> {
    let mut manifest: serde_yaml::Value =
        serde_yaml::from_str(system_yaml).map_err(|error| error.to_string())?;
    let mut netlists = serde_json::Map::new();
    if let Some(models) = manifest
        .get_mut("cosim_models")
        .and_then(serde_yaml::Value::as_sequence_mut)
    {
        for entry in models {
            let config: labwired_config::CosimModelConfig =
                serde_yaml::from_value(entry.clone()).map_err(|error| error.to_string())?;
            if config.adapter != labwired_config::CosimAdapter::Analog
                || !analog_ngspice::selects_ngspice(&config)?
            {
                continue;
            }
            let translation = browser_translation(&config)?;
            let path = translation.config.model.clone().unwrap_or_default();
            netlists.insert(path, translation.netlist.into());
            *entry =
                serde_yaml::to_value(&translation.config).map_err(|error| error.to_string())?;
        }
    }
    let system_yaml = serde_yaml::to_string(&manifest).map_err(|error| error.to_string())?;
    Ok(serde_json::json!({ "system_yaml": system_yaml, "netlists": netlists }).to_string())
}

/// [`analog_ngspice_decks_json`] for the host page: returns
/// `{"system_yaml": ..., "netlists": {path: deck}}` as a JSON string.
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn analog_ngspice_decks(system_yaml: &str) -> Result<String, JsValue> {
    analog_ngspice_decks_json(system_yaml).map_err(|error| JsValue::from_str(&error))
}

fn js_error_message(error: &JsValue) -> String {
    error
        .as_string()
        .or_else(|| {
            js_sys::Reflect::get(error, &JsValue::from_str("message"))
                .ok()
                .and_then(|message| message.as_string())
        })
        .unwrap_or_else(|| format!("{error:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> labwired_config::CosimModelConfig {
        serde_yaml::from_str(
            r#"
id: source-sns-an1
adapter: ngspice
model: ./ntc.cir
step_ns: 100000
"#,
        )
        .unwrap()
    }

    #[test]
    fn browser_source_pin_hashes_the_host_netlist_and_checks_its_path() {
        let netlist = "NTC divider\nV3V3 3v3 0 dc 3.3\n.tran 100u 1\n.end\n";
        let json = serde_json::json!({
            "schema_version": 1,
            "sources": [{
                "model_id": "source-sns-an1",
                "model_path": "./ntc.cir",
                "netlist": netlist,
            }],
        })
        .to_string();
        assert_eq!(
            source_pin_from_json(&config(), &json).unwrap(),
            Some(CosimSourcePin::spice_netlist_file("./ntc.cir", netlist))
        );

        let mismatched = json.replace("./ntc.cir", "./different.cir");
        let error = source_pin_from_json(&config(), &mismatched).unwrap_err();
        assert!(error.contains("does not match manifest path"), "{error}");
    }

    #[test]
    fn browser_source_pin_rejects_duplicate_and_malformed_metadata() {
        let source = serde_json::json!({
            "model_id": "source-sns-an1",
            "model_path": "./ntc.cir",
            "netlist": "NTC\n.tran 100u 1\n.end\n",
        });
        let duplicate = serde_json::json!({
            "schema_version": 1,
            "sources": [source.clone(), source.clone()],
        })
        .to_string();
        assert!(source_pin_from_json(&config(), &duplicate)
            .unwrap_err()
            .contains("duplicate source pins"));
        assert!(source_pin_from_json(&config(), "not-json")
            .unwrap_err()
            .contains("invalid JSON"));
        let missing_source = serde_json::json!({
            "schema_version": 1,
            "sources": [],
        })
        .to_string();
        assert!(source_pin_from_json(&config(), &missing_source)
            .unwrap_err()
            .contains("do not include this model"));
        let unsupported_schema = serde_json::json!({
            "schema_version": 2,
            "sources": [source],
        })
        .to_string();
        assert!(source_pin_from_json(&config(), &unsupported_schema)
            .unwrap_err()
            .contains("unsupported schema version 2"));
    }
}
