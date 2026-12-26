// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Parser for the SPICE subset the in-core analog engine solves.
//!
//! The subset is deliberately small, because everything in it has to stay
//! deterministic in the browser with no dependencies. Unsupported elements
//! and circuit constructs such as subcircuits, model libraries, and AC/DC
//! sweeps are not approximated or silently dropped: they are a hard error that
//! names the line and points at the ngspice adapter, which supports a much
//! larger SPICE subset.
//!
//! ## Elements
//!
//! | Element | Line |
//! |---|---|
//! | Resistor | `R<name> n1 n2 <value> [beta=<K> [tnom=<°C>] [temp=<°C>]] [tc1=<1/°C> [tc2=<1/°C²>] [tnom=<°C>] [temp=<°C>]` |
//! | Capacitor | `C<name> n1 n2 <value> [ic=<v>]` |
//! | Inductor | `L<name> n1 n2 <value> [ic=<i>]` |
//! | Mutual inductance | `K<name> L<name1> L<name2> <k>` |
//! | Voltage source | `V<name> n+ n- <source>` |
//! | Current source | `I<name> n+ n- <source>` |
//! | Switch | `S<name> n1 n2 <ctrl> ron=<r> roff=<r>` or `S<name> n1 n2 nc+ nc- vt=<v> [vh=<v>] [invert=0\|1] ron=<r> roff=<r>` |
//! | Voltage switch | `S<name> n1 n2 nc+ nc- vt=<v> [vh=<v>] [invert=0|1] [signed=0|1] ron=<r> roff=<r>` |
//! | ngspice switch | `S<name> n1 n2 nc+ nc- <model>` with `.model <model> SW(VT= VH= RON= ROFF=)` |
//! | Diode | `D<name> n+ n- <model>` |
//! | BJT | `Q<name> nc nb ne <model>` |
//! | MOSFET | `M<name> nd ng ns nb <model> [w=<m>] [l=<m>] [ad=<m²>] [as=<m²>] [pd=<m>] [ps=<m>] [nrd=<squares>] [nrs=<squares>]` |
//! | JFET | `J<name> nd ng ns <model>` |
//! | VCVS | `E<name> n+ n- nc+ nc- <gain>` |
//! | VCCS | `G<name> n+ n- nc+ nc- <transconductance>` |
//! | CCCS | `F<name> n+ n- <vsource> <gain>` |
//! | CCVS | `H<name> n+ n- <vsource> <transresistance>` |
//! | Op-amp / comparator | `X<name> in+ in- v+ v- out <model>` |
//!
//! The four dependent sources are SPICE's linear ones and nothing more: `POLY`,
//! `VALUE={...}` and `TABLE` forms are refused by name. `E` and `H` each add a
//! branch current, numbered after every voltage source and inductor; `F` and
//! `H` read the branch current of the element they name, which must be one that
//! carries one (a `V`, `L`, `E` or `H`).
//!
//! A `K` element couples two inductors with signed mutual inductance
//! `M = k·sqrt(L1·L2)`. Each inductor's terminal order defines its dot
//! convention: positive `k` gives aiding voltage for currents entering both
//! first-listed terminals. Coupling lines may precede their inductors.
//!
//! `X` is SPICE's subcircuit call, and the in-core engine has no subcircuits.
//! It accepts an `X` line only when its model names an `OPAMP` or `COMP` card
//! (built in, or declared with `.model`); the pin order is the one vendor
//! op-amp and comparator models use (`IN+ IN- VCC VEE OUT`). Any other `X` line
//! is a real subcircuit call and is refused with the pointer to ngspice. The
//! element is lowered, at parse time, into the primitives above; see
//! [`OpAmpModel`] and [`ComparatorModel`] for exactly what it becomes.
//!
//! `<source>` is `[dc] <value>`, `SIN(vo va freq [td [theta]])`,
//! `PULSE(v1 v2 [td [tr [tf [pw [per]]]]])`, `EXP(v1 v2 td1 tau1 td2 tau2)`,
//! `PWL(t1 v1 [t2 v2 ...])`, `SFFM(vo va fc mdi fm [td [phasem [phasec]]])` or
//! `AM(vo vmo vma fm fc [td [phasem [phasec]]])`,
//! spelled as in SPICE. A source that
//! carries a function is driven by the clock, so it cannot also be a routed
//! input — [`super::adapter`] rejects a manifest that wires one.
//!
//! A resistor can use either an NTC `beta` law or the instance coefficients
//! `tc1`/`tc2`, not both. The polynomial form is
//! `R = Rnom · (1 + TC1·ΔT + TC2·ΔT²)`; `tnom` and `temp` default to 27 °C for
//! that form. The temperature is imposed externally; self-heating is not
//! modelled.
//!
//! ## Models
//!
//! `.model <name> D|NPN|PNP|NMOS|PMOS|NJF|PJF (<param>=<value> ...)` declares a model
//! card; parameters may also be written without the parentheses, and a card may
//! be declared after the elements that use it. The parser records unsupported
//! parameters on referenced diode, BJT, JFET, and MOSFET cards; analog adapters
//! reject runs that use those cards rather than claiming unsupported behavior.
//! Temperature settings and control blocks are also recorded and rejected by
//! the adapter. See [`super::device`] for the supported equations and limits.
//! OPAMP and COMP `IBIAS`/`IOS` model the
//! average and signed difference of DC currents at the two input pins; `RIN`
//! models fixed differential resistance between them, and `RINCM` models an
//! equal fixed resistance from each input to `V−`; `CMRR` converts common-mode
//! input voltage relative to the supply midpoint into input-referred
//! differential voltage;
//! `CINCM` models common-mode capacitance from each input to `V−`, `CIND`
//! models differential capacitance between the inputs, `IQ` models a
//! constant quiescent current from `V+` to `V−`, OPAMP `IOLIM` clamps the
//! output current symmetrically, and OPAMP `SR` caps the gain-node capacitor
//! current for large-signal slew. BJT
//! high-injection rolloff from `IKF`/`IKR` with optional `NKF` (default
//! exponent 0.5), base recombination from `ISE`/`NE`/`ISC`/`NC`, and transit-time
//! charge from `TF`/`TR`,
//! including the forward `XTF`/`VTF`/`ITF` adjustment, plus ohmic terminal
//! resistances `RB`/`RC`/`RE` are modelled. JFET
//! channel current uses the Parker–Skellern fit `B` (default 1); terminal
//! resistances `RD`/`RS` create series resistors to its intrinsic
//! drain/source nodes. MOSFET `RD`/`RS` and `RSH` multiplied by instance
//! `NRD`/`NRS` do the same; level-1 `GAMMA`/`PHI` body effect is also modelled;
//! MOSFET `IS` is used for the two bulk junction currents. `CGSO` and
//! `CGDO` are capacitance per unit width (F/m), and `CGBO` is capacitance per
//! unit length (F/m); each is multiplied by instance `W` or `L` and integrated
//! as linear overlap charge. `CBD` and `CBS` integrate nonlinear bulk junction
//! charge with the shared `PB`, `MJ`, and `FC` parameters; each explicitly
//! supplied total capacitance takes precedence over `CJ` times its area.
//! Otherwise `CJ` scales by `AD`/`AS`, and `CJSW` scales independently by
//! `PD`/`PS`, using `MJSW` for sidewall grading. `TOX`, when present, enables
//! intrinsic channel charge: Meyer by default, or the engine-specific
//! Ward–Dutton terminal-charge model with `CHARGEMOD=WARD_DUTTON`. See
//! [`super::device`] for what is and is not modelled.
//!
//! An element may also name one of seven built-in cards and skip `.model`
//! entirely: `D` (1N4148-class, `IS=2.52n N=1.752`), `NPN`, `PNP` (β = 100),
//! `NMOS`, `PMOS` (`VTO=±1 V`, `KP=20u`, `LAMBDA=0.02`, bulk `IS=1e-14`),
//! `NJF` and `PJF` (level-1 defaults). Those are *this engine's* convenience
//! values and are not ngspice's parameter defaults; a
//! parameter omitted from a real `.model` line gets ngspice's default, so a
//! deck written out in full means the same thing to both engines.
//!
//! Five more built-in cards name part families, for the same reason: an
//! imported board says `1N4733A` or `LM358`, not a parameter list. They are
//! `1N4733A` (5.1 V zener), `SMAJ5.0A` (5 V TVS), `IDEAL_OPAMP`, `LM358` and
//! `LM393`; [`builtin_model`] gives their values and where each came from.
//! They are *-like* cards — the datasheet's headline numbers, not the vendor's
//! macro model.
//!
//! A diode card may carry `IK`/`IKF` (forward knee current) and `IKR` (reverse
//! knee current) to reduce the Shockley current under high injection. It may
//! also carry `BV` (reverse breakdown voltage), `IBV` (the current
//! at `BV`, default 1 mA) and `NBV` (breakdown emission coefficient, default
//! `N`); with `BV` set the diode is solved with ngspice's three-region level-1
//! equation, and with it unset the diode is exactly what it was before
//! breakdown existed. `ISR`/`NR` add its optional recombination-current branch;
//! `CJO`, `VJ`, `M`, and `FC` add depletion charge to transient steps; `TT`
//! adds quasi-static diffusion charge, or `TT` with `VP > 0` selects the
//! first-order soft reverse-recovery model. BJT `TF`/`TR`
//! add transit-time charge based on the forward/reverse transport current;
//! `XTF`/`VTF`/`ITF` adjust the forward transit time with bias;
//! `RB`/`RC`/`RE` add series resistance between the external terminals and
//! probeable internal junction nodes when nonzero. JFET
//! `CGS`/`CGD`/`PB`/`FC` add gate-junction depletion charge; fixed level-1
//! grading coefficient `M=0.5` is used. MOSFET `CGSO`/`CGDO`/`CGBO` add linear
//! gate overlap charge based on instance `W`/`L`; `TOX` enables intrinsic
//! channel charge (Meyer by default, or engine-specific Ward–Dutton with
//! `CHARGEMOD=WARD_DUTTON`). `.model <name> OPAMP(...)` and
//! `.model <name> COMP(...)` are this engine's own card types, not ngspice's.
//!
//! ## Directives and comments
//!
//! Plus `*` comments, `;`/`$` trailing comments, `.end`, `.ic V(node)=<v>` and
//! `.options`/`.print`/`.tran`/`.save`/`.control`…`.endc`. The low-level
//! parser records temperature settings and script blocks; analog adapters reject
//! those because this engine does not execute them.
//!
//! Note on the first line: a classic SPICE deck treats line 1 as a title and
//! ignores it. This parser does not, because silently dropping an element line
//! is the worst failure mode a netlist parser has. Put a `*` on your comment.

use std::collections::BTreeMap;
use std::fmt;

/// A node reference: `None` is ground, `Some(i)` indexes [`Circuit::node_name`].
pub type NodeRef = Option<usize>;

/// Everything that can go wrong between a netlist string and a solved step.
///
/// Every parse variant carries the 1-based line number and the line's text, so
/// a manifest can report which line of which file the user has to fix.
#[derive(Debug, Clone, PartialEq)]
pub enum AnalogError {
    /// A line is in the subset's vocabulary but malformed.
    Parse {
        /// 1-based line number in the netlist.
        line: usize,
        /// The offending line, trimmed.
        text: String,
        /// What was wrong with it.
        message: String,
    },
    /// A line names an element this engine does not model at all.
    Unsupported {
        /// 1-based line number in the netlist.
        line: usize,
        /// The offending line, trimmed.
        text: String,
    },
    /// The circuit is bigger than the in-core dense solver accepts.
    TooLarge {
        /// Nodes + branch currents the circuit needs.
        unknowns: usize,
        /// The ceiling.
        max: usize,
    },
    /// The MNA matrix has no unique solution (a floating node, a shorted
    /// voltage source, a zero-valued resistor).
    Singular {
        /// The unknown at which elimination found no pivot.
        row: usize,
    },
    /// A device conductance into one node ran away until the matrix lost its
    /// pivot: a junction driven by an ideal source with no series resistance.
    /// The matrix is not singular, so this is not reported as [`Self::Singular`].
    RunawayConductance {
        /// The node with the largest conductance into it.
        node: String,
        /// That conductance, siemens.
        siemens: f64,
    },
    /// Newton–Raphson ran out of iterations on one step of a nonlinear
    /// circuit.
    ///
    /// This is the variant that exists so a hard circuit reports *where* it
    /// gave up instead of quietly filling the trace with `NaN`: the caller
    /// gets the step, the simulated time, and the unknown that was still
    /// moving when the budget ran out.
    NoConvergence {
        /// 0-based internal step index since the solver was built, or `None`
        /// for the DC operating point.
        step: Option<u64>,
        /// Simulated time at the end of the step, in seconds.
        time: f64,
        /// Iterations attempted before giving up.
        iterations: u32,
        /// Name of the unknown with the largest residual movement.
        unknown: String,
        /// How much that unknown still moved on the last iteration.
        delta: f64,
    },
    /// The manifest `config` block is not a usable analog configuration.
    Config(String),
}

impl AnalogError {
    /// 1-based netlist line this error is about, when it is about a line.
    pub fn line(&self) -> Option<usize> {
        match self {
            Self::Parse { line, .. } | Self::Unsupported { line, .. } => Some(*line),
            _ => None,
        }
    }

    /// The netlist line's text, when this error is about a line.
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Parse { text, .. } | Self::Unsupported { text, .. } => Some(text),
            _ => None,
        }
    }
}

impl fmt::Display for AnalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse {
                line,
                text,
                message,
            } => write!(f, "netlist line {line}: {message} (in `{text}`)"),
            // The exact wording the design calls for: it has to tell the user
            // which adapter does support the line they wrote.
            Self::Unsupported { text, .. } => write!(
                f,
                "element `{text}` needs ngspice; use `adapter: external_process` \
                 with `tools/cosim/labwired_ngspice.py`"
            ),
            Self::TooLarge { unknowns, max } => write!(
                f,
                "circuit needs {unknowns} unknowns (nodes + branch currents), over the \
                 in-core limit of {max}; use `adapter: external_process` with \
                 `tools/cosim/labwired_ngspice.py`"
            ),
            Self::Singular { row } => write!(
                f,
                "circuit matrix is singular at unknown {row}: check for a floating node, \
                 a zero-ohm resistor or two voltage sources in parallel"
            ),
            Self::RunawayConductance { node, siemens } => write!(
                f,
                "conductance into node `{node}` reached {siemens:.1e} S, which no part \
                 has: an ideal voltage source probably forward-biases a junction with no \
                 series resistance; add the source's resistance to the netlist"
            ),
            Self::NoConvergence {
                step,
                time,
                iterations,
                unknown,
                delta,
            } => {
                let where_ = match step {
                    Some(step) => format!("step {step} (t = {time:e} s)"),
                    None => "the DC operating point".to_string(),
                };
                write!(
                    f,
                    "Newton iteration did not converge at {where_} after {iterations} \
                     iterations; `{unknown}` was still moving by {delta:e} per iteration. \
                     Try a smaller `substeps` interval, or use `adapter: external_process` \
                     with `tools/cosim/labwired_ngspice.py`"
                )
            }
            Self::Config(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for AnalogError {}

/// Beta-model NTC parameters attached to an `R` element.
///
/// Temperature is an external environment input. Self-heating and thermal
/// inertia are not modelled; at a fixed temperature the part is an ordinary
/// resistor with `R = R25 · exp(B · (1/T − 1/T25))`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NtcModel {
    /// Material beta value, in kelvin.
    pub beta: f64,
    /// The Celsius temperature at which the resistor's `ohms` value applies.
    pub nominal_temperature_celsius: f64,
    /// Current external temperature input, in Celsius.
    pub temperature_celsius: f64,
}

/// Polynomial temperature coefficients on a resistor instance.
///
/// The resistor value is `Rnom · (1 + TC1·ΔT + TC2·ΔT²)`, where `ΔT` is the
/// instance temperature minus the parameter measurement temperature. This is
/// an externally specified temperature; the resistor does not self-heat.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResistorTemperatureModel {
    /// First-order coefficient, per °C.
    pub tc1: f64,
    /// Second-order coefficient, per °C².
    pub tc2: f64,
    /// Parameter measurement temperature, in °C.
    pub nominal_temperature_celsius: f64,
    /// Instance temperature, in °C.
    pub temperature_celsius: f64,
}

impl ResistorTemperatureModel {
    /// Resistance at `temperature_celsius`, in ohms.
    pub fn resistance_ohms(self, nominal_ohms: f64) -> f64 {
        let delta = self.temperature_celsius - self.nominal_temperature_celsius;
        nominal_ohms * (1.0 + self.tc1 * delta + self.tc2 * delta * delta)
    }
}

impl NtcModel {
    /// Resistance at `temperature_celsius`, in ohms.
    pub fn resistance_ohms(self, r25_ohms: f64) -> f64 {
        let t = self.temperature_celsius + 273.15;
        let t25 = self.nominal_temperature_celsius + 273.15;
        r25_ohms * libm::exp(self.beta * (1.0 / t - 1.0 / t25))
    }
}

/// `R<name> n1 n2 <ohms>` with optional NTC or `tc1=`/`tc2=` temperature data.
#[derive(Debug, Clone, PartialEq)]
pub struct Resistor {
    /// Element name as written, e.g. `R1`.
    pub name: String,
    /// First terminal.
    pub a: NodeRef,
    /// Second terminal.
    pub b: NodeRef,
    /// Fixed resistance, or nominal resistance for either temperature model.
    pub ohms: f64,
    /// Optional external-temperature Beta model.
    pub ntc: Option<NtcModel>,
    /// Optional first- and second-order temperature coefficient model.
    pub temperature_coefficients: Option<ResistorTemperatureModel>,
}

impl Resistor {
    /// Resistance at the model's current external temperature, in ohms.
    pub fn resistance_ohms(&self) -> f64 {
        if let Some(ntc) = self.ntc {
            ntc.resistance_ohms(self.ohms)
        } else if let Some(model) = self.temperature_coefficients {
            model.resistance_ohms(self.ohms)
        } else {
            self.ohms
        }
    }
}

/// `C<name> n1 n2 <farads> [ic=<volts>]`.
#[derive(Debug, Clone, PartialEq)]
pub struct Capacitor {
    /// Element name as written.
    pub name: String,
    /// Positive terminal (the one `ic=` is measured at, relative to `b`).
    pub a: NodeRef,
    /// Negative terminal.
    pub b: NodeRef,
    /// Capacitance in farads.
    pub farads: f64,
    /// Initial voltage across the element, overriding the operating point.
    pub ic: Option<f64>,
}

/// `L<name> n1 n2 <henries> [ic=<amps>]`.
#[derive(Debug, Clone, PartialEq)]
pub struct Inductor {
    /// Element name as written.
    pub name: String,
    /// Terminal the branch current flows into.
    pub a: NodeRef,
    /// Terminal the branch current flows out of.
    pub b: NodeRef,
    /// Inductance in henries.
    pub henries: f64,
    /// Initial current `a` → `b`, overriding the operating point.
    pub ic: Option<f64>,
}

/// `K<name> L<name1> L<name2> <k>` — a pair of magnetically coupled
/// inductors. `mutual_henries` is signed, so a negative coupling coefficient
/// reverses the dot convention.
#[derive(Debug, Clone, PartialEq)]
pub struct MutualInductor {
    /// Element name as written.
    pub name: String,
    /// Index of the first coupled inductor in [`Circuit::inductors`].
    pub first: usize,
    /// Index of the second coupled inductor in [`Circuit::inductors`].
    pub second: usize,
    /// Signed mutual inductance in henries: `k·sqrt(L1·L2)`.
    pub mutual_henries: f64,
}

/// How an independent source's value depends on time.
///
/// The operating point is solved at `t = 0` with [`Waveform::at`] evaluated
/// there, which is what SPICE's `.tran` does when it is not given `uic`, so a
/// deck starts from the same state in both engines.
#[derive(Debug, Clone, PartialEq)]
pub enum Waveform {
    /// A constant. This is the only kind a routed input may drive.
    Dc(f64),
    /// `SIN(vo va freq [td [theta]])`:
    /// `vo + va·exp(−(t−td)·theta)·sin(2π·freq·(t−td))` after `td`, `vo`
    /// before it.
    Sin {
        /// Offset, volts or amps.
        offset: f64,
        /// Peak amplitude.
        amplitude: f64,
        /// Frequency in hertz.
        frequency: f64,
        /// Delay before the sine starts, seconds.
        delay: f64,
        /// Exponential damping factor, 1/s.
        theta: f64,
    },
    /// `PULSE(v1 v2 [td [tr [tf [pw [per]]]]])` — a trapezoidal pulse train.
    Pulse {
        /// Initial (and resting) value.
        v1: f64,
        /// Pulsed value.
        v2: f64,
        /// Delay before the first edge, seconds.
        delay: f64,
        /// Rise time, seconds.
        rise: f64,
        /// Fall time, seconds.
        fall: f64,
        /// Time held at `v2`, seconds, not counting the edges.
        width: f64,
        /// Period, seconds.
        period: f64,
    },
    /// `EXP(v1 v2 td1 tau1 td2 tau2)`: `v1` until `td1`, then an exponential
    /// approach to `v2` with time constant `tau1`; from `td2` a second
    /// exponential with time constant `tau2` is added that pulls back toward
    /// `v1`.
    Exp {
        /// Initial value.
        v1: f64,
        /// Value the rise approaches.
        v2: f64,
        /// Delay before the rise starts, seconds.
        rise_delay: f64,
        /// Rise time constant, seconds.
        rise_tau: f64,
        /// Delay before the fall starts, seconds.
        fall_delay: f64,
        /// Fall time constant, seconds.
        fall_tau: f64,
    },
    /// `PWL(t1 v1 [t2 v2 ...])`: straight lines between `(time, value)`
    /// points, `v1` before the first point and the last value after the last
    /// point. Times do not decrease; a time given twice is a step that holds
    /// the earlier value at that time.
    Pwl(Vec<(f64, f64)>),
    /// Voltage-source PWL with a time shift (`td=`) or a repeating span (`r=`).
    PwlWithOptions {
        /// The `(time, value)` points.
        points: Vec<(f64, f64)>,
        /// The `td=` delay, seconds.
        delay: f64,
        /// Index of the point that `r=` names, where each repeat starts.
        repeat_from: Option<usize>,
    },
    /// `SFFM(vo va fc mdi fm [td [phasem [phasec]]])`: a single-frequency FM
    /// sine, `vo + va·sin(2π·fc·τ + phasec + mdi·sin(2π·fm·τ + phasem))` with
    /// `τ = t - td`, for `τ > 0`, and 0 at `τ <= 0`. The phases are in
    /// degrees.
    ///
    /// This is the ngspice-46 and later order, which the browser
    /// (ngspice-47) runs. ngspice-43 to 45 read the third and fifth values
    /// the other way round (upstream commit `b5112b18e5` put them back). The
    /// first five values are required, with `0 <= mdi <= fc/fm`, the range
    /// ngspice clamps `mdi` into.
    Sffm {
        /// Offset, volts or amps.
        offset: f64,
        /// Peak amplitude.
        amplitude: f64,
        /// Carrier frequency in hertz.
        carrier: f64,
        /// Modulation index.
        index: f64,
        /// Modulating frequency in hertz.
        signal: f64,
        /// `td`: seconds at 0 before the waveform starts.
        delay: f64,
        /// `phasem`: phase of the modulating sine, degrees.
        signal_phase: f64,
        /// `phasec`: phase of the carrier, degrees.
        carrier_phase: f64,
    },
    /// `AM(vo vmo vma fm fc [td [phasem [phasec]]])`: an amplitude-modulated
    /// sine, `vo + (vmo + vma·sin(2π·fm·τ + phasem))·sin(2π·fc·τ + phasec)`
    /// with `τ = t - td`, for `τ > 0`, and 0 at `τ <= 0`. The phases are in
    /// degrees.
    ///
    /// This is the ngspice-43 and later order and formula. ngspice-42 and
    /// earlier read `AM(va vo mf fc td)` with a different formula. The first
    /// five values are required.
    Am {
        /// Offset, volts or amps.
        offset: f64,
        /// Carrier amplitude without modulation.
        amplitude: f64,
        /// Peak of the modulating sine.
        modulation: f64,
        /// Modulating frequency in hertz.
        signal: f64,
        /// Carrier frequency in hertz.
        carrier: f64,
        /// `td`: seconds at 0 before the waveform starts.
        delay: f64,
        /// `phasem`: phase of the modulating sine, degrees.
        signal_phase: f64,
        /// `phasec`: phase of the carrier, degrees.
        carrier_phase: f64,
    },
}

/// A SPICE phase in degrees, in radians, with ngspice's arithmetic.
fn radians(degrees: f64) -> f64 {
    degrees * core::f64::consts::PI / 180.0
}

impl Waveform {
    /// Value at `t` seconds.
    ///
    /// Deterministic: `sin`, `exp` and `floor` come from `libm` rather than
    /// from the platform's libm, for the reason [`super::device`] gives.
    pub fn at(&self, t: f64) -> f64 {
        match *self {
            Self::Exp {
                v1,
                v2,
                rise_delay,
                rise_tau,
                fall_delay,
                fall_tau,
            } => {
                let mut value = v1;
                if t > rise_delay {
                    value += (v2 - v1) * (1.0 - libm::exp(-(t - rise_delay) / rise_tau));
                }
                if t > fall_delay {
                    value += (v1 - v2) * (1.0 - libm::exp(-(t - fall_delay) / fall_tau));
                }
                value
            }
            Self::Pwl(ref points) => Self::pwl_at(t, points, Self::pwl_slack(t, points)),
            Self::PwlWithOptions {
                ref points,
                delay,
                repeat_from,
            } => Self::pwl_at(
                Self::pwl_phase(t, points, delay, repeat_from).1,
                points,
                Self::pwl_slack(t, points),
            ),
            Self::Dc(value) => value,
            Self::Sffm {
                offset,
                amplitude,
                carrier,
                index,
                signal,
                delay,
                signal_phase,
                carrier_phase,
            } => {
                // ngspice holds the source at 0 until the delay has passed,
                // so the operating point sees 0 even when `vo` is not.
                let t = t - delay;
                if t <= 0.0 {
                    return 0.0;
                }
                let tau = 2.0 * core::f64::consts::PI;
                let (phasem, phasec) = (radians(signal_phase), radians(carrier_phase));
                offset
                    + amplitude
                        * libm::sin(
                            (tau * carrier * t + phasec)
                                + index * libm::sin(tau * signal * t + phasem),
                        )
            }
            Self::Am {
                offset,
                amplitude,
                modulation,
                signal,
                carrier,
                delay,
                signal_phase,
                carrier_phase,
            } => {
                // The same 0 V start as SFFM.
                let t = t - delay;
                if t <= 0.0 {
                    return 0.0;
                }
                let tau = 2.0 * core::f64::consts::PI;
                let (phasem, phasec) = (radians(signal_phase), radians(carrier_phase));
                offset
                    + (amplitude + modulation * libm::sin(tau * signal * t + phasem))
                        * libm::sin(tau * carrier * t + phasec)
            }
            Self::Sin {
                offset,
                amplitude,
                frequency,
                delay,
                theta,
            } => {
                if t <= delay {
                    offset
                } else {
                    let elapsed = t - delay;
                    let envelope = if theta == 0.0 {
                        1.0
                    } else {
                        libm::exp(-elapsed * theta)
                    };
                    offset
                        + amplitude
                            * envelope
                            * libm::sin(2.0 * core::f64::consts::PI * frequency * elapsed)
                }
            }
            Self::Pulse {
                v1,
                v2,
                delay,
                rise,
                fall,
                width,
                period,
            } => {
                if t < delay {
                    return v1;
                }
                let mut phase = t - delay;
                if period > 0.0 && phase >= period {
                    phase -= libm::floor(phase / period) * period;
                }
                if rise > 0.0 && phase < rise {
                    v1 + (v2 - v1) * (phase / rise)
                } else if phase < rise + width {
                    v2
                } else if fall > 0.0 && phase < rise + width + fall {
                    v2 + (v1 - v2) * ((phase - rise - width) / fall)
                } else {
                    v1
                }
            }
        }
    }

