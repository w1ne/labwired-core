//! The two-contact-one-pad fixture: two externally-driven contacts wired to the
//! same GPIO pad, with conflicting stimulus.
//!
//! This is the case that made `redrive_on_first_input` unsound (#2365): each
//! contact used to re-present its relaxed level unconditionally, so whichever
//! device was serviced last owned the pad. The arbitration seam
//! ([`SystemBus::present_pad_bit`](crate::bus::SystemBus::present_pad_bit))
//! makes the pad a function of the claims instead of the call order, and this
//! fixture proves it on a real bus with a real STM32 GPIO port — the pad is
//! read back through IDR, not through the arbiter's own bookkeeping.

use crate::bus::{Bus, SystemBus};
use crate::pins::DriveStrength;

/// GPIOA at the STM32G0 base.
const GPIOA: u64 = 0x5000_0000;
/// IDR of a `GpioPort` in that register layout.
const IDR: u64 = GPIOA + 0x10;

fn bus() -> SystemBus {
    let mut bus = SystemBus::empty();
    bus.add_peripheral(
        "gpioa",
        GPIOA,
        1024,
        None,
        Box::new(crate::peripherals::gpio::GpioPort::new_stm32v2_with_resets(
            0, 0, 0,
        )),
    );
    bus
}

/// PA0 as firmware and the browser both see it.
fn pad(bus: &SystemBus) -> bool {
    bus.read_u32(IDR).unwrap() & 1 != 0
}

#[test]
fn a_closed_contact_owns_the_pad_while_a_released_one_only_presents_its_rest() {
    let mut bus = bus();

    // Two normally-open contacts on PA0, both released: each presents the
    // harness pull high. Nothing is closed, so the pad is high.
    for sw in ["sw1", "sw2"] {
        assert!(bus.present_pad_bit(IDR, 0, sw, true, DriveStrength::Resting));
    }
    assert!(pad(&bus), "two released contacts pull the pad high");

    // sw2 closes to ground.
    bus.present_pad_bit(IDR, 0, "sw2", false, DriveStrength::Hard);
    assert!(!pad(&bus), "a closed contact wins over both pulls");

    // sw1 is nudged — its rules run, and `flush_pending_input_drives` makes it
    // re-present its relaxed level. That is a resting claim: it must NOT take
    // the pad back from the closed contact.
    bus.present_pad_bit(IDR, 0, "sw1", true, DriveStrength::Resting);
    assert!(
        !pad(&bus),
        "a released contact re-presenting its rest must not drive a shared pad"
    );

    // sw2 opens again: the pad returns to the pulls.
    bus.present_pad_bit(IDR, 0, "sw2", true, DriveStrength::Resting);
    assert!(pad(&bus), "the pad follows the remaining resting claim");
}

#[test]
fn the_pad_does_not_depend_on_which_contact_is_presented_first() {
    let mut forward = bus();
    forward.present_pad_bit(IDR, 0, "sw1", true, DriveStrength::Resting);
    forward.present_pad_bit(IDR, 0, "sw2", false, DriveStrength::Hard);

    let mut reverse = bus();
    reverse.present_pad_bit(IDR, 0, "sw2", false, DriveStrength::Hard);
    reverse.present_pad_bit(IDR, 0, "sw1", true, DriveStrength::Resting);

    assert!(!pad(&forward));
    assert!(!pad(&reverse), "service order must not decide the pad");
    assert!(forward.shared_pad_contentions().is_empty());
    assert!(forward.present_pad_bit(IDR, 0, "sw1", false, DriveStrength::Hard));
}

#[test]
fn two_contacts_shorting_opposite_rails_are_reported_not_guessed() {
    let mut bus = bus();
    bus.present_pad_bit(IDR, 0, "sw1", true, DriveStrength::Hard);
    assert!(pad(&bus));

    // sw2 closes to ground while sw1 is still closed to VDD. Neither may
    // overwrite the other: the pad keeps the level it had and the disagreement
    // is reported, because a short is not a level.
    bus.present_pad_bit(IDR, 0, "sw2", false, DriveStrength::Hard);
    assert!(pad(&bus), "a hard/hard disagreement must not flip the pad");

    let contentions = bus.shared_pad_contentions();
    assert_eq!(contentions.len(), 1);
    assert_eq!(contentions[0].pad, (0, 0));
    let mut levels: Vec<bool> = contentions[0]
        .claims
        .iter()
        .map(|(_, level)| *level)
        .collect();
    levels.sort_unstable();
    assert_eq!(levels, vec![false, true]);

    // Releasing either end of the short resolves it.
    bus.present_pad_bit(IDR, 0, "sw2", true, DriveStrength::Resting);
    assert!(bus.shared_pad_contentions().is_empty());
    assert!(pad(&bus));
}

#[test]
fn withdrawing_a_claim_gives_the_pad_back_to_the_remaining_claims() {
    let mut bus = bus();
    bus.present_pad_bit(IDR, 0, "sw1", true, DriveStrength::Resting);
    bus.present_pad_bit(IDR, 0, "sw2", false, DriveStrength::Hard);
    assert!(!pad(&bus));

    // sw2 stops presenting anything at all (unplugged, not released).
    assert!(bus.release_pad_bit(IDR, 0, "sw2"));
    assert!(pad(&bus), "the remaining resting claim takes the pad back");

    // The last driver leaving hands the pad to the port's own default.
    assert!(bus.release_pad_bit(IDR, 0, "sw1"));
    assert!(bus.shared_pad_contentions().is_empty());
}

#[test]
fn rejected_pad_operations_do_not_create_phantom_claims() {
    let mut bus = bus();
    let bit = u8::MAX;
    let key = bus.resolve_input_pad(IDR, bit).expect("mapped register");
    assert!(!bus.drive_input_bit(IDR, bit, true), "invalid pad");
    assert!(!bus.present_pad_bit(IDR, bit, "a", true, DriveStrength::Hard));
    assert!(bus.shared_pads.is_idle(key));
    assert!(!bus.present_pad_bit(IDR, bit, "b", false, DriveStrength::Hard));
    assert!(bus.shared_pads.is_idle(key));
    assert!(bus.shared_pad_contentions().is_empty());
    assert!(!bus.release_pad_bit(IDR, bit, "a"));
    assert!(bus.shared_pads.is_idle(key));
}
