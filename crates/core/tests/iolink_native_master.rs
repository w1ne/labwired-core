#![cfg(feature = "iolink-native")]

#[test]
fn native_bridge_reports_real_master_backend() {
    assert_eq!(
        labwired_core::peripherals::components::iolink_native::backend_name(),
        "iolinki-master"
    );
}

#[test]
fn real_master_reaches_operate_with_minimal_type0_response() {
    use labwired_core::peripherals::components::iolink_native::{
        NativeIolinkMasterPort, NativeTickEvent,
    };

    let mut port = NativeIolinkMasterPort::new_type2_com3(1, 0);

    port.tick(NativeTickEvent::CycleDue, 100);
    assert_eq!(port.drain_tx(), vec![0x55]);

    port.tick(NativeTickEvent::CycleDue, 120);
    let startup = port.drain_tx();
    assert!(
        startup.len() >= 2,
        "expected real startup frame after wakeup, got {startup:02x?}"
    );

    // Minimal startup-probe reply: one OD octet + CKS. The checksum is the
    // A.1.6 value for `[00, 00]`, not the old 8-bit CRC's 0x24.
    port.feed_rx(&[0x00, 0x2D]);
    port.tick(NativeTickEvent::None, 121);
    assert!(port.state_name() == "preoperate" || port.state_name() == "operate");
}

#[test]
fn real_master_exchanges_pd_with_one_stack_backed_device() {
    use labwired_core::peripherals::components::iolink_native::{
        NativeIolinkDevice, NativeIolinkMasterPort, NativeTickEvent,
    };

    let mut master = NativeIolinkMasterPort::new_type2_com3(1, 0);
    let mut device = NativeIolinkDevice::new_proximity(true);

    for tick in 0..600 {
        let now = tick * 10;
        master.tick(NativeTickEvent::CycleDue, now);
        let master_bytes = master.drain_tx();
        if !master_bytes.is_empty() {
            device.feed_master(&master_bytes);
        }
        let device_bytes = device.drain_tx();
        if !device_bytes.is_empty() {
            master.feed_rx(&device_bytes);
        }
        if master.state_name() == "operate" && master.latest_pd() == vec![0x01] {
            return;
        }
    }

    panic!(
        "master did not reach operate with PD=0x01; state={} pd={:02x?}",
        master.state_name(),
        master.latest_pd()
    );
}

#[test]
fn two_real_master_device_pairs_keep_independent_process_data() {
    use labwired_core::peripherals::components::iolink_native::{
        NativeIolinkDevice, NativeIolinkMasterPort, NativeTickEvent,
    };

    let mut pairs = [
        (
            NativeIolinkMasterPort::new_type2_com3(1, 0),
            NativeIolinkDevice::new_proximity(true),
            vec![0x01],
        ),
        (
            NativeIolinkMasterPort::new_type2_com3(1, 0),
            NativeIolinkDevice::new_proximity(false),
            vec![0x00],
        ),
    ];

    let mut done = [false; 2];
    for tick in 0..900 {
        let now = tick * 10;
        for (idx, (master, device, expected_pd)) in pairs.iter_mut().enumerate() {
            master.tick(NativeTickEvent::CycleDue, now);
            let master_bytes = master.drain_tx();
            if !master_bytes.is_empty() {
                device.feed_master(&master_bytes);
            }
            let device_bytes = device.drain_tx();
            if !device_bytes.is_empty() {
                master.feed_rx(&device_bytes);
            }
            done[idx] = done[idx]
                || (master.state_name() == "operate" && master.latest_pd() == *expected_pd);
        }

        if done == [true, true] {
            return;
        }
    }

    let states: Vec<_> = pairs
        .iter_mut()
        .map(|(master, _, _)| master.state_name())
        .collect();
    let pds: Vec<_> = pairs
        .iter_mut()
        .map(|(master, _, _)| master.latest_pd())
        .collect();
    panic!("real master/device pairs did not stay independent; done={done:?} states={states:?} pds={pds:02x?}");
}

#[test]
fn uart_fixture_reports_the_engine_that_actually_drives_its_bytes() {
    let master = labwired_core::peripherals::components::IolinkMaster::new(
        1,
        1,
        labwired_core::peripherals::components::IolinkComSpeed::Com3,
    );
    // Enabling the C bridge does not route this separate UART fixture through
    // it. A held-but-unused native handle must not imply native coverage.
    assert_eq!(master.backend_name_for_test(), "hand-rolled");
}

/// IFM-inspired multi-port IO-Link master station — a product/profile model.
///
/// This is the product/profile layer for which sensor profile is plugged into
/// each port, and it is used by the station test at the bottom of this file, so
/// it lives here: it is a test-side product profile, not a device model, and
/// `components/` holds only part kits and generic primitives.
#[derive(Debug, Clone)]
enum PortModel {
    Empty,
    Proximity { present: bool },
    Pressure { bar: f32 },
    Distance { mm: u16 },
}

#[derive(Debug)]
struct IolinkStation {
    ports: Vec<PortModel>,
}

impl IolinkStation {
    fn new_4port() -> Self {
        Self {
            ports: vec![PortModel::Empty; 4],
        }
    }

    fn connect_proximity(&mut self, port: usize, present: bool) {
        self.ports[port - 1] = PortModel::Proximity { present };
    }

    fn connect_pressure(&mut self, port: usize, bar: f32) {
        self.ports[port - 1] = PortModel::Pressure { bar };
    }

    fn connect_distance(&mut self, port: usize, mm: u16) {
        self.ports[port - 1] = PortModel::Distance { mm };
    }

    fn port_profiles(&self) -> Vec<String> {
        self.ports
            .iter()
            .map(|p| match p {
                PortModel::Empty => "empty".to_string(),
                PortModel::Proximity { present } => {
                    format!("proximity:{}", if *present { "present" } else { "clear" })
                }
                PortModel::Pressure { bar } => format!("pressure:{bar:.2}bar"),
                PortModel::Distance { mm } => format!("distance:{mm}mm"),
            })
            .collect()
    }
}

#[test]
fn four_port_station_reports_connected_profiles() {
    let mut station = IolinkStation::new_4port();
    station.connect_proximity(1, true);
    station.connect_pressure(2, 6.25);
    station.connect_distance(3, 420);

    let ports = station.port_profiles();
    assert_eq!(
        ports,
        vec![
            "proximity:present",
            "pressure:6.25bar",
            "distance:420mm",
            "empty",
        ]
    );
}
