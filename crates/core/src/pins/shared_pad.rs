// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Who owns a pad when more than one part drives it.
//!
//! A pad is not a private wire. Two contacts in parallel on one endstop input,
//! a switch and a sensor both pulling the same line, an open-drain bus whose
//! parts release in turn — in every one of those the outside world presents a
//! level to the chip from more than one source, and the *last writer* is not a
//! model of anything. This module is the one place that decides what the chip
//! sees, from the claims alone:
//!
//! * A [`DriveStrength::Hard`] claim is a closed path to a rail — a pressed
//!   contact, a push-pull output. It wins over every resting claim.
//! * A [`DriveStrength::Resting`] claim is a level *presented* rather than
//!   forced: the relaxed side of a contact, a pulled line. It only decides the
//!   pad when nothing holds it hard.
//! * Equally hard claims that disagree are a short. Nothing is invented: the
//!   pad keeps the level it already presents and the disagreement is reported
//!   through [`SharedPads::contentions`], so a run can say so instead of
//!   silently following whichever part was serviced last.
//!
//! Every answer depends only on the set of claims, never on the order they
//! arrive in, so two devices serviced in either order (or in the same order
//! twice) produce the same pad.

use std::collections::BTreeMap;

/// How hard a part holds a pad.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveStrength {
    /// The part presents a level without forcing it — the relaxed side of a
    /// contact, a pulled line. Yields to any [`Self::Hard`] claim.
    Resting,
    /// The part is a closed connection to a rail. Cannot be overridden.
    Hard,
}

/// One part's claim on a pad.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Contribution {
    pub level: bool,
    pub strength: DriveStrength,
}

/// What the pad should present once a claim changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    /// Present this level to the chip.
    Drive(bool),
    /// Equally hard claims disagree. The pad keeps the level it already
    /// presents; the collision is visible through
    /// [`SharedPads::contentions`].
    Contended,
    /// No claim remains: the outside world has let go of the pad.
    Released,
}

/// Equally hard claims disagreeing on one pad.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PadContention {
    /// The pads are identified the way the bus identifies them.
    pub pad: (usize, u8),
    /// Every claim holding the pad, in driver-name order.
    pub claims: Vec<(String, bool)>,
}

/// The claims on every pad that has more than one possible driver.
///
/// A pad with a single driver never needs an entry here (its driver can present
/// straight away); this map only grows where arbitration is real.
#[derive(Debug, Default, Clone)]
pub struct SharedPads {
    pads: BTreeMap<(usize, u8), BTreeMap<String, Contribution>>,
}

impl SharedPads {
    /// Record that `driver` now presents `level` with `strength` on `pad` and
    /// answer what the pad should present as a result.
    pub fn present(
        &mut self,
        pad: (usize, u8),
        driver: &str,
        level: bool,
        strength: DriveStrength,
    ) -> Resolution {
        let claim = Contribution { level, strength };
        let claims = self.pads.entry(pad).or_default();
        if claims.get(driver) != Some(&claim) {
            claims.insert(driver.to_string(), claim);
        }
        merge(claims)
    }

    /// Drop `driver`'s claim — the part let go, was removed, or reset — and
    /// answer what the pad should present without it.
    pub fn release(&mut self, pad: (usize, u8), driver: &str) -> Resolution {
        let Some(claims) = self.pads.get_mut(&pad) else {
            return Resolution::Released;
        };
        claims.remove(driver);
        let resolution = merge(claims);
        if claims.is_empty() {
            self.pads.remove(&pad);
        }
        resolution
    }

    /// Every pad whose hardest tier disagrees, for diagnostics and tests.
    pub fn contentions(&self) -> Vec<PadContention> {
        self.pads
            .iter()
            .filter(|(_, claims)| merge(claims) == Resolution::Contended)
            .map(|(pad, claims)| PadContention {
                pad: *pad,
                claims: claims
                    .iter()
                    .filter(|(_, claim)| Some(claim.strength) == deciding_strength(claims))
                    .map(|(driver, claim)| (driver.clone(), claim.level))
                    .collect(),
            })
            .collect()
    }

    /// One driver's existing claim, for rollback when the physical pad refuses it.
    pub(crate) fn claim(&self, pad: (usize, u8), driver: &str) -> Option<Contribution> {
        self.pads.get(&pad)?.get(driver).copied()
    }

