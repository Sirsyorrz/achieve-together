//! Turns the recording log into who has footage of which moment.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result};
use serde::Serialize;

use crate::progress;
use crate::store::{Recorded, Store, HOST};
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
/// `known` is the last answer, whose hour numbers must not change when more of the log arrives.
/// `recording` is whether the host records right now.
pub fn splits(all: &Recordings, known: Option<Splits>, recording: bool) -> Option<Splits> {
    let host = all.get(HOST)?;
    let mut splits: Option<Splits> = None;
    let mut last_end = 0;
    for (i, entry) in host.iter().enumerate() {
        let start = entry.start;
        let mut current = match splits {
            Some(splits) if start - last_end < SESSION_GAP => splits,
            _ => Splits {
                from: start,
                until: None,
                first: splits.map_or(1, |s| s.first + hours_used(all, s, start)),
            },
        };
        if let Some(known) = known.filter(|k| k.from == current.from) {
            current.first = known.first;
        }
        let last_file = entry.files.last().map_or(start, |f| f.at);
        last_end = entry.end.unwrap_or(last_file + SPLIT_EVERY);
        let running = recording && entry.end.is_none() && i + 1 == host.len();
        current.until = (!running).then_some(last_end + SESSION_GAP);
        splits = Some(current);
    }
    splits
}

/// How many hours of a session anyone recorded, before the next one began at `next`.
fn hours_used(all: &Recordings, session: Splits, next: i64) -> i64 {
    let over = session.until.map_or(next, |until| until.min(next));
    let ends = all.values().flatten().filter(|r| r.start < over).map(|r| {
        let last_file = r.files.last().map_or(r.start, |f| f.at);
        r.end.unwrap_or(last_file).min(over - 1)
    });
    let last = ends.max().unwrap_or(session.from).max(session.from);
    (last - session.from) / SPLIT_EVERY + 1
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

    /// Which hour a file belongs to, if it belongs to this session.
    pub fn label(&self, began: i64, ended: Option<i64>) -> Option<String> {
        if self.applies(self.from, began) {
            let near = ended.is_none_or(|ended| self.from - ended < SESSION_GAP);
            return near.then(|| format!("hour {:02} early", self.first));
        }
        let over = self.until.is_some_and(|until| began >= until);
        let hour = self.first + (began - self.from).max(0) / SPLIT_EVERY;
        (!over).then(|| format!("hour {hour:02}"))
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
    /// Files the app renamed, as (logged name, new name).
    renamed: Vec<(String, String)>,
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
    let mut renamed = store.renamed()?;
    let players = store.players()?.into_iter().map(|p| SyncPlayer {
        recordings: recordings.remove(&p.id).unwrap_or_default(),
        sizes: files
            .iter()
            .filter(|(player, ..)| *player == p.id)
            .map(|(_, name, size)| (name.clone(), *size))
            .collect(),
        renamed: renamed.remove(&p.id).unwrap_or_default(),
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

    fn room(host: &[Recording], others: &[Recording]) -> Recordings {
        [(HOST.to_string(), host.to_vec()), ("sam".to_string(), others.to_vec())].into()
    }

    fn splits(host: &[Recording]) -> Option<Splits> {
        super::splits(&room(host, &[]), None, true)
    }

    #[test]
    fn hours_go_on_in_the_next_session() {
        let host = [recording(0, Some(100)), recording(1000, None)];
        let first = |others: &[Recording], known| {
            super::splits(&room(&host, others), known, true).unwrap().first
        };
        assert_eq!(first(&[], None), 3);
        let stayed = [recording(30, Some(130))];
        assert_eq!(first(&stayed, None), 4, "someone went on after the host");
        let far = [recording(30, Some(900))];
        assert_eq!(first(&far, None), 4, "but the schedule had ended");
        let known = Splits { from: 1000 * MIN, until: None, first: 3 };
        assert_eq!(first(&stayed, Some(known)), 3, "names already given stay right");
    }

    #[test]
    fn schedule_ends_if_the_host_vanished() {
        let vanished = super::splits(&room(&[recording(0, None)], &[]), None, false).unwrap();
        assert_eq!(vanished.until, Some(119 * MIN));
    }

    #[test]
    fn labels() {
        let splits = Splits { from: 1000 * MIN, until: Some(1200 * MIN), first: 5 };
        let label = |began: i64, ended: Option<i64>| {
            splits.label(began * MIN, ended.map(|e| e * MIN)).unwrap_or_default()
        };
        assert_eq!(label(1000, None), "hour 05");
        assert_eq!(label(997, None), "hour 05");
        assert_eq!(label(980, Some(1000)), "hour 05 early");
        assert_eq!(label(800, Some(900)), "");
        assert_eq!(label(1057, None), "hour 05");
        assert_eq!(label(1059, None), "hour 06");
        assert_eq!(label(1200, None), "");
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