    /// True when a routed input may drive this source.
    pub fn is_constant(&self) -> bool {
        matches!(self, Self::Dc(_))
    }

    /// True when this waveform's slope changes somewhere in `(from, to]`.
    ///
    /// The solver carries the reactive elements' derivative from the previous
    /// step. That derivative is still consistent across a step of a smooth
    /// waveform, but not across a corner: a pulse edge, or the moment a
    /// delayed sine starts. [`Solver::advance`](super::mna::Solver) restarts
    /// trapezoidal integration with backward Euler on the step that ends at
    /// the corner (see the `mna` module docs). A waveform that merely changes
    /// value every step is not a corner.
    ///
    /// The step is half open, `(from, to]`, so a corner exactly on a step
    /// boundary restarts the step that arrives at it, and the next step
    /// resumes trapezoidal from the consistent state backward Euler leaves.
    /// That is the breakpoint rule SPICE uses.
    ///
    /// A pulse or exponential whose two levels are equal, a sine of zero
    /// amplitude and a table of one level are constant and have no corners.
    pub fn has_corner_between(&self, from: f64, to: f64) -> bool {
        if !matches!(from.partial_cmp(&to), Some(std::cmp::Ordering::Less)) {
            return false;
        }
        match *self {
            Self::Dc(_) => false,
            // Smooth for `t > td`. ngspice sets no breakpoint at the step
            // from the operating point to `vo` at `td = 0`, so neither does
            // this engine. A later start is a corner, as for a delayed sine.
            Self::Sffm { delay, .. } | Self::Am { delay, .. } => {
                delay > 0.0 && from < delay && to >= delay
            }
            Self::Exp {
                v1,
                v2,
                rise_delay,
                fall_delay,
                ..
            } => {
                v1 != v2
                    && [rise_delay, fall_delay]
                        .iter()
                        .any(|&corner| from < corner && corner <= to)
            }
            Self::Pwl(ref points) => {
                Self::pwl_has_corner(points, from, to, false, Self::pwl_slack(to, points))
            }
            Self::PwlWithOptions {
                ref points,
                delay,
                repeat_from,
            } => {
                let (from_cycles, from_time) = Self::pwl_phase(from, points, delay, repeat_from);
                let (to_cycles, to_time) = Self::pwl_phase(to, points, delay, repeat_from);
                Self::pwl_has_corner(
                    points,
                    from_time,
                    to_time,
                    from_cycles != to_cycles,
                    Self::pwl_slack(to, points),
                )
            }
            Self::Sin {
                amplitude, delay, ..
            } => amplitude != 0.0 && from < delay && to >= delay,
            Self::Pulse {
                v1,
                v2,
                delay,
                rise,
                fall,
                width,
                period,
            } => {
                if v1 == v2 {
                    return false;
                }
                // A pulse with zero rise, width and fall never leaves `v1`
                // according to `at`, yet the wrap counts below still report a
                // corner each period. That over-reports by one backward-Euler
                // step per period, which changes no value and is harmless.
                // The phase arithmetic must match `at` exactly: a corner is a
                // segment boundary of the waveform `at` evaluates, so deriving
                // the corner from different arithmetic can miss an edge that
                // sits within one rounding step of `to`.
                if from < delay {
                    return to >= delay;
                }
                let (from_cycles, from_phase) = Self::pulse_phase(from, delay, period);
                let (to_cycles, to_phase) = Self::pulse_phase(to, delay, period);
                if from_cycles != to_cycles {
                    return true;
                }
                // Segment boundaries inside one period: the end of the rise,
                // the end of the top and the end of the fall. The start of the
                // rise is phase 0, which only `from` or a wrap can reach here.
                [rise, rise + width, rise + width + fall]
                    .iter()
                    .any(|&corner| from_phase < corner && corner <= to_phase)
            }
        }
    }

    /// How far a solver clock at `clock` seconds can be from a table time it
    /// was meant to land on. ngspice lands on a table time exactly, with a
    /// breakpoint. A fixed-step clock is a sum of steps and arrives a little
    /// to either side, which at a step would pick the value one solver step
    /// early or late. The sum's error grows with the clock, not with the
    /// table time, so the slack is relative to the clock. A long run would
    /// let that swallow a short table, so the slack also stays at most 1e-3
    /// of the shortest segment. A solver step finer than the slack, which
    /// takes a run of more than 1e9 such steps, can still see the step one
    /// solver step late.
    fn pwl_slack(clock: f64, points: &[(f64, f64)]) -> f64 {
        let shortest = points
            .windows(2)
            .map(|pair| pair[1].0 - pair[0].0)
            .filter(|&gap| gap > 0.0)
            .fold(f64::INFINITY, f64::min);
        (clock.abs() * 1e-9).min(shortest * 1e-3)
    }

    /// `t`, or the time of the step (a time given twice) within `slack` of it.
    fn pwl_snap(t: f64, points: &[(f64, f64)], slack: f64) -> f64 {
        points
            .windows(2)
            .find(|pair| pair[0].0 == pair[1].0 && (t - pair[0].0).abs() <= slack)
            .map_or(t, |pair| pair[0].0)
    }

    fn pwl_at(t: f64, points: &[(f64, f64)], slack: f64) -> f64 {
        let Some(&(first_time, first_value)) = points.first() else {
            return 0.0;
        };
        let t = Self::pwl_snap(t, points, slack);
        if t <= first_time {
            return first_value;
        }
        // First point at or after `t`; every earlier point is before it.
        let next = points.partition_point(|&(time, _)| time < t).max(1);
        let Some(&(t1, v1)) = points.get(next) else {
            return points[points.len() - 1].1;
        };
        let (t0, v0) = points[next - 1];
        let fraction = (t - t0) / (t1 - t0);
        let delta = v1 - v0;
        if delta.is_finite() {
            v0 + delta * fraction
        } else {
            // Use the weighted form when the difference of two finite
            // endpoints overflows, such as -1e308 to 1e308.
            v0 * (1.0 - fraction) + v1 * fraction
        }
    }

    fn pwl_has_corner(
        points: &[(f64, f64)],
        from: f64,
        to: f64,
        crosses_repeat: bool,
        slack: f64,
    ) -> bool {
        let from = Self::pwl_snap(from, points, slack);
        let to = Self::pwl_snap(to, points, slack);
        // Every point counts, including points on a straight segment.
        points.iter().any(|&(_, value)| value != points[0].1)
            && (crosses_repeat
                || points.iter().any(|&(time, _)| from < time && time <= to)
                // A time given twice is a step. `pwl_at` holds the earlier
                // value at that time, as ngspice does, so the jump is inside
                // the step that leaves it.
                || points
                    .windows(2)
                    .any(|pair| pair[0].0 == pair[1].0 && from <= pair[0].0 && pair[0].0 < to))
    }

    /// Maps `t` onto the PWL table time, as ngspice's `vsrcload.c` does:
    /// subtract the delay, then, past the last point of a repeating table,
    /// fold back into the span from the repeat point to the last point.
    /// Returns the whole repeats counted and the table time.
    fn pwl_phase(
        t: f64,
        points: &[(f64, f64)],
        delay: f64,
        repeat_from: Option<usize>,
    ) -> (f64, f64) {
        let slack = Self::pwl_slack(t, points);
        let t = t - delay;
        let end = points.last().map_or(0.0, |&(time, _)| time);
        let Some(start) = repeat_from.and_then(|index| points.get(index)).map(|p| p.0) else {
            return (0.0, t);
        };
        if t <= end || start >= end {
            return (0.0, t);
        }
        let period = end - start;
        let elapsed = t - start;
        let cycles = libm::floor(elapsed / period);
        let phase = if cycles.is_finite() {
            elapsed - cycles * period
        } else {
            libm::fmod(elapsed, period)
        };
        // The table has a step at each repeat when its value at the last
        // time is another one than it repeats from. That value is the first
        // one given for the last time, so a table that steps at its last
        // point counts. When the repeat point is itself a step, the span
        // resumes at the last value given for it. A time on that step is
        // still the end of the span.
        let held = points[points.partition_point(|&(time, _)| time < end)].1;
        let resumed = points[points.partition_point(|&(time, _)| time <= start) - 1].1;
        let steps = repeat_from.is_some_and(|index| points[index].1 != held) || resumed != held;
        if steps && phase <= slack {
            return (cycles - 1.0, end);
        }
        if steps && period - phase <= slack {
            return (cycles, end);
        }
        (cycles, phase + start)
    }

    /// Splits `t` into whole periods after `delay` and the phase inside the
    /// period, using the same arithmetic as [`Self::at`].
    fn pulse_phase(t: f64, delay: f64, period: f64) -> (f64, f64) {
        let mut phase = t - delay;
        if period > 0.0 && phase >= period {
            let cycles = libm::floor(phase / period);
            phase -= cycles * period;
            (cycles, phase)
        } else {
            (0.0, phase)
        }
    }
}

/// `V<name> n+ n- <source>`.
#[derive(Debug, Clone, PartialEq)]
pub struct VoltageSource {
    /// Element name as written, e.g. `Vgpio`.
    pub name: String,
    /// Positive terminal.
    pub p: NodeRef,
    /// Negative terminal.
    pub n: NodeRef,
    /// Value at `t = 0`; routed inputs replace it once time runs.
    pub dc: f64,
    /// Time dependence. `Dc` sources are the ones a routed input may drive.
    pub wave: Waveform,
}

/// `I<name> n+ n- <source>`. Positive current flows from `p` through the
/// source to `n`, as in SPICE.
#[derive(Debug, Clone, PartialEq)]
pub struct CurrentSource {
    /// Element name as written.
    pub name: String,
    /// Positive terminal.
    pub p: NodeRef,
    /// Negative terminal.
    pub n: NodeRef,
    /// Value at `t = 0`; routed inputs replace it once time runs.
    pub dc: f64,
    /// Time dependence. `Dc` sources are the ones a routed input may drive.
    pub wave: Waveform,
}

/// Which way round a three-terminal device's junctions face.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Polarity {
    /// NPN or N-channel: the device conducts for positive controlling
    /// voltages, and its sign factor is `+1`.
    N,
    /// PNP or P-channel: every terminal voltage and current is mirrored, and
    /// its sign factor is `−1`.
    P,
}

impl Polarity {
    /// `+1.0` for [`Polarity::N`], `−1.0` for [`Polarity::P`] — the factor
    /// that turns circuit coordinates into device coordinates.
    pub fn sign(self) -> f64 {
        match self {
            Self::N => 1.0,
            Self::P => -1.0,
        }
    }
}

/// Resolved parameters of a `.model <name> D(...)` card.
///
/// Defaults are ngspice's, so a `.model` line that omits a parameter means the
/// same thing to both engines.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DiodeModel {
    /// Saturation current `IS`, amps.
    pub is: f64,
    /// Emission coefficient `N`.
    pub n: f64,
    /// Forward high-injection knee current `IK` (also called `IKF`), amps.
    /// Zero disables the correction, matching ngspice's default.
    pub ik: f64,
    /// Reverse high-injection knee current `IKR`, amps. Zero disables the
    /// correction, matching ngspice's default.
    pub ikr: f64,
    /// Recombination saturation current `ISR`, amps. Zero means the optional
    /// ngspice recombination branch is disabled, matching an omitted `ISR`.
    pub isr: f64,
    /// Recombination emission coefficient `NR`, default 2 in ngspice 47.
    pub nr: f64,
    /// Ohmic series resistance `RS`. Non-zero adds one internal node.
    pub rs: f64,
    /// Forward transit time `TT`, seconds. Zero disables diffusion charge,
    /// matching ngspice's default.
    pub tt: f64,
    /// Soft reverse-recovery coefficient `VP`. Positive `VP` with positive
    /// `TT` replaces quasi-static diffusion charge with a first-order charge
    /// state; zero keeps `Qd = TT·Id`.
    pub vp: f64,
    /// Reverse breakdown voltage `BV`, volts, positive. `None` is a diode
    /// with no breakdown at all, solved exactly as before `BV` existed.
    pub bv: Option<f64>,
    /// Current at the breakdown knee `IBV`, amps. ngspice-47's default, 1 mA.
    pub ibv: f64,
    /// Breakdown emission coefficient `NBV`. `None` means "same as `N`",
    /// which is ngspice's default.
    pub nbv: Option<f64>,
    /// Zero-bias junction capacitance `CJO`, farads. Zero disables depletion
    /// charge, matching ngspice's default.
    pub cjo: f64,
    /// Junction potential `VJ`, volts, default 1 V.
    pub vj: f64,
    /// Junction grading coefficient `M`, default 0.5.
    pub m: f64,
    /// Forward-bias depletion-capacitance transition coefficient `FC`, default
    /// 0.5.
    pub fc: f64,
}

impl Default for DiodeModel {
    fn default() -> Self {
        Self {
            is: 1e-14,
            n: 1.0,
            ik: 0.0,
            ikr: 0.0,
            isr: 0.0,
            nr: 2.0,
            rs: 0.0,
            tt: 0.0,
            vp: 0.0,
            bv: None,
            ibv: 1e-3,
            nbv: None,
            cjo: 0.0,
            vj: 1.0,
            m: 0.5,
            fc: 0.5,
        }
    }
}

/// How a comparator's output stage drives its pin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComparatorOutput {
    /// Open collector / open drain: pulls `out` down to `v-` through `ROUT`
    /// when `in+ < in-`, and lets it float otherwise. Needs a pull-up. This is
    /// the LM393/LM339 output.
    OpenCollector,
    /// Push-pull: drives `out` to either rail through `ROUT`.
    PushPull,
}

/// Resolved parameters of a `.model <name> OPAMP(...)` card.
///
/// The element is a voltage-feedback op-amp macro, lowered into primitives:
///
/// ```text
///   gain node p:  G  = AOL/Rg · (v(in+) − v(in−) + VOS)  into p
///                 Rg = 1 MΩ   and   Cg = AOL/(2π·GBW·Rg)   from p to ground
///                 optional SR limits the Cg current to ±(Cg·SR)
///   clamps:       D  p → (v+ − DROP_HI)      D  (v− + DROP_LO) → p
///   output:       Thevenin v(p) behind ROUT, i.e.  G = 1/ROUT into out,
///                 R = ROUT from out to ground; optional IOLIM clamps the
///                 current once |v(p) − v(out)| / ROUT reaches the limit
/// ```
///
/// So the DC gain is `AOL`, the single pole sits at `GBW/AOL`, the unity-gain
/// frequency is `GBW`, and the output cannot leave `[v− + DROP_LO, v+ −
/// DROP_HI]` by more than one clamp-diode drop (a few mV — the clamp diode's
/// emission coefficient is 0.02, so its knee is 50× sharper than silicon's).
/// The clamps are real diodes solved with SPICE's `pnjlim`, which is what lets
/// Newton walk a saturated output back into the linear region. The rails come
/// from the `v+`/`v−` pins, so the same card works at ±15 V and at 3.3 V.
///
/// `IBIAS` is the average signed DC current into `v−`, and `IOS` is the signed
/// difference `I(+) − I(−)`. The input currents are `IBIAS ± IOS/2`; negative
/// values source current from `v−` into the inputs. This is a constant-current
/// approximation, with no input bias temperature dependence.
///
/// `RIN` is a fixed differential resistance between the inputs. Zero disables
/// it; a positive value draws `(v(in+) − v(in−))/RIN` from the non-inverting
/// pin and returns it to the inverting pin. `RINCM` is one fixed resistance
/// from each input to `v−`; zero disables those paths. Neither has temperature
/// dependence.
///
/// `CMRR`, when present, converts common-mode input voltage relative to the
/// supply midpoint into input-referred differential voltage using
/// `10^(−CMRR/20)`. Omission gives ideal common-mode rejection.
///
/// `IOLIM` is an optional, symmetric output-current limit. Below the limit the
/// output follows the normal Thevenin source and `ROUT`; above it, the output
/// current is held at `±IOLIM`. Omission leaves the output stage unlimited.
///
/// `SR` (volts/second) optionally caps the gain-node capacitor current to
/// `Cg · SR`, where `Cg = AOL/(2π·GBW·Rg)`. A large input step therefore
/// cannot move the gain node faster than the selected slew rate. The limit
/// acts on transient capacitor current only; it preserves settled DC gain.
/// Omission preserves the linear one-pole response.
///
/// `CINCM` is the common-mode capacitance from each input to `v−`; `CIND` is
/// the differential capacitance between the inputs. Both are fixed linear
/// capacitances with no voltage or temperature dependence. `IQ` is a fixed
/// quiescent current from `v+` to `v−`, independent of signal and output load.
///
/// What it does not model: signal- or load-dependent supply current. The
/// output stage's current returns through ground, not through the supply pins.
/// Clamp current reaches `v+`/`v−`; input bias current reaches `v−`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OpAmpModel {
    /// DC open-loop gain `AOL`, V/V.
    pub aol: f64,
    /// Gain-bandwidth product `GBW`, Hz.
    pub gbw: f64,
    /// Output resistance `ROUT`, ohms.
    pub rout: f64,
    /// Input offset voltage `VOS`, volts, added to `v(in+) − v(in−)`.
    pub vos: f64,
    /// Average signed DC bias current, amps; positive current flows from the
    /// input pins into `v−`.
    pub ibias: f64,
    /// Signed input offset current `I(+) − I(−)`, amps.
    pub ios: f64,
    /// Differential resistance between the inputs, ohms; zero disables it.
    pub rin: f64,
    /// Common-mode resistance from each input to `v−`, ohms; zero disables it.
    pub rin_cm: f64,
    /// Common-mode input capacitance from each input to `v−`, farads.
    pub cin_cm: f64,
    /// Differential capacitance between the two inputs, farads.
    pub cin_diff: f64,
    /// Quiescent current drawn from `v+` to `v−`, amps.
    pub iq: f64,
    /// Common-mode rejection ratio in dB. `None` means ideal rejection.
    pub cmrr: Option<f64>,
    /// Symmetric output current limit, amps. `None` leaves the output stage
    /// unlimited, preserving the ordinary Thevenin `ROUT` behavior.
    pub ilim: Option<f64>,
    /// Large-signal output slew rate `SR`, volts per second. `None` leaves the
    /// gain-node capacitor current unlimited, preserving the one-pole response.
    pub sr: Option<f64>,
    /// `DROP_HI`: how far below `v+` the output saturates, volts.
    pub drop_hi: f64,
    /// `DROP_LO`: how far above `v−` the output saturates, volts.
    pub drop_lo: f64,
}

impl Default for OpAmpModel {
    fn default() -> Self {
        Self {
            aol: 1e5,
            gbw: 1e6,
            rout: 100.0,
            vos: 0.0,
            ibias: 0.0,
            ios: 0.0,
            rin: 0.0,
            rin_cm: 0.0,
            cin_cm: 0.0,
            cin_diff: 0.0,
            iq: 0.0,
            cmrr: None,
            ilim: None,
            sr: None,
            drop_hi: 0.0,
            drop_lo: 0.0,
        }
    }
}

/// Resolved parameters of a `.model <name> COMP(...)` card.
///
/// A comparator is an op-amp with no compensation, a decision node of fixed
/// 1 V span, and an output stage:
///
/// ```text
///   decision node q (referenced to v−):
///       G  = AOL/Rq · (v(in−) − v(in+) − VOS + VHYS·(v(q) − v(v−) − ½))  into q
///       Rq = 1 MΩ,  Cq = AOL/(2π·GBW·Rq),  diode-clamped to [v−, v− + 1 V]
///   OUTPUT=OC:  an N-channel switch from out to v−, gate q, VTO = 0.5 V,
///               on-resistance ROUT at full drive
///   OUTPUT=PP:  a second node p = −10⁴·(v(q) − v(v−) − ½), clamped to the
///               rails, driving out through ROUT like the op-amp's output
/// ```
///
/// `VHYS` is internal positive feedback: the input thresholds sit at
/// `−VOS ± VHYS/2`, a window `VHYS` volts wide, independent of the supply.
/// `GBW` here sets the response time: the decision node slews at
/// `2π·GBW·overdrive` volts per second across its 1 V span.
///
/// `IBIAS` is the average signed DC current into `v−`, and `IOS` is the signed
/// difference `I(+) − I(−)`. The input currents are `IBIAS ± IOS/2`; negative
/// values source current from `v−` into the inputs. This constant-current
/// approximation has no temperature dependence. `CINCM` is the common-mode
/// capacitance from each input to `v−`; `CIND` is the differential capacitance
/// between the inputs. Both are fixed linear capacitances. `RIN` is a fixed
/// differential resistance between the inputs; zero disables it. `RINCM` is
/// one fixed resistance from each input to `v−`; zero disables those paths.
/// `IQ` is a fixed quiescent current from `v+` to `v−`, independent of signal
/// and output load. `CMRR`, when present, converts common-mode input voltage
/// relative to the supply midpoint into input-referred differential voltage
/// using `10^(−CMRR/20)`. Omission gives ideal common-mode rejection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ComparatorModel {
    /// DC gain `AOL`, V/V.
    pub aol: f64,
    /// Gain-bandwidth product `GBW`, Hz.
    pub gbw: f64,
    /// Output on-resistance (open collector) or output resistance (push-pull),
    /// ohms.
    pub rout: f64,
    /// Input offset voltage `VOS`, volts.
    pub vos: f64,
    /// Average signed DC bias current, amps; positive current flows from the
    /// input pins into `v−`.
    pub ibias: f64,
    /// Signed input offset current `I(+) − I(−)`, amps.
    pub ios: f64,
    /// Differential resistance between the inputs, ohms; zero disables it.
    pub rin: f64,
    /// Common-mode resistance from each input to `v−`, ohms; zero disables it.
    pub rin_cm: f64,
    /// Common-mode input capacitance from each input to `v−`, farads.
    pub cin_cm: f64,
    /// Differential capacitance between the two inputs, farads.
    pub cin_diff: f64,
    /// Quiescent current drawn from `v+` to `v−`, amps.
    pub iq: f64,
    /// Common-mode rejection ratio in dB. `None` means ideal rejection.
    pub cmrr: Option<f64>,
    /// Hysteresis window `VHYS`, volts. Zero is none.
    pub vhys: f64,
    /// `OUTPUT=OC` (default) or `OUTPUT=PP`.
    pub output: ComparatorOutput,
}

impl Default for ComparatorModel {
    fn default() -> Self {
        Self {
            aol: 2e5,
            gbw: 10e6,
            rout: 60.0,
            vos: 0.0,
            ibias: 0.0,
            ios: 0.0,
            rin: 0.0,
            rin_cm: 0.0,
            cin_cm: 0.0,
            cin_diff: 0.0,
            iq: 0.0,
            cmrr: None,
            vhys: 0.0,
            output: ComparatorOutput::OpenCollector,
        }
    }
}

/// Which regulator a `.model <name> LDO|LDOADJ|BUCK(...)` card describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegulatorKind {
    /// `LDO`: a fixed linear regulator, pins `in out gnd`. The output is
    /// referenced to the `gnd` pin.
    Linear,
    /// `LDOADJ`: an adjustable three-terminal linear regulator (LM317), pins
    /// `in out adj`. It holds `v(out) − v(adj)` at `VREF` and drives `IADJ`
    /// out of the `adj` pin; the external divider sets the output.
    LinearAdjustable,
    /// `BUCK`: an averaged step-down converter, pins `in out gnd` (fixed,
    /// `VOUT` set) or `in out gnd fb` (adjustable, `VREF` set).
    Buck,
}

/// Resolved parameters of a regulator card: `LDO`, `LDOADJ` or `BUCK`.
///
/// Every regulator lowers into the same core, written about a reference pin
/// `ref` (the `gnd` pin, or the `adj` pin of an `LDOADJ`) and one internal
/// set-point node `a` that holds the output the regulator is trying to make,
/// `v(out) − v(ref)`:
///
/// ```text
///   set point a:  Norton drive to VSET through Ra = 1 MΩ
///                 (VSET = VOUT, or VREF for LDOADJ; plus LINE·(v(in) − v(ref)
///                 − VSET − VDO) of line regulation). An adjustable BUCK
///                 instead drives a with an error amplifier:
///                 AOL/Ra · (VREF − (v(fb) − v(ref))).
///   command:      d = clamp(v(a), 0, max(DMAX·(v(in) − v(ref)) − VDO, 0))
///                 (an exact piecewise-linear voltage source in MNA)
///   conditioning  D  a → headroom (bounds the internal error amplifier;
///                 its diode drop does not shift the exact output command)
///   current limit D  a → a + K·(ILIM − I(out)),  K = 100 V/A
///   output:       E  oi = v(ref) + max(d, v(out) − v(ref)), then ROUT to out
///                 (source-only: the output cannot discharge into the part)
///   input:        LDO/LDOADJ: F draws the output current from in into ref
///                 (a pass element: I(in) = I(out));
///                 BUCK: a power-balance sink draws
///                 max(v(out) − v(ref), 0) · max(I(out), 0)
///                 / (EFF · max(v(in) − v(ref), 0.1 V))
///                 from in into ref.
///   quiescent:    IQ from in to ref (IADJ from in out of the adj pin), scaled
///                 by the bounded command (bounded feedback for an adjustable
///                 BUCK), so it vanishes when there is no positive headroom.
/// ```
///
/// With a passive load below `ILIM`, the output relative to `ref` is the
/// bounded command minus `ROUT·I(out)`. Past `ILIM`, the current-limit diode
/// ([`REGULATOR_LIMIT_DIODE`]) holds current within its few-milliamp soft knee.
/// An unpowered part has zero command and does not sink an externally charged
/// output; the external circuit discharges its capacitor. This is an explicit
/// source-only assumption of these averaged models, not a statement that all
/// physical LDOs or converters block reverse current. The output branch and
/// input power sink retain their ordinary current/probe sign conventions.
///
/// What it does not model: reverse leakage or back-power paths, dropout that
/// grows with load current, ripple and switching (the buck is averaged: no
/// inductor current or loop dynamics), the LM317's minimum load current, and
/// thermal shutdown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RegulatorModel {
    /// Topology.
    pub kind: RegulatorKind,
    /// Fixed output voltage `VOUT`, volts. Zero on an adjustable part.
    pub vout: f64,
    /// Reference `VREF`, volts: `v(out) − v(adj)` of an `LDOADJ`, `v(fb)` of
    /// an adjustable `BUCK`.
    pub vref: f64,
    /// Dropout / headroom `VDO`, volts: the least `v(in) − v(out)` (for a
    /// buck, `DMAX·v(in) − v(out)`) the part regulates at.
    pub vdo: f64,
    /// Maximum duty cycle `DMAX` of a buck, 0..=1. 1 for a linear part.
    pub dmax: f64,
    /// Output current limit `ILIM`, amps.
    pub ilim: f64,
    /// Quiescent current `IQ` (`IADJ` on an `LDOADJ`), amps.
    pub iq: f64,
    /// Output resistance `ROUT`, ohms: the load regulation, ΔV/ΔI.
    pub rout: f64,
    /// Line regulation `LINE`, V/V: ΔVout/ΔVin while regulating.
    pub line: f64,
    /// Conversion efficiency `EFF` of a buck, 0..=1.
    pub eff: f64,
    /// Error-amplifier gain `AOL` of an adjustable buck, V/V.
    pub aol: f64,
}