    /// The claims currently holding `pad`, in driver-name order.
    pub fn claims(&self, pad: (usize, u8)) -> Vec<(String, Contribution)> {
        self.pads
            .get(&pad)
            .map(|claims| {
                claims
                    .iter()
                    .map(|(driver, claim)| (driver.clone(), *claim))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Whether nothing holds `pad`.
    pub fn is_idle(&self, pad: (usize, u8)) -> bool {
        match self.pads.get(&pad) {
            Some(claims) => claims.is_empty(),
            None => true,
        }
    }
}

/// The strength tier that decides a pad: the hardest tier with any claimant.
fn deciding_strength(claims: &BTreeMap<String, Contribution>) -> Option<DriveStrength> {
    [DriveStrength::Hard, DriveStrength::Resting]
        .into_iter()
        .find(|tier| claims.values().any(|claim| claim.strength == *tier))
}

fn merge(claims: &BTreeMap<String, Contribution>) -> Resolution {
    let Some(tier) = deciding_strength(claims) else {
        return Resolution::Released;
    };
    let mut level = None;
    for claim in claims.values().filter(|claim| claim.strength == tier) {
        match level {
            None => level = Some(claim.level),
            Some(seen) if seen != claim.level => return Resolution::Contended,
            Some(_) => {}
        }
    }
    level.map_or(Resolution::Released, Resolution::Drive)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAD: (usize, u8) = (3, 7);

    fn pads() -> SharedPads {
        SharedPads::default()
    }

    #[test]
    fn one_hard_driver_owns_its_pad() {
        let mut pads = pads();
        assert_eq!(
            pads.present(PAD, "sw", true, DriveStrength::Hard),
            Resolution::Drive(true)
        );
        assert_eq!(
            pads.present(PAD, "sw", false, DriveStrength::Hard),
            Resolution::Drive(false)
        );
    }

    #[test]
    fn a_hard_driver_beats_a_resting_one_in_either_order() {
        let mut a = pads();
        a.present(PAD, "pressed", false, DriveStrength::Hard);
        let after = a.present(PAD, "released", true, DriveStrength::Resting);

        let mut b = pads();
        b.present(PAD, "released", true, DriveStrength::Resting);
        let before = b.present(PAD, "pressed", false, DriveStrength::Hard);

        assert_eq!(after, Resolution::Drive(false));
        assert_eq!(before, Resolution::Drive(false));
        assert_eq!(
            a.claims(PAD),
            b.claims(PAD),
            "claim order must not change the pad"
        );
    }

    #[test]
    fn releasing_the_hard_driver_restores_the_resting_one() {
        let mut pads = pads();
        pads.present(PAD, "released", true, DriveStrength::Resting);
        pads.present(PAD, "pressed", false, DriveStrength::Hard);
        assert_eq!(
            pads.release(PAD, "pressed"),
            Resolution::Drive(true),
            "a released contact gives the pad back to whatever else presents it"
        );
        assert_eq!(pads.release(PAD, "released"), Resolution::Released);
        assert!(pads.is_idle(PAD));
    }

    #[test]
    fn two_resting_drivers_that_agree_are_not_a_contention() {
        let mut pads = pads();
        pads.present(PAD, "a", true, DriveStrength::Resting);
        assert_eq!(
            pads.present(PAD, "b", true, DriveStrength::Resting),
            Resolution::Drive(true)
        );
        assert!(pads.contentions().is_empty());
    }

    #[test]
    fn two_hard_drivers_that_agree_are_not_a_contention() {
        let mut pads = pads();
        pads.present(PAD, "a", true, DriveStrength::Hard);
        assert_eq!(
            pads.present(PAD, "b", true, DriveStrength::Hard),
            Resolution::Drive(true)
        );
        assert!(pads.contentions().is_empty());
    }

    #[test]
    fn two_hard_drivers_that_disagree_hold_the_pad_and_are_reported() {
        let mut pads = pads();
        pads.present(PAD, "a", true, DriveStrength::Hard);
        assert_eq!(
            pads.present(PAD, "b", false, DriveStrength::Hard),
            Resolution::Contended,
            "a short must not silently follow the last device serviced"
        );
        let reported = pads.contentions();
        assert_eq!(reported.len(), 1);
        assert_eq!(reported[0].pad, PAD);
        assert_eq!(
            reported[0].claims,
            vec![("a".to_string(), true), ("b".to_string(), false)]
        );
        // Clearing the short lets the surviving driver decide again.
        assert_eq!(pads.release(PAD, "b"), Resolution::Drive(true));
        assert!(pads.contentions().is_empty());
    }

    #[test]
    fn repeated_identical_claims_do_not_change_the_pad() {
        let mut pads = pads();
        pads.present(PAD, "a", false, DriveStrength::Resting);
        for _ in 0..5 {
            assert_eq!(
                pads.present(PAD, "a", false, DriveStrength::Resting),
                Resolution::Drive(false),
                "re-presenting the same claim (a redrive) is idempotent"
            );
        }
    }

    #[test]
    fn releasing_an_unknown_driver_is_harmless() {
        let mut pads = pads();
        assert_eq!(pads.release(PAD, "ghost"), Resolution::Released);
        pads.present(PAD, "a", true, DriveStrength::Hard);
        assert_eq!(pads.release(PAD, "ghost"), Resolution::Drive(true));
    }
}
