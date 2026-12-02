#[cfg(test)]
mod tests {
    use labwired_core::flex::FlexRuntime;

    fn manifest(second_address: u8) -> String {
        format!(
            r#"
schema_version: 1
name: uart-transport-test
assumptions: ["functional byte stream"]
unsupported_checks: ["electrical pads"]
ports:
  - {{name: direction, signal: controller.tx, access: write, kind: bool, initial: 0}}
  - {{name: value1, signal: peer1.command, access: read, kind: number, unit: count}}
  - {{name: value2, signal: peer2.command, access: read, kind: number, unit: count}}
cosim_models: []
console: {{name: serial, input: true}}
uart_buses:
  - name: uart1
    baud_rate: 1000000
    direction_signal: controller.tx
    devices:
      - {{id: peer1, type: private:test-uart, config: {{address: 1}}, outputs: {{command: peer1.command}}}}
      - {{id: peer2, type: private:test-uart, config: {{address: {second_address}}}, outputs: {{command: peer2.command}}}}
parts:
  - schema: labwired.part/v1
    type: private:test-uart
    behavior:
      primitive: uart_device
      vars: {{address: 1, command: 0}}
      uart:
        baud: 1000000
        pace: device
        char_bits: 10
        frames: {{framing: silence, gap_us: 20}}
        responses:
          - match: {{bytes: "dst:u8 value:u8"}}
            when: "var(dst) == var(address)"
            do: [{{var: command, value: "var(value)"}}]
            respond_bytes: ["var(address)", "var(command)"]
            delay_us: 100
"#
        )
    }

    fn send(runtime: &mut FlexRuntime) {
        runtime.write(0, 1.0).unwrap();
        runtime.uart_write(0, 1).unwrap();
        runtime.advance_ns(10_000).unwrap();
        runtime.uart_write(0, 42).unwrap();
        runtime.advance_ns(10_000).unwrap();
        runtime.write(0, 0.0).unwrap();
        runtime.advance_ns(30_000).unwrap();
    }

    #[test]
    fn inline_uart_pack_runs_same_model_with_address_and_observed_variables() {
        let mut runtime = FlexRuntime::from_yaml(&manifest(2)).unwrap();
        assert_eq!(runtime.uart_bus_id("uart1").unwrap(), 0);
        assert_eq!(runtime.bus_id("uart1").unwrap(), 0);
        runtime.uart_configure(0, 1_000_000).unwrap();
        send(&mut runtime);
        assert_eq!(runtime.read(1).unwrap(), 42.0);
        assert_eq!(runtime.read(2).unwrap(), 0.0);
        assert_eq!(runtime.uart_available(0).unwrap(), 0);
        runtime.advance_ns(200_000).unwrap();
        assert_eq!(runtime.uart_available(0).unwrap(), 2);
        assert_eq!(runtime.uart_read(0).unwrap(), Some(1));
        assert_eq!(runtime.uart_read(0).unwrap(), Some(42));
        assert_eq!(runtime.uart_read(0).unwrap(), None);
        assert_eq!(runtime.uart_trace_snapshot(0).bytes.len(), 4);
    }

