// SPDX-License-Identifier: MIT
//! Explicit loopback-only USB/IP export of one L476 firmware session.
//! Wire format: https://docs.kernel.org/usb/usbip_protocol.html
use anyhow::{bail, ensure, Context, Result};
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::{
    bus::SystemBus,
    cpu::CortexM,
    peripherals::usb_host::{HostStep, Setup, TransferError, UsbHostLog, UsbHostPort},
    system::cortex_m::configure_cortex_m,
    Machine,
};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::time::Duration;

struct Device {
    machine: Machine<CortexM>,
    index: usize,
}

impl Device {
    fn boot(elf: &Path) -> Result<Self> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut chip = ChipDescriptor::from_file(root.join("configs/chips/stm32l476.yaml"))?;
        chip.cpu_hz = 4_000_000;
        let system: SystemManifest = serde_yaml::from_str("name: usbip\nchip: stm32l476.yaml")?;
        let mut bus = SystemBus::from_config(&chip, &system)?;
        let index = bus
            .find_peripheral_index_by_name("usb_otg_fs")
            .context("missing USB peripheral")?;
        let (cpu, _) = configure_cortex_m(&mut bus);
        let mut machine = Machine::new(cpu, bus);
        machine.load_firmware(&labwired_loader::load_elf(elf)?)?;
        let mut dev = Self { machine, index };
        for _ in 0..500_000 {
            dev.machine.step()?;
            if dev.usb()?.host_ready() {
                return Ok(dev);
            }
        }
        bail!("firmware enumeration timed out")
    }

    fn usb(&mut self) -> Result<&mut dyn UsbHostPort> {
        self.machine.bus.peripherals[self.index]
            .dev
            .usb_host()
            .context("controller does not support host transfers")
    }

    fn transfer(&mut self, step: HostStep) -> Result<(i32, Vec<u8>)> {
        if let Err(e) = self.usb()?.submit_transfer(step) {
            return Ok((errno(e), Vec::new()));
        }
        for _ in 0..500_000 {
            if let Some(result) = self.usb()?.poll_transfer() {
                return Ok(match result {
                    Ok(data) => (0, data),
                    Err(e) => (errno(e), Vec::new()),
                });
            }
            self.machine.step()?;
        }
        // Never reuse a peripheral with a request still pending.
        bail!("firmware exceeded the transfer instruction budget")
    }
}

fn errno(e: TransferError) -> i32 {
    match e {
        TransferError::Stall => -32,
        TransferError::Timeout => -110,
        TransferError::Overflow => -75,
        TransferError::Disconnected => -19,
        TransferError::Busy => -16,
        TransferError::Invalid => -22,
    }
}

// Descriptor fields come from the firmware's actual EP0 replies.
fn describe(log: &UsbHostLog) -> Result<([u8; 312], Vec<u8>)> {
    let d = &log.device_descriptor;
    let c = &log.config_descriptor;
    ensure!(
        d.len() >= 18 && c.len() >= 9 && d[1] == 1 && c[1] == 2,
        "incomplete USB descriptors"
    );
    ensure!(
        log.control.iter().any(|(s, _, ok)| *ok
            && s.bm_request_type == 0
            && s.b_request == 9
            && s.w_value == u16::from(c[5])),
        "firmware did not accept SET_CONFIGURATION"
    );
    let mut device = [0u8; 312];
    let path = b"/sys/devices/virtual/labwired/1-1";
    device[..path.len()].copy_from_slice(path);
    device[256..259].copy_from_slice(b"1-1");
    device[291] = 1; // bus
    device[295] = 1; // device
    device[299] = 2; // full speed
    device[300..306].copy_from_slice(&[d[9], d[8], d[11], d[10], d[13], d[12]]);
    device[306..].copy_from_slice(&[d[4], d[5], d[6], c[5], d[17], c[4]]);
    let mut interfaces = Vec::new();
    let mut rest = c.as_slice();
    while !rest.is_empty() {
        let len = usize::from(rest[0]);
        ensure!((2..=rest.len()).contains(&len), "invalid descriptor length");
        let (item, next) = rest.split_at(len);
        if item[1] == 4 {
            ensure!(len >= 9, "short interface");
            if item[3] == 0 {
                interfaces.extend_from_slice(&[item[5], item[6], item[7], 0]);
            }
        }
        rest = next;
    }
    ensure!(
        interfaces.len() == 4 * usize::from(c[4]),
        "interface count mismatch"
    );
    Ok((device, interfaces))
}

