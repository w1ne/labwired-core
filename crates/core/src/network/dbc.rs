// SPDX-License-Identifier: MIT
//! Decode integer DBC signals at the trace boundary, outside simulated time.
//! Parse once and reuse for recorded or live frames. Numeric values are
//! physical values, not VAL_ labels. No encoding or extended multiplexing.

use regex::Regex;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};

#[derive(Default)]
pub struct Dbc {
    messages: HashMap<(u32, bool), Message>,
}

struct Message {
    name: String,
    len: usize,
    signals: Vec<Signal>,
    selector: Option<usize>,
}

struct Signal {
    name: String,
    unit: String,
    // Source bit indices, most significant first. Motorola numbering wraps
    // from bit 0 of one byte to bit 7 of the next.
    bits: Vec<usize>,
    signed: bool,
    factor: f64,
    offset: f64,
    branch: Option<u64>,
}

#[derive(Serialize, Debug)]
pub struct Decoded<'a> {
    pub message: &'a str,
    pub signals: BTreeMap<&'a str, f64>,
    pub units: BTreeMap<&'a str, &'a str>,
}

impl Signal {
    fn raw(&self, data: &[u8]) -> u64 {
        self.bits.iter().fold(0, |v, &bit| {
            (v << 1) | u64::from((data[bit / 8] >> (bit % 8)) & 1)
        })
    }

    fn physical(&self, data: &[u8]) -> Result<f64, String> {
        let raw = self.raw(data);
        let value = if self.signed {
            let shift = 64 - self.bits.len();
            i128::from(((raw << shift) as i64) >> shift)
        } else {
            i128::from(raw)
        };
        if self.factor != 0.0 && (value as f64) as i128 != value {
            return Err(format!("{} exceeds exact numeric precision", self.name));
        }
        let scaled = value as f64 * self.factor + self.offset;
        if !scaled.is_finite() {
            return Err(format!("{} overflow", self.name));
        }
        Ok(scaled)
    }
}

