//! No profile is selected automatically, even if an old installation exists.
#[cfg(feature = "ice-tcp")]
extern crate livekit as _;
#[test]
fn no_implicit_profile() {
    use sivryn_client_core::{pilot, server_profile};
    assert!(server_profile::activate_pin("../old".into()).is_err());
    assert!(server_profile::id().is_none());
    assert!(pilot::endpoint().is_empty());
    assert!(pilot::membership_client().is_err());
}
