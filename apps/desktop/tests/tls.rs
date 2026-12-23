//! The desktop build links rustls with both `ring` and `aws-lc-rs` (via
//! reqwest, tokio-tungstenite and LiveKit). Without an explicit provider,
//! the first `wss://` connection panicked right after login.

// With the strict transport enabled, link the same native RTC adapter as
// the desktop. The TLS-only test otherwise drops the provider of vk_ice_*.
#[cfg(feature = "ice-tcp")]
extern crate livekit as _;

#[test]
fn tls_client_config_builds_after_installing_provider() {
    sivryn_client_core::install_crypto_provider();
    let _ = rustls::ClientConfig::builder();
}
