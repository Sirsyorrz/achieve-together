//! What the page shows about updates. The desktop window does the updating.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Phase {
    #[default]
    Idle,
    Found {
        version: String,
    },
    Downloading {
        percent: u64,
    },
    Ready,
    Note {
        text: String,
    },
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Request {
    Check,
    Install,
    Restart,
    Dismiss,
}