impl RegulatorModel {
    /// The card's defaults for `kind`: a working part, not a datasheet.
    pub fn defaults(kind: RegulatorKind) -> Self {
        let common = Self {
            kind,
            vout: 0.0,
            vref: 0.0,
            vdo: 0.0,
            dmax: 1.0,
            ilim: 1.0,
            iq: 0.0,
            rout: 0.01,
            line: 0.0,
            eff: 1.0,
            aol: 1e5,
        };
        match kind {
            RegulatorKind::Linear => Self {
                vout: 3.3,
                vdo: 0.3,
                ..common
            },
            RegulatorKind::LinearAdjustable => Self {
                vref: 1.25,
                vdo: 1.5,
                ilim: 1.5,
                iq: 50e-6,
                ..common
            },
            RegulatorKind::Buck => Self {
                eff: 0.9,
                ilim: 3.0,
                ..common
            },
        }
    }

    /// True for a buck whose output is set by a divider into `fb`.
    pub fn is_adjustable_buck(&self) -> bool {
        self.kind == RegulatorKind::Buck && self.vref > 0.0
    }

    /// The set point a fixed part (or an `LDOADJ`) holds `v(out) − v(ref)` at.
    pub fn setpoint(&self) -> f64 {
        match self.kind {
            RegulatorKind::LinearAdjustable => self.vref,
            RegulatorKind::Linear | RegulatorKind::Buck => self.vout,
        }
    }
}

/// Gain of a regulator's current-limit sense, volts per amp.
///
/// The limit clamp compares `K·(ILIM − I(out))` against the clamp diode's
/// knee, so it conducts a few milliamps past `ILIM` at 100 V/A (see
/// [`REGULATOR_LIMIT_DIODE`]). Sensing the output voltage across `ROUT`
/// instead would put the knee at `(clamp drop)/ROUT`, which on a 10 mΩ part
/// is amperes.
pub const REGULATOR_LIMIT_GAIN: f64 = 100.0;

/// The current-limit clamp's diode: a plain `IS=1e-12 N=1` junction.
///
/// Softer than [`MACRO_CLAMP_DIODE`] on purpose. The limit loop runs through
/// the output current, whose slope against the set point is `K/ROUT` (10⁴ on
/// a 10 mΩ part); with the macro clamp's 50× sharper knee on top, the loop is
/// too stiff for SPICE's timestep control (ngspice stops with "timestep too
/// small" at the knee). At N = 1 the knee is ~0.4 V at the set point's
/// microamps — 4 mA of limit error at K = 100 V/A.
pub const REGULATOR_LIMIT_DIODE: DiodeModel = DiodeModel {
    is: 1e-12,
    n: 1.0,
    ik: 0.0,
    ikr: 0.0,
    isr: 0.0,
    nr: 2.0,
    rs: 0.0,
    tt: 0.0,
    vp: 0.0,
    bv: None,
    ibv: 1e-3,
    nbv: None,
    cjo: 0.0,
    vj: 1.0,
    m: 0.5,
    fc: 0.5,
};

/// Floor on the input voltage a buck's power-balance sink divides by, volts.
///
/// Below it the converter delivers almost nothing (its output is clamped to
/// `DMAX·v(in) − VDO`), and dividing a vanishing output power by a vanishing
/// input voltage is 0/0; the floor turns that into "a vanishing input current".
pub const POWER_SINK_VMIN: f64 = 0.1;

/// The averaged buck's input: a current
/// `max(v(op) − v(on), 0) · max(I, 0)` divided by
/// `eff · max(v(p) − v(n), POWER_SINK_VMIN)` flows from
/// `p` through the element to `n`, where `I` is the output current, i.e. minus
/// the branch current of `control` (an `E` sourcing the output).
///
/// Only a `BUCK` lowering creates one; there is no netlist letter for it.
#[derive(Debug, Clone, PartialEq)]
pub struct PowerSink {
    /// Element name (`<X name>#pin`).
    pub name: String,
    /// Input terminal the current leaves the circuit at.
    pub p: NodeRef,
    /// Terminal the current returns at (the regulator's `gnd` pin).
    pub n: NodeRef,
    /// Positive output terminal the delivered power is measured at.
    pub op: NodeRef,
    /// Negative output terminal.
    pub on: NodeRef,
    /// The `E` element sourcing the output current.
    pub control: String,
    /// That element's branch-current index.
    pub control_branch: usize,
    /// Conversion efficiency, 0 < eff <= 1.
    pub eff: f64,
}

/// Resolved parameters of a `.model <name> NPN|PNP(...)` card.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BjtModel {
    /// NPN or PNP.
    pub polarity: Polarity,
    /// Transport saturation current `IS`, amps.
    pub is: f64,
    /// Forward current gain `BF`.
    pub bf: f64,
    /// Reverse current gain `BR`.
    pub br: f64,
    /// Forward emission coefficient `NF`.
    pub nf: f64,
    /// Reverse emission coefficient `NR`.
    pub nr: f64,
    /// Forward Early voltage `VAF`, volts. Infinity disables forward Early
    /// effect, matching ngspice's default.
    pub vaf: f64,
    /// Reverse Early voltage `VAR`, volts. Infinity disables reverse Early
    /// effect, matching ngspice's default.
    pub var: f64,
    /// Forward beta rolloff knee current `IKF`, amps. Infinity disables
    /// forward high-injection rolloff, matching ngspice's default.
    pub ikf: f64,
    /// Reverse beta rolloff knee current `IKR`, amps. Infinity disables
    /// reverse high-injection rolloff, matching ngspice's default.
    pub ikr: f64,
    /// Optional high-current beta rolloff exponent `NKF` (`NK`). `None`
    /// retains ngspice's default square-root form (exponent 0.5).
    pub nkf: Option<f64>,
    /// Base-emitter recombination saturation current `ISE`, amps. Zero
    /// disables this current, matching ngspice's default.
    pub ise: f64,
    /// Base-emitter recombination emission coefficient `NE`.
    pub ne: f64,
    /// Base-collector recombination saturation current `ISC`, amps. Zero
    /// disables this current, matching ngspice's default.
    pub isc: f64,
    /// Base-collector recombination emission coefficient `NC`.
    pub nc: f64,
    /// Zero-bias base-emitter depletion capacitance `CJE`, farads.
    pub cje: f64,
    /// Base-emitter junction potential `VJE`, volts.
    pub vje: f64,
    /// Base-emitter junction grading coefficient `MJE`.
    pub mje: f64,
    /// Zero-bias base-collector depletion capacitance `CJC`, farads.
    pub cjc: f64,
    /// Base-collector junction potential `VJC`, volts.
    pub vjc: f64,
    /// Base-collector junction grading coefficient `MJC`.
    pub mjc: f64,
    /// Forward-bias depletion-capacitance coefficient `FC`.
    pub fc: f64,
    /// Ideal forward transit time `TF`, seconds. Zero disables forward
    /// diffusion charge, matching ngspice's default.
    pub tf: f64,
    /// Forward transit-time bias coefficient `XTF`. Zero disables the
    /// `VBC`/current-dependent adjustment, matching ngspice's default.
    pub xtf: f64,
    /// Voltage scale `VTF` for the forward transit-time `VBC` dependence,
    /// volts. Infinity disables that voltage dependence, matching ngspice's default.
    pub vtf: f64,
    /// High-current scale `ITF` for the forward transit-time adjustment,
    /// amps. Zero disables current suppression, matching ngspice's default.
    pub itf: f64,
    /// Ideal reverse transit time `TR`, seconds. Zero disables reverse
    /// diffusion charge, matching ngspice's default.
    pub tr: f64,
    /// Zero-bias base terminal resistance `RB`, ohms. Zero disables the
    /// internal base node, matching ngspice's default.
    pub rb: f64,
    /// Minimum high-current base resistance `RBM`, ohms. `None` means RBM=RB,
    /// ngspice's default, so the base resistance stays fixed.
    pub rbm: Option<f64>,
    /// Base current where resistance falls halfway from RB to RBM (`IRB`),
    /// amps. Infinity disables the current-dependent transition, ngspice's
    /// default.
    pub irb: f64,
    /// Ohmic collector terminal resistance `RC`, ohms. Zero disables the
    /// internal collector node, matching ngspice's default.
    pub rc: f64,
    /// Ohmic emitter terminal resistance `RE`, ohms. Zero disables the
    /// internal emitter node, matching ngspice's default.
    pub re: f64,
}

impl BjtModel {
    fn defaults(polarity: Polarity) -> Self {
        Self {
            polarity,
            is: 1e-16,
            bf: 100.0,
            br: 1.0,
            nf: 1.0,
            nr: 1.0,
            vaf: f64::INFINITY,
            var: f64::INFINITY,
            ikf: f64::INFINITY,
            ikr: f64::INFINITY,
            nkf: None,
            ise: 0.0,
            ne: 1.5,
            isc: 0.0,
            nc: 2.0,
            cje: 0.0,
            vje: 0.75,
            mje: 0.33,
            cjc: 0.0,
            vjc: 0.75,
            mjc: 0.33,
            fc: 0.5,
            tf: 0.0,
            xtf: 0.0,
            vtf: f64::INFINITY,
            itf: 0.0,
            tr: 0.0,
            rb: 0.0,
            rbm: None,
            irb: f64::INFINITY,
            rc: 0.0,
            re: 0.0,
        }
    }
}

/// Intrinsic MOSFET channel charge formulation selected by the model card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MosChannelChargeModel {
    /// ngspice-compatible piecewise Meyer capacitance model.
    Meyer,
    /// Engine-specific Ward–Dutton inversion-charge partition.
    WardDutton,
}

/// Resolved parameters of a `.model <name> NMOS|PMOS(...)` card, SPICE
/// level 1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MosModel {
    /// N-channel or P-channel.
    pub polarity: Polarity,
    /// Zero-bias threshold `VTO`, volts — **negative for a normal PMOS**, as
    /// in ngspice.
    pub vto: f64,
    /// Transconductance parameter `KP`, A/V².
    pub kp: f64,
    /// Channel-length modulation `LAMBDA`, 1/V.
    pub lambda: f64,
    /// Ohmic drain terminal resistance `RD`, ohms. Zero disables the internal
    /// drain node, matching ngspice's default.
    pub rd: f64,
    /// Whether the model card explicitly supplied `RD`. When present, this
    /// value takes precedence over `RSH`, including when it is zero.
    pub rd_given: bool,
    /// Ohmic source terminal resistance `RS`, ohms. Zero disables the internal
    /// source node, matching ngspice's default.
    pub rs: f64,
    /// Whether the model card explicitly supplied `RS`. When present, this
    /// value takes precedence over `RSH`, including when it is zero.
    pub rs_given: bool,
    /// Drain/source diffusion sheet resistance `RSH`, ohms per square. When
    /// the corresponding direct `RD` or `RS` is zero, the instance's `NRD` or
    /// `NRS` multiplies this value.
    pub rsh: f64,
    /// Bulk threshold parameter `GAMMA`, sqrt(V).
    pub gamma: f64,
    /// Surface potential `PHI`, volts.
    pub phi: f64,
    /// Bulk junction saturation current `IS`, amps.
    pub is: f64,
    /// Zero-bias bulk-drain junction capacitance `CBD`, farads.
    pub cbd: f64,
    /// Whether `CBD` was explicitly supplied; an explicit zero also overrides
    /// the geometry-derived bottom capacitance `CJ·AD`.
    pub cbd_given: bool,
    /// Zero-bias bulk-source junction capacitance `CBS`, farads.
    pub cbs: f64,
    /// Whether `CBS` was explicitly supplied; an explicit zero also overrides
    /// the geometry-derived bottom capacitance `CJ·AS`.
    pub cbs_given: bool,
    /// Zero-bias bottom junction capacitance density `CJ`, F/m².
    pub cj: f64,
    /// Zero-bias sidewall junction capacitance density `CJSW`, F/m.
    pub cjsw: f64,
    /// Bulk junction potential `PB`, volts.
    pub pb: f64,
    /// Bulk junction grading coefficient `MJ`.
    pub mj: f64,
    /// Bulk junction sidewall grading coefficient `MJSW`.
    pub mjsw: f64,
    /// Forward-bias depletion-capacitance coefficient `FC`.
    pub fc: f64,
    /// Default channel width `W`, metres (the element line may override it).
    pub w: f64,
    /// Default channel length `L`, metres (the element line may override it).
    pub l: f64,
    /// Gate-source overlap capacitance per unit width `CGSO`, F/m.
    pub cgso: f64,
    /// Gate-drain overlap capacitance per unit width `CGDO`, F/m.
    pub cgdo: f64,
    /// Gate-bulk overlap capacitance per unit length `CGBO`, F/m.
    pub cgbo: f64,
    /// Gate oxide thickness `TOX`, metres. When present, enables intrinsic
    /// channel charge; absent means no intrinsic channel capacitance, matching
    /// ngspice's level-1 behavior.
    pub tox: Option<f64>,
    /// Intrinsic channel charge formulation. `WardDutton` is an engine
    /// extension selected by `CHARGEMOD=WARD_DUTTON`; `Meyer` is the default.
    pub channel_charge_model: MosChannelChargeModel,
}

/// Resolved parameters of a `.model <name> NJF|PJF(...)` card, SPICE
/// level 1 with the Parker–Skellern `B` fitting parameter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JfetModel {
    /// N-channel or P-channel.
    pub polarity: Polarity,
    /// Pinch-off voltage `VTO`, volts, in the channel's own frame as SPICE
    /// writes it: negative for a depletion device of **either** polarity, so a
    /// vendor `PJF` card means the same thing here and in ngspice.
    pub vto: f64,
    /// Transconductance parameter `BETA`, A/V².
    pub beta: f64,
    /// Channel-length modulation `LAMBDA`, 1/V.
    pub lambda: f64,
    /// Parker–Skellern fitting parameter B for the level-1 channel equation.
    pub b: f64,
    /// Ohmic drain terminal resistance `RD`, ohms. Zero disables the internal
    /// drain node, matching ngspice's default.
    pub rd: f64,
    /// Ohmic source terminal resistance `RS`, ohms. Zero disables the internal
    /// source node, matching ngspice's default.
    pub rs: f64,
    /// Gate-junction saturation current `IS`, amps.
    pub is: f64,
    /// Zero-bias gate-source depletion capacitance `CGS`, farads.
    pub cgs: f64,
    /// Zero-bias gate-drain depletion capacitance `CGD`, farads.
    pub cgd: f64,
    /// Gate-junction potential `PB`, volts.
    pub pb: f64,
    /// Forward-bias depletion-capacitance coefficient `FC`.
    pub fc: f64,
}

impl JfetModel {
    fn defaults(polarity: Polarity) -> Self {
        Self {
            polarity,
            vto: -2.0,
            beta: 1e-4,
            lambda: 0.0,
            b: 1.0,
            rd: 0.0,
            rs: 0.0,
            is: 1e-14,
            cgs: 0.0,
            cgd: 0.0,
            pb: 1.0,
            fc: 0.5,
        }
    }
}

impl MosModel {
    fn defaults(polarity: Polarity) -> Self {
        Self {
            polarity,
            vto: 0.0,
            kp: 2e-5,
            lambda: 0.0,
            rd: 0.0,
            rd_given: false,
            rs: 0.0,
            rs_given: false,
            rsh: 0.0,
            gamma: 0.0,
            phi: 0.6,
            is: 1e-14,
            cbd: 0.0,
            cbd_given: false,
            cbs: 0.0,
            cbs_given: false,
            cj: 0.0,
            cjsw: 0.0,
            pb: 0.8,
            mj: 0.5,
            mjsw: 0.5,
            fc: 0.5,
            w: 1e-4,
            l: 1e-4,
            cgso: 0.0,
            cgdo: 0.0,
            cgbo: 0.0,
            tox: None,
            channel_charge_model: MosChannelChargeModel::Meyer,
        }
    }
}

/// Resolved parameters of a `.model <name> SW(...)` card.
///
/// Defaults are ngspice's. ngspice closes the switch when the signed control
/// voltage rises above `VT + VH` and opens it when the voltage falls below
/// `VT − VH`, so `VH` is half the hysteresis band, not the dropout.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SwitchModel {
    /// Threshold voltage, `VT`.
    pub vt: f64,
    /// Half-width of the hysteresis band, `VH`.
    pub vh: f64,
    /// Closed resistance, `RON`.
    pub ron: f64,
    /// Open resistance, `ROFF`.
    pub roff: f64,
}

impl Default for SwitchModel {
    fn default() -> Self {
        Self {
            vt: 0.0,
            vh: 0.0,
            ron: 1.0,
            // ngspice's default is `1 / GMIN` with its default GMIN of 1e-12.
            roff: 1e12,
        }
    }
}

/// One `.model` card, before it is attached to an element.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ModelCard {
    /// A `D` card.
    Diode(DiodeModel),
    /// An `NPN` or `PNP` card.
    Bjt(BjtModel),
    /// An `NMOS` or `PMOS` card.
    Mos(MosModel),
    /// An `NJF` or `PJF` card.
    Jfet(JfetModel),
    /// An `OPAMP` card (this engine's type, not ngspice's).
    OpAmp(OpAmpModel),
    /// A `COMP` card (this engine's type, not ngspice's).
    Comparator(ComparatorModel),
    /// An `LDO`, `LDOADJ` or `BUCK` card (this engine's types).
    Regulator(RegulatorModel),
    /// An `SW` card, ngspice's voltage-controlled switch.
    Switch(SwitchModel),
    /// A `CSW` card, ngspice's current-controlled switch. `vt`/`vh` hold
    /// `IT`/`IH`, in amps.
    CurrentSwitch(SwitchModel),
}

impl ModelCard {
    /// The card's SPICE type keyword, for diagnostics.
    fn kind(&self) -> &'static str {
        match self {
            Self::OpAmp(_) => "OPAMP",
            Self::Comparator(_) => "COMP",
            Self::Regulator(model) => match model.kind {
                RegulatorKind::Linear => "LDO",
                RegulatorKind::LinearAdjustable => "LDOADJ",
                RegulatorKind::Buck => "BUCK",
            },
            Self::Diode(_) => "D",
            Self::Switch(_) => "SW",
            Self::CurrentSwitch(_) => "CSW",
            Self::Bjt(model) => match model.polarity {
                Polarity::N => "NPN",
                Polarity::P => "PNP",
            },
            Self::Mos(model) => match model.polarity {
                Polarity::N => "NMOS",
                Polarity::P => "PMOS",
            },
            Self::Jfet(model) => match model.polarity {
                Polarity::N => "NJF",
                Polarity::P => "PJF",
            },
        }
    }
}

/// The five model names an element may use with no `.model` line of its own.
///
/// These are this engine's convenience values, **not** ngspice's parameter
/// defaults: `NMOS` here is a working enhancement FET, whereas ngspice's
/// level-1 defaults (`VTO = 0`) describe a device that is never off. Write a
/// `.model` line when the deck has to mean the same thing to both engines.
pub(crate) fn builtin_model(name: &str) -> Option<ModelCard> {
    match name.to_ascii_uppercase().as_str() {
        // 1N4148-class small-signal silicon switching diode.
        "D" => Some(ModelCard::Diode(DiodeModel {
            is: 2.52e-9,
            n: 1.752,
            rs: 0.0,
            ..DiodeModel::default()
        })),
        // 1N4733A-like 5.1 V, 1 W zener. The datasheet's headline point is
        // VZ = 5.1 V at IZT = 49 mA with ZZT ≤ 7 Ω. Level-1 breakdown puts the
        // junction at BV when IBV flows, and RS adds IZT·RS on top, so
        // BV = 4.8 V with RS = 6 Ω lands VZ(49 mA) at 5.09 V; the dynamic
        // impedance there is RS + N·Vt/IZT = 6.6 Ω. The price of one RS for
        // both directions is a soft forward knee: 1.9 V at 200 mA, where the
        // datasheet says ≤ 1.2 V.
        "1N4733A" => Some(ModelCard::Diode(DiodeModel {
            is: 1e-11,
            n: 1.2,
            ik: 0.0,
            ikr: 0.0,
            isr: 0.0,
            nr: 2.0,
            rs: 6.0,
            tt: 0.0,
            vp: 0.0,
            bv: Some(4.8),
            ibv: 49e-3,
            nbv: None,
            cjo: 0.0,
            vj: 1.0,
            m: 0.5,
            fc: 0.5,
        })),
        // SMAJ5.0A-like 400 W unidirectional TVS. Datasheet: VBR 6.40–7.07 V
        // at IT = 10 mA, VC = 9.2 V at IPP = 43.5 A. BV sits mid-window at
        // 6.7 V; RS = 52.5 mΩ is what puts the junction plus RS·IPP at 9.2 V
        // for 43.5 A.
        "SMAJ5.0A" => Some(ModelCard::Diode(DiodeModel {
            is: 1e-12,
            n: 1.0,
            ik: 0.0,
            ikr: 0.0,
            isr: 0.0,
            nr: 2.0,
            rs: 0.0525,
            tt: 0.0,
            vp: 0.0,
            bv: Some(6.7),
            ibv: 10e-3,
            nbv: None,
            cjo: 0.0,
            vj: 1.0,
            m: 0.5,
            fc: 0.5,
        })),
        "NJF" => Some(ModelCard::Jfet(JfetModel::defaults(Polarity::N))),
        "PJF" => Some(ModelCard::Jfet(JfetModel::defaults(Polarity::P))),
        // An op-amp that is ideal for any circuit a board puts around it:
        // 120 dB, 10 MHz, 1 Ω, rail to rail.
        "IDEAL_OPAMP" => Some(ModelCard::OpAmp(OpAmpModel {
            aol: 1e6,
            gbw: 10e6,
            rout: 1.0,
            ..OpAmpModel::default()
        })),
        // LM358-like (TI LM358 datasheet, typical): AOL 100 V/mV, GBW
        // 0.7 MHz, output swings to within 1.5 V of V+ and to ground. ROUT is
        // not a datasheet number; 50 Ω is a plausible bipolar class-AB stage.
        // VOS is zero: a typical offset has no sign, so any value here would
        // be a wrong one for most parts.
        "LM358" => Some(ModelCard::OpAmp(OpAmpModel {
            aol: 1e5,
            gbw: 0.7e6,
            rout: 50.0,
            vos: 0.0,
            ibias: 0.0,
            ios: 0.0,
            rin: 0.0,
            rin_cm: 0.0,
            cin_cm: 0.0,
            cin_diff: 0.0,
            iq: 0.0,
            cmrr: None,
            ilim: None,
            sr: None,
            drop_hi: 1.5,
            drop_lo: 0.0,
        })),
        // LM393-like (TI LM393 datasheet, typical): AOL 200 V/mV, open
        // collector sinking 4 mA at VOL = 150 mV (so ROUT = 37.5 Ω), and a
        // 1.3 µs response to 5 mV of overdrive — which is what GBW = 12 MHz
        // gives the 1 V decision node: 0.5 V / (2π · 12 MHz · 5 mV) = 1.3 µs.
        "LM393" => Some(ModelCard::Comparator(ComparatorModel {
            aol: 2e5,
            gbw: 12e6,
            rout: 37.5,
            ..ComparatorModel::default()
        })),
        // ── Regulators. *-like* cards: the datasheet's typical headline
        // numbers, lowered as described on `RegulatorModel`. ROUT is the
        // load-regulation spec over its stated current range; LINE the
        // line-regulation spec over its stated input range. ──
        //
        // AMS1117-3.3 / -5.0 (Advanced Monolithic Systems AMS1117 datasheet,
        // electrical characteristics, typical): dropout 1.1 V at 800 mA,
        // current limit 1.1 A (900 mA min), quiescent current 5 mA, line
        // regulation 1 mV over 4.75–12 V (6.5–12 V for -5.0), load
        // regulation 1 mV over 0–800 mA.
        "AMS1117-3.3" => Some(ModelCard::Regulator(RegulatorModel {
            vout: 3.3,
            vdo: 1.1,
            ilim: 1.1,
            iq: 5e-3,
            rout: 1e-3 / 0.8,
            line: 1e-3 / (12.0 - 4.75),
            ..RegulatorModel::defaults(RegulatorKind::Linear)
        })),
        "AMS1117-5.0" => Some(ModelCard::Regulator(RegulatorModel {
            vout: 5.0,
            vdo: 1.1,
            ilim: 1.1,
            iq: 5e-3,
            rout: 1e-3 / 0.8,
            line: 1e-3 / (12.0 - 6.5),
            ..RegulatorModel::defaults(RegulatorKind::Linear)
        })),
        // LM7805 (TI LM340/LM7805 datasheet, typical at 25 °C): dropout 2 V
        // at 1 A, short-circuit current 2.1 A, quiescent current 5 mA, line
        // regulation 3 mV over 7.5–20 V, load regulation 15 mV over
        // 5 mA–1.5 A.
        "LM7805" => Some(ModelCard::Regulator(RegulatorModel {
            vout: 5.0,
            vdo: 2.0,
            ilim: 2.1,
            iq: 5e-3,
            rout: 15e-3 / 1.495,
            line: 3e-3 / (20.0 - 7.5),
            ..RegulatorModel::defaults(RegulatorKind::Linear)
        })),
        // MCP1700-3.3 (Microchip MCP1700 datasheet, typical): dropout 178 mV
        // at 250 mA, short-circuit current 408 mA, quiescent current 1.6 µA,
        // line regulation 0.05 %/V, load regulation −0.4 % over 0.1–250 mA.
        "MCP1700-3.3" => Some(ModelCard::Regulator(RegulatorModel {
            vout: 3.3,
            vdo: 0.178,
            ilim: 0.408,
            iq: 1.6e-6,
            rout: 0.004 * 3.3 / 0.2499,
            line: 0.0005 * 3.3,
            ..RegulatorModel::defaults(RegulatorKind::Linear)
        })),
        // A generic 3.3 V LDO: 300 mV dropout, 500 mA limit, 50 µA quiescent.
        // Not a part; the card to reach for when a schematic says "LDO".
        "LDO" | "LDO-3.3" => Some(ModelCard::Regulator(RegulatorModel {
            vout: 3.3,
            vdo: 0.3,
            ilim: 0.5,
            iq: 50e-6,
            rout: 0.01,
            ..RegulatorModel::defaults(RegulatorKind::Linear)
        })),
        // LM317 (TI LM317 datasheet, typical): VREF 1.25 V, IADJ 50 µA,
        // current limit 2.2 A, line regulation 0.01 %/V, load regulation
        // 0.1 % over 10 mA–1.5 A. Dropout is read off the dropout curve at
        // 1 A: about 1.7 V.
        "LM317" => Some(ModelCard::Regulator(RegulatorModel {
            vref: 1.25,
            vdo: 1.7,
            ilim: 2.2,
            iq: 50e-6,
            rout: 0.001 * 5.0 / 1.49,
            line: 0.0001 * 1.25,
            ..RegulatorModel::defaults(RegulatorKind::LinearAdjustable)
        })),
        // MP1584 (MPS MP1584EN datasheet, typical): feedback 0.8 V, peak
        // current limit 4 A (a 3 A part), quiescent current 100 µA, ~90 %
        // efficient at 12 V → 5 V, 1 A. VDO is not a datasheet number: the
        // 150 mΩ high-side switch at 3 A, about 0.45 V.
        "MP1584" => Some(ModelCard::Regulator(RegulatorModel {
            vref: 0.8,
            vdo: 0.45,
            ilim: 4.0,
            iq: 100e-6,
            rout: 0.01,
            eff: 0.9,
            ..RegulatorModel::defaults(RegulatorKind::Buck)
        })),
        // LM2596 (TI LM2596 datasheet, typical): feedback 1.23 V (-ADJ),
        // switch current limit 4.5 A, quiescent current 5 mA, switch
        // saturation 1.16 V at 3 A (the VDO), efficiency 80 % for the 5 V
        // part at 12 V, 3 A (73 % for -ADJ at 3 V).
        "LM2596-5.0" => Some(ModelCard::Regulator(RegulatorModel {
            vout: 5.0,
            vdo: 1.16,
            ilim: 4.5,
            iq: 5e-3,
            rout: 0.01,
            eff: 0.80,
            ..RegulatorModel::defaults(RegulatorKind::Buck)
        })),
        "LM2596-ADJ" => Some(ModelCard::Regulator(RegulatorModel {
            vref: 1.23,
            vdo: 1.16,
            ilim: 4.5,
            iq: 5e-3,
            rout: 0.01,
            eff: 0.73,
            ..RegulatorModel::defaults(RegulatorKind::Buck)
        })),
        "NPN" => Some(ModelCard::Bjt(BjtModel::defaults(Polarity::N))),
        "PNP" => Some(ModelCard::Bjt(BjtModel::defaults(Polarity::P))),
        "NMOS" => Some(ModelCard::Mos(MosModel {
            vto: 1.0,
            lambda: 0.02,
            ..MosModel::defaults(Polarity::N)
        })),
        "PMOS" => Some(ModelCard::Mos(MosModel {
            vto: -1.0,
            lambda: 0.02,
            ..MosModel::defaults(Polarity::P)
        })),
        _ => None,
    }
}

