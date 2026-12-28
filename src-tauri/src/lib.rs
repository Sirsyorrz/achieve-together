pub mod agent;
pub mod app;
pub mod board;
pub mod host;
pub mod link;
pub mod obs;
pub mod player;
pub mod relay;
pub mod server;
pub mod steam;
pub mod store;
pub mod timeline;
pub mod update;
pub mod wire;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub const RELAY_URL: &str = "https://relay.example.com";

/// Shows a message outside the app's own window.
pub type Notify = Arc<dyn Fn(&str) + Send + Sync>;

pub fn data_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| ".".into()).join("Achiv Together")
}

pub fn random_hex(bytes: usize) -> String {
    (0..bytes).map(|_| format!("{:02x}", rand::random::<u8>())).collect()
}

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
