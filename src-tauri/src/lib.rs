pub mod board;
pub mod host;
pub mod relay;
pub mod server;
pub mod steam;
pub mod store;
pub mod wire;

use std::time::{SystemTime, UNIX_EPOCH};

pub const RELAY_URL: &str = "https://relay.example.com";

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Must run once before anything connects to the relay.
// The suggested aws-lc backend needs extra build tools on Windows.
#[allow(deprecated)]
pub fn init_tls() {
    // Fails only if a provider is already set, which is just as good.
    let _ = rustls::crypto::ring::default_provider().install_default();
}