/// `D<name> n+ n- <model>` — a Shockley junction diode.
#[derive(Debug, Clone, PartialEq)]
pub struct Diode {
    /// Element name as written, e.g. `D1`.
    pub name: String,
    /// Anode, the terminal the netlist names first.
    pub anode: NodeRef,
    /// Cathode.
    pub cathode: NodeRef,
    /// The junction's anode side: the same node as [`Self::anode`] when
    /// `RS = 0`, and the internal node `<name>#internal` when it is not.
    pub junction_anode: NodeRef,
    /// Model name as written, for diagnostics.
    pub model_name: String,
    /// Resolved model parameters.
    pub model: DiodeModel,
    /// The breakdown voltage the reverse exponential is actually written
    /// about — ngspice's `tBrkdwnV`, i.e. `BV` moved so that the current at
    /// `−BV` is `IBV` — or `None` when the model has no `BV`. See
    /// [`super::device::breakdown_voltage`].
    pub breakdown: Option<f64>,
}

/// `E<name> n+ n- nc+ nc- <gain>` — voltage-controlled voltage source:
/// `v(n+) − v(n−) = gain · (v(nc+) − v(nc−))`. Adds a branch current.
#[derive(Debug, Clone, PartialEq)]
pub struct Vcvs {
    /// Element name as written.
    pub name: String,
    /// Positive output terminal.
    pub p: NodeRef,
    /// Negative output terminal.
    pub n: NodeRef,
    /// Positive controlling node.
    pub cp: NodeRef,
    /// Negative controlling node.
    pub cn: NodeRef,
    /// Voltage gain, V/V.
    pub gain: f64,
    /// Internal regulator constraint. Ordinary netlist `E` sources have none.
    pub limit: Option<VcvsLimit>,
}

/// Exact internal voltage constraints used by the averaged regulator models.
/// Each active piece is affine and is stamped with its analytic Jacobian.
/// There is no additional netlist syntax or separate solver for these sources.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum VcvsLimit {
    /// Bound the controlling voltage between zero and available headroom.
    RegulatorCommand {
        /// Input pin.
        input: NodeRef,
        /// Ground or adjustable-reference pin.
        reference: NodeRef,
        /// Maximum duty cycle (one for a linear regulator).
        dmax: f64,
        /// Headroom subtracted from the scaled input, volts.
        vdo: f64,
    },
    /// Do not drive below the external output, measured against the source's
    /// negative terminal. Behind ROUT this prevents reverse output current.
    SourceOnly {
        /// External output pin.
        output: NodeRef,
    },
}

/// `G<name> n+ n- nc+ nc- <gm>` — voltage-controlled current source. A current
/// `gm · (v(nc+) − v(nc−))` flows from `n+` through the source to `n−`, as in
/// SPICE.
#[derive(Debug, Clone, PartialEq)]
pub struct Vccs {
    /// Element name as written.
    pub name: String,
    /// Terminal the current leaves the circuit at.
    pub p: NodeRef,
    /// Terminal the current returns to the circuit at.
    pub n: NodeRef,
    /// Positive controlling node.
    pub cp: NodeRef,
    /// Negative controlling node.
    pub cn: NodeRef,
    /// Transconductance, siemens.
    pub gm: f64,
}

/// A symmetric current limit in an op-amp's Norton output stage.
///
/// The output current is `clamp((v(drive) − v(output))/ROUT, −IOLIM, IOLIM)`.
/// The drive node is only a control: the limited output current does not load
/// the op-amp's internal gain node.
#[derive(Debug, Clone, PartialEq)]
pub struct OutputCurrentLimit {
    /// Element name (`<X name>#go`).
    pub name: String,
    /// Internal op-amp drive node, used as the Thevenin voltage.
    pub drive: NodeRef,
    /// External output pin.
    pub output: NodeRef,
    /// Small-signal output resistance, ohms.
    pub rout: f64,
    /// Symmetric output-current limit, amps.
    pub ilim: f64,
}

/// A slew-limited op-amp compensation-stage transconductance.
///
/// At an operating point it contributes the full `gm · error` current. During
/// transient steps it compensates the gain-node `Rg` path and clamps only the
/// capacitor current to `±ilim`, preserving settled gain while limiting
/// `Cg · dV/dt`. `error` includes differential input, common-mode error
/// relative to the supply midpoint, and input offset voltage.
#[derive(Debug, Clone, PartialEq)]
pub struct SlewLimitedVccs {
    /// Element name (`<X name>#g`).
    pub name: String,
    /// Terminal the current leaves the circuit at.
    pub p: NodeRef,
    /// Terminal the current returns to the circuit at.
    pub n: NodeRef,
    /// Non-inverting input pin.
    pub input_plus: NodeRef,
    /// Inverting input pin.
    pub input_minus: NodeRef,
    /// Positive supply pin, used for the common-mode reference.
    pub vcc: NodeRef,
    /// Negative supply pin, used for the common-mode reference.
    pub vee: NodeRef,
    /// Transconductance, siemens.
    pub gm: f64,
    /// Common-mode error gain (linear, not dB).
    pub cm_gain: f64,
    /// Input offset voltage, volts.
    pub vos: f64,
    /// Symmetric gain-node capacitor current limit, amps.
    pub ilim: f64,
}

/// `F<name> n+ n- <vsource> <gain>` — current-controlled current source: a
/// current `gain · i(vsource)` flows from `n+` through the source to `n−`.
#[derive(Debug, Clone, PartialEq)]
pub struct Cccs {
    /// Element name as written.
    pub name: String,
    /// Terminal the current leaves the circuit at.
    pub p: NodeRef,
    /// Terminal the current returns to the circuit at.
    pub n: NodeRef,
    /// Name of the element whose branch current controls this one.
    pub control: String,
    /// That element's branch-current index (see [`Circuit::branch_index`]).
    pub control_branch: usize,
    /// Current gain, A/A.
    pub gain: f64,
}

/// `H<name> n+ n- <vsource> <r>` — current-controlled voltage source:
/// `v(n+) − v(n−) = r · i(vsource)`. Adds a branch current.
#[derive(Debug, Clone, PartialEq)]
pub struct Ccvs {
    /// Element name as written.
    pub name: String,
    /// Positive output terminal.
    pub p: NodeRef,
    /// Negative output terminal.
    pub n: NodeRef,
    /// Name of the element whose branch current controls this one.
    pub control: String,
    /// That element's branch-current index (see [`Circuit::branch_index`]).
    pub control_branch: usize,
    /// Transresistance, ohms.
    pub ohms: f64,
}

/// `Q<name> nc nb ne <model>` — an Ebers–Moll bipolar transistor.
#[derive(Debug, Clone, PartialEq)]
pub struct Bjt {
    /// Element name as written, e.g. `Q1`.
    pub name: String,
    /// Collector.
    pub c: NodeRef,
    /// Base.
    pub b: NodeRef,
    /// Emitter.
    pub e: NodeRef,
    /// Collector junction node. Equals `c` when `RC = 0`, else the internal
    /// node `<name>#collector`.
    pub junction_c: NodeRef,
    /// Base junction node. Equals `b` when `RB = 0`, else the internal node
    /// `<name>#base`.
    pub junction_b: NodeRef,
    /// Emitter junction node. Equals `e` when `RE = 0`, else the internal
    /// node `<name>#emitter`.
    pub junction_e: NodeRef,
    /// Model name as written, for diagnostics.
    pub model_name: String,
    /// Resolved model parameters.
    pub model: BjtModel,
}

/// `M<name> nd ng ns nb <model> [w=<m>] [l=<m>] [ad=<m²>] [as=<m²>] [pd=<m>] [ps=<m>] [nrd=<squares>] [nrs=<squares>]` — a level-1 MOSFET.
#[derive(Debug, Clone, PartialEq)]
pub struct Mosfet {
    /// Element name as written, e.g. `M1`.
    pub name: String,
    /// Drain.
    pub d: NodeRef,
    /// Gate.
    pub g: NodeRef,
    /// Source.
    pub s: NodeRef,
    /// Intrinsic drain after the effective drain resistance, or `d` when it
    /// is zero.
    pub junction_d: NodeRef,
    /// Intrinsic source before the effective source resistance, or `s` when
    /// it is zero.
    pub junction_s: NodeRef,
    /// Bulk. Its drain and source pn junctions use the MOS model's `IS`, and
    /// `GAMMA`/`PHI` use its bias relative to the effective source for body effect.
    pub bulk: NodeRef,
    /// Model name as written, for diagnostics.
    pub model_name: String,
    /// Resolved model parameters.
    pub model: MosModel,
    /// `KP·W/L`, A/V² — the transconductance the solver actually stamps.
    pub beta: f64,
    /// Instance channel width `W`, metres.
    pub w: f64,
    /// Instance channel length `L`, metres.
    pub l: f64,
    /// Drain diffusion area `AD`, m², used with model `CJ` when `CBD` is absent.
    pub ad: f64,
    /// Source diffusion area `AS`, m², used with model `CJ` when `CBS` is absent.
    pub as_: f64,
    /// Drain diffusion perimeter `PD`, metres, used with model `CJSW`.
    pub pd: f64,
    /// Source diffusion perimeter `PS`, metres, used with model `CJSW`.
    pub ps: f64,
    /// Effective drain terminal resistance, from `RD` or `RSH·NRD`, ohms.
    pub drain_resistance_ohms: f64,
    /// Effective source terminal resistance, from `RS` or `RSH·NRS`, ohms.
    pub source_resistance_ohms: f64,
}

impl Mosfet {
    /// Effective linear gate overlap capacitances in G-S, G-D, G-B order.
    pub fn overlap_capacitances(&self) -> [f64; 3] {
        [
            self.model.cgso * self.w,
            self.model.cgdo * self.w,
            self.model.cgbo * self.l,
        ]
    }

    /// Zero-bias bottom and sidewall capacitances for the selected bulk
    /// junction, in that order.
    pub fn bulk_junction_capacitances(&self, drain: bool) -> [f64; 2] {
        let model = self.model;
        if drain {
            [
                if model.cbd_given {
                    model.cbd
                } else {
                    model.cj * self.ad
                },
                model.cjsw * self.pd,
            ]
        } else {
            [
                if model.cbs_given {
                    model.cbs
                } else {
                    model.cj * self.as_
                },
                model.cjsw * self.ps,
            ]
        }
    }

    /// Nonlinear bulk-junction charge and differential capacitance in
    /// normalized MOSFET coordinates. `drain` selects the bulk-drain junction;
    /// otherwise the bulk-source junction is used. Explicit `CBD`/`CBS`
    /// overrides only the bottom-area term; sidewall charge remains additive.
    pub fn bulk_junction_charge(&self, voltage: f64, drain: bool) -> (f64, f64) {
        let model = self.model;
        let [bottom, sidewall] = self.bulk_junction_capacitances(drain);
        let (bottom_charge, bottom_capacitance) =
            super::device::junction_depletion_charge(voltage, bottom, model.pb, model.mj, model.fc);
        let (sidewall_charge, sidewall_capacitance) = super::device::junction_depletion_charge(
            voltage, sidewall, model.pb, model.mjsw, model.fc,
        );
        (
            bottom_charge + sidewall_charge,
            bottom_capacitance + sidewall_capacitance,
        )
    }
}

/// `J<name> nd ng ns <model>` — a SPICE level-1 JFET.
#[derive(Debug, Clone, PartialEq)]
pub struct Jfet {
    /// Element name as written, e.g. `J1`.
    pub name: String,
    /// Drain.
    pub d: NodeRef,
    /// Gate.
    pub g: NodeRef,
    /// Source.
    pub s: NodeRef,
    /// Intrinsic drain after `RD`, or `d` when `RD` is zero.
    pub junction_d: NodeRef,
    /// Intrinsic source before `RS`, or `s` when `RS` is zero.
    pub junction_s: NodeRef,
    /// Model name as written, for diagnostics.
    pub model_name: String,
    /// Resolved model parameters.
    pub model: JfetModel,
}

/// Voltage threshold control for a switch: closes from the voltage between
/// `pos` and `neg` rather than from a routed boolean input.
///
/// `|V(pos) − V(neg)|` is compared to `vt` with hysteresis `vh`. With
/// `invert == false` (NO contact) the switch closes at `|V| >= vt` and stays
/// closed until `|V|` falls through `vt − vh`. With `invert == true` (NC
/// contact) the switch stays closed while `|V| < vt` and only re-closes from
/// open at `|V| <= vt − vh`, so the contact is closed while the coil is
/// de-energised.
///
/// An NO/NC pair that shares the same sense nodes transfers atomically in one
/// solver update (no break-before-make delay).
#[derive(Debug, Clone, PartialEq)]
pub struct VoltageSwitchControl {
    /// Positive sense node. Ground for a current-sensed (`W`) switch.
    pub pos: NodeRef,
    /// Negative sense node. Ground for a current-sensed (`W`) switch.
    pub neg: NodeRef,
    /// Closing threshold in volts (`|V|` rising through `vt`).
    pub vt: f64,
    /// Hysteresis in volts; the opening threshold is `vt − vh` (clamped at 0 unless `signed`).
    pub vh: f64,
    /// When true, the contact is the complement (NC) of the NO threshold rule.
    pub invert: bool,
    /// Sense V(pos)-V(neg) instead of its magnitude (logic/UVLO). Default false.
    pub signed: bool,
    /// ngspice `SW` comparisons: close only above `vt`, open only below
    /// `vt − vh`, and hold the last state on either edge. The inline form
    /// closes at `vt` itself and opens at the dropout itself. Only the
    /// normally-open rule reads it; an `SW` card never sets `invert`.
    pub strict: bool,
    /// Contact state the operating point starts from: ngspice's `ON`
    /// keyword. Inside the hysteresis band the switch keeps it; outside the
    /// band the control decides, as in ngspice. Default false (open).
    pub initially_closed: bool,
    /// Opening threshold taken straight from an `SW` card as `VT − VH`.
    /// `vt − vh` rebuilt from the stored `VT + VH` and `2·VH` can miss that
    /// value by an ulp, which moves ngspice's inclusive lower edge. `None`
    /// for the inline form, which derives its dropout from `vt − vh`.
    pub dropout: Option<f64>,
    /// ngspice `W`: the element whose branch current is sensed instead of
    /// `V(pos) − V(neg)`. The thresholds are then in amps. `None` for a
    /// voltage-sensed switch.
    pub control: Option<String>,
    /// Branch-current index of [`Self::control`] (see
    /// [`Circuit::branch_index`]). Unused when `control` is `None`.
    pub control_branch: usize,
}

/// `S<name> n1 n2 <ctrl> ron=<r> roff=<r>` — an ideal switch whose control is a
/// routed boolean input name, not a circuit node.
///
/// Or `S<name> n1 n2 nc+ nc- vt=<v> [vh=<v>] [invert=0|1] [signed=0|1] ron=<r> roff=<r>` —
/// the same switch closed by the absolute voltage between `nc+` and `nc-`.
/// `signed=1` instead senses the signed difference, for logic and undervoltage
/// lockout where a negative supply must never count as enabled.
/// When `voltage` is `Some`, `ctrl` is empty and the adapter does not expose a
/// routed input for this element.
#[derive(Debug, Clone, PartialEq)]
pub struct Switch {
    /// Element name as written.
    pub name: String,
    /// First terminal.
    pub a: NodeRef,
    /// Second terminal.
    pub b: NodeRef,
    /// Name of the routed boolean input that opens and closes it.
    /// Empty when [`Self::voltage`] is set.
    pub ctrl: String,
    /// Closed resistance in ohms.
    pub ron: f64,
    /// Open resistance in ohms.
    pub roff: f64,
    /// Voltage-threshold control, when the switch is not digitally routed.
    pub voltage: Option<VoltageSwitchControl>,
}

/// A vendor model parameter accepted by the parser but not used by the solver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IgnoredModelParameter {
    /// Source line containing the model card.
    pub line: usize,
    /// Model name as written in the card.
    pub model: String,
    /// Parameter name, normalized to uppercase.
    pub parameter: String,
}

/// A parsed netlist: elements in file order plus the node table.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Circuit {
    node_names: Vec<String>,
    node_index: BTreeMap<String, usize>,
    /// Parameters omitted from model cards actually used by this circuit.
    pub ignored_model_parameters: Vec<IgnoredModelParameter>,
    /// Temperature directives that the fixed-temperature engine cannot honor.
    pub ignored_temperature_directives: Vec<usize>,
    /// Script blocks are not executed by the in-core adapter.
    pub ignored_control_directives: Vec<usize>,
    /// `(line, model)` of each element this engine models from its own
    /// library: a built-in card used with no `.model` line, or an `X` macro.
    /// Another SPICE engine has neither.
    pub library_models: Vec<(usize, String)>,
    /// Resistors, in netlist order.
    pub resistors: Vec<Resistor>,
    /// Capacitors, in netlist order.
    pub capacitors: Vec<Capacitor>,
    /// Inductors, in netlist order.
    pub inductors: Vec<Inductor>,
    /// Pairwise mutual inductances, in netlist order.
    pub mutual_inductors: Vec<MutualInductor>,
    /// Voltage sources, in netlist order.
    pub voltage_sources: Vec<VoltageSource>,
    /// Current sources, in netlist order.
    pub current_sources: Vec<CurrentSource>,
    /// Switches, in netlist order.
    pub switches: Vec<Switch>,
    /// Diodes, in netlist order.
    pub diodes: Vec<Diode>,
    /// Bipolar transistors, in netlist order.
    pub bjts: Vec<Bjt>,
    /// MOSFETs, in netlist order.
    pub mosfets: Vec<Mosfet>,
    /// JFETs, in netlist order.
    pub jfets: Vec<Jfet>,
    /// Voltage-controlled voltage sources (`E`), in netlist order.
    pub vcvs: Vec<Vcvs>,
    /// Voltage-controlled current sources (`G`), in netlist order.
    pub vccs: Vec<Vccs>,
    /// Current-controlled current sources (`F`), in netlist order.
    pub cccs: Vec<Cccs>,
    /// Current-controlled voltage sources (`H`), in netlist order.
    pub ccvs: Vec<Ccvs>,
    /// Power-balance sinks, one per lowered `BUCK`.
    pub power_sinks: Vec<PowerSink>,
    /// Op-amp output stages with an explicit `IOLIM`.
    pub output_current_limits: Vec<OutputCurrentLimit>,
    /// Op-amp compensation stages with an explicit `SR`.
    pub slew_limited_vccs: Vec<SlewLimitedVccs>,
    /// `.ic V(node)=value` entries, in netlist order.
    pub node_ic: Vec<(usize, f64)>,
}

impl Circuit {
    /// Number of non-ground nodes (the `N` of the MNA system).
    pub fn node_count(&self) -> usize {
        self.node_names.len()
    }

    /// Name of node `index`, as first written in the netlist.
    pub fn node_name(&self, index: usize) -> &str {
        &self.node_names[index]
    }

    /// Resolve a node name. `Some(None)` is ground; `None` means the netlist
    /// never mentions that name — which is why probes can be checked up front
    /// instead of silently reading zero.
    pub fn node(&self, name: &str) -> Option<NodeRef> {
        let key = name.trim().to_ascii_lowercase();
        if is_ground(&key) {
            return Some(None);
        }
        self.node_index.get(&key).map(|index| Some(*index))
    }

    /// Number of branch currents (the `M`): one per voltage source, then one
    /// per inductor, then one per `E`, then one per `H`, in that order.
    ///
    /// The dependent sources come last so that adding one to a netlist never
    /// renumbers a voltage source's or inductor's branch.
    pub fn branch_count(&self) -> usize {
        self.voltage_sources.len() + self.inductors.len() + self.vcvs.len() + self.ccvs.len()
    }

    /// Branch-current index of the named voltage source, inductor, `E` or `H`.
    pub fn branch_index(&self, name: &str) -> Option<usize> {
        let key = name.trim().to_ascii_lowercase();
        self.voltage_sources
            .iter()
            .map(|e| &e.name)
            .chain(self.inductors.iter().map(|e| &e.name))
            .chain(self.vcvs.iter().map(|e| &e.name))
            .chain(self.ccvs.iter().map(|e| &e.name))
            .position(|candidate| candidate.to_ascii_lowercase() == key)
    }

    /// Name of the element owning branch current `index`.
    pub fn branch_name(&self, index: usize) -> &str {
        let mut index = index;
        if index < self.voltage_sources.len() {
            return &self.voltage_sources[index].name;
        }
        index -= self.voltage_sources.len();
        if index < self.inductors.len() {
            return &self.inductors[index].name;
        }
        index -= self.inductors.len();
        if index < self.vcvs.len() {
            return &self.vcvs[index].name;
        }
        &self.ccvs[index - self.vcvs.len()].name
    }

    /// `N + M`: the dimension of the MNA system.
    pub fn unknowns(&self) -> usize {
        self.node_count() + self.branch_count()
    }

    fn intern(&mut self, name: &str) -> NodeRef {
        let key = name.trim().to_ascii_lowercase();
        if is_ground(&key) {
            return None;
        }
        if let Some(index) = self.node_index.get(&key) {
            return Some(*index);
        }
        let index = self.node_names.len();
        self.node_names.push(name.trim().to_string());
        self.node_index.insert(key, index);
        Some(index)
    }

    fn has_element(&self, name: &str, pending_mutuals: &[PendingMutualInductor]) -> bool {
        let key = name.to_ascii_lowercase();
        let matches = |candidate: &str| candidate.to_ascii_lowercase() == key;
        self.resistors.iter().any(|e| matches(&e.name))
            || self.capacitors.iter().any(|e| matches(&e.name))
            || self.inductors.iter().any(|e| matches(&e.name))
            || self.voltage_sources.iter().any(|e| matches(&e.name))
            || self.current_sources.iter().any(|e| matches(&e.name))
            || self.switches.iter().any(|e| matches(&e.name))
            || self.diodes.iter().any(|e| matches(&e.name))
            || self.bjts.iter().any(|e| matches(&e.name))
            || self.mosfets.iter().any(|e| matches(&e.name))
            || self.jfets.iter().any(|e| matches(&e.name))
            || self.vcvs.iter().any(|e| matches(&e.name))
            || self.vccs.iter().any(|e| matches(&e.name))
            || self.cccs.iter().any(|e| matches(&e.name))
            || self.ccvs.iter().any(|e| matches(&e.name))
            || self.power_sinks.iter().any(|e| matches(&e.name))
            || self.output_current_limits.iter().any(|e| matches(&e.name))
            || self.slew_limited_vccs.iter().any(|e| matches(&e.name))
            || pending_mutuals.iter().any(|e| matches(&e.name))
    }

    /// True when the circuit holds at least one device whose stamp depends on
    /// the solution, i.e. when a step needs Newton iteration.
    ///
    /// This is the switch that keeps the linear engine exactly what it was:
    /// when it is false, [`super::mna::Solver::advance`] runs the same code,
    /// in the same order, on the same values as before diodes existed.
    pub fn is_nonlinear(&self) -> bool {
        !self.diodes.is_empty()
            || !self.bjts.is_empty()
            || !self.mosfets.is_empty()
            || !self.jfets.is_empty()
            || !self.power_sinks.is_empty()
            || self.vcvs.iter().any(|source| source.limit.is_some())
            || !self.output_current_limits.is_empty()
            || !self.slew_limited_vccs.is_empty()
    }

    /// True when any independent source carries a transient function, so the
    /// solver has to re-evaluate sources against the clock each step.
    pub fn has_waveforms(&self) -> bool {
        self.voltage_sources.iter().any(|s| !s.wave.is_constant())
            || self.current_sources.iter().any(|s| !s.wave.is_constant())
    }
}

fn is_ground(lowercased: &str) -> bool {
    lowercased == "0" || lowercased == "gnd" || lowercased == "ground"
}

/// Parse a SPICE value with an optional engineering suffix (`10k`, `100n`,
/// `2.2meg`, `1e-6`). Trailing unit letters are ignored, as in SPICE, so
/// `100nF` and `10kohm` mean what they look like.
pub fn parse_spice_value(raw: &str) -> Option<f64> {
    let text = raw.trim();
    let bytes = text.as_bytes();
    let mut index = 0;

    if index < bytes.len() && (bytes[index] == b'+' || bytes[index] == b'-') {
        index += 1;
    }
    let digits_start = index;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    if index < bytes.len() && bytes[index] == b'.' {
        index += 1;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
    }
    if index == digits_start || (index == digits_start + 1 && bytes[digits_start] == b'.') {
        return None;
    }
    // An exponent only counts when digits actually follow it: `1e-6` is a
    // number, `1exp` is the number 1 with a suffix SPICE ignores.
    let mut exponent_at = None;
    if index < bytes.len() && (bytes[index] == b'e' || bytes[index] == b'E') {
        let mut probe = index + 1;
        if probe < bytes.len() && (bytes[probe] == b'+' || bytes[probe] == b'-') {
            probe += 1;
        }
        if probe < bytes.len() && bytes[probe].is_ascii_digit() {
            while probe < bytes.len() && bytes[probe].is_ascii_digit() {
                probe += 1;
            }
            exponent_at = Some(index);
            index = probe;
        }
    }

    let suffix = text[index..].to_ascii_lowercase();
    if suffix.starts_with("mil") {
        return text[..index].parse::<f64>().ok().map(|mils| mils * 25.4e-6);
    }
    let power: i32 = if suffix.starts_with("meg") {
        6
    } else {
        match suffix.as_bytes().first() {
            None => 0,
            Some(b't') => 12,
            Some(b'g') => 9,
            Some(b'k') => 3,
            Some(b'm') => -3,
            Some(b'u') => -6,
            Some(b'n') => -9,
            Some(b'p') => -12,
            Some(b'f') => -15,
            // Anything else is a unit spelling (`5ohm`, `3volt`), not a scale.
            Some(_) => 0,
        }
    };

    // Scale by moving the decimal exponent rather than multiplying, so `100n`
    // is the same double as `100e-9` — the value a user would get writing it
    // out — instead of `100.0 * 1e-9`, which is one ulp away from it.
    let (mantissa, exponent) = match exponent_at {
        Some(at) => (&text[..at], text[at + 1..index].parse::<i32>().ok()?),
        None => (&text[..index], 0),
    };
    let mantissa = mantissa.strip_suffix('.').unwrap_or(mantissa);
    format!("{mantissa}e{}", exponent.checked_add(power)?)
        .parse()
        .ok()
}

