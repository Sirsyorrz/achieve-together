//! What players' apps and the host's app say to each other through the relay.

use serde::{Deserialize, Serialize};

/// Times are milliseconds on the shared clock.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Event {
    #[serde(rename_all = "camelCase")]
    Unlock { achievement: String, at: i64 },
    #[serde(rename_all = "camelCase")]
    Recording { file: String, action: RecordingAction, at: i64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RecordingAction {
    Start,
    Split,
    Stop,
    Crash,
}

/// `id` is chosen by the player's app and stays the same when it resends.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Queued {
    pub id: String,
    pub event: Event,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Obs {
    #[default]
    Closed,
    Idle,
    Recording,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub in_game: bool,
    pub obs: Obs,
    pub recording_since: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum FromPlayer {
    Events { events: Vec<Queued> },
    Status { status: Status },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ToPlayer {
    Game {
        appid: u32,
        name: String,
    },
    /// These events are on the host's disk, so the player's app can forget them.
    Saved {
        ids: Vec<String>,
    },
}
