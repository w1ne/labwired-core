// Actual Cortex-M guest plus a behavioral endpoint on the same core radio medium.
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::peripherals::ieee802154_air::{
    airtime_ns, fcs, Ieee802154AirBus, RxFilter, TURNAROUND_NS,
};
use labwired_core::system::cortex_m::configure_cortex_m;
use labwired_core::{Bus, Cpu, Machine};
use std::path::Path;
fn frame(dst: u8, src: u8, seq: u8, payload: &[u8]) -> Vec<u8> {
    let mut b = vec![
        0x61, 0xdc, seq, 0xcd, 0xab, dst, 0, 0, 0, 0, 0, 0, 0, src, 0, 0, 0, 0, 0, 0, 0,
    ];
    b.extend_from_slice(payload);
    b.extend_from_slice(&fcs(&b).to_le_bytes());
    b
}
fn scenario(root: &Path, elf: &Path, kind: &str) -> Vec<String> {
    let chip_path = root.join("configs/chips/cc2538sf53.yaml");
    let chip = ChipDescriptor::from_file(&chip_path).unwrap();
    let mut manifest =
        SystemManifest::from_file(root.join("configs/systems/cc2538dk.yaml")).unwrap();
    manifest.chip = chip_path.to_str().unwrap().into();
    let mut bus = labwired_core::bus::SystemBus::from_config(&chip, &manifest).unwrap();
    let air = Ieee802154AirBus::new();
    let behavior = air.register().unwrap();
    let ch = 0x0b;
    air.set_filter(
        behavior,
        &RxFilter {
            listening: true,
            channel: ch,
            frame_filter: true,
            accept_types: 0x0f,
            max_frame_version: 1,
            autoack: true,
            pan_id: 0xabcd,
            ext_addr: [1, 0, 0, 0, 0, 0, 0, 0],
            ..Default::default()
        },
    );
    bus.attach_ieee802154_air(air.clone());
    let (cpu, _) = configure_cortex_m(&mut bus);
    let mut machine = Machine::new(cpu, bus);
    machine
        .load_firmware(&labwired_loader::load_elf(elf).unwrap())
        .unwrap();
    machine.reset().unwrap();
    eprintln!("pc after reset={:08x}", machine.cpu.get_pc());
    machine.advance_to_cycle(16000).unwrap();
    eprintln!(
        "pc after advance={:08x} cycles={}",
        machine.cpu.get_pc(),
        machine.total_cycles
    );
    let read = |m: &Machine<labwired_core::cpu::CortexM>, n: u64| -> u32 {
        let mut b = [0; 4];
        for (i, byte) in b.iter_mut().enumerate() {
            *byte = m.bus.read_u8(0x20000000 + n * 4 + i as u64).unwrap()
        }
        u32::from_le_bytes(b)
    };
    assert_eq!(
        read(&machine, 0),
        0x52454144,
        "guest did not initialize radio"
    );
    let mut request = frame(
        if kind == "wrong_address" { 3 } else { 2 },
        1,
        0x5a,
        b"ping",
    );
    if kind == "bad_crc" {
        let n = request.len();
        request[n - 1] ^= 1;
    }
    let request_end = air.transmit(
        behavior,
        if kind == "wrong_channel" { 0x10 } else { ch },
        request.clone(),
        1_000_000,
    );
    machine.advance_to_cycle(160_000).unwrap();
    let mailbox: Vec<_> = (0..6).map(|i| read(&machine, i)).collect();
    let rx = air.take_received(behavior, 0, 10_000_000);
    let trace = air.trace_snapshot();
    let mut lines=vec![format!("{{\"case\":\"{kind}\",\"mailbox\":{:?},\"native_cycles\":{},\"frames\":{},\"received\":{}}}",mailbox,machine.total_cycles,trace.len(),rx.len())];
    if kind == "valid" {
        assert_eq!(mailbox[0], 0x50415353);
        assert_eq!(mailbox[1], 1);
        assert_eq!(mailbox[2], 0x5a);
        assert!(mailbox[3] & 0x80 != 0);
        assert_eq!(mailbox[4], 0x50494e47);
        assert_eq!(mailbox[5], 0x504f4e47);
        let reply = frame(1, 2, 0x5a, b"pong");
        assert!(
            rx.iter().any(|f| f.source == 1 && f.mpdu == reply),
            "native reply missing"
        );
        let ack = rx
            .iter()
            .find(|f| f.source == 1 && f.mpdu.len() == 5 && f.mpdu[2] == 0x5a)
            .expect("native AUTOACK missing");
        assert_eq!(ack.start_ns, request_end + TURNAROUND_NS);
        assert_eq!(ack.end_ns, ack.start_ns + airtime_ns(5));
        let response = rx
            .iter()
            .find(|f| f.source == 1 && f.mpdu == reply)
            .unwrap();
        assert!(
            response.start_ns >= ack.end_ns,
            "native response overlaps its own ACK"
        );
        let return_ack = trace
            .iter()
            .find(|f| f.source == 0 && f.mpdu.len() == 5 && f.seq > response.seq)
            .expect("behavioral ACK missing");
        assert_eq!(return_ack.start_ns, response.end_ns + TURNAROUND_NS);
        assert!(
            return_ack.end_ns <= 10_000_000,
            "exchange exceeded 10 ms budget"
        );
    } else if kind == "bad_crc" {
        assert_eq!(mailbox[0], 0x42414421);
        assert_eq!(mailbox[1], 1);
        assert_eq!(mailbox[3] & 0x80, 0);
        assert!(
            rx.iter().all(|f| f.source != 1),
            "CRC-invalid input was ACKed or answered"
        );
    } else {
        assert_eq!(mailbox[1], 0, "invalid input reached native firmware");
        assert_eq!(mailbox[0], 0x52454144);
        assert!(
            rx.iter().all(|f| f.source != 1),
            "unexpected native transmission or ACK"
        );
    }
    for f in trace {
        let hex = f
            .mpdu
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        lines.push(format!("{{\"case\":\"{kind}\",\"sequence\":{},\"source\":{},\"channel\":{},\"start_ns\":{},\"end_ns\":{},\"mpdu_hex\":\"{hex}\"}}",f.seq,f.source,f.channel,f.start_ns,f.end_ns));
    }
    lines
}
fn main() {
    let args: Vec<_> = std::env::args().collect();
    let root = Path::new(&args[1]);
    let elf = Path::new(&args[2]);
    for case in ["valid", "wrong_channel", "wrong_address", "bad_crc"] {
        for line in scenario(root, elf, case) {
            println!("{line}")
        }
    }
}