    #[test]
    fn reports_preserve_legacy_shape_without_hiding_declared_uart_buses() {
        let legacy = FlexRuntime::from_yaml(
            "schema_version: 1\nname: no-serial-bus\nports: []\ncosim_models: []\n",
        )
        .unwrap();
        let report = serde_json::to_value(legacy.run_report()).unwrap();
        assert!(report.get("uart_buses").is_none());

        let serial = FlexRuntime::from_yaml(&manifest(2)).unwrap();
        let report = serde_json::to_value(serial.run_report()).unwrap();
        assert_eq!(report["uart_buses"][0]["name"], "uart1");
        assert_eq!(report["uart_buses"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn time_partition_does_not_change_byte_stream_or_timestamps() {
        let off_grid = manifest(2).replace("delay_us: 100", "delay_us: 103");
        let mut a = FlexRuntime::from_yaml(&off_grid).unwrap();
        let mut b = FlexRuntime::from_yaml(&off_grid).unwrap();
        send(&mut a);
        send(&mut b);
        a.advance_ns(200_000).unwrap();
        for _ in 0..2000 {
            b.advance_ns(100).unwrap();
        }
        assert_eq!(
            serde_json::to_value(a.uart_trace_snapshot(0)).unwrap(),
            serde_json::to_value(b.uart_trace_snapshot(0)).unwrap()
        );
    }

    #[test]
    fn wrong_direction_baud_and_missing_observation_fail_explicitly() {
        let mut runtime = FlexRuntime::from_yaml(&manifest(2)).unwrap();
        assert!(runtime
            .uart_write(0, 1)
            .unwrap_err()
            .to_string()
            .contains("disabled"));
        assert!(runtime.uart_configure(0, 115200).is_err());
        assert!(FlexRuntime::from_yaml(
            &manifest(2).replace("outputs: {command:", "outputs: {missing:")
        )
        .is_err());
    }

    #[test]
    fn simultaneous_serial_responders_fail_instead_of_concatenating_replies() {
        let mut runtime = FlexRuntime::from_yaml(&manifest(1)).unwrap();
        send(&mut runtime);
        assert!(runtime
            .advance_ns(200_000)
            .unwrap_err()
            .to_string()
            .contains("collision"));
        assert!(runtime.uart_available(0).is_err());
    }

    #[test]
    fn output_only_console_preserves_legacy_report_and_rejects_input() {
        let legacy = manifest(2).replace("name: serial, input: true", "name: serial");
        let config = labwired_config::FlexManifest::from_yaml(&legacy).unwrap();
        let encoded = serde_json::to_value(&config).unwrap();
        assert!(encoded["console"].get("input").is_none());
        let mut runtime = FlexRuntime::from_yaml(&legacy).unwrap();
        for error in [
            runtime.console_inject(b"G").unwrap_err(),
            runtime.console_available().unwrap_err(),
            runtime.console_read().unwrap_err(),
        ] {
            assert!(error.to_string().contains("console.input: true"));
        }
        runtime.console_write(b"OUTPUT\n").unwrap();
        assert_eq!(runtime.console_capture().unwrap().text, "OUTPUT\n");
        assert!(runtime
            .run_report()
            .console
            .unwrap()
            .not_modeled
            .contains(&"input_to_firmware"));
    }

    #[test]
    fn console_input_is_ordered_bounded_and_independent_of_output() {
        let mut runtime = FlexRuntime::from_yaml(&manifest(2)).unwrap();
        assert!(!runtime
            .run_report()
            .console
            .unwrap()
            .not_modeled
            .contains(&"input_to_firmware"));
        runtime.console_inject(b"GO\n").unwrap();
        runtime.console_write(b"READY\n").unwrap();
        assert_eq!(runtime.console_available().unwrap(), 3);
        assert_eq!(runtime.console_read().unwrap(), Some(b'G'));
        assert!(runtime.console_inject(&vec![0; 4096]).is_err());
        assert_eq!(runtime.console_available().unwrap(), 2);
        assert_eq!(runtime.console_capture().unwrap().text, "READY\n");
    }
    #[test]
    fn uart_work_counts_toward_the_existing_synchronous_budget() {
        let mut runtime = FlexRuntime::from_yaml(&manifest(2)).unwrap();
        assert!(runtime
            .advance_ns(1_000_000_000)
            .unwrap_err()
            .to_string()
            .contains("simulation steps"));
        assert_eq!(runtime.time_ns(), 0);
        runtime.advance_ns_in_pieces(1_000_000_000).unwrap();
        assert_eq!(runtime.time_ns(), 1_000_000_000);
    }

    #[test]
    fn unpaced_and_non_8n1_devices_are_refused_instead_of_sampling_at_poll_rate() {
        let mut document: serde_yaml::Value = serde_yaml::from_str(&manifest(2)).unwrap();
        let uart = &mut document["parts"][0]["behavior"]["uart"];
        uart.as_mapping_mut()
            .unwrap()
            .remove(serde_yaml::Value::String("pace".into()));
        uart["frames"] = serde_yaml::from_str("{terminator: '\\n'}").unwrap();
        uart["responses"] = serde_yaml::from_str("[{match: GO, respond: OK}]").unwrap();
        let unpaced = serde_yaml::to_string(&document).unwrap();
        assert!(FlexRuntime::from_yaml(&unpaced)
            .err()
            .unwrap()
            .to_string()
            .contains("device-paced"));
        let parity = manifest(2).replace("char_bits: 10", "char_bits: 11");
        assert!(FlexRuntime::from_yaml(&parity)
            .err()
            .unwrap()
            .to_string()
            .contains("8N1"));
    }

    #[test]
    fn internal_uart_dependencies_require_an_explicit_host_sampling_boundary() {
        let mut document: serde_yaml::Value = serde_yaml::from_str(&manifest(2)).unwrap();
        document["cosim_models"] = serde_yaml::from_str("[{id: plant, adapter: behavior, step_ns: 1000, inputs: {command: peer1.command}, outputs: {}}]").unwrap();
        let consumer = serde_yaml::to_string(&document).unwrap();
        assert!(FlexRuntime::from_yaml(&consumer)
            .err()
            .unwrap()
            .to_string()
            .contains("explicit host sampling boundary"));

        let mut document: serde_yaml::Value = serde_yaml::from_str(&manifest(2)).unwrap();
        document["ports"].as_sequence_mut().unwrap().remove(0);
        document["cosim_models"] = serde_yaml::from_str("[{id: source, adapter: behavior, step_ns: 1000, inputs: {}, outputs: {level: controller.tx}}]").unwrap();
        let direction = serde_yaml::to_string(&document).unwrap();
        assert!(FlexRuntime::from_yaml(&direction)
            .err()
            .unwrap()
            .to_string()
            .contains("explicit write port"));
    }
    #[test]
    fn length_fields_split_concatenated_packets_and_reject_bad_frames() {
        let mut document: serde_yaml::Value = serde_yaml::from_str(&manifest(2)).unwrap();
        let uart = &mut document["parts"][0]["behavior"]["uart"];
        uart["frames"] = serde_yaml::from_str("{framing: length_field, sync: [165, 90], length_field: {offset: 2, add: 3}, max_bytes: 32}").unwrap();
        uart["responses"] = serde_yaml::from_str(
            r#"
- match: {bytes: "0xA5 0x5A 0x03 dst:u8 value:u8 check:u8"}
  when: "var(dst) == 0 && ((~(3 + var(dst) + var(value))) & 255) == var(check)"
  do: [{var: command, value: "var(value)"}]
- match: {bytes: "0xA5 0x5A 0x03 dst:u8 value:u8 check:u8"}
  when: "var(dst) == var(address) && ((~(3 + var(dst) + var(value))) & 255) == var(check)"
  do: [{var: command, value: "var(value)"}]
  respond_bytes: ["var(address)", "var(command)"]
  delay_us: 100
- match: {bytes: "0xA5 0x5A 0x02 dst:u8 check:u8"}
  when: "var(dst) == var(address) && ((~(2 + var(dst))) & 255) == var(check)"
  respond_bytes: ["var(address)", "var(command)"]
  delay_us: 100
"#,
        )
        .unwrap();
        let yaml = serde_yaml::to_string(&document).unwrap();
        let mut r = FlexRuntime::from_yaml(&yaml).unwrap();
        let tx = |r: &mut FlexRuntime, bytes: &[u8]| {
            r.write(0, 1.0).unwrap();
            for &byte in bytes {
                r.uart_write(0, byte).unwrap();
                r.advance_ns(10_000).unwrap();
            }
            r.write(0, 0.0).unwrap();
        };
        // Broadcast and read are separate frames despite a gap below 50 us.
        tx(&mut r, &[165, 90, 3, 0, 27, !30u8]);
        r.advance_ns(16_000).unwrap();
        tx(&mut r, &[165, 90, 2, 1, !3u8]);
        r.advance_ns(300_000).unwrap();
        assert_eq!((r.read(1).unwrap(), r.read(2).unwrap()), (27.0, 27.0));
        assert_eq!(
            (r.uart_read(0).unwrap(), r.uart_read(0).unwrap()),
            (Some(1), Some(27))
        );
        assert_eq!(r.uart_read(0).unwrap(), None);
        // A corrupt checksum neither changes a command nor sends a reply.
        tx(&mut r, &[165, 90, 3, 1, 42, 0]);
        r.advance_ns(300_000).unwrap();
        assert_eq!(r.read(1).unwrap(), 27.0);
        assert_eq!(r.uart_available(0).unwrap(), 0);
        // Partial packets cannot dispatch; completing one uses the same parser.
        tx(&mut r, &[165, 90, 3]);
        r.advance_ns(500_000).unwrap();
        assert_eq!(r.uart_available(0).unwrap(), 0);
        tx(&mut r, &[1, 42, !46u8]);
        r.advance_ns(300_000).unwrap();
        assert_eq!(r.read(1).unwrap(), 42.0);
        while r.uart_read(0).unwrap().is_some() {}
        // Noise and oversized lengths resynchronize before the next header.
        tx(&mut r, &[0, 165, 4, 165, 90, 255, 165, 90, 2, 2, !4u8]);
        r.advance_ns(300_000).unwrap();
        assert_eq!(
            (r.uart_read(0).unwrap(), r.uart_read(0).unwrap()),
            (Some(2), Some(27))
        );
    }
}
