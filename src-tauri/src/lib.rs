pub mod agent;
pub mod app;
pub mod board;
pub mod card_shop;
pub mod host;
pub mod invite;
pub mod link;
pub mod naming;
pub mod obs;
pub mod player;
pub mod progress;
pub mod relay;
pub mod reset;
pub mod resolve;
pub mod server;
pub mod source_record;
pub mod steam;
pub mod store;
pub mod timeline;
pub mod update;
pub mod wire;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// Shows a message outside the app's own window.
pub type Notify = Arc<dyn Fn(&str) + Send + Sync>;

pub fn data_dir() -> PathBuf {
    let base = dirs::data_dir().unwrap_or_else(|| ".".into());
    let (folder, old) = (base.join("Achieve Together"), base.join("Achiv Together"));
    // 0.1.0 had another name. If it is still open the folder can't move, so use it where it is.
    if !folder.exists() && old.exists() && std::fs::rename(&old, &folder).is_err() {
        return old;
    }
    folder
}

/// Keeps Windows from flashing a console window for each command.
pub fn hide_console(command: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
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
