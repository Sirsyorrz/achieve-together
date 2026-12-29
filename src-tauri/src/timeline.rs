//! Turns the recording log into who has footage of which moment.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result};
use serde::Serialize;

use crate::store::{Recorded, Store};
use crate::wire::RecordingAction;

/// Breaks shorter than this belong to the same session.
const SESSION_GAP: i64 = 60 * 60_000;

/// One press of Start Recording, which can cover several files.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Recording {
    pub start: i64,
    /// `start` can be about a second off.
    pub rough: bool,
    /// Missing while it runs, or if the app never saw it end.
    pub end: Option<i64>,
    pub files: Vec<File>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct File {
    pub name: String,
    /// Exact for the first file. OBS reports splits up to a second late.
    pub at: i64,
}

pub type Recordings = BTreeMap<String, Vec<Recording>>;

/// Expects the log in time order.
pub fn recordings(log: &[Recorded]) -> Recordings {
    let mut all = Recordings::new();
    for entry in log {
        let list = all.entry(entry.player.clone()).or_default();
        let file = File { name: entry.file.clone(), at: entry.at };
        match entry.action {
            RecordingAction::Start => {
                // After a restart the app reports a recording it finds already running, by the
                // name of its first file.
                let known = |r: &Recording| r.files.iter().any(|f| f.name == entry.file);
                if let Some(last) = list.last_mut().filter(|r| known(r)) {
                    last.end = None;
                    continue;
                }
                list.push(Recording {
                    start: entry.at,
                    rough: entry.rough,
                    end: None,
                    files: vec![file],
                });
            }
            // The last recording is the right one even if it seemed over: the app may have
            // lost touch with OBS for a moment and taken that for a crash.
            RecordingAction::Split => {
                if let Some(last) = list.last_mut() {
                    last.end = None;
                    last.files.push(file);
                }
            }
            RecordingAction::Stop | RecordingAction::Crash => {
                if let Some(last) = list.last_mut() {
                    last.end = Some(entry.at);
                }
            }
        }
    }
    all
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Session {
    pub start: i64,
    pub end: i64,
    pub unlocks: usize,
}

/// The group's session with the most unlocks. `played` must be ordered by start.
pub fn busiest_session(
    played: &[(String, i64, i64)],
    unlocks: impl Iterator<Item = i64>,
) -> Option<Session> {
    let mut sessions: Vec<Session> = Vec::new();
    for &(_, start, end) in played {
        match sessions.last_mut() {
            Some(last) if start - last.end < SESSION_GAP => last.end = last.end.max(end),
            _ => sessions.push(Session { start, end, unlocks: 0 }),
        }
    }
    for at in unlocks {
        if let Some(session) = sessions.iter_mut().find(|s| s.start <= at && at <= s.end) {
            session.unlocks += 1;
        }
    }
    sessions.into_iter().filter(|s| s.unlocks > 0).max_by_key(|s| s.unlocks)
}

/// Milliseconds each player spent recording. Recordings with no known end don't count.
pub fn recorded_time(recordings: &Recordings) -> HashMap<&str, i64> {
    let length = |r: &Recording| r.end.map_or(0, |end| end - r.start);
    recordings.iter().map(|(p, list)| (p.as_str(), list.iter().map(length).sum())).collect()
}

/// Everything the Resolve script needs to place clips and markers.
#[derive(Debug, Serialize)]
pub struct SyncLog {
    version: u32,
    room: String,
    game: String,
    players: Vec<SyncPlayer>,
    unlocks: Vec<SyncUnlock>,
}

#[derive(Debug, Serialize)]
struct SyncPlayer {
    id: String,
    name: String,
    recordings: Vec<Recording>,
    /// Sizes of finished files, to tell apart files with the same name.
    sizes: Vec<(String, u64)>,
}

#[derive(Debug, Serialize)]
struct SyncUnlock {
    achievement: String,
    player: String,
    at: i64,
    first: bool,
}

pub fn sync_log(store: &Store) -> Result<SyncLog> {
    let room = store.room()?.context("no room yet")?;
    let mut recordings = recordings(&store.recordings()?);
    let files = store.files()?;
    let players = store.players()?.into_iter().map(|p| SyncPlayer {
        recordings: recordings.remove(&p.id).unwrap_or_default(),
        sizes: files
            .iter()
            .filter(|(player, ..)| *player == p.id)
            .map(|(_, name, size)| (name.clone(), *size))
            .collect(),
        id: p.id,
        name: p.name,
    });
    let mut all = store.unlocks()?;
    let mut unlocks: Vec<SyncUnlock> = store
        .achievements()?
        .into_iter()
        .flat_map(|listed| {
            let list = all.remove(&listed.achievement.id).unwrap_or_default();
            list.into_iter().enumerate().map(move |(i, u)| SyncUnlock {
                achievement: listed.achievement.name.clone(),
                player: u.player,
                at: u.at,
                first: i == 0,
            })
        })
        .collect();
    unlocks.sort_by_key(|u| u.at);
    Ok(SyncLog {
        version: 1,
        room: room.code,
        game: room.game,
        players: players.collect(),
        unlocks,
    })
}
