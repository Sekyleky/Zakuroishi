//! What a resolution is under a device's tier, kept apart from the GLES code
//! so a host test reaches it (recomp-abi runs it).

/// the resolution to draw at: the player's, or while never picked, the
/// default of the verdict the device has now.
pub fn resolution(saved: f32, follows: bool, strong: bool) -> f32 {
    match (follows, strong) {
        (false, _) => saved,
        (true, true) => 2.0,
        (true, false) => 1.0,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_picked_value_stays_when_the_verdict_changes() {
        // picked while strong, equal to that tier's default
        assert_eq!(super::resolution(2.0, false, false), 2.0);
        assert_eq!(super::resolution(1.0, false, true), 1.0);
        // never picked: follows
        assert_eq!(super::resolution(2.0, true, false), 1.0);
        assert_eq!(super::resolution(1.0, true, true), 2.0);
    }
}