/// Strip a `*` comment line and any `;` / `$` trailing comment.
fn strip_comment(line: &str) -> &str {
    let cut = line.find([';', '$']).unwrap_or(line.len());
    line[..cut].trim()
}

struct LineCtx<'a> {
    number: usize,
    text: &'a str,
}

impl LineCtx<'_> {
    fn parse_err(&self, message: impl Into<String>) -> AnalogError {
        AnalogError::Parse {
            line: self.number,
            text: self.text.to_string(),
            message: message.into(),
        }
    }

    fn unsupported(&self) -> AnalogError {
        AnalogError::Unsupported {
            line: self.number,
            text: self.text.to_string(),
        }
    }

    fn value(&self, raw: &str, what: &str) -> Result<f64, AnalogError> {
        parse_spice_value(raw)
            .ok_or_else(|| self.parse_err(format!("{what} `{raw}` is not a SPICE value")))
    }
}

/// One device line as parsed, before its `.model` card is known.
///
/// Model cards may be written after the elements that use them, so the parser
/// collects the terminals in one pass and binds the parameters in a second.
struct PendingDevice {
    line: usize,
    text: String,
    letter: char,
    name: String,
    nodes: Vec<NodeRef>,
    model_name: String,
    width: Option<f64>,
    length: Option<f64>,
    nrd: Option<f64>,
    nrs: Option<f64>,
    ad: Option<f64>,
    as_: Option<f64>,
    pd: Option<f64>,
    ps: Option<f64>,
    /// ngspice `S ... ON` / `W ... ON`: the switch starts closed.
    switch_on: bool,
    /// ngspice `W`: the element whose branch current controls the switch.
    control: Option<String>,
}

/// A K line held until all its L elements have been parsed.
struct PendingMutualInductor {
    line: usize,
    text: String,
    name: String,
    first: String,
    second: String,
    coupling: f64,
}

/// Parse a netlist into a [`Circuit`].
pub fn parse_netlist(text: &str) -> Result<Circuit, AnalogError> {
    let mut circuit = Circuit::default();
    let mut ended = false;
    let mut models: BTreeMap<String, ModelCard> = BTreeMap::new();
    let mut pending: Vec<PendingDevice> = Vec::new();
    let mut pending_mutuals: Vec<PendingMutualInductor> = Vec::new();
    let mut in_control = false;
    // Line of every `F`/`H`, in the order they were pushed, for the error when
    // the element they name carries no branch current.
    let mut controls: Vec<(char, usize, String)> = Vec::new();

    for (offset, raw_line) in text.lines().enumerate() {
        let number = offset + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('*') {
            continue;
        }
        let line = strip_comment(trimmed);
        if line.is_empty() {
            continue;
        }
        let ctx = LineCtx { number, text: line };
        // A `.control` block is ngspice's scripting language, not a circuit.
        // The parser records the block and skips its commands. Analog adapters
        // reject it because it may change the circuit or solver settings.
        if in_control {
            if line.eq_ignore_ascii_case(".endc") {
                in_control = false;
            }
            continue;
        }
        if ended {
            return Err(ctx.parse_err("netlist continues after `.end`"));
        }

        let tokens: Vec<&str> = line.split_whitespace().collect();
        let head = tokens[0];

        if let Some(directive) = head.strip_prefix('.') {
            match directive.to_ascii_lowercase().as_str() {
                "end" => ended = true,
                "ic" => parse_ic(&mut circuit, &ctx, &tokens[1..])?,
                "model" => parse_model(
                    &mut models,
                    &mut circuit.ignored_model_parameters,
                    &ctx,
                    &tokens[1..],
                )?,
                "control" => {
                    circuit.ignored_control_directives.push(number);
                    in_control = true;
                }
                // Temperature is fixed in this engine, so record temperature
                // options as well as explicit .temp directives.
                "temp" => circuit.ignored_temperature_directives.push(number),
                "options" | "option" => {
                    if tokens[1..].iter().any(|token| {
                        matches!(
                            token
                                .split('=')
                                .next()
                                .unwrap_or("")
                                .to_ascii_lowercase()
                                .as_str(),
                            "temp" | "tnom"
                        )
                    }) {
                        circuit.ignored_temperature_directives.push(number);
                    }
                }
                "tran" | "op" | "print" | "plot" | "save" | "probe" | "width" | "nodeset"
                | "title" | "endc" => {}
                _ => return Err(ctx.unsupported()),
            }
            continue;
        }

        let letter = head
            .chars()
            .next()
            .map(|c| c.to_ascii_uppercase())
            .unwrap_or(' ');
        if !matches!(
            letter,
            'R' | 'C'
                | 'L'
                | 'K'
                | 'V'
                | 'I'
                | 'S'
                | 'W'
                | 'D'
                | 'Q'
                | 'M'
                | 'J'
                | 'E'
                | 'G'
                | 'F'
                | 'H'
                | 'X'
        ) {
            return Err(ctx.unsupported());
        }
        if head.len() < 2 {
            return Err(ctx.parse_err(format!("element `{head}` has no name after `{letter}`")));
        }
        if circuit.has_element(head, &pending_mutuals) {
            return Err(ctx.parse_err(format!("element `{head}` is declared twice")));
        }

        match letter {
            'R' => {
                let rest = &tokens[1..];
                if rest.len() < 3 {
                    return Err(ctx.parse_err("expected `R<name> n1 n2 <value>`"));
                }
                let ohms = ctx.value(rest[2], "resistance")?;
                if !ohms.is_finite() || ohms == 0.0 {
                    return Err(ctx.parse_err("resistance must be finite and non-zero"));
                }
                let mut beta = None;
                let mut nominal_temperature_celsius = None;
                let mut temperature_celsius = None;
                let mut tc1 = None;
                let mut tc2 = None;
                let mut has_temperature_parameter = false;
                for token in &rest[3..] {
                    let (key, value) = token.split_once('=').ok_or_else(|| {
                        ctx.parse_err(
                            "resistor options must be `beta=`, `tc1=`, `tc2=`, `tnom=` or `temp=`",
                        )
                    })?;
                    let parsed = ctx.value(value, key)?;
                    match key.to_ascii_lowercase().as_str() {
                        "beta" => beta = Some(parsed),
                        "tc1" => tc1 = Some(parsed),
                        "tc2" => tc2 = Some(parsed),
                        "tnom" => {
                            nominal_temperature_celsius = Some(parsed);
                            has_temperature_parameter = true;
                        }
                        "temp" => {
                            temperature_celsius = Some(parsed);
                            has_temperature_parameter = true;
                        }
                        other => {
                            return Err(ctx.parse_err(format!(
                                "unknown resistor parameter `{other}`; expected `beta`, `tc1`, `tc2`, `tnom` or `temp`"
                            )))
                        }
                    }
                }
                let has_temperature_coefficients = tc1.is_some() || tc2.is_some();
                if beta.is_some() && has_temperature_coefficients {
                    return Err(ctx.parse_err("an NTC `beta` model cannot also use `tc1` or `tc2`"));
                }
                if beta.is_none() && !has_temperature_coefficients && has_temperature_parameter {
                    return Err(ctx.parse_err(
                        "`tnom` and `temp` require an NTC `beta` or resistor `tc1`/`tc2`",
                    ));
                }
                let ntc = if let Some(beta) = beta {
                    if beta <= 0.0 || ohms <= 0.0 {
                        return Err(ctx.parse_err("an NTC resistor needs `beta > 0` and `r25 > 0`"));
                    }
                    let nominal_temperature_celsius = nominal_temperature_celsius.unwrap_or(25.0);
                    let temperature_celsius = temperature_celsius.unwrap_or(25.0);
                    if nominal_temperature_celsius <= -273.15 || temperature_celsius <= -273.15 {
                        return Err(ctx.parse_err("NTC temperatures must be above absolute zero"));
                    }
                    let model = NtcModel {
                        beta,
                        nominal_temperature_celsius,
                        temperature_celsius,
                    };
                    let resistance = model.resistance_ohms(ohms);
                    if !resistance.is_finite()
                        || resistance <= 0.0
                        || !resistance.recip().is_finite()
                    {
                        return Err(ctx.parse_err("NTC parameters must produce positive finite resistance with finite conductance"));
                    }
                    Some(model)
                } else {
                    None
                };
                let temperature_coefficients = if has_temperature_coefficients {
                    let tc1 = tc1.unwrap_or(0.0);
                    let tc2 = tc2.unwrap_or(0.0);
                    let nominal_temperature_celsius = nominal_temperature_celsius.unwrap_or(27.0);
                    let temperature_celsius = temperature_celsius.unwrap_or(27.0);
                    if !tc1.is_finite() || !tc2.is_finite() {
                        return Err(ctx.parse_err("resistor `tc1` and `tc2` must be finite"));
                    }
                    if nominal_temperature_celsius <= -273.15 || temperature_celsius <= -273.15 {
                        return Err(
                            ctx.parse_err("resistor temperatures must be above absolute zero")
                        );
                    }
                    let model = ResistorTemperatureModel {
                        tc1,
                        tc2,
                        nominal_temperature_celsius,
                        temperature_celsius,
                    };
                    let resistance = model.resistance_ohms(ohms);
                    if !resistance.is_finite()
                        || resistance <= 0.0
                        || !resistance.recip().is_finite()
                    {
                        return Err(ctx.parse_err(
                            "resistor temperature coefficients must produce a finite positive resistance with finite conductance",
                        ));
                    }
                    Some(model)
                } else {
                    None
                };
                if ntc.is_none() && temperature_coefficients.is_none() && !ohms.recip().is_finite()
                {
                    return Err(ctx.parse_err("resistance must have finite conductance"));
                }
                let a = circuit.intern(rest[0]);
                let b = circuit.intern(rest[1]);
                circuit.resistors.push(Resistor {
                    name: head.to_string(),
                    a,
                    b,
                    ohms,
                    ntc,
                    temperature_coefficients,
                });
            }
            'C' => {
                let (n1, n2, value, ic) =
                    two_nodes_value_ic(&ctx, &tokens[1..], "C<name> n1 n2 <value> [ic=<v>]")?;
                let farads = ctx.value(value, "capacitance")?;
                if farads <= 0.0 {
                    return Err(ctx.parse_err("capacitance must be positive"));
                }
                let ic = ic.map(|raw| ctx.value(raw, "ic")).transpose()?;
                let a = circuit.intern(n1);
                let b = circuit.intern(n2);
                circuit.capacitors.push(Capacitor {
                    name: head.to_string(),
                    a,
                    b,
                    farads,
                    ic,
                });
            }
            'L' => {
                let (n1, n2, value, ic) =
                    two_nodes_value_ic(&ctx, &tokens[1..], "L<name> n1 n2 <value> [ic=<i>]")?;
                let henries = ctx.value(value, "inductance")?;
                if henries <= 0.0 {
                    return Err(ctx.parse_err("inductance must be positive"));
                }
                let ic = ic.map(|raw| ctx.value(raw, "ic")).transpose()?;
                let a = circuit.intern(n1);
                let b = circuit.intern(n2);
                circuit.inductors.push(Inductor {
                    name: head.to_string(),
                    a,
                    b,
                    henries,
                    ic,
                });
            }
            'K' => {
                let rest = &tokens[1..];
                if rest.len() != 3 {
                    return Err(ctx.parse_err("expected `K<name> L<name1> L<name2> <k>`"));
                }
                if ![rest[0], rest[1]].iter().all(|name| {
                    name.chars()
                        .next()
                        .is_some_and(|letter| letter.eq_ignore_ascii_case(&'L'))
                }) {
                    return Err(ctx.parse_err("a K element must name two inductors"));
                }
                let coupling = ctx.value(rest[2], "coupling coefficient")?;
                if !coupling.is_finite() || coupling.abs() > 1.0 {
                    return Err(ctx.parse_err("coupling coefficient must be finite and in [-1, 1]"));
                }
                pending_mutuals.push(PendingMutualInductor {
                    line: number,
                    text: line.to_string(),
                    name: head.to_string(),
                    first: rest[0].to_string(),
                    second: rest[1].to_string(),
                    coupling,
                });
            }
            'V' | 'I' => {
                let shape = if letter == 'V' {
                    "V<name> n+ n- <source>"
                } else {
                    "I<name> n+ n- <source>"
                };
                let rest = &tokens[1..];
                if rest.len() < 3 {
                    return Err(ctx.parse_err(format!("expected `{shape}`")));
                }
                let (np, nn) = (rest[0], rest[1]);
                let wave = parse_source(&ctx, &rest[2..], shape, letter)?;
                let dc = wave.at(0.0);
                let p = circuit.intern(np);
                let n = circuit.intern(nn);
                if letter == 'V' {
                    circuit.voltage_sources.push(VoltageSource {
                        name: head.to_string(),
                        p,
                        n,
                        dc,
                        wave,
                    });
                } else {
                    circuit.current_sources.push(CurrentSource {
                        name: head.to_string(),
                        p,
                        n,
                        dc,
                        wave,
                    });
                }
            }
            'D' | 'Q' | 'M' | 'J' => {
                let (terminals, shape) = match letter {
                    'D' => (2, "D<name> n+ n- <model>"),
                    'Q' => (3, "Q<name> nc nb ne <model>"),
                    'M' => (
                        4,
                        "M<name> nd ng ns nb <model> [w=<m>] [l=<m>] [ad=<m²>] [as=<m²>] [pd=<m>] [ps=<m>] [nrd=<squares>] [nrs=<squares>]",
                    ),
                    _ => (3, "J<name> nd ng ns <model>"),
                };
                let rest = &tokens[1..];
                if rest.len() < terminals + 1 {
                    return Err(ctx.parse_err(format!("expected `{shape}`")));
                }
                let mut width = None;
                let mut length = None;
                let mut nrd = None;
                let mut nrs = None;
                let mut ad = None;
                let mut as_ = None;
                let mut pd = None;
                let mut ps = None;
                for token in &rest[terminals + 1..] {
                    let (key, value) = token
                        .split_once('=')
                        .ok_or_else(|| ctx.parse_err(format!("expected `{shape}`")))?;
                    match key.to_ascii_lowercase().as_str() {
                        "w" if letter == 'M' => width = Some(ctx.value(value, "w")?),
                        "l" if letter == 'M' => length = Some(ctx.value(value, "l")?),
                        "nrd" if letter == 'M' => nrd = Some(ctx.value(value, "nrd")?),
                        "nrs" if letter == 'M' => nrs = Some(ctx.value(value, "nrs")?),
                        "ad" if letter == 'M' => ad = Some(ctx.value(value, "ad")?),
                        "as" if letter == 'M' => as_ = Some(ctx.value(value, "as")?),
                        "pd" if letter == 'M' => pd = Some(ctx.value(value, "pd")?),
                        "ps" if letter == 'M' => ps = Some(ctx.value(value, "ps")?),
                        other => {
                            return Err(ctx.parse_err(format!(
                                "unknown parameter `{other}`; expected `{shape}`"
                            )))
                        }
                    }
                }
                if matches!(width, Some(w) if w <= 0.0) || matches!(length, Some(l) if l <= 0.0) {
                    return Err(ctx.parse_err("w and l must be positive"));
                }
                if matches!(nrd, Some(squares) if !squares.is_finite() || squares < 0.0)
                    || matches!(nrs, Some(squares) if !squares.is_finite() || squares < 0.0)
                {
                    return Err(ctx.parse_err("nrd and nrs must be >= 0 and finite"));
                }
                if [ad, as_, pd, ps]
                    .into_iter()
                    .flatten()
                    .any(|geometry| !geometry.is_finite() || geometry < 0.0)
                {
                    return Err(ctx.parse_err("ad, as, pd and ps must be >= 0 and finite"));
                }
                // The terminals are interned now so that node numbering still
                // follows netlist order; the model is bound after the last
                // line, because `.model` may come after its elements.
                let nodes = rest[..terminals]
                    .iter()
                    .map(|name| circuit.intern(name))
                    .collect();
                pending.push(PendingDevice {
                    line: ctx.number,
                    text: line.to_string(),
                    letter,
                    name: head.to_string(),
                    nodes,
                    model_name: rest[terminals].to_string(),
                    width,
                    length,
                    nrd,
                    nrs,
                    ad,
                    as_,
                    pd,
                    ps,
                    switch_on: false,
                    control: None,
                });
            }
            'E' | 'G' => {
                let shape = if letter == 'E' {
                    "E<name> n+ n- nc+ nc- <gain>"
                } else {
                    "G<name> n+ n- nc+ nc- <gm>"
                };
                let rest = &tokens[1..];
                refuse_behavioural_source(&ctx, rest)?;
                if rest.len() != 5 {
                    return Err(ctx.parse_err(format!("expected `{shape}`")));
                }
                let value = ctx.value(rest[4], if letter == 'E' { "gain" } else { "gm" })?;
                let p = circuit.intern(rest[0]);
                let n = circuit.intern(rest[1]);
                let cp = circuit.intern(rest[2]);
                let cn = circuit.intern(rest[3]);
                let name = head.to_string();
                if letter == 'E' {
                    circuit.vcvs.push(Vcvs {
                        name,
                        p,
                        n,
                        cp,
                        cn,
                        gain: value,
                        limit: None,
                    });
                } else {
                    circuit.vccs.push(Vccs {
                        name,
                        p,
                        n,
                        cp,
                        cn,
                        gm: value,
                    });
                }
            }
            'F' | 'H' => {
                let shape = if letter == 'F' {
                    "F<name> n+ n- <vsource> <gain>"
                } else {
                    "H<name> n+ n- <vsource> <r>"
                };
                let rest = &tokens[1..];
                refuse_behavioural_source(&ctx, rest)?;
                if rest.len() != 4 {
                    return Err(ctx.parse_err(format!("expected `{shape}`")));
                }
                let value = ctx.value(rest[3], if letter == 'F' { "gain" } else { "r" })?;
                let p = circuit.intern(rest[0]);
                let n = circuit.intern(rest[1]);
                let name = head.to_string();
                let control = rest[2].to_string();
                // The controlling element may be declared later, and its
                // branch number is only final once every `V`, `L`, `E` and `H`
                // (the lowered op-amps' included) exists; bound after the
                // last line.
                controls.push((letter, ctx.number, line.to_string()));
                if letter == 'F' {
                    circuit.cccs.push(Cccs {
                        name,
                        p,
                        n,
                        control,
                        control_branch: usize::MAX,
                        gain: value,
                    });
                } else {
                    circuit.ccvs.push(Ccvs {
                        name,
                        p,
                        n,
                        control,
                        control_branch: usize::MAX,
                        ohms: value,
                    });
                }
            }
            'X' => {
                let rest = &tokens[1..];
                if rest.len() < 2 {
                    return Err(ctx.unsupported());
                }
                // Whether this is an op-amp or a real subcircuit call depends on
                // a `.model` line that may not have been read yet, so it is
                // decided with the other devices, after the last line.
                let (model_name, terminals) = rest.split_last().expect("checked above");
                let nodes = terminals.iter().map(|name| circuit.intern(name)).collect();
                pending.push(PendingDevice {
                    line: ctx.number,
                    text: line.to_string(),
                    letter,
                    name: head.to_string(),
                    nodes,
                    model_name: model_name.to_string(),
                    width: None,
                    length: None,
                    nrd: None,
                    nrs: None,
                    ad: None,
                    as_: None,
                    pd: None,
                    ps: None,
                    switch_on: false,
                    control: None,
                });
            }
            'W' => {
                let shape = "W<name> n1 n2 <vsource> <model> [ON|OFF]";
                let rest = &tokens[1..];
                if !(rest.len() == 4 || rest.len() == 5) || rest.iter().any(|t| t.contains('=')) {
                    return Err(ctx.parse_err(format!("expected `{shape}`")));
                }
                let switch_on = match rest.get(4).map(|token| token.to_ascii_uppercase()) {
                    None => false,
                    Some(keyword) if keyword == "OFF" => false,
                    Some(keyword) if keyword == "ON" => true,
                    Some(_) => {
                        return Err(ctx.parse_err(format!(
                            "switch initial state `{}` must be ON or OFF",
                            rest[4]
                        )))
                    }
                };
                let nodes = rest[..2].iter().map(|name| circuit.intern(name)).collect();
                // The controlling source's branch is bound after the last
                // line, with the `F` and `H` controls.
                pending.push(PendingDevice {
                    line: ctx.number,
                    text: line.to_string(),
                    letter,
                    name: head.to_string(),
                    nodes,
                    model_name: rest[3].to_string(),
                    width: None,
                    length: None,
                    nrd: None,
                    nrs: None,
                    ad: None,
                    as_: None,
                    pd: None,
                    ps: None,
                    switch_on,
                    control: Some(rest[2].to_string()),
                });
            }
            'S' => {
                let digital = "S<name> n1 n2 <ctrl> ron=<r> roff=<r>";
                let voltage = "S<name> n1 n2 nc+ nc- vt=<v> [vh=<v>] [invert=0|1] [signed=0|1] ron=<r> roff=<r>";
                let rest = &tokens[1..];
                // ngspice's own form, `S<name> n1 n2 nc+ nc- <model> [ON|OFF]`,
                // carries its thresholds on a `.model SW` card that may come
                // later. `OFF` is ngspice's default initial state.
                let initial_state = match rest.get(5).map(|token| token.to_ascii_uppercase()) {
                    None => Some(false),
                    Some(keyword) if keyword == "OFF" => Some(false),
                    Some(keyword) if keyword == "ON" => Some(true),
                    Some(_) => None,
                };
                let positional = rest.iter().all(|token| !token.contains('='));
                if rest.len() == 6 && positional && initial_state.is_none() {
                    return Err(ctx.parse_err(format!(
                        "switch initial state `{}` must be ON or OFF",
                        rest[5]
                    )));
                }
                if let (5 | 6, true, Some(switch_on)) = (rest.len(), positional, initial_state) {
                    let nodes = rest[..4].iter().map(|name| circuit.intern(name)).collect();
                    pending.push(PendingDevice {
                        line: ctx.number,
                        text: line.to_string(),
                        letter,
                        name: head.to_string(),
                        nodes,
                        model_name: rest[4].to_string(),
                        width: None,
                        length: None,
                        nrd: None,
                        nrs: None,
                        ad: None,
                        as_: None,
                        pd: None,
                        ps: None,
                        switch_on,
                        control: None,
                    });
                    continue;
                }
                let voltage_form = rest.iter().any(|token| {
                    token
                        .split_once('=')
                        .map(|(key, _)| key.eq_ignore_ascii_case("vt"))
                        .unwrap_or(false)
                });
                if voltage_form {
                    if rest.len() < 6 {
                        return Err(ctx.parse_err(format!("expected `{voltage}`")));
                    }
                    let mut ron = None;
                    let mut roff = None;
                    let mut vt = None;
                    let mut vh = 0.0;
                    let mut invert = false;
                    let mut signed = false;
                    for token in &rest[4..] {
                        let (key, value) = token
                            .split_once('=')
                            .ok_or_else(|| ctx.parse_err(format!("expected `{voltage}`")))?;
                        match key.to_ascii_lowercase().as_str() {
                            "ron" => ron = Some(ctx.value(value, "ron")?),
                            "roff" => roff = Some(ctx.value(value, "roff")?),
                            "vt" => vt = Some(ctx.value(value, "vt")?),
                            "vh" => vh = ctx.value(value, "vh")?,
                            "signed" => {
                                let parsed = ctx.value(value, "signed")?;
                                if parsed != 0.0 && parsed != 1.0 {
                                    return Err(ctx.parse_err("signed must be 0 or 1"));
                                }
                                signed = parsed != 0.0;
                            }
                            "invert" => {
                                let parsed = ctx.value(value, "invert")?;
                                if parsed != 0.0 && parsed != 1.0 {
                                    return Err(ctx.parse_err("invert must be 0 or 1"));
                                }
                                invert = parsed != 0.0;
                            }
                            other => {
                                return Err(
                                    ctx.parse_err(format!("unknown switch parameter `{other}`"))
                                )
                            }
                        }
                    }
                    let (Some(ron), Some(roff), Some(vt)) = (ron, roff, vt) else {
                        return Err(ctx.parse_err(format!("expected `{voltage}`")));
                    };
                    if ron <= 0.0 || roff <= 0.0 {
                        return Err(ctx.parse_err("ron and roff must be positive"));
                    }
                    if vt <= 0.0 {
                        return Err(ctx.parse_err("vt must be positive"));
                    }
                    if vh < 0.0 || vh > vt {
                        return Err(ctx.parse_err("vh must be in [0, vt]"));
                    }
                    let a = circuit.intern(rest[0]);
                    let b = circuit.intern(rest[1]);
                    let pos = circuit.intern(rest[2]);
                    let neg = circuit.intern(rest[3]);
                    circuit.switches.push(Switch {
                        name: head.to_string(),
                        a,
                        b,
                        ctrl: String::new(),
                        ron,
                        roff,
                        voltage: Some(VoltageSwitchControl {
                            pos,
                            neg,
                            vt,
                            vh,
                            invert,
                            signed,
                            strict: false,
                            initially_closed: false,
                            dropout: None,
                            control: None,
                            control_branch: usize::MAX,
                        }),
                    });
                } else {
                    if rest.len() != 5 {
                        return Err(ctx.parse_err(format!("expected `{digital}`")));
                    }
                    let mut ron = None;
                    let mut roff = None;
                    for token in &rest[3..] {
                        let (key, value) = token
                            .split_once('=')
                            .ok_or_else(|| ctx.parse_err(format!("expected `{digital}`")))?;
                        match key.to_ascii_lowercase().as_str() {
                            "ron" => ron = Some(ctx.value(value, "ron")?),
                            "roff" => roff = Some(ctx.value(value, "roff")?),
                            other => {
                                return Err(
                                    ctx.parse_err(format!("unknown switch parameter `{other}`"))
                                )
                            }
                        }
                    }
                    let (Some(ron), Some(roff)) = (ron, roff) else {
                        return Err(ctx.parse_err(format!("expected `{digital}`")));
                    };
                    if ron <= 0.0 || roff <= 0.0 {
                        return Err(ctx.parse_err("ron and roff must be positive"));
                    }
                    let a = circuit.intern(rest[0]);
                    let b = circuit.intern(rest[1]);
                    circuit.switches.push(Switch {
                        name: head.to_string(),
                        a,
                        b,
                        ctrl: rest[2].to_string(),
                        ron,
                        roff,
                        voltage: None,
                    });
                }
            }
            _ => unreachable!("element letter filtered above"),
        }
    }

    bind_mutual_inductors(&mut circuit, pending_mutuals)?;
    // An unused card does not affect this circuit. Report only omitted
    // parameters on models referenced by a device in this netlist.
    let used_models: std::collections::BTreeSet<String> = pending
        .iter()
        .map(|device| device.model_name.to_ascii_lowercase())
        .collect();
    circuit
        .ignored_model_parameters
        .retain(|item| used_models.contains(&item.model.to_ascii_lowercase()));
    bind_models(&mut circuit, &models, pending)?;
    bind_controls(&mut circuit, &controls)?;
    Ok(circuit)
}

