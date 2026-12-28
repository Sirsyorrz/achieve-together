//! What players' apps and the host's app say to each other through the relay.

use serde::{Deserialize, Serialize};

/// Times are milliseconds on the shared clock. Files are names without folders.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Event {
    Unlock {
        achievement: String,
        at: i64,
    },
    Recording {
        file: String,
        action: RecordingAction,
        at: i64,
        /// The app joined partway through, so `at` can be about a second off.
        #[serde(default)]
        rough: bool,
    },
    /// A finished file. Two players can have files with the same name, but not the same size.
    File {
        file: String,
        size: u64,
    },
    Played {
        from: i64,
        to: i64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RecordingAction {
    Start,
    /// `file` is the new one.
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
#[serde(rename_all = "camelCase", default)]
pub struct Status {
    pub in_game: bool,
    pub obs: Obs,
    pub recording_since: Option<i64>,
    /// The frame rate OBS records at, to spot players who don't match.
    pub fps: Option<f64>,
    /// What this player should fix, in plain words.
    pub problems: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Game {
    pub appid: u32,
    pub name: String,
    /// When the room was made. Earlier unlocks don't count.
    pub since: i64,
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
    Game(Game),
    /// These events are on the host's disk, so the player's app can forget them.
    Saved {
        ids: Vec<String>,
    },
}