impl Dbc {
    pub fn parse(text: &str) -> Result<Self, String> {
        let bo = Regex::new(r"^BO_\s+([0-9]+)\s+(\w+)\s*:\s*([0-9]+)\s+\S+\s*$").unwrap();
        let sg = Regex::new(r#"^SG_\s+(\w+)\s*(M|m[0-9]+)?\s*:\s*([0-9]+)\|([0-9]+)@([01])([+-])\s*\(\s*([^,]+),\s*([^)]+)\)\s*\[[^\]]*\]\s*"([^"]*)""#).unwrap();
        let mut db = Self::default();
        let mut current = None;
        for (i, line) in text.lines().enumerate() {
            let line = line.trim();
            let bad = || format!("invalid or unsupported DBC declaration on line {}", i + 1);
            let mut fields = line.split_whitespace();
            let Some(tag) = fields.next() else { continue };
            match tag {
                "BO_" => {
                    let c = bo.captures(line).ok_or_else(bad)?;
                    let raw: u32 = c[1].parse().map_err(|_| bad())?;
                    let key = (raw & 0x7fff_ffff, raw >> 31 != 0);
                    let len = c[3].parse().map_err(|_| bad())?;
                    if key.0 > if key.1 { 0x1fff_ffff } else { 0x7ff }
                        || len > 64
                        || db.messages.contains_key(&key)
                    {
                        return Err(bad());
                    }
                    db.messages.insert(
                        key,
                        Message {
                            name: c[2].into(),
                            len,
                            signals: vec![],
                            selector: None,
                        },
                    );
                    current = db.messages.get_mut(&key);
                }
                "SG_" => {
                    let msg: &mut Message = current.as_deref_mut().ok_or_else(bad)?;
                    let c = sg.captures(line).ok_or_else(bad)?;
                    let mut bit: usize = c[3].parse().map_err(|_| bad())?;
                    let width: usize = c[4].parse().map_err(|_| bad())?;
                    if !(1..=64).contains(&width) {
                        return Err(bad());
                    }
                    let little = &c[5] == "1";
                    let mut bits = Vec::with_capacity(width);
                    for _ in 0..width {
                        if bit >= msg.len * 8 {
                            return Err(bad());
                        }
                        bits.push(bit);
                        bit = if little {
                            bit + 1
                        } else if bit % 8 == 0 {
                            bit + 15
                        } else {
                            bit - 1
                        };
                    }
                    if little {
                        bits.reverse()
                    }
                    let branch = match c.get(2).map(|s| s.as_str()) {
                        Some("M") => {
                            if msg.selector.replace(msg.signals.len()).is_some() || &c[6] == "-" {
                                return Err(bad());
                            }
                            None
                        }
                        Some(m) => Some(m[1..].parse().map_err(|_| bad())?),
                        None => None,
                    };
                    let factor: f64 = c[7].trim().parse().map_err(|_| bad())?;
                    let offset: f64 = c[8].trim().parse().map_err(|_| bad())?;
                    if !factor.is_finite()
                        || !offset.is_finite()
                        || msg.signals.iter().any(|s| {
                            (branch.is_none() || s.branch.is_none() || s.branch == branch)
                                && (s.name == c[1] || s.bits.iter().any(|bit| bits.contains(bit)))
                        })
                    {
                        return Err(bad());
                    }
                    msg.signals.push(Signal {
                        name: c[1].into(),
                        unit: c[9].into(),
                        bits,
                        signed: &c[6] == "-",
                        factor,
                        offset,
                        branch,
                    });
                }
                // Bare keywords also occur in the NS_ list.
                "SIG_VALTYPE_" | "SG_MUL_VAL_" | "SIG_TYPE_REF_" if fields.next().is_some() => {
                    return Err(bad())
                }
                _ => {}
            }
        }
        if db.messages.is_empty() {
            return Err("no DBC messages".into());
        }
        for msg in db.messages.values() {
            if msg.selector.is_none() && msg.signals.iter().any(|s| s.branch.is_some()) {
                return Err(format!("{} has no multiplexor", msg.name));
            }
        }
        Ok(db)
    }

    pub fn decode(&self, id: u32, extended: bool, data: &[u8]) -> Result<Decoded<'_>, String> {
        let msg = self
            .messages
            .get(&(id, extended))
            .ok_or_else(|| format!("unknown DBC id {id:#x} ext={extended}"))?;
        if data.len() != msg.len {
            return Err(format!("expected {} bytes, got {}", msg.len, data.len()));
        }
        let selector = msg.selector.map(|idx| msg.signals[idx].raw(data));
        let mut decoded = Decoded {
            message: &msg.name,
            signals: BTreeMap::new(),
            units: BTreeMap::new(),
        };
        let mut matched = false;
        for signal in &msg.signals {
            if signal.branch.is_some() {
                if signal.branch != selector {
                    continue;
                }
                matched = true;
            }
            decoded.signals.insert(&signal.name, signal.physical(data)?);
            if !signal.unit.is_empty() {
                decoded.units.insert(&signal.name, &signal.unit);
            }
        }
        if selector.is_some() && !matched {
            return Err(format!("unknown multiplexor value for {}", msg.name));
        }
        Ok(decoded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extended_mux_uses_raw_selector_and_switches_byte_order() {
        let db = Dbc::parse(
            r#"BO_ 2147483649 Demo: 3 ECU
 SG_ Mode M : 0|8@1+ (1,0) [0|1] "" ECU
 SG_ A m1 : 15|16@0- (0.5,-1) [-20000|20000] "V" ECU
 SG_ B m0 : 8|16@1+ (1,0) [0|65535] "" ECU"#,
        )
        .unwrap();
        let a = db.decode(1, true, &[1, 255, 254]).unwrap();
        assert_eq!(a.signals["A"], -2.0);
        assert_eq!(a.units["A"], "V");
        assert!(!a.signals.contains_key("B"));
        assert_eq!(db.decode(1, true, &[0, 1, 2]).unwrap().signals["B"], 513.0);
        assert!(db.decode(1, false, &[0, 1, 2]).is_err());
        assert!(db.decode(1, true, &[1]).is_err());
        assert!(db.decode(1, true, &[2, 0, 0]).is_err());
    }
}