/// Refuse the nonlinear dependent-source forms by name, so they read as
/// "outside the subset" rather than as a malformed linear source.
fn refuse_behavioural_source(ctx: &LineCtx<'_>, rest: &[&str]) -> Result<(), AnalogError> {
    let behavioural = rest.iter().any(|token| {
        let upper = token.to_ascii_uppercase();
        upper.starts_with("POLY")
            || upper.starts_with("VALUE")
            || upper.starts_with("TABLE")
            || upper.starts_with("LAPLACE")
            || upper.contains('{')
    });
    if behavioural {
        Err(ctx.unsupported())
    } else {
        Ok(())
    }
}

/// Resolve each `F`/`H` to the branch current of the element it names.
///
/// Done last because the branch numbering is final only once every `V`, `L`,
/// `E` and `H` exists, including the ones an op-amp lowers into.
fn bind_controls(
    circuit: &mut Circuit,
    controls: &[(char, usize, String)],
) -> Result<(), AnalogError> {
    let resolve = |circuit: &Circuit, letter: char, index: usize, name: &str| {
        circuit.branch_index(name).ok_or_else(|| {
            let message = format!(
                "`{name}` carries no branch current; an F or H element must name a \
                 V, L, E or H element"
            );
            // A lowered regulator's own F comes after every written one and
            // names an E it just made, so only a written line can fail here;
            // the fallback keeps a would-be bug an error rather than a panic.
            match controls.iter().filter(|(l, _, _)| *l == letter).nth(index) {
                Some((_, line, text)) => AnalogError::Parse {
                    line: *line,
                    text: text.clone(),
                    message,
                },
                None => AnalogError::Config(message),
            }
        })
    };
    for index in 0..circuit.cccs.len() {
        let branch = resolve(circuit, 'F', index, &circuit.cccs[index].control)?;
        circuit.cccs[index].control_branch = branch;
    }
    for index in 0..circuit.ccvs.len() {
        let branch = resolve(circuit, 'H', index, &circuit.ccvs[index].control)?;
        circuit.ccvs[index].control_branch = branch;
    }
    for index in 0..circuit.switches.len() {
        let Some(control) = circuit.switches[index]
            .voltage
            .as_ref()
            .and_then(|control| control.control.clone())
        else {
            continue;
        };
        let branch = circuit.branch_index(&control).ok_or_else(|| {
            AnalogError::Config(format!(
                "`{}`: `{control}` carries no branch current; a W element must name a \
                 V, L, E or H element",
                circuit.switches[index].name
            ))
        })?;
        if let Some(sense) = circuit.switches[index].voltage.as_mut() {
            sense.control_branch = branch;
        }
    }
    for index in 0..circuit.power_sinks.len() {
        let name = circuit.power_sinks[index].control.clone();
        let branch = circuit.branch_index(&name).ok_or_else(|| {
            AnalogError::Config(format!("power sink control `{name}` carries no branch"))
        })?;
        circuit.power_sinks[index].control_branch = branch;
    }
    Ok(())
}

/// Resolve K elements after every inductor is known, allowing forward references.
fn bind_mutual_inductors(
    circuit: &mut Circuit,
    pending: Vec<PendingMutualInductor>,
) -> Result<(), AnalogError> {
    for coupling in pending {
        let ctx = LineCtx {
            number: coupling.line,
            text: &coupling.text,
        };
        let find_inductor = |name: &str| {
            circuit
                .inductors
                .iter()
                .position(|inductor| inductor.name.eq_ignore_ascii_case(name))
        };
        let first = find_inductor(&coupling.first).ok_or_else(|| {
            ctx.parse_err(format!(
                "`{}` is not an inductor in this netlist",
                coupling.first
            ))
        })?;
        let second = find_inductor(&coupling.second).ok_or_else(|| {
            ctx.parse_err(format!(
                "`{}` is not an inductor in this netlist",
                coupling.second
            ))
        })?;
        if first == second {
            return Err(ctx.parse_err("a K element must couple two different inductors"));
        }
        if circuit.mutual_inductors.iter().any(|existing| {
            (existing.first == first && existing.second == second)
                || (existing.first == second && existing.second == first)
        }) {
            return Err(ctx.parse_err("the same inductor pair cannot be coupled twice"));
        }
        let first_l = circuit.inductors[first].henries;
        let second_l = circuit.inductors[second].henries;
        let mutual_henries = coupling.coupling * (first_l.sqrt() * second_l.sqrt());
        if !mutual_henries.is_finite() {
            return Err(ctx.parse_err("inductor values produce non-finite mutual inductance"));
        }
        circuit.mutual_inductors.push(MutualInductor {
            name: coupling.name,
            first,
            second,
            mutual_henries,
        });
    }
    Ok(())
}

/// Attach each device's model card, once every `.model` line has been read.
fn bind_models(
    circuit: &mut Circuit,
    models: &BTreeMap<String, ModelCard>,
    pending: Vec<PendingDevice>,
) -> Result<(), AnalogError> {
    for device in pending {
        let ctx = LineCtx {
            number: device.line,
            text: &device.text,
        };
        let key = device.model_name.to_ascii_lowercase();
        let declared = models.get(&key).copied();
        let resolved = declared.or_else(|| builtin_model(&device.model_name));
        if device.letter == 'X' || (declared.is_none() && resolved.is_some()) {
            circuit
                .library_models
                .push((device.line, device.model_name.clone()));
        }
        if device.letter == 'X' {
            // Only an op-amp, comparator or regulator card makes an `X` line
            // ours; any other `X` is a call into a subcircuit library.
            match resolved {
                Some(ModelCard::OpAmp(model)) => {
                    lower_opamp(circuit, &ctx, &device, model)?;
                }
                Some(ModelCard::Comparator(model)) => {
                    lower_comparator(circuit, &ctx, &device, model)?;
                }
                Some(ModelCard::Regulator(model)) => {
                    lower_regulator(circuit, &ctx, &device, model)?;
                }
                _ => return Err(ctx.unsupported()),
            }
            continue;
        }
        let card = resolved.ok_or_else(|| {
            ctx.parse_err(format!(
                "no `.model {}` line, and `{}` is not one of the built-in models \
                     `D`, `NPN`, `PNP`, `NMOS`, `PMOS`, `NJF`, `PJF`, `1N4733A`, `SMAJ5.0A`",
                device.model_name, device.model_name
            ))
        })?;
        let wrong_kind = |wanted: &str| {
            ctx.parse_err(format!(
                "`{}` is a {} element but `{}` is a {} model",
                device.name,
                wanted,
                device.model_name,
                card.kind()
            ))
        };
        match device.letter {
            'D' => {
                let ModelCard::Diode(model) = card else {
                    return Err(wrong_kind("D"));
                };
                if model.is <= 0.0
                    || model.n <= 0.0
                    || !model.ik.is_finite()
                    || model.ik < 0.0
                    || !model.ikr.is_finite()
                    || model.ikr < 0.0
                    || !model.isr.is_finite()
                    || model.isr < 0.0
                    || !model.nr.is_finite()
                    || model.nr <= 0.0
                    || model.rs < 0.0
                    || !model.tt.is_finite()
                    || model.tt < 0.0
                    || !model.vp.is_finite()
                    || model.vp < 0.0
                    || !model.cjo.is_finite()
                    || model.cjo < 0.0
                    || !model.vj.is_finite()
                    || model.vj <= 0.0
                    || !model.m.is_finite()
                    || model.m < 0.0
                    || !model.fc.is_finite()
                    || model.fc < 0.0
                    || model.fc >= 1.0
                {
                    return Err(ctx.parse_err(
                        "a diode model needs IS > 0, N > 0, IK/IKR >= 0, ISR >= 0, NR > 0, RS >= 0, TT >= 0, VP >= 0, CJO >= 0, VJ > 0, M >= 0 and 0 <= FC < 1"
                            .to_string(),
                    ));
                }
                let breakdown = match model.bv {
                    None => None,
                    Some(bv) => {
                        let nbv = model.nbv.unwrap_or(model.n);
                        if bv <= 0.0 || model.ibv <= 0.0 || nbv <= 0.0 {
                            return Err(ctx.parse_err(
                                "a diode model with BV needs BV > 0, IBV > 0 and NBV > 0"
                                    .to_string(),
                            ));
                        }
                        Some(super::device::breakdown_voltage(
                            bv, model.ibv, model.is, nbv,
                        ))
                    }
                };
                // A series resistance needs somewhere to drop its voltage, so
                // it gets the internal node SPICE also creates. It is a real
                // node: it costs an unknown and `v(d1#internal)` probes it.
                let junction_anode = if model.rs > 0.0 {
                    circuit.intern(&format!("{}#internal", device.name))
                } else {
                    device.nodes[0]
                };
                circuit.diodes.push(Diode {
                    name: device.name,
                    anode: device.nodes[0],
                    cathode: device.nodes[1],
                    junction_anode,
                    model_name: device.model_name,
                    model,
                    breakdown,
                });
            }
            'Q' => {
                let ModelCard::Bjt(model) = card else {
                    return Err(wrong_kind("Q"));
                };
                if model.is <= 0.0 || model.bf <= 0.0 || model.br <= 0.0 {
                    return Err(
                        ctx.parse_err("a BJT model needs IS > 0, BF > 0 and BR > 0".to_string())
                    );
                }
                if model.nf <= 0.0 || model.nr <= 0.0 {
                    return Err(ctx.parse_err("a BJT model needs NF > 0 and NR > 0".to_string()));
                }
                if (model.vaf.is_nan() || model.vaf < 0.0)
                    || (model.var.is_nan() || model.var < 0.0)
                {
                    return Err(ctx.parse_err(
                        "a BJT model needs VAF >= 0 and VAR >= 0 (zero disables Early effect)"
                            .to_string(),
                    ));
                }
                if (model.ikf.is_nan() || model.ikf <= 0.0)
                    || (model.ikr.is_nan() || model.ikr <= 0.0)
                {
                    return Err(ctx.parse_err(
                        "a BJT model needs IKF > 0 and IKR > 0 (infinity disables high-injection rolloff)"
                            .to_string(),
                    ));
                }
                if model.nkf.is_some_and(|nkf| !nkf.is_finite() || nkf < 0.0) {
                    return Err(ctx.parse_err(
                        "a BJT model needs NKF >= 0 when the high-current beta exponent is supplied"
                            .to_string(),
                    ));
                }
                if (model.ise.is_nan() || model.ise < 0.0)
                    || (model.isc.is_nan() || model.isc < 0.0)
                    || (model.ne.is_nan() || model.ne <= 0.0)
                    || (model.nc.is_nan() || model.nc <= 0.0)
                {
                    return Err(ctx.parse_err(
                        "a BJT model needs ISE >= 0, ISC >= 0, NE > 0 and NC > 0".to_string(),
                    ));
                }
                if !model.cje.is_finite()
                    || model.cje < 0.0
                    || !model.vje.is_finite()
                    || model.vje <= 0.0
                    || !model.mje.is_finite()
                    || model.mje < 0.0
                    || !model.cjc.is_finite()
                    || model.cjc < 0.0
                    || !model.vjc.is_finite()
                    || model.vjc <= 0.0
                    || !model.mjc.is_finite()
                    || model.mjc < 0.0
                    || !model.fc.is_finite()
                    || model.fc < 0.0
                    || model.fc >= 1.0
                    || !model.tf.is_finite()
                    || model.tf < 0.0
                    || !model.xtf.is_finite()
                    || model.xtf < 0.0
                    || (model.vtf.is_nan() || model.vtf < 0.0)
                    || !model.itf.is_finite()
                    || model.itf < 0.0
                    || !model.tr.is_finite()
                    || model.tr < 0.0
                {
                    return Err(ctx.parse_err(
                        "a BJT model needs CJE/CJC/TF/TR/XTF/ITF >= 0, VJE/VJC > 0, MJE/MJC >= 0, VTF >= 0 and 0 <= FC < 1"
                            .to_string(),
                    ));
                }
                if !model.rb.is_finite()
                    || model.rb < 0.0
                    || model
                        .rbm
                        .is_some_and(|rbm| !rbm.is_finite() || rbm < 0.0 || rbm > model.rb)
                    || (model.irb.is_nan() || model.irb <= 0.0)
                    || !model.rc.is_finite()
                    || model.rc < 0.0
                    || !model.re.is_finite()
                    || model.re < 0.0
                {
                    return Err(ctx.parse_err(
                        "a BJT model needs RB/RC/RE >= 0, 0 <= RBM <= RB and IRB > 0".to_string(),
                    ));
                }
                let junction_node = |circuit: &mut Circuit,
                                     terminal: NodeRef,
                                     resistance: f64,
                                     suffix: &str|
                 -> Result<NodeRef, AnalogError> {
                    if resistance == 0.0 {
                        return Ok(terminal);
                    }
                    let internal_name = format!("{}#{suffix}", device.name);
                    if circuit.node(&internal_name).is_some() {
                        return Err(ctx.parse_err(format!(
                            "internal BJT node `{internal_name}` is already used by the netlist"
                        )));
                    }
                    Ok(circuit.intern(&internal_name))
                };
                let junction_c = junction_node(circuit, device.nodes[0], model.rc, "collector")?;
                let junction_b = junction_node(circuit, device.nodes[1], model.rb, "base")?;
                let junction_e = junction_node(circuit, device.nodes[2], model.re, "emitter")?;
                circuit.bjts.push(Bjt {
                    name: device.name,
                    c: device.nodes[0],
                    b: device.nodes[1],
                    e: device.nodes[2],
                    junction_c,
                    junction_b,
                    junction_e,
                    model_name: device.model_name,
                    model,
                });
            }
            'M' => {
                let ModelCard::Mos(model) = card else {
                    return Err(wrong_kind("M"));
                };
                if model.kp <= 0.0 || model.is <= 0.0 || model.gamma < 0.0 {
                    return Err(ctx.parse_err(
                        "a MOSFET model needs KP > 0, IS > 0 and GAMMA >= 0".to_string(),
                    ));
                }
                if model.gamma > 0.0 && model.phi <= 0.0 {
                    return Err(
                        ctx.parse_err("a MOSFET model with GAMMA > 0 needs PHI > 0".to_string())
                    );
                }
                let w = device.width.unwrap_or(model.w);
                let l = device.length.unwrap_or(model.l);
                if w <= 0.0 || l <= 0.0 {
                    return Err(ctx.parse_err("a MOSFET model needs W > 0 and L > 0".to_string()));
                }
                if ![model.cgso, model.cgdo, model.cgbo]
                    .into_iter()
                    .all(|capacitance| capacitance.is_finite() && capacitance >= 0.0)
                {
                    return Err(ctx.parse_err(
                        "a MOSFET model needs CGSO/CGDO/CGBO >= 0 and finite".to_string(),
                    ));
                }
                if !model.cbd.is_finite()
                    || model.cbd < 0.0
                    || !model.cbs.is_finite()
                    || model.cbs < 0.0
                    || !model.cj.is_finite()
                    || model.cj < 0.0
                    || !model.cjsw.is_finite()
                    || model.cjsw < 0.0
                    || !model.pb.is_finite()
                    || model.pb <= 0.0
                    || !model.mj.is_finite()
                    || model.mj < 0.0
                    || !model.mjsw.is_finite()
                    || model.mjsw < 0.0
                    || !model.fc.is_finite()
                    || model.fc < 0.0
                    || model.fc >= 1.0
                {
                    return Err(ctx.parse_err(
                        "a MOSFET model needs CBD/CBS/CJ/CJSW >= 0, PB > 0, MJ/MJSW >= 0 and 0 <= FC < 1",
                    ));
                }
                let ad = device.ad.unwrap_or(0.0);
                let as_ = device.as_.unwrap_or(0.0);
                let pd = device.pd.unwrap_or(0.0);
                let ps = device.ps.unwrap_or(0.0);
                let junction_capacitances = [
                    if model.cbd_given {
                        model.cbd
                    } else {
                        model.cj * ad
                    },
                    model.cjsw * pd,
                    if model.cbs_given {
                        model.cbs
                    } else {
                        model.cj * as_
                    },
                    model.cjsw * ps,
                    (if model.cbd_given {
                        model.cbd
                    } else {
                        model.cj * ad
                    }) + model.cjsw * pd,
                    (if model.cbs_given {
                        model.cbs
                    } else {
                        model.cj * as_
                    }) + model.cjsw * ps,
                ];
                if junction_capacitances
                    .into_iter()
                    .any(|capacitance| !capacitance.is_finite())
                {
                    return Err(ctx.parse_err(
                        "a MOSFET's effective junction capacitances from CJ/CJSW and AD/AS/PD/PS must be finite",
                    ));
                }
                if !model.rd.is_finite()
                    || model.rd < 0.0
                    || !model.rs.is_finite()
                    || model.rs < 0.0
                    || !model.rsh.is_finite()
                    || model.rsh < 0.0
                {
                    return Err(ctx.parse_err("a MOSFET model needs RD/RS/RSH >= 0 and finite"));
                }
                if !(model.cgso * w).is_finite()
                    || !(model.cgdo * w).is_finite()
                    || !(model.cgbo * l).is_finite()
                {
                    return Err(ctx.parse_err(
                        "a MOSFET model's effective overlap capacitances must be finite"
                            .to_string(),
                    ));
                }
                if let Some(tox) = model.tox {
                    if !tox.is_finite() || tox <= 0.0 {
                        return Err(ctx.parse_err("a MOSFET model needs TOX > 0 and finite"));
                    }
                    let cox = 3.453_133e-11 * w * l / tox;
                    if !cox.is_finite() {
                        return Err(ctx.parse_err(
                            "a MOSFET model's effective oxide capacitance must be finite",
                        ));
                    }
                }
                if model.channel_charge_model == MosChannelChargeModel::WardDutton
                    && model.tox.is_none()
                {
                    return Err(ctx.parse_err(
                        "MOSFET `CHARGEMOD=WARD_DUTTON` needs `TOX` to define oxide charge",
                    ));
                }
                let junction_node = |circuit: &mut Circuit,
                                     terminal: NodeRef,
                                     resistance: f64,
                                     suffix: &str|
                 -> Result<NodeRef, AnalogError> {
                    if resistance == 0.0 {
                        return Ok(terminal);
                    }
                    let internal_name = format!("{}#{suffix}", device.name);
                    if circuit.node(&internal_name).is_some() {
                        return Err(ctx.parse_err(format!(
                            "internal MOSFET node `{internal_name}` is already used by the netlist"
                        )));
                    }
                    Ok(circuit.intern(&internal_name))
                };
                // SPICE accepts the model's direct resistance or its sheet
                // resistance times the instance square count. An explicitly
                // supplied direct value takes precedence for that terminal,
                // including zero, which disables its series resistor.
                let nrd = device.nrd.unwrap_or(1.0);
                let nrs = device.nrs.unwrap_or(1.0);
                let drain_resistance_ohms = if model.rd_given {
                    model.rd
                } else {
                    model.rsh * nrd
                };
                let source_resistance_ohms = if model.rs_given {
                    model.rs
                } else {
                    model.rsh * nrs
                };
                if !drain_resistance_ohms.is_finite()
                    || !source_resistance_ohms.is_finite()
                    || (drain_resistance_ohms > 0.0 && !(1.0 / drain_resistance_ohms).is_finite())
                    || (source_resistance_ohms > 0.0 && !(1.0 / source_resistance_ohms).is_finite())
                {
                    return Err(ctx.parse_err(
                        "a MOSFET's effective RD/RS from RSH and NRD/NRS must be finite",
                    ));
                }
                let junction_d =
                    junction_node(circuit, device.nodes[0], drain_resistance_ohms, "drain")?;
                let junction_s =
                    junction_node(circuit, device.nodes[2], source_resistance_ohms, "source")?;
                circuit.mosfets.push(Mosfet {
                    name: device.name,
                    d: device.nodes[0],
                    g: device.nodes[1],
                    s: device.nodes[2],
                    junction_d,
                    junction_s,
                    bulk: device.nodes[3],
                    model_name: device.model_name,
                    model,
                    beta: model.kp * w / l,
                    w,
                    l,
                    ad,
                    as_,
                    pd,
                    ps,
                    drain_resistance_ohms,
                    source_resistance_ohms,
                });
            }
            'J' => {
                let ModelCard::Jfet(model) = card else {
                    return Err(wrong_kind("J"));
                };
                if model.beta <= 0.0 || model.is <= 0.0 {
                    return Err(ctx.parse_err("a JFET model needs BETA > 0 and IS > 0"));
                }
                if !model.rd.is_finite()
                    || model.rd < 0.0
                    || !model.rs.is_finite()
                    || model.rs < 0.0
                {
                    return Err(ctx.parse_err("a JFET model needs RD/RS >= 0 and finite"));
                }
                if !model.b.is_finite() || model.b <= 0.0 {
                    return Err(ctx.parse_err("a JFET model needs B > 0 and finite"));
                }
                if !model.cgs.is_finite()
                    || model.cgs < 0.0
                    || !model.cgd.is_finite()
                    || model.cgd < 0.0
                    || !model.pb.is_finite()
                    || model.pb <= 0.0
                    || !model.fc.is_finite()
                    || model.fc < 0.0
                    || model.fc >= 1.0
                {
                    return Err(
                        ctx.parse_err("a JFET model needs CGS/CGD >= 0, PB > 0 and 0 <= FC < 1")
                    );
                }
                let junction_node = |circuit: &mut Circuit,
                                     terminal: NodeRef,
                                     resistance: f64,
                                     suffix: &str|
                 -> Result<NodeRef, AnalogError> {
                    if resistance == 0.0 {
                        return Ok(terminal);
                    }
                    let internal_name = format!("{}#{suffix}", device.name);
                    if circuit.node(&internal_name).is_some() {
                        return Err(ctx.parse_err(format!(
                            "internal JFET node `{internal_name}` is already used by the netlist"
                        )));
                    }
                    Ok(circuit.intern(&internal_name))
                };
                let junction_d = junction_node(circuit, device.nodes[0], model.rd, "drain")?;
                let junction_s = junction_node(circuit, device.nodes[2], model.rs, "source")?;
                circuit.jfets.push(Jfet {
                    name: device.name,
                    d: device.nodes[0],
                    g: device.nodes[1],
                    s: device.nodes[2],
                    junction_d,
                    junction_s,
                    model_name: device.model_name,
                    model,
                });
            }
            'S' => {
                let ModelCard::Switch(model) = card else {
                    return Err(wrong_kind("S"));
                };
                if !(model.ron.is_finite()
                    && model.ron > 0.0
                    && model.roff.is_finite()
                    && model.roff > 0.0)
                {
                    return Err(ctx.parse_err("a switch model needs RON > 0 and ROFF > 0"));
                }
                if !model.vt.is_finite() || !model.vh.is_finite() {
                    return Err(ctx.parse_err("a switch model needs finite VT and VH"));
                }
                if model.vh < 0.0 {
                    return Err(ctx.unsupported());
                }
                // ngspice's band `VT ± VH` on the signed voltage is this
                // engine's signed switch closing at `VT + VH` with a dropout
                // of `2·VH` below it.
                circuit.switches.push(Switch {
                    name: device.name,
                    a: device.nodes[0],
                    b: device.nodes[1],
                    ctrl: String::new(),
                    ron: model.ron,
                    roff: model.roff,
                    voltage: Some(VoltageSwitchControl {
                        pos: device.nodes[2],
                        neg: device.nodes[3],
                        vt: model.vt + model.vh,
                        vh: 2.0 * model.vh,
                        invert: false,
                        signed: true,
                        strict: true,
                        initially_closed: device.switch_on,
                        dropout: Some(model.vt - model.vh),
                        control: None,
                        control_branch: usize::MAX,
                    }),
                });
            }
            'W' => {
                let ModelCard::CurrentSwitch(model) = card else {
                    return Err(wrong_kind("W"));
                };
                if !(model.ron.is_finite()
                    && model.ron > 0.0
                    && model.roff.is_finite()
                    && model.roff > 0.0)
                {
                    return Err(ctx.parse_err("a switch model needs RON > 0 and ROFF > 0"));
                }
                if !model.vt.is_finite() || !model.vh.is_finite() {
                    return Err(ctx.parse_err("a current switch model needs finite IT and IH"));
                }
                if model.vh < 0.0 {
                    return Err(ctx.unsupported());
                }
                // The `SW` band rule on the signed branch current: close
                // above `IT + IH`, open below `IT − IH`.
                circuit.switches.push(Switch {
                    name: device.name,
                    a: device.nodes[0],
                    b: device.nodes[1],
                    ctrl: String::new(),
                    ron: model.ron,
                    roff: model.roff,
                    voltage: Some(VoltageSwitchControl {
                        pos: None,
                        neg: None,
                        vt: model.vt + model.vh,
                        vh: 2.0 * model.vh,
                        invert: false,
                        signed: true,
                        strict: true,
                        initially_closed: device.switch_on,
                        dropout: Some(model.vt - model.vh),
                        control: device.control,
                        control_branch: usize::MAX,
                    }),
                });
            }
            _ => unreachable!("device letter filtered above"),
        }
    }
    Ok(())
}

