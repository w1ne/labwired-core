// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! A generic switching RL network exposes absolute-MNA cancellation: nanoampere
//! leakage coexists with milliohm paths at a 24 V common-mode voltage.
//! No device fit or customer model is needed to reproduce the Newton failure.

use labwired_core::analog::{parse_netlist, Integration, Solver};

fn fixture(capacitor: bool, rule: Integration) -> Solver {
    let mut deck = String::from("Vbus bus 0 dc 24\n");
    if capacitor {
        deck.push_str("Cbus bus 0 1m\n");
    }
    for phase in ["a", "b", "c"] {
        deck.push_str(&format!(
            "Sh{phase} bus h{phase} high{phase} ron=0.005 roff=1e12\n\
             Rhe{phase} h{phase} p{phase} 0.005\n\
             Sl{phase} p{phase} l{phase} low{phase} ron=0.005 roff=1e12\n\
             Rle{phase} l{phase} 0 0.005\n\
             Dh{phase} p{phase} bus D\n\
             Dl{phase} 0 p{phase} D\n\
             R{phase} p{phase} r{phase} 0.5\n\
             L{phase} r{phase} star 100u\n"
        ));
    }
    let mut solver = Solver::new(parse_netlist(&deck).unwrap(), rule).unwrap();
    for phase in ["a", "b", "c"] {
        let index = solver.switch_index(&format!("Sh{phase}")).unwrap();
        solver.set_switch(index, true);
    }
    solver.solve_operating_point().unwrap();
    solver
}

fn voltage(solver: &Solver, node: &str) -> f64 {
    solver.node_voltage(solver.circuit().node(node).unwrap())
}

fn assert_conservation(solver: &Solver) {
    let mut ground_load = 0.0;
    let mut star_current = 0.0;
    for phase in ["a", "b", "c"] {
        let diode = solver
            .circuit()
            .diodes
            .iter()
            .position(|d| d.name == format!("Dl{phase}"))
            .unwrap();
        // Independent source/load KCL: the ideal constant supply fixes the
        // parallel capacitor voltage, hence its current is exactly zero.
        ground_load -= solver.diode_current(diode);
        ground_load += voltage(solver, &format!("p{phase}")) / (1e12 + 0.005);
        star_current +=
            solver.branch_current(solver.circuit().branch_index(&format!("L{phase}")).unwrap());
    }
    let supply = solver.branch_current(solver.circuit().branch_index("Vbus").unwrap());
    assert!(
        (supply + ground_load).abs() < 1e-15,
        "source/load KCL: supply={supply:.17e}, load={ground_load:.17e}"
    );
    assert!(
        star_current.abs() < 1e-15,
        "floating-star KCL: {star_current:.17e}"
    );
    assert!((voltage(solver, "bus") - 24.0).abs() < 1e-12);
}

#[test]
fn dead_time_transition_keeps_nanoampere_kcl_at_high_common_mode() {
    for rule in [Integration::BackwardEuler, Integration::Trapezoidal] {
        for capacitor in [false, true] {
            let mut solver = fixture(capacitor, rule);
            for _ in 0..50 {
                solver.advance(5e-9).unwrap();
            }
            assert_conservation(&solver);
            let high = solver.switch_index("Shb").unwrap();
            solver.set_switch(high, false);
            // All other high paths stay on; the opened phase floats during
            // dead time. The previous absolute solve fails at this first step.
            for step in 0..40 {
                solver
                    .advance(5e-9)
                    .expect("dead time must converge without relaxed limits");
                assert_conservation(&solver);
                if step == 0 {
                    // A switch discontinuity restarts both rules with BE.
                    // The newly floating branch must develop the voltage
                    // needed to supply its leakage through the inductors.
                    assert!(voltage(&solver, "pb") < voltage(&solver, "pa"));
                }
            }
            // Trapezoidal integration can ring around the common-mode
            // voltage; current conservation must still hold on every step.
            assert!((voltage(&solver, "pb") - 24.0).abs() < 1e-3);
        }
    }
}

#[test]
fn open_driver_leakage_and_driven_leds_conserve_current() {
    // The two junctions settle at different rates. Both must stay converged
    // while the open switches supply only picoamps through the series resistors.
    let deck = "D1 a 0 green
D2 b 0 red
R1 p a 330
R2 q b 330
.model green D (IS=2.126e-18 N=2 RS=13.42)
.model red D (IS=3.799e-18 N=2 RS=6.416)
V1 x 0 dc 0
S1 x p en1 ron=25 roff=1e12
V2 y 0 dc 0
S2 y q en2 ron=25 roff=1e12";
    let mut solver = Solver::new(parse_netlist(deck).unwrap(), Integration::BackwardEuler).unwrap();
    for i in 0..2 {
        solver.set_voltage_source(i, 3.3);
    }
    for closed in [false, true, false] {
        for i in 0..2 {
            solver.set_switch(i, closed);
        }
        solver.advance(1e-5).unwrap();
        for (i, node) in ["a", "b"].into_iter().enumerate() {
            let current = solver.diode_current(i);
            let resistance = if closed { 25.0 } else { 1e12 };
            let expected = (3.3 - voltage(&solver, node)) / (resistance + 330.0);
            assert!(
                (current - expected).abs() < 1e-15,
                "{current} vs {expected}"
            );
            if closed {
                assert!((0.003..0.005).contains(&current));
            } else {
                assert!((1e-12..3.3e-12).contains(&current));
            }
        }
    }
}
