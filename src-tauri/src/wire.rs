//! What players' apps and the host's app say to each other through the relay.

use serde::{Deserialize, Serialize};

use crate::progress::Progress;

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
        /// What the app named it afterwards. `file` stays the name in the log.
        #[serde(default)]
        renamed: Option<String>,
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

/// What OBS records, to spot players who don't match.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Video {
    pub width: u32,
    pub height: u32,
    /// Frames per second as a fraction, because 59.94 is really 60000/1001.
    pub fps_num: u32,
    pub fps_den: u32,
}

impl Video {
    pub fn fps(&self) -> f64 {
        (f64::from(self.fps_num) / f64::from(self.fps_den.max(1)) * 100.0).round() / 100.0
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Status {
    pub in_game: bool,
    pub obs: Obs,
    pub recording_since: Option<i64>,
    pub video: Option<Video>,
    /// What this player should fix, in plain words.
    pub problems: Vec<String>,
}

/// When everyone's recordings go on in a new file, counted from the host's first start.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Splits {
    pub from: i64,
    /// When the host has been away long enough for the session to be over.
    pub until: Option<i64>,
    /// The number of the session's first hour, counted since the room was made.
    #[serde(default = "first_hour")]
    pub first: i64,
}

fn first_hour() -> i64 {
    1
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
    Events {
        events: Vec<Queued>,
    },
    Status {
        status: Status,
    },
    /// Not an event: hosts older than this would drop the whole batch it came in.
    Progress {
        progress: Progress,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ToPlayer {
    Game(Game),
    /// What the host records, for players to match.
    HostVideo {
        video: Video,
    },
    Splits(Splits),
    /// These events are on the host's disk, so the player's app can forget them.
    Saved {
        ids: Vec<String>,
    },
}