/// Parse the value part of a `V`/`I` line: `[dc] <value>`, `SIN(...)`,
/// `PULSE(...)`, `EXP(...)`, `PWL(...)`, `SFFM(...)` or `AM(...)`.
///
/// SPICE allows the argument list to be written with or without commas and
/// with the parenthesis detached from the keyword (`SIN (0 5 1k)`), so the
/// tokens are re-joined and split on the punctuation rather than trusted to
/// arrive one per argument.
fn parse_source(
    ctx: &LineCtx<'_>,
    tokens: &[&str],
    shape: &str,
    letter: char,
) -> Result<Waveform, AnalogError> {
    let joined = tokens.join(" ");
    let upper = joined.trim().to_ascii_uppercase();

    for keyword in ["SIN", "PULSE", "EXP", "PWL", "SFFM", "AM"] {
        let Some(rest) = upper.strip_prefix(keyword) else {
            continue;
        };
        let rest = rest.trim_start();
        if !rest.starts_with('(') {
            continue;
        }
        let body = joined.trim()[joined.trim().len() - rest.len()..].trim();
        let missing_paren = || ctx.parse_err(format!("`{keyword}(` is missing its closing `)`"));
        let normalized;
        let (body, options) = if keyword == "PWL" {
            // ngspice reads the `r=` and `td=` options both inside and after
            // the parentheses, with or without spaces around `=`.
            let (inner, after) = body[1..].split_once(')').ok_or_else(missing_paren)?;
            if inner.contains('(') || after.contains(['(', ')']) {
                return Err(ctx.parse_err("unexpected parenthesis in PWL source"));
            }
            if !after.trim().is_empty() && !after.contains('=') {
                return Err(ctx.parse_err("expected PWL options after the closing `)`"));
            }
            normalized = format!("{inner} {after}")
                .split('=')
                .map(str::trim)
                .collect::<Vec<_>>()
                .join("=");
            let split = normalized.find('=').map_or(normalized.len(), |equals| {
                normalized[..equals]
                    .rfind([',', ' ', '\t'])
                    .map_or(0, |space| space + 1)
            });
            normalized.split_at(split)
        } else {
            let inner = body
                .strip_prefix('(')
                .and_then(|inner| inner.strip_suffix(')'))
                .ok_or_else(missing_paren)?;
            (inner, "")
        };
        let args: Vec<f64> = body
            .split([',', ' ', '\t'])
            .filter(|token| !token.is_empty())
            .map(|token| ctx.value(token, "source parameter"))
            .collect::<Result<_, _>>()?;
        if args.iter().any(|value| !value.is_finite()) {
            return Err(ctx.parse_err(format!("{keyword} parameters must be finite")));
        }
        let arg = |index: usize, fallback: f64| args.get(index).copied().unwrap_or(fallback);

        if keyword == "PWL" {
            if args.is_empty() || args.len() % 2 != 0 {
                return Err(ctx.parse_err("expected `PWL(t1 v1 [t2 v2 ...])`"));
            }
            let points: Vec<(f64, f64)> = args.chunks(2).map(|pair| (pair[0], pair[1])).collect();
            if points[0].0 < 0.0 {
                return Err(ctx.parse_err("PWL times must not be negative"));
            }
            if points.windows(2).any(|pair| pair[1].0 < pair[0].0) {
                return Err(ctx.parse_err(
                    "PWL times must not decrease from point to point; give a time twice to draw a step",
                ));
            }
            if options.is_empty() {
                return Ok(Waveform::Pwl(points));
            }
            if letter == 'I' {
                return Err(ctx.parse_err("PWL options `r=` and `td=` require a voltage source"));
            }
            let (delay, repeat_from) = parse_pwl_options(ctx, options, &points)?;
            if delay == 0.0 && repeat_from.is_none() {
                return Ok(Waveform::Pwl(points));
            }
            return Ok(Waveform::PwlWithOptions {
                points,
                delay,
                repeat_from,
            });
        }
        if keyword == "EXP" {
            // SPICE defaults `tau1`, `td2` and `tau2` to the `.tran` print
            // step. This engine takes its step from the manifest and ignores
            // `.tran`, so a default here would not be the one ngspice uses.
            if args.len() != 6 {
                return Err(ctx.parse_err(
                    "expected `EXP(v1 v2 td1 tau1 td2 tau2)` with all six values; the SPICE \
                     defaults depend on the `.tran` step, which this engine does not read",
                ));
            }
            let (rise_delay, rise_tau, fall_delay, fall_tau) = (args[2], args[3], args[4], args[5]);
            if rise_delay < 0.0 || fall_delay < rise_delay {
                return Err(ctx.parse_err("EXP needs 0 <= td1 <= td2"));
            }
            if rise_tau <= 0.0 || fall_tau <= 0.0 {
                return Err(ctx.parse_err("EXP time constants must be positive"));
            }
            return Ok(Waveform::Exp {
                v1: args[0],
                v2: args[1],
                rise_delay,
                rise_tau,
                fall_delay,
                fall_tau,
            });
        }

        if keyword == "SFFM" {
            // SPICE defaults `fc` and `fm` from the `.tran` stop time, which
            // this engine does not read, so the first five values are
            // required. ngspice-43 to 45 read the third and fifth values the
            // other way round; this follows ngspice-46 and later.
            if !(5..=8).contains(&args.len()) {
                return Err(ctx.parse_err(
                    "expected `SFFM(vo va fc mdi fm [td [phasem [phasec]]])` (ngspice-46 \
                     order) with at least the first five values; the SPICE defaults depend \
                     on the `.tran` stop time",
                ));
            }
            let (carrier, index, signal) = (args[2], args[3], args[4]);
            if carrier <= 0.0 || signal <= 0.0 {
                return Err(ctx.parse_err("SFFM frequencies must be positive"));
            }
            // ngspice clamps `mdi` into `0..=fc/fm` with a warning; refuse it
            // instead of silently changing the deck.
            if index < 0.0 || index > carrier / signal {
                return Err(ctx
                    .parse_err("SFFM needs 0 <= mdi <= fc/fm; ngspice clamps it into that range"));
            }
            return Ok(Waveform::Sffm {
                offset: args[0],
                amplitude: args[1],
                carrier,
                index,
                signal,
                delay: arg(5, 0.0),
                signal_phase: arg(6, 0.0),
                carrier_phase: arg(7, 0.0),
            });
        }
        if keyword == "AM" {
            // ngspice-43 changed the `AM` argument list and formula outright;
            // this follows ngspice-43 and later. As for SFFM, the SPICE
            // defaults for `fm` and `fc` depend on the `.tran` stop time.
            if !(5..=8).contains(&args.len()) {
                return Err(ctx.parse_err(
                    "expected `AM(vo vmo vma fm fc [td [phasem [phasec]]])` (ngspice-43 \
                     order) with at least the first five values; the SPICE defaults depend \
                     on the `.tran` stop time",
                ));
            }
            let (signal, carrier) = (args[3], args[4]);
            if carrier <= 0.0 || signal <= 0.0 {
                return Err(ctx.parse_err("AM frequencies must be positive"));
            }
            return Ok(Waveform::Am {
                offset: args[0],
                amplitude: args[1],
                modulation: args[2],
                signal,
                carrier,
                delay: arg(5, 0.0),
                signal_phase: arg(6, 0.0),
                carrier_phase: arg(7, 0.0),
            });
        }
        if keyword == "SIN" {
            if args.len() < 3 || args.len() > 5 {
                return Err(ctx.parse_err("expected `SIN(vo va freq [td [theta]])`"));
            }
            return Ok(Waveform::Sin {
                offset: args[0],
                amplitude: args[1],
                frequency: args[2],
                delay: arg(3, 0.0),
                theta: arg(4, 0.0),
            });
        }
        if args.len() < 2 || args.len() > 7 {
            return Err(ctx.parse_err("expected `PULSE(v1 v2 [td [tr [tf [pw [per]]]]])`"));
        }
        let period = arg(6, 0.0);
        let rise = arg(3, 0.0);
        let fall = arg(4, 0.0);
        let width = arg(5, period);
        if rise < 0.0 || fall < 0.0 || width < 0.0 || period < 0.0 {
            return Err(ctx.parse_err("PULSE times must not be negative"));
        }
        if period > 0.0 && rise + width + fall > period {
            return Err(ctx.parse_err(
                "PULSE tr + pw + tf is longer than per, so the pulse never returns to v1"
                    .to_string(),
            ));
        }
        return Ok(Waveform::Pulse {
            v1: args[0],
            v2: args[1],
            delay: arg(2, 0.0),
            rise,
            fall,
            width,
            period,
        });
    }

    let raw = match tokens.len() {
        1 => tokens[0],
        2 if tokens[0].eq_ignore_ascii_case("dc") => tokens[1],
        _ => {
            return Err(ctx.parse_err(format!(
                "expected `{shape}`, where `<source>` is `[dc] <value>`, \
                 `SIN(vo va freq [td [theta]])`, `PULSE(v1 v2 [td [tr [tf [pw [per]]]]])`, \
                 `EXP(v1 v2 td1 tau1 td2 tau2)`, `PWL(t1 v1 [t2 v2 ...]) [r=t] [td=t]`, \
                 `SFFM(vo va fm mdi fc)` or `AM(vo vmo vma fm fc)`"
            )))
        }
    };
    let value = ctx.value(raw, "source value")?;
    if !value.is_finite() {
        return Err(ctx.parse_err("source value must be finite"));
    }
    Ok(Waveform::Dc(value))
}

/// Parse the `r=` and `td=` options that follow a PWL table, with the
/// checks ngspice's `vsrcpar.c` makes: `r` must name a point before the last
/// one, and `r` below -0.5 (ngspice's `r=-1`) turns repeating off.
fn parse_pwl_options(
    ctx: &LineCtx<'_>,
    options: &str,
    points: &[(f64, f64)],
) -> Result<(f64, Option<usize>), AnalogError> {
    let (mut delay, mut repeat) = (None, None);
    for option in options.split([',', ' ', '\t']).filter(|s| !s.is_empty()) {
        let (key, raw) = option.split_once('=').unwrap_or((option, ""));
        let slot = match key.to_ascii_lowercase().as_str() {
            "r" => &mut repeat,
            "td" => &mut delay,
            _ => {
                return Err(ctx.parse_err(format!(
                    "PWL option `{option}` is not `r=<time>` or `td=<delay>`; the \
                     options follow the points"
                )))
            }
        };
        if slot.is_some() {
            return Err(ctx.parse_err(format!("PWL option `{key}=` is given twice")));
        }
        if raw.contains('=') {
            return Err(ctx.parse_err(format!("malformed PWL option `{option}`")));
        }
        let value = ctx.value(raw, "PWL option")?;
        if !value.is_finite() {
            return Err(ctx.parse_err("PWL parameters must be finite"));
        }
        *slot = Some(value);
    }
    let delay = delay.unwrap_or(0.0);
    let repeat_from = match repeat {
        None => None,
        Some(r) if r < -0.5 => None,
        Some(r) => {
            let last = points[points.len() - 1].0;
            if r >= last {
                return Err(ctx.parse_err("PWL r= must be before the last point"));
            }
            let index = points
                .iter()
                .position(|&(time, _)| time == r)
                .ok_or_else(|| ctx.parse_err("PWL r= must be the time of one of the points"))?;
            Some(index)
        }
    };
    Ok((delay, repeat_from))
}

/// Parse `.model <name> <type>(<param>=<value> ...)`.
///
/// Unknown diode, BJT, JFET, and MOS model parameters are recorded as omissions.
/// Analog adapters reject runs using them. The low-level parser keeps the
/// record available to its caller.
fn parse_model(
    models: &mut BTreeMap<String, ModelCard>,
    omissions: &mut Vec<IgnoredModelParameter>,
    ctx: &LineCtx<'_>,
    tokens: &[&str],
) -> Result<(), AnalogError> {
    if tokens.len() < 2 {
        return Err(ctx.parse_err("expected `.model <name> <type>(<param>=<value> ...)`"));
    }
    let name = tokens[0];
    let key = name.to_ascii_lowercase();
    if models.contains_key(&key) {
        return Err(ctx.parse_err(format!("`.model {name}` is declared twice")));
    }

    // `NPN(BF=100)`, `NPN (BF=100)` and `NPN BF=100` all mean the same thing.
    let rest = tokens[1..].join(" ");
    let (kind, body) = match rest.find('(') {
        Some(at) => (
            rest[..at].trim().to_string(),
            rest[at + 1..]
                .trim_end()
                .strip_suffix(')')
                .ok_or_else(|| ctx.parse_err("`.model` is missing its closing `)`"))?
                .to_string(),
        ),
        None => {
            let mut parts = rest.splitn(2, char::is_whitespace);
            (
                parts.next().unwrap_or("").trim().to_string(),
                parts.next().unwrap_or("").to_string(),
            )
        }
    };

    let mut card = match kind.to_ascii_uppercase().as_str() {
        "D" => ModelCard::Diode(DiodeModel::default()),
        "NPN" => ModelCard::Bjt(BjtModel::defaults(Polarity::N)),
        "PNP" => ModelCard::Bjt(BjtModel::defaults(Polarity::P)),
        "NMOS" => ModelCard::Mos(MosModel::defaults(Polarity::N)),
        "PMOS" => ModelCard::Mos(MosModel::defaults(Polarity::P)),
        "NJF" => ModelCard::Jfet(JfetModel::defaults(Polarity::N)),
        "PJF" => ModelCard::Jfet(JfetModel::defaults(Polarity::P)),
        "OPAMP" => ModelCard::OpAmp(OpAmpModel::default()),
        "COMP" => ModelCard::Comparator(ComparatorModel::default()),
        "LDO" => ModelCard::Regulator(RegulatorModel::defaults(RegulatorKind::Linear)),
        "LDOADJ" => ModelCard::Regulator(RegulatorModel::defaults(RegulatorKind::LinearAdjustable)),
        "BUCK" => ModelCard::Regulator(RegulatorModel::defaults(RegulatorKind::Buck)),
        "SW" => ModelCard::Switch(SwitchModel::default()),
        "CSW" => ModelCard::CurrentSwitch(SwitchModel::default()),
        other => {
            return Err(ctx.parse_err(format!(
                "`.model` type `{other}` is not one of `D`, `NPN`, `PNP`, `NMOS`, `PMOS`, `NJF`, `PJF`, \
                 `SW`, `CSW`, `OPAMP`, `COMP`, `LDO`, `LDOADJ`, `BUCK`"
            )))
        }
    };

    for item in body.split([',', ' ', '\t']).filter(|part| !part.is_empty()) {
        let (param, raw) = item
            .split_once('=')
            .ok_or_else(|| ctx.parse_err(format!("`{item}` is not a `<param>=<value>` pair")))?;
        // The one parameter that is a word, not a number.
        if let ModelCard::Comparator(model) = &mut card {
            if param.eq_ignore_ascii_case("OUTPUT") {
                model.output = match raw.to_ascii_uppercase().as_str() {
                    "OC" | "OD" => ComparatorOutput::OpenCollector,
                    "PP" => ComparatorOutput::PushPull,
                    other => {
                        return Err(ctx.parse_err(format!(
                            "comparator `OUTPUT={other}` is not `OC` (open collector), \
                             `OD` (open drain) or `PP` (push-pull)"
                        )))
                    }
                };
                continue;
            }
        }
        if let ModelCard::Mos(model) = &mut card {
            if param.eq_ignore_ascii_case("CHARGEMOD") {
                model.channel_charge_model = match raw.to_ascii_uppercase().as_str() {
                    "MEYER" => MosChannelChargeModel::Meyer,
                    "WARD_DUTTON" | "WARD-DUTTON" => MosChannelChargeModel::WardDutton,
                    other => {
                        return Err(ctx.parse_err(format!(
                            "MOSFET `CHARGEMOD={other}` is not `MEYER` or `WARD_DUTTON`"
                        )))
                    }
                };
                continue;
            }
        }
        let value = ctx.value(raw, param)?;
        let param = param.to_ascii_uppercase();
        match (&mut card, param.as_str()) {
            (ModelCard::Switch(model), "VT") => model.vt = value,
            (ModelCard::Switch(model), "VH") => model.vh = value,
            (ModelCard::Switch(model), "RON") => model.ron = value,
            (ModelCard::Switch(model), "ROFF") => model.roff = value,
            // ngspice rejects an unknown `SW` parameter, and a misspelt
            // threshold silently left at 0 V would close the switch at 0 V.
            (ModelCard::Switch(_), other) => {
                return Err(ctx.parse_err(format!(
                    "switch model parameter `{other}` is not one of `VT`, `VH`, `RON`, `ROFF`"
                )))
            }
            (ModelCard::CurrentSwitch(model), "IT") => model.vt = value,
            (ModelCard::CurrentSwitch(model), "IH") => model.vh = value,
            (ModelCard::CurrentSwitch(model), "RON") => model.ron = value,
            (ModelCard::CurrentSwitch(model), "ROFF") => model.roff = value,
            (ModelCard::CurrentSwitch(_), other) => {
                return Err(ctx.parse_err(format!(
                    "current switch model parameter `{other}` is not one of `IT`, `IH`, `RON`, `ROFF`"
                )))
            }
            (ModelCard::Diode(model), "IS") => model.is = value,
            (ModelCard::Diode(model), "N") => model.n = value,
            (ModelCard::Diode(model), "IK" | "IKF") => model.ik = value,
            (ModelCard::Diode(model), "IKR") => model.ikr = value,
            (ModelCard::Diode(model), "ISR") => model.isr = value,
            (ModelCard::Diode(model), "NR") => model.nr = value,
            (ModelCard::Diode(model), "RS") => model.rs = value,
            (ModelCard::Diode(model), "TT") => model.tt = value,
            (ModelCard::Diode(model), "VP") => model.vp = value,
            (ModelCard::Diode(model), "BV") => model.bv = Some(value),
            (ModelCard::Diode(model), "IBV") => model.ibv = value,
            (ModelCard::Diode(model), "NBV") => model.nbv = Some(value),
            (ModelCard::Diode(model), "CJO") => model.cjo = value,
            (ModelCard::Diode(model), "VJ") => model.vj = value,
            (ModelCard::Diode(model), "M") => model.m = value,
            (ModelCard::Diode(model), "FC") => model.fc = value,
            (ModelCard::OpAmp(model), "AOL") => model.aol = value,
            (ModelCard::OpAmp(model), "GBW") => model.gbw = value,
            (ModelCard::OpAmp(model), "ROUT") => model.rout = value,
            (ModelCard::OpAmp(model), "VOS") => model.vos = value,
            (ModelCard::OpAmp(model), "IBIAS") => model.ibias = value,
            (ModelCard::OpAmp(model), "IOS") => model.ios = value,
            (ModelCard::OpAmp(model), "CINCM") => model.cin_cm = value,
            (ModelCard::OpAmp(model), "CIND") => model.cin_diff = value,
            (ModelCard::OpAmp(model), "RIN") => model.rin = value,
            (ModelCard::OpAmp(model), "RINCM") => model.rin_cm = value,
            (ModelCard::OpAmp(model), "IQ") => model.iq = value,
            (ModelCard::OpAmp(model), "CMRR") => model.cmrr = Some(value),
            (ModelCard::OpAmp(model), "IOLIM") => model.ilim = Some(value),
            (ModelCard::OpAmp(model), "SR") => model.sr = Some(value),
            (ModelCard::OpAmp(model), "DROP_HI") => model.drop_hi = value,
            (ModelCard::OpAmp(model), "DROP_LO") => model.drop_lo = value,
            (ModelCard::Comparator(model), "AOL") => model.aol = value,
            (ModelCard::Comparator(model), "GBW") => model.gbw = value,
            (ModelCard::Comparator(model), "ROUT") => model.rout = value,
            (ModelCard::Comparator(model), "VOS") => model.vos = value,
            (ModelCard::Comparator(model), "IBIAS") => model.ibias = value,
            (ModelCard::Comparator(model), "IOS") => model.ios = value,
            (ModelCard::Comparator(model), "CINCM") => model.cin_cm = value,
            (ModelCard::Comparator(model), "CIND") => model.cin_diff = value,
            (ModelCard::Comparator(model), "RIN") => model.rin = value,
            (ModelCard::Comparator(model), "RINCM") => model.rin_cm = value,
            (ModelCard::Comparator(model), "IQ") => model.iq = value,
            (ModelCard::Comparator(model), "CMRR") => model.cmrr = Some(value),
            (ModelCard::Comparator(model), "VHYS") => model.vhys = value,
            // This engine's own card types have no vendor parameters to
            // tolerate, so a misspelt one is an error rather than a silently
            // ideal op-amp.
            (ModelCard::OpAmp(_), other) => {
                return Err(ctx.parse_err(format!(
                    "`{other}` is not an OPAMP parameter; expected AOL, GBW, ROUT, VOS, \
                     IBIAS, IOS, CINCM, CIND, RIN, RINCM, IQ, CMRR, IOLIM, SR, DROP_HI, DROP_LO"
                )))
            }
            (ModelCard::Regulator(model), param) => {
                let kind = model.kind;
                let allowed: &[&str] = match kind {
                    RegulatorKind::Linear => &["VOUT", "VDO", "ILIM", "IQ", "ROUT", "LINE"],
                    RegulatorKind::LinearAdjustable => {
                        &["VREF", "VDO", "ILIM", "IADJ", "ROUT", "LINE"]
                    }
                    RegulatorKind::Buck => &[
                        "VOUT", "VREF", "VDO", "DMAX", "ILIM", "IQ", "ROUT", "EFF", "AOL",
                    ],
                };
                if !allowed.contains(&param) {
                    return Err(ctx.parse_err(format!(
                        "`{param}` is not a {} parameter; expected {}",
                        ModelCard::Regulator(*model).kind(),
                        allowed.join(", ")
                    )));
                }
                match param {
                    "VOUT" => model.vout = value,
                    "VREF" => model.vref = value,
                    "VDO" => model.vdo = value,
                    "DMAX" => model.dmax = value,
                    "ILIM" => model.ilim = value,
                    "IQ" | "IADJ" => model.iq = value,
                    "ROUT" => model.rout = value,
                    "LINE" => model.line = value,
                    "EFF" => model.eff = value,
                    "AOL" => model.aol = value,
                    _ => unreachable!("checked against `allowed`"),
                }
            }
            (ModelCard::Comparator(_), other) => {
                return Err(ctx.parse_err(format!(
                    "`{other}` is not a COMP parameter; expected AOL, GBW, ROUT, VOS, IBIAS, IOS, CINCM, CIND, RIN, RINCM, IQ, CMRR, VHYS, \
                     OUTPUT"
                )))
            }
            (ModelCard::Bjt(model), "IS") => model.is = value,
            (ModelCard::Bjt(model), "BF") => model.bf = value,
            (ModelCard::Bjt(model), "BR") => model.br = value,
            (ModelCard::Bjt(model), "NF") => model.nf = value,
            (ModelCard::Bjt(model), "NR") => model.nr = value,
            (ModelCard::Bjt(model), "VAF" | "VA") => model.vaf = value,
            (ModelCard::Bjt(model), "VAR" | "VB") => model.var = value,
            (ModelCard::Bjt(model), "IKF") => model.ikf = value,
            (ModelCard::Bjt(model), "IKR") => model.ikr = value,
            (ModelCard::Bjt(model), "NKF" | "NK") => model.nkf = Some(value),
            (ModelCard::Bjt(model), "ISE") => model.ise = value,
            (ModelCard::Bjt(model), "NE") => model.ne = value,
            (ModelCard::Bjt(model), "ISC") => model.isc = value,
            (ModelCard::Bjt(model), "NC") => model.nc = value,
            (ModelCard::Bjt(model), "CJE") => model.cje = value,
            (ModelCard::Bjt(model), "VJE" | "PE") => model.vje = value,
            (ModelCard::Bjt(model), "MJE" | "ME") => model.mje = value,
            (ModelCard::Bjt(model), "CJC") => model.cjc = value,
            (ModelCard::Bjt(model), "VJC" | "PC") => model.vjc = value,
            (ModelCard::Bjt(model), "MJC" | "MC") => model.mjc = value,
            (ModelCard::Bjt(model), "FC") => model.fc = value,
            (ModelCard::Bjt(model), "TF") => model.tf = value,
            (ModelCard::Bjt(model), "XTF") => model.xtf = value,
            (ModelCard::Bjt(model), "VTF") => model.vtf = value,
            (ModelCard::Bjt(model), "ITF") => model.itf = value,
            (ModelCard::Bjt(model), "TR") => model.tr = value,
            (ModelCard::Bjt(model), "RB") => model.rb = value,
            (ModelCard::Bjt(model), "RBM") => model.rbm = Some(value),
            (ModelCard::Bjt(model), "IRB") => model.irb = value,
            (ModelCard::Bjt(model), "RC") => model.rc = value,
            (ModelCard::Bjt(model), "RE") => model.re = value,
            (ModelCard::Mos(model), "VTO" | "VT0") => model.vto = value,
            (ModelCard::Mos(model), "KP") => model.kp = value,
            (ModelCard::Mos(model), "LAMBDA") => model.lambda = value,
            (ModelCard::Mos(model), "RD") => {
                model.rd = value;
                model.rd_given = true;
            }
            (ModelCard::Mos(model), "RS") => {
                model.rs = value;
                model.rs_given = true;
            }
            (ModelCard::Mos(model), "RSH") => model.rsh = value,
            (ModelCard::Mos(model), "GAMMA") => model.gamma = value,
            (ModelCard::Mos(model), "PHI") => model.phi = value,
            (ModelCard::Mos(model), "IS") => model.is = value,
            (ModelCard::Mos(model), "CBD") => {
                model.cbd = value;
                model.cbd_given = true;
            }
            (ModelCard::Mos(model), "CBS") => {
                model.cbs = value;
                model.cbs_given = true;
            }
            (ModelCard::Mos(model), "CJ") => model.cj = value,
            (ModelCard::Mos(model), "CJSW") => model.cjsw = value,
            (ModelCard::Mos(model), "PB") => model.pb = value,
            (ModelCard::Mos(model), "MJ") => model.mj = value,
            (ModelCard::Mos(model), "MJSW") => model.mjsw = value,
            (ModelCard::Mos(model), "FC") => model.fc = value,
            (ModelCard::Mos(model), "W") => model.w = value,
            (ModelCard::Mos(model), "L") => model.l = value,
            (ModelCard::Mos(model), "CGSO") => model.cgso = value,
            (ModelCard::Mos(model), "CGDO") => model.cgdo = value,
            (ModelCard::Mos(model), "CGBO") => model.cgbo = value,
            (ModelCard::Mos(model), "TOX") => model.tox = Some(value),
            // A level this engine cannot honour is the one parameter worth
            // refusing: silently solving a BSIM card with Shichman-Hodges
            // would be wrong by orders of magnitude, not by a capacitance.
            (ModelCard::Mos(_), "LEVEL") if value != 1.0 => {
                return Err(ctx.parse_err(format!(
                    "MOSFET `LEVEL={value}` is not modelled in-core; only level 1 \
                     (Shichman-Hodges) is. Use `adapter: external_process` with \
                     `tools/cosim/labwired_ngspice.py`"
                )))
            }
            (ModelCard::Jfet(model), "VTO" | "VT0") => model.vto = value,
            (ModelCard::Jfet(model), "BETA") => model.beta = value,
            (ModelCard::Jfet(model), "LAMBDA") => model.lambda = value,
            (ModelCard::Jfet(model), "B") => model.b = value,
            (ModelCard::Jfet(model), "RD") => model.rd = value,
            (ModelCard::Jfet(model), "RS") => model.rs = value,
            (ModelCard::Jfet(model), "IS") => model.is = value,
            (ModelCard::Jfet(model), "CGS") => model.cgs = value,
            (ModelCard::Jfet(model), "CGD") => model.cgd = value,
            (ModelCard::Jfet(model), "PB") => model.pb = value,
            (ModelCard::Jfet(model), "FC") => model.fc = value,
            (ModelCard::Jfet(_), "LEVEL") if value != 1.0 => {
                return Err(ctx.parse_err(format!(
                    "JFET `LEVEL={value}` is not modelled in-core; only level 1 is. Use \
                     `adapter: external_process` with `tools/cosim/labwired_ngspice.py`"
                )))
            }
            (ModelCard::Mos(_), "LEVEL") | (ModelCard::Jfet(_), "LEVEL") => {}
            (ModelCard::Diode(_) | ModelCard::Bjt(_) | ModelCard::Mos(_) | ModelCard::Jfet(_), _) => {
                omissions.push(IgnoredModelParameter {
                    line: ctx.number,
                    model: name.to_string(),
                    parameter: param.clone(),
                });
            }
        }
    }

    models.insert(key, card);
    Ok(())
}

// ---------------------------------------------------------------------------
// Op-amp and comparator lowering
// ---------------------------------------------------------------------------

/// Resistance of the op-amp's and comparator's internal gain nodes, ohms.
///
/// Any value gives the same transfer function (the transconductance and the
/// capacitor scale with it); 1 MΩ keeps a saturated stage's clamp current in
/// the tenths of an amp rather than the kiloamps a 1 Ω node would push through
/// its clamp diode, which is what keeps the clamp within millivolts of the rail.
pub const MACRO_GAIN_RESISTANCE: f64 = 1e6;

/// The internal clamp diode of the op-amp and comparator macros.
///
/// `N = 0.02` puts its thermal voltage at 0.52 mV: a knee 50× sharper than a
/// silicon junction, so a clamped output sits within ~15 mV of its rail at
/// half an amp of clamp current. It is an ordinary diode to the solver —
/// limited by `pnjlim`, stamped like any other — which is the point: the
/// saturation nonlinearity is one Newton already knows how to converge.
pub const MACRO_CLAMP_DIODE: DiodeModel = DiodeModel {
    is: 1e-12,
    n: 0.02,
    ik: 0.0,
    ikr: 0.0,
    isr: 0.0,
    nr: 2.0,
    rs: 0.0,
    tt: 0.0,
    vp: 0.0,
    bv: None,
    ibv: 1e-3,
    nbv: None,
    cjo: 0.0,
    vj: 1.0,
    m: 0.5,
    fc: 0.5,
};

