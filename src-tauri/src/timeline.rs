//! Turns the recording log into who has footage of which moment.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result};
use serde::Serialize;

use crate::progress;
use crate::store::{Recorded, Store};
use crate::wire::{RecordingAction, Splits};

/// Breaks shorter than this belong to the same session.
const SESSION_GAP: i64 = 60 * 60_000;
const SPLIT_EVERY: i64 = 59 * 60_000;
/// Starting this much before the host doesn't cost a player a tiny first file.
const EARLY_LEEWAY: i64 = 5 * 60_000;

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

/// The split times of the host's latest session. Stopping for a moment doesn't move them.
pub fn splits(host: &[Recording]) -> Option<Splits> {
    let mut splits: Option<Splits> = None;
    let mut last_end = 0;
    for recording in host {
        let from = splits
            .filter(|_| recording.start - last_end < SESSION_GAP)
            .map_or(recording.start, |s| s.from);
        splits = Some(Splits { from, until: recording.end.map(|end| end + SESSION_GAP) });
        let last_file = recording.files.last().map_or(recording.start, |f| f.at);
        last_end = recording.end.unwrap_or(last_file + SPLIT_EVERY);
    }
    splits
}

impl Splits {
    /// The latest split time, which is the host's start before the first one.
    pub fn latest(&self, now: i64) -> Option<i64> {
        let over = self.until.is_some_and(|until| now >= until);
        (now >= self.from && !over).then(|| now - (now - self.from) % SPLIT_EVERY)
    }

    /// Whether a file that began at `began` should end at the split time `at`.
    pub fn applies(&self, at: i64, began: i64) -> bool {
        let leeway = if at == self.from { EARLY_LEEWAY } else { 0 };
        began < at - leeway
    }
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
    let mut all = progress::unlocks(store)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: i64 = 60_000;

    fn recording(start: i64, end: Option<i64>) -> Recording {
        let files = vec![File { name: "a.mp4".into(), at: start * MIN }];
        Recording { start: start * MIN, rough: false, end: end.map(|e| e * MIN), files }
    }

    #[test]
    fn schedule_survives_a_restart_but_not_a_new_session() {
        let from = |list: &[Recording]| splits(list).unwrap().from / MIN;
        assert_eq!(splits(&[]), None);
        assert_eq!(from(&[recording(10, Some(40)), recording(50, None)]), 10);
        assert_eq!(from(&[recording(10, None), recording(80, None)]), 10);
        assert_eq!(from(&[recording(10, Some(40)), recording(100, None)]), 100);
    }

    #[test]
    fn schedule_ends_after_the_host_is_gone() {
        let splits = splits(&[recording(0, Some(30))]).unwrap();
        assert_eq!(splits.latest(89 * MIN), Some(59 * MIN));
        assert_eq!(splits.latest(90 * MIN), None);
    }

    #[test]
    fn everyone_splits_with_the_host() {
        let splits = splits(&[recording(100, None)]).unwrap();
        assert_eq!(splits.latest(99 * MIN), None);
        assert_eq!(splits.latest(101 * MIN), Some(100 * MIN));
        assert_eq!(splits.latest(159 * MIN), Some(159 * MIN));
        assert_eq!(splits.latest(220 * MIN), Some(218 * MIN));

        let applies = |at: i64, began: i64| splits.applies(at * MIN, began * MIN);
        assert!(!applies(100, 100), "the host's own start");
        assert!(!applies(100, 97), "a little early");
        assert!(applies(100, 80), "very early");
        assert!(applies(159, 157), "joined just before a split");
        assert!(!applies(159, 160), "joined just after a split");
    }
}
