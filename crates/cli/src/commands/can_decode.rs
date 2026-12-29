// SPDX-License-Identifier: MIT
use labwired_core::network::{
    can_recording::{hex_bytes, CanRecording},
    dbc::Dbc,
};
use std::io::{self, Write};
use std::path::PathBuf;

#[derive(clap::Args, Debug)]
pub struct CanDecode {
    /// Path to an integer-signal DBC.
    #[arg(long)]
    dbc: PathBuf,
    /// LabWired JSONL recording or candump log. Read stdin if omitted.
    recording: Option<PathBuf>,
    /// Cycles per second for candump input (default gives nanoseconds).
    #[arg(long, default_value_t = 1_000_000_000)]
    clock_hz: u64,
}

pub fn run(args: CanDecode) -> anyhow::Result<()> {
    let dbc = Dbc::parse(&std::fs::read_to_string(args.dbc)?).map_err(anyhow::Error::msg)?;
    let text = match args.recording {
        Some(path) => std::fs::read_to_string(path)?,
        None => io::read_to_string(io::stdin().lock())?,
    };
    let rec = CanRecording::parse(&text, args.clock_hz).map_err(anyhow::Error::msg)?;
    anyhow::ensure!(!rec.entries.is_empty(), "no CAN frames");
    let mut out = io::BufWriter::new(io::stdout().lock());
    let mut errors = 0;
    for entry in &rec.entries {
        let f = &entry.frame;
        let mut row = serde_json::json!({
            "clock_hz":rec.clock_hz, "controller":rec.controller,
            "frame":{"cycle":entry.cycle,"dir":entry.dir,"id":f.id,"ext":f.extended,
                "fd":f.fd,"brs":f.bitrate_switch,"rtr":f.remote,"data":hex_bytes(&f.data)}
        });
        let result = if f.remote {
            Err("remote request has no signal payload".into())
        } else {
            dbc.decode(f.id, f.extended, &f.data)
        };
        match result {
            Ok(decoded) => {
                row["message"] = decoded.message.into();
                row["units"] = serde_json::to_value(decoded.units)?;
                row["signals"] = serde_json::to_value(decoded.signals)?;
            }
            Err(error) => {
                errors += 1;
                row["error"] = error.into();
            }
        }
        serde_json::to_writer(&mut out, &row)?;
        writeln!(out)?;
    }
    out.flush()?;
    anyhow::ensure!(errors == 0, "{errors} CAN frames could not be decoded");
    Ok(())
}