/// Loop gain of the push-pull comparator's output node, V/V from the 1 V
/// decision node. Large enough that the output is always hard against a rail
/// except for the few nanoseconds the decision node spends crossing.
pub const COMPARATOR_PP_GAIN: f64 = 1e4;

/// Builds the primitives one `X` line lowers into, named `<X name>#<part>`.
struct Lowering<'c> {
    circuit: &'c mut Circuit,
    prefix: String,
}

impl Lowering<'_> {
    fn node(&mut self, part: &str) -> NodeRef {
        let name = format!("{}#{part}", self.prefix);
        self.circuit.intern(&name)
    }

    fn name(&self, part: &str) -> String {
        format!("{}#{part}", self.prefix)
    }

    fn resistor(&mut self, part: &str, a: NodeRef, b: NodeRef, ohms: f64) {
        let name = self.name(part);
        self.circuit.resistors.push(Resistor {
            name,
            a,
            b,
            ohms,
            ntc: None,
            temperature_coefficients: None,
        });
    }

    fn capacitor(&mut self, part: &str, a: NodeRef, b: NodeRef, farads: f64) {
        let name = self.name(part);
        self.circuit.capacitors.push(Capacitor {
            name,
            a,
            b,
            farads,
            ic: None,
        });
    }

    fn output_current_limit(
        &mut self,
        part: &str,
        drive: NodeRef,
        output: NodeRef,
        rout: f64,
        ilim: f64,
    ) {
        let name = self.name(part);
        self.circuit.output_current_limits.push(OutputCurrentLimit {
            name,
            drive,
            output,
            rout,
            ilim,
        });
    }

    fn vccs(&mut self, part: &str, p: NodeRef, n: NodeRef, cp: NodeRef, cn: NodeRef, gm: f64) {
        let name = self.name(part);
        self.circuit.vccs.push(Vccs {
            name,
            p,
            n,
            cp,
            cn,
            gm,
        });
    }

    fn current(&mut self, part: &str, p: NodeRef, n: NodeRef, amps: f64) {
        let name = self.name(part);
        self.circuit.current_sources.push(CurrentSource {
            name,
            p,
            n,
            dc: amps,
            wave: Waveform::Dc(amps),
        });
    }

    fn voltage(&mut self, part: &str, p: NodeRef, n: NodeRef, volts: f64) {
        let name = self.name(part);
        self.circuit.voltage_sources.push(VoltageSource {
            name,
            p,
            n,
            dc: volts,
            wave: Waveform::Dc(volts),
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn vcvs(&mut self, part: &str, p: NodeRef, n: NodeRef, cp: NodeRef, cn: NodeRef, gain: f64) {
        let name = self.name(part);
        self.circuit.vcvs.push(Vcvs {
            name,
            p,
            n,
            cp,
            cn,
            gain,
            limit: None,
        });
    }

    fn clamp(&mut self, part: &str, anode: NodeRef, cathode: NodeRef) {
        let name = self.name(part);
        self.circuit.diodes.push(Diode {
            name,
            anode,
            cathode,
            junction_anode: anode,
            model_name: "clamp".to_string(),
            model: MACRO_CLAMP_DIODE,
            breakdown: None,
        });
    }

    /// A rail offset by `drop` volts toward the inside of the supply, or the
    /// rail itself when `drop` is zero (no extra unknowns).
    fn offset_rail(&mut self, part: &str, rail: NodeRef, drop: f64, below: bool) -> NodeRef {
        if drop == 0.0 {
            return rail;
        }
        let node = self.node(part);
        let source = format!("v{part}");
        if below {
            // v(rail) − v(node) = drop
            self.voltage(&source, rail, node, drop);
        } else {
            // v(node) − v(rail) = drop
            self.voltage(&source, node, rail, drop);
        }
        node
    }
}

fn macro_pins(
    ctx: &LineCtx<'_>,
    device: &PendingDevice,
    kind: &str,
) -> Result<[NodeRef; 5], AnalogError> {
    <[NodeRef; 5]>::try_from(device.nodes.as_slice()).map_err(|_| {
        ctx.parse_err(format!(
            "`{}` is an {kind} with {} pins; expected `X<name> in+ in- v+ v- out {}`",
            device.name,
            device.nodes.len(),
            device.model_name
        ))
    })
}

fn check_macro(ctx: &LineCtx<'_>, aol: f64, gbw: f64, rout: f64) -> Result<(), AnalogError> {
    if !(aol > 1.0 && gbw > 0.0 && rout > 0.0) {
        return Err(ctx.parse_err("an OPAMP/COMP model needs AOL > 1, GBW > 0 and ROUT > 0"));
    }
    Ok(())
}

/// Split a macro's average input bias current and signed input offset current
/// into the currents drawn by its non-inverting and inverting pins.
fn input_bias_currents(ctx: &LineCtx<'_>, ibias: f64, ios: f64) -> Result<(f64, f64), AnalogError> {
    if !ibias.is_finite() {
        return Err(ctx.parse_err("IBIAS must be finite"));
    }
    if !ios.is_finite() {
        return Err(ctx.parse_err("IOS must be finite"));
    }
    let half_offset = 0.5 * ios;
    let input_plus = ibias + half_offset;
    let input_minus = ibias - half_offset;
    if !input_plus.is_finite() || !input_minus.is_finite() {
        return Err(ctx.parse_err("IBIAS and IOS produce a non-finite input current"));
    }
    Ok((input_plus, input_minus))
}

/// Check the fixed common-mode and differential capacitances on a macro input.
fn check_input_capacitances(
    ctx: &LineCtx<'_>,
    cin_cm: f64,
    cin_diff: f64,
) -> Result<(), AnalogError> {
    if !cin_cm.is_finite() || cin_cm < 0.0 {
        return Err(ctx.parse_err("CINCM must be finite and non-negative"));
    }
    if !cin_diff.is_finite() || cin_diff < 0.0 {
        return Err(ctx.parse_err("CIND must be finite and non-negative"));
    }
    Ok(())
}

/// Check the fixed differential resistance between macro inputs.
fn check_input_resistance(ctx: &LineCtx<'_>, rin: f64) -> Result<(), AnalogError> {
    if !rin.is_finite() || rin < 0.0 {
        return Err(ctx.parse_err("RIN must be finite and non-negative"));
    }
    Ok(())
}

/// Check the fixed common-mode input resistance on a macro.
fn check_common_mode_input_resistance(ctx: &LineCtx<'_>, rin_cm: f64) -> Result<(), AnalogError> {
    if !rin_cm.is_finite() || rin_cm < 0.0 {
        return Err(ctx.parse_err("RINCM must be finite and non-negative"));
    }
    Ok(())
}

/// Convert an optional macro CMRR in dB into common-mode-to-differential gain.
fn check_common_mode_rejection(
    ctx: &LineCtx<'_>,
    cmrr_db: Option<f64>,
) -> Result<f64, AnalogError> {
    let Some(cmrr_db) = cmrr_db else {
        return Ok(0.0);
    };
    if !cmrr_db.is_finite() || cmrr_db < 0.0 {
        return Err(ctx.parse_err("CMRR must be finite and non-negative"));
    }
    Ok(libm::pow(10.0, -cmrr_db / 20.0))
}

/// Quiescent supply current flows only from `v+` to `v−` in these macro cards.
fn check_quiescent_current(ctx: &LineCtx<'_>, iq: f64) -> Result<(), AnalogError> {
    if !iq.is_finite() || iq < 0.0 {
        return Err(ctx.parse_err("IQ must be finite and non-negative"));
    }
    Ok(())
}

/// Lower the macro's fixed input capacitances as ordinary MNA capacitors.
fn lower_input_capacitances(
    lower: &mut Lowering<'_>,
    inp: NodeRef,
    inn: NodeRef,
    vee: NodeRef,
    cin_cm: f64,
    cin_diff: f64,
) {
    if cin_cm > 0.0 {
        lower.capacitor("cinp", inp, vee, cin_cm);
        lower.capacitor("cinm", inn, vee, cin_cm);
    }
    if cin_diff > 0.0 {
        lower.capacitor("cind", inp, inn, cin_diff);
    }
}

/// Lower the macro's differential input resistance as an ordinary MNA resistor.
fn lower_input_resistance(lower: &mut Lowering<'_>, inp: NodeRef, inn: NodeRef, rin: f64) {
    if rin > 0.0 {
        lower.resistor("rin", inp, inn, rin);
    }
}

/// Lower two equal common-mode input resistors, one from each input to `v−`.
fn lower_common_mode_input_resistance(
    lower: &mut Lowering<'_>,
    inp: NodeRef,
    inn: NodeRef,
    vee: NodeRef,
    rin_cm: f64,
) {
    if rin_cm > 0.0 {
        lower.resistor("rincmp", inp, vee, rin_cm);
        lower.resistor("rincmm", inn, vee, rin_cm);
    }
}

/// Lower an op-amp into the MNA circuit.
fn lower_opamp(
    circuit: &mut Circuit,
    ctx: &LineCtx<'_>,
    device: &PendingDevice,
    model: OpAmpModel,
) -> Result<(), AnalogError> {
    let [inp, inn, vcc, vee, out] = macro_pins(ctx, device, "op-amp")?;
    check_macro(ctx, model.aol, model.gbw, model.rout)?;
    if model.drop_hi < 0.0 || model.drop_lo < 0.0 {
        return Err(ctx.parse_err("DROP_HI and DROP_LO must not be negative"));
    }
    check_input_capacitances(ctx, model.cin_cm, model.cin_diff)?;
    check_input_resistance(ctx, model.rin)?;
    check_common_mode_input_resistance(ctx, model.rin_cm)?;
    check_quiescent_current(ctx, model.iq)?;
    if let Some(ilim) = model.ilim {
        if !ilim.is_finite() || ilim <= 0.0 {
            return Err(ctx.parse_err("IOLIM must be finite and positive"));
        }
    }
    let cm_gain = check_common_mode_rejection(ctx, model.cmrr)?;
    let (ibias_plus, ibias_minus) = input_bias_currents(ctx, model.ibias, model.ios)?;
    let rg = MACRO_GAIN_RESISTANCE;
    let gm = model.aol / rg;
    let cg = model.aol / (2.0 * core::f64::consts::PI * model.gbw * rg);
    let slew_current_limit = if let Some(sr) = model.sr {
        if !sr.is_finite() || sr <= 0.0 {
            return Err(ctx.parse_err("SR must be finite and positive"));
        }
        let ilim = cg * sr;
        if !ilim.is_finite() || ilim <= 0.0 {
            return Err(ctx.parse_err("SR and macro parameters produce an invalid slew current"));
        }
        Some(ilim)
    } else {
        None
    };

    let mut lower = Lowering {
        circuit,
        prefix: device.name.clone(),
    };
    lower_input_capacitances(&mut lower, inp, inn, vee, model.cin_cm, model.cin_diff);
    lower_input_resistance(&mut lower, inp, inn, model.rin);
    lower_common_mode_input_resistance(&mut lower, inp, inn, vee, model.rin_cm);
    if model.iq > 0.0 {
        lower.current("iq", vcc, vee, model.iq);
    }
    let p = lower.node("p");
    if let Some(ilim) = slew_current_limit {
        let source = SlewLimitedVccs {
            name: lower.name("g"),
            p: None,
            n: p,
            input_plus: inp,
            input_minus: inn,
            vcc,
            vee,
            gm,
            cm_gain,
            vos: model.vos,
            ilim,
        };
        lower.circuit.slew_limited_vccs.push(source);
    } else {
        // gm·(v(in+) − v(in−)) flows from ground through the source into p.
        lower.vccs("g", None, p, inp, inn, gm);
        if cm_gain > 0.0 {
            // The input-referred error is the common-mode voltage relative to
            // the midpoint of the supply rails, attenuated by 10^(−CMRR/20).
            let gcm = 0.5 * gm * cm_gain;
            lower.vccs("gcmp", None, p, inp, vee, gcm);
            lower.vccs("gcmm", None, p, inn, vcc, gcm);
        }
        if model.vos != 0.0 {
            lower.current("ios", None, p, gm * model.vos);
        }
    }
    lower.resistor("rg", p, None, rg);
    lower.capacitor("cg", p, None, cg);
    if ibias_plus != 0.0 {
        lower.current("ibp", inp, vee, ibias_plus);
    }
    if ibias_minus != 0.0 {
        lower.current("ibn", inn, vee, ibias_minus);
    }
    let hi = lower.offset_rail("hi", vcc, model.drop_hi, true);
    let lo = lower.offset_rail("lo", vee, model.drop_lo, false);
    lower.clamp("dhi", p, hi);
    lower.clamp("dlo", lo, p);
    if let Some(ilim) = model.ilim {
        lower.output_current_limit("go", p, out, model.rout, ilim);
    } else {
        // Thevenin v(p) behind ROUT, as a Norton pair: no extra unknown.
        lower.vccs("go", None, out, p, None, 1.0 / model.rout);
        lower.resistor("ro", out, None, model.rout);
    }
    Ok(())
}

/// Lower a comparator `X` line; see [`ComparatorModel`] for the circuit.
fn lower_comparator(
    circuit: &mut Circuit,
    ctx: &LineCtx<'_>,
    device: &PendingDevice,
    model: ComparatorModel,
) -> Result<(), AnalogError> {
    let [inp, inn, vcc, vee, out] = macro_pins(ctx, device, "comparator")?;
    check_macro(ctx, model.aol, model.gbw, model.rout)?;
    if model.vhys < 0.0 {
        return Err(ctx.parse_err("VHYS must not be negative"));
    }
    check_input_capacitances(ctx, model.cin_cm, model.cin_diff)?;
    check_input_resistance(ctx, model.rin)?;
    check_common_mode_input_resistance(ctx, model.rin_cm)?;
    check_quiescent_current(ctx, model.iq)?;
    let cm_gain = check_common_mode_rejection(ctx, model.cmrr)?;
    let (ibias_plus, ibias_minus) = input_bias_currents(ctx, model.ibias, model.ios)?;
    let rq = MACRO_GAIN_RESISTANCE;
    let gm = model.aol / rq;
    let cq = model.aol / (2.0 * core::f64::consts::PI * model.gbw * rq);

    let mut lower = Lowering {
        circuit,
        prefix: device.name.clone(),
    };
    lower_input_capacitances(&mut lower, inp, inn, vee, model.cin_cm, model.cin_diff);
    lower_input_resistance(&mut lower, inp, inn, model.rin);
    lower_common_mode_input_resistance(&mut lower, inp, inn, vee, model.rin_cm);
    if model.iq > 0.0 {
        lower.current("iq", vcc, vee, model.iq);
    }
    // The decision node q, referenced to v−: high means "in− is above in+",
    // i.e. the output should be LOW.
    let q = lower.node("q");
    lower.vccs("g", vee, q, inn, inp, gm);
    if cm_gain > 0.0 {
        // The comparator's input polarity is opposite the op-amp's: common-
        // mode error is subtracted from (v(in−) − v(in+)). Reference it to
        // the midpoint of the two supply pins and apply the CMRR attenuation.
        let gcm = 0.5 * gm * cm_gain;
        lower.vccs("gcmp", q, vee, inp, vee, gcm);
        lower.vccs("gcmm", q, vee, inn, vcc, gcm);
    }
    lower.resistor("rq", q, vee, rq);
    lower.capacitor("cq", q, vee, cq);
    if model.vos != 0.0 {
        // −gm·VOS into q, i.e. +VOS on v(in+) − v(in−).
        lower.current("ios", q, vee, gm * model.vos);
    }
    if ibias_plus != 0.0 {
        lower.current("ibp", inp, vee, ibias_plus);
    }
    if ibias_minus != 0.0 {
        lower.current("ibn", inn, vee, ibias_minus);
    }
    if model.vhys != 0.0 {
        // gm·VHYS·(v(q) − v(v−) − ½) into q: positive feedback that holds
        // whichever state q is in until the input crosses by VHYS/2.
        let gh = gm * model.vhys;
        lower.vccs("gh", vee, q, q, vee, gh);
        lower.current("ih", q, vee, 0.5 * gh);
    }
    let q_hi = lower.offset_rail("qhi", vee, 1.0, false);
    lower.clamp("dqh", q, q_hi);
    lower.clamp("dql", vee, q);

    match model.output {
        ComparatorOutput::OpenCollector => {
            // An N-channel switch, gate q against v−: VTO = 0.5 V is the middle
            // of q's span, and KP = 2/ROUT makes the on-resistance at
            // v(q) − v(v−) = 1 V exactly ROUT.
            let name = lower.name("mo");
            let kp = 2.0 / model.rout;
            let mos = MosModel {
                polarity: Polarity::N,
                vto: 0.5,
                kp,
                lambda: 0.0,
                rd: 0.0,
                rd_given: false,
                rs: 0.0,
                rs_given: false,
                rsh: 0.0,
                gamma: 0.0,
                phi: 0.6,
                is: 1e-14,
                cbd: 0.0,
                cbd_given: false,
                cbs: 0.0,
                cbs_given: false,
                cj: 0.0,
                cjsw: 0.0,
                pb: 0.8,
                mj: 0.5,
                mjsw: 0.5,
                fc: 0.5,
                w: 1.0,
                l: 1.0,
                cgso: 0.0,
                cgdo: 0.0,
                cgbo: 0.0,
                tox: None,
                channel_charge_model: MosChannelChargeModel::Meyer,
            };
            lower.circuit.mosfets.push(Mosfet {
                name,
                d: out,
                g: q,
                s: vee,
                junction_d: out,
                junction_s: vee,
                bulk: vee,
                model_name: "comparator-output".to_string(),
                model: mos,
                beta: kp,
                w: 1.0,
                l: 1.0,
                ad: 0.0,
                as_: 0.0,
                pd: 0.0,
                ps: 0.0,
                drain_resistance_ohms: 0.0,
                source_resistance_ohms: 0.0,
            });
        }
        ComparatorOutput::PushPull => {
            let p = lower.node("p");
            let rp = MACRO_GAIN_RESISTANCE;
            let gp = COMPARATOR_PP_GAIN / rp;
            // −gp·(v(q) − v(v−) − ½) into p, referenced to ground.
            lower.vccs("gp", p, None, q, vee, gp);
            lower.current("ip", None, p, 0.5 * gp);
            lower.resistor("rp", p, None, rp);
            lower.clamp("dph", p, vcc);
            lower.clamp("dpl", vee, p);
            lower.vccs("go", None, out, p, None, 1.0 / model.rout);
            lower.resistor("ro", out, None, model.rout);
        }
    }
    Ok(())
}

/// The pin order of a regulator `X` line, for the error when it is wrong.
fn regulator_shape(model: &RegulatorModel) -> &'static str {
    match model.kind {
        RegulatorKind::Linear => "in out gnd",
        RegulatorKind::LinearAdjustable => "in out adj",
        RegulatorKind::Buck if model.is_adjustable_buck() => "in out gnd fb",
        RegulatorKind::Buck => "in out gnd",
    }
}

/// Lower a regulator `X` line; see [`RegulatorModel`] for the circuit.
fn lower_regulator(
    circuit: &mut Circuit,
    ctx: &LineCtx<'_>,
    device: &PendingDevice,
    model: RegulatorModel,
) -> Result<(), AnalogError> {
    if model.kind == RegulatorKind::Buck && (model.vout > 0.0) == model.is_adjustable_buck() {
        return Err(ctx.parse_err(
            "a BUCK model sets exactly one of VOUT (fixed, pins `in out gnd`) and VREF \
             (adjustable, pins `in out gnd fb`)",
        ));
    }
    let shape = regulator_shape(&model);
    let wanted = shape.split(' ').count();
    if device.nodes.len() != wanted {
        return Err(ctx.parse_err(format!(
            "`{}` is a regulator with {} pins; expected `X<name> {shape} {}`",
            device.name,
            device.nodes.len(),
            device.model_name
        )));
    }
    let (input, out, reference) = (device.nodes[0], device.nodes[1], device.nodes[2]);
    let feedback = device.nodes.get(3).copied();
    let valid = model.ilim > 0.0
        && model.rout > 0.0
        && model.vdo >= 0.0
        && model.iq >= 0.0
        && model.dmax > 0.0
        && model.dmax <= 1.0
        && model.eff > 0.0
        && model.eff <= 1.0
        && model.aol > 1.0
        && model.line.is_finite();
    if !valid {
        return Err(ctx.parse_err(
            "a regulator model needs ILIM > 0, ROUT > 0, VDO >= 0, IQ >= 0, \
             0 < DMAX <= 1, 0 < EFF <= 1 and AOL > 1",
        ));
    }
    let adjustable_buck = model.is_adjustable_buck();
    let setpoint = if adjustable_buck {
        model.vref
    } else {
        model.setpoint()
    };
    if setpoint <= 0.0 {
        return Err(ctx.parse_err("a regulator's VOUT or VREF must be positive"));
    }

    let ra = MACRO_GAIN_RESISTANCE;
    let mut lower = Lowering {
        circuit,
        prefix: device.name.clone(),
    };

    // The set point a, as a ground-referenced voltage: what v(out) − v(ref)
    // should be.
    let a = lower.node("a");
    lower.resistor("ra", a, None, ra);
    match feedback {
        Some(fb) => {
            // Error amplifier: AOL/Ra · (VREF − (v(fb) − v(ref))) into a.
            let gm = model.aol / ra;
            lower.current("iref", None, a, gm * model.vref);
            lower.vccs("gerr", a, None, fb, reference, gm);
        }
        None => {
            // VSET plus LINE·(v(in) − v(ref) − VSET − VDO): the line term is
            // zero at the input where regulation begins.
            let base = setpoint - model.line * (setpoint + model.vdo);
            lower.current("iset", None, a, base / ra);
            if model.line != 0.0 {
                lower.vccs("gline", None, a, input, reference, model.line / ra);
            }
        }
    }

    // Exact headroom bounds have no diode offset at zero input. Keep the
    // raw setpoint for the current-limit loop, but use its bounded command
    // for the output and quiescent current.
    let command = lower.node("command");
    let command_limit = VcvsLimit::RegulatorCommand {
        input,
        reference,
        dmax: model.dmax,
        vdo: model.vdo,
    };
    // Keep the macro's auxiliary amplifier clamp. It conditions the error
    // amplifier during a saturated-to-regulating transition; its diode drop
    // cannot change the exactly bounded external command or supply off-state
    // power. Unlike the former diode approximation, hd itself is exact zero
    // when there is no positive headroom.
    let hd = lower.node("hd");
    lower.vcvs("ehd", hd, None, input, reference, model.dmax);
    lower.circuit.vcvs.last_mut().unwrap().limit = Some(command_limit);
    lower.clamp("dh", a, hd);
    lower.vcvs("ed", command, None, a, None, 1.0);
    lower.circuit.vcvs.last_mut().unwrap().limit = Some(command_limit);

    // Source-only averaged output. When an external capacitor is above the
    // command, oi follows out exactly and ROUT carries no reverse current.
    let oi = lower.node("oi");
    lower.vcvs("eo", oi, reference, command, None, 1.0);
    lower.circuit.vcvs.last_mut().unwrap().limit = Some(VcvsLimit::SourceOnly { output: out });
    lower.resistor("ro", oi, out, model.rout);
    let eo = lower.name("eo");

    // Current limit: a ≤ a + K·(ILIM − I(out)), i.e. the clamp conducts once
    // I(out) passes ILIM (by the clamp's few millivolts over K). The output
    // current comes from the output E's branch (H: v(m) = K·i(eo) = −K·I).
    let m = lower.node("m");
    let name = lower.name("hm");
    lower.circuit.ccvs.push(Ccvs {
        name,
        p: m,
        n: None,
        control: eo.clone(),
        control_branch: usize::MAX,
        ohms: REGULATOR_LIMIT_GAIN,
    });
    let l0 = lower.node("l0");
    lower.vcvs("el", l0, m, a, None, 1.0);
    let l1 = lower.node("l1");
    lower.voltage("vl", l1, l0, REGULATOR_LIMIT_GAIN * model.ilim);
    let name = lower.name("dl");
    lower.circuit.diodes.push(Diode {
        name,
        anode: a,
        cathode: l1,
        junction_anode: a,
        model_name: "limit-clamp".to_string(),
        model: REGULATOR_LIMIT_DIODE,
        breakdown: None,
    });

    // Input current. The output E draws I(out) from ref; a linear part takes
    // exactly that from in (F cancels it at ref), a buck takes the power.
    if model.kind == RegulatorKind::Buck {
        let name = lower.name("pin");
        lower.circuit.power_sinks.push(PowerSink {
            name,
            p: input,
            n: reference,
            op: out,
            on: reference,
            control: eo,
            control_branch: usize::MAX,
            eff: model.eff,
        });
    } else {
        let name = lower.name("fi");
        lower.circuit.cccs.push(Cccs {
            name,
            p: input,
            n: reference,
            control: eo,
            control_branch: usize::MAX,
            gain: -1.0,
        });
    }

    // Quiescent (or adjust-pin) current is bounded by available headroom,
    // including exact zero with no input. An adjustable buck scales IQ by
    // its feedback fraction, not by its larger output command.
    if model.iq > 0.0 {
        let (control, nominal) = match feedback {
            Some(fb) => {
                let bounded_feedback = lower.node("q");
                lower.vcvs("eq", bounded_feedback, None, fb, reference, 1.0);
                lower.circuit.vcvs.last_mut().unwrap().limit = Some(command_limit);
                (bounded_feedback, model.vref)
            }
            None => (command, setpoint),
        };
        lower.vccs("gq", input, reference, control, None, model.iq / nominal);
    }
    Ok(())
}

#[allow(clippy::type_complexity)]
fn two_nodes_value_ic<'a>(
    ctx: &LineCtx<'_>,
    tokens: &[&'a str],
    shape: &str,
) -> Result<(&'a str, &'a str, &'a str, Option<&'a str>), AnalogError> {
    match tokens.len() {
        3 => Ok((tokens[0], tokens[1], tokens[2], None)),
        4 => {
            let (key, value) = tokens[3]
                .split_once('=')
                .ok_or_else(|| ctx.parse_err(format!("expected `{shape}`")))?;
            if !key.eq_ignore_ascii_case("ic") {
                return Err(ctx.parse_err(format!("unknown parameter `{key}`; expected `{shape}`")));
            }
            Ok((tokens[0], tokens[1], tokens[2], Some(value)))
        }
        _ => Err(ctx.parse_err(format!("expected `{shape}`"))),
    }
}

fn parse_ic(circuit: &mut Circuit, ctx: &LineCtx<'_>, tokens: &[&str]) -> Result<(), AnalogError> {
    // `.ic V(a)=5 V(b)=1.25`, tolerating spaces around `=`.
    let joined = tokens.join(" ").replace(" =", "=").replace("= ", "=");
    if joined.trim().is_empty() {
        return Err(ctx.parse_err("expected `.ic V(node)=<value>`"));
    }
    for item in joined.split_whitespace() {
        let (lhs, rhs) = item
            .split_once('=')
            .ok_or_else(|| ctx.parse_err("expected `.ic V(node)=<value>`"))?;
        let lhs = lhs.trim();
        let node_name = lhs
            .strip_prefix('V')
            .or_else(|| lhs.strip_prefix('v'))
            .and_then(|rest| rest.strip_prefix('('))
            .and_then(|rest| rest.strip_suffix(')'))
            .ok_or_else(|| {
                ctx.parse_err(format!(
                    "`{lhs}` is not a node reference; expected `V(node)`"
                ))
            })?;
        let value = ctx.value(rhs, "initial condition")?;
        let node = circuit.intern(node_name);
        match node {
            Some(index) => circuit.node_ic.push((index, value)),
            None => return Err(ctx.parse_err("`.ic` cannot set the ground node")),
        }
    }
    Ok(())
}