fn submit(dev: &mut Device, s: &mut TcpStream, h: &[u8; 48]) -> Result<()> {
    let word = |i: usize| u32::from_be_bytes(h[i..i + 4].try_into().unwrap());
    ensure!(
        word(8) == 0x10001 && word(12) <= 1 && word(16) <= 15,
        "invalid USB/IP target"
    );
    let input = word(12) == 1;
    let ep = word(16) as u8;
    let len = word(24) as usize;
    ensure!(
        len <= 65535 && matches!(word(32), 0 | u32::MAX),
        "unsupported transfer size or ISO"
    );
    let mut out = vec![0; if input { 0 } else { len }];
    s.read_exact(&mut out)?;
    let step = if ep == 0 {
        let le = |i| u16::from_le_bytes([h[i], h[i + 1]]);
        let setup = Setup {
            bm_request_type: h[40],
            b_request: h[41],
            w_value: le(42),
            w_index: le(44),
            w_length: le(46),
            data: out,
        };
        ensure!(
            usize::from(setup.w_length) == len && (len == 0 || setup.dir_in() == input),
            "inconsistent setup"
        );
        HostStep::Control(setup)
    } else if input {
        HostStep::In { ep, max: len }
    } else {
        HostStep::Out { ep, data: out }
    };
    let (status, data) = dev.transfer(step)?;
    let actual = if status != 0 {
        0
    } else if input {
        data.len()
    } else {
        len
    };
    let mut reply = [0u8; 48];
    reply[3] = 3; // RET_SUBMIT
    reply[4..8].copy_from_slice(&h[4..8]);
    reply[20..24].copy_from_slice(&status.to_be_bytes());
    reply[24..28].copy_from_slice(&(actual as u32).to_be_bytes());
    reply[32..36].fill(0xff);
    s.write_all(&reply)?;
    if input {
        s.write_all(&data)?;
    }
    Ok(())
}

fn serve(listener: TcpListener, mut dev: Device) -> Result<()> {
    let (device, interfaces) = describe(dev.usb()?.host_log())?;
    println!("USB/IP {} busid 1-1", listener.local_addr()?);
    loop {
        let (mut s, _) = listener.accept()?;
        s.set_nodelay(true)?;
        s.set_read_timeout(Some(Duration::from_secs(30)))?;
        s.set_write_timeout(Some(Duration::from_secs(5)))?;
        let mut request = [0; 8];
        s.read_exact(&mut request)?;
        match request {
            [1, 17, 128, 5, 0, 0, 0, 0] => {
                s.write_all(&[1, 17, 0, 5, 0, 0, 0, 0, 0, 0, 0, 1])?;
                s.write_all(&device)?;
                s.write_all(&interfaces)?;
            }
            [1, 17, 128, 3, 0, 0, 0, 0] => {
                let mut bus = [0; 32];
                s.read_exact(&mut bus)?;
                if bus != device[256..288] {
                    s.write_all(&[1, 17, 0, 3, 0, 0, 0, 1])?;
                    continue;
                }
                s.write_all(&[1, 17, 0, 3, 0, 0, 0, 0])?;
                s.write_all(&device)?;
                let mut h = [0; 48];
                while s.read(&mut h[..1])? != 0 {
                    s.read_exact(&mut h[1..])?;
                    match u32::from_be_bytes(h[..4].try_into()?) {
                        1 => submit(&mut dev, &mut s, &h)?,
                        2 => {
                            // Serial execution. Every earlier submit has already replied.
                            let mut reply = [0; 48];
                            reply[3] = 4;
                            reply[4..8].copy_from_slice(&h[4..8]);
                            s.write_all(&reply)?;
                        }
                        _ => bail!("unknown USB/IP command"),
                    }
                }
                return Ok(());
            }
            _ => bail!("expected USB/IP 1.1.1 list or import"),
        }
    }
}

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let elf = args.next().context("usage: usbip firmware.elf [port]")?;
    let port = args
        .next()
        .map(|s| s.to_string_lossy().parse::<u16>())
        .transpose()?
        .unwrap_or(3240);
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))?;
    serve(listener, Device::boot(Path::new(&elf))?)
}
