//! The host's SQLite file: one room and everything that happened in it.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::steam::Achievement;
use crate::wire::{Event, Queued, RecordingAction};

/// The host plays too, and is stored like any other player.
pub const HOST: &str = "host";

const SCHEMA: &str = "
CREATE TABLE room (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    code TEXT NOT NULL,
    host_key TEXT NOT NULL,
    appid INTEGER NOT NULL,
    game TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    mode TEXT NOT NULL DEFAULT 'any',
    -- Unlocks from before this don't count.
    since INTEGER NOT NULL
);
CREATE TABLE achievements (
    id TEXT PRIMARY KEY,
    position INTEGER NOT NULL,
    name TEXT NOT NULL,
    description TEXT NOT NULL,
    icon TEXT NOT NULL,
    protected INTEGER NOT NULL,
    excluded INTEGER NOT NULL DEFAULT 0,
    -- Percent of all players on Steam who have it.
    rarity REAL
);
CREATE TABLE players (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    removed INTEGER NOT NULL DEFAULT 0
);
-- No link to achievements: a game update can add some before the host's list has them.
CREATE TABLE unlocks (
    player TEXT NOT NULL REFERENCES players(id),
    achievement TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (player, achievement)
);
CREATE TABLE recordings (
    player TEXT NOT NULL REFERENCES players(id),
    event_id TEXT NOT NULL,
    file TEXT NOT NULL,
    action TEXT NOT NULL,
    at INTEGER NOT NULL,
    rough INTEGER NOT NULL,
    PRIMARY KEY (player, event_id)
);
CREATE TABLE files (
    player TEXT NOT NULL REFERENCES players(id),
    file TEXT NOT NULL,
    size INTEGER NOT NULL,
    PRIMARY KEY (player, file, size)
);
CREATE TABLE played (
    player TEXT NOT NULL REFERENCES players(id),
    start INTEGER NOT NULL,
    end INTEGER NOT NULL,
    PRIMARY KEY (player, start)
);
";

const ADD_NOTES: &str = "CREATE TABLE notes (key TEXT PRIMARY KEY, value TEXT NOT NULL);";

const ADD_RENAMED: &str = "
CREATE TABLE renamed (
    player TEXT NOT NULL REFERENCES players(id),
    file TEXT NOT NULL,
    name TEXT NOT NULL,
    PRIMARY KEY (player, file)
);
PRAGMA user_version = 4;
";

const ADD_SINCE: &str = "
ALTER TABLE room ADD COLUMN since INTEGER NOT NULL DEFAULT 0;
UPDATE room SET since = created_at;
";

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    /// One unlock completes an achievement for the group.
    Any,
    /// Every player has to unlock it.
    All,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Room {
    pub code: String,
    pub host_key: String,
    pub appid: u32,
    pub game: String,
    pub created_at: i64,
    /// Unlocks from before this don't count. 0 when everything players already had does.
    pub since: i64,
    pub mode: Mode,
}

pub struct Player {
    pub id: String,
    pub name: String,
    pub removed: bool,
}

pub struct Unlock {
    pub player: String,
    pub achievement: String,
    pub at: i64,
}

pub struct Listed {
    pub achievement: Achievement,
    /// Left out of the goal by the host.
    pub excluded: bool,
    pub rarity: Option<f64>,
}

pub struct Recorded {
    pub player: String,
    pub file: String,
    pub action: RecordingAction,
    pub at: i64,
    pub rough: bool,
}

pub struct Store {
    db: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        Self::init(Connection::open(path).with_context(|| format!("opening {}", path.display()))?)
    }

    pub fn in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(db: Connection) -> Result<Self> {
        db.pragma_update(None, "journal_mode", "WAL")?;
        // Players delete their copy once told an event is saved, so it must survive a power cut.
        db.pragma_update(None, "synchronous", "FULL")?;
        db.pragma_update(None, "foreign_keys", true)?;
        let version: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        match version {
            0 => db.execute_batch(&format!("BEGIN; {SCHEMA} {ADD_NOTES} {ADD_RENAMED} COMMIT;"))?,
            1 => {
                db.execute_batch(&format!("BEGIN; {ADD_SINCE} {ADD_NOTES} {ADD_RENAMED} COMMIT;"))?
            }
            2 => db.execute_batch(&format!("BEGIN; {ADD_NOTES} {ADD_RENAMED} COMMIT;"))?,
            3 => db.execute_batch(&format!("BEGIN; {ADD_RENAMED} COMMIT;"))?,
            _ => {}
        }
        Ok(Self { db })
    }

    pub fn room(&self) -> Result<Option<Room>> {
        let sql = "SELECT code, host_key, appid, game, created_at, mode, since FROM room";
        let row = self.db.query_row(sql, [], |r| {
            Ok(Room {
                code: r.get(0)?,
                host_key: r.get(1)?,
                appid: r.get(2)?,
                game: r.get(3)?,
                created_at: r.get(4)?,
                mode: if r.get::<_, String>(5)? == "all" { Mode::All } else { Mode::Any },
                since: r.get(6)?,
            })
        });
        Ok(row.optional()?)
    }

    pub fn create_room(&self, room: &Room, host_name: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO room (id, code, host_key, appid, game, created_at, since)
             VALUES (1, ?, ?, ?, ?, ?, ?)",
            params![room.code, room.host_key, room.appid, room.game, room.created_at, room.since],
        )?;
        self.set_mode(room.mode)?;
        self.upsert_player(HOST, host_name)
    }

    pub fn set_mode(&self, mode: Mode) -> Result<()> {
        let mode = if mode == Mode::All { "all" } else { "any" };
        self.db.execute("UPDATE room SET mode = ?", [mode])?;
        Ok(())
    }

    pub fn note(&self, key: &str) -> Option<String> {
        let sql = "SELECT value FROM notes WHERE key = ?";
        self.db.query_row(sql, [key], |r| r.get(0)).optional().ok().flatten()
    }

    pub fn set_note(&self, key: &str, value: &str) -> Result<()> {
        self.db.execute("INSERT OR REPLACE INTO notes VALUES (?, ?)", [key, value])?;
        Ok(())
    }

    /// Adds new achievements and refreshes known ones, keeping what the host excluded.
    pub fn sync_achievements<'a>(
        &mut self,
        list: impl Iterator<Item = &'a Achievement>,
    ) -> Result<()> {
        let tx = self.db.transaction()?;
        for (position, a) in list.enumerate() {
            tx.execute(
                "INSERT INTO achievements (id, position, name, description, icon, protected)
                 VALUES (?, ?, ?, ?, ?, ?)
                 ON CONFLICT (id) DO UPDATE SET position = excluded.position,
                     name = excluded.name, description = excluded.description,
                     icon = excluded.icon, protected = excluded.protected",
                params![a.id, position as i64, a.name, a.description, a.icon, a.protected],
            )?;
        }
        Ok(tx.commit()?)
    }

    pub fn achievements(&self) -> Result<Vec<Listed>> {
        let mut query = self.db.prepare(
            "SELECT id, name, description, icon, protected, excluded, rarity
             FROM achievements ORDER BY position",
        )?;
        let rows = query.query_map([], |r| {
            let achievement = Achievement {
                id: r.get(0)?,
                name: r.get(1)?,
                description: r.get(2)?,
                icon: r.get(3)?,
                protected: r.get(4)?,
            };
            Ok(Listed { achievement, excluded: r.get(5)?, rarity: r.get(6)? })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn set_excluded(&mut self, ids: &[String], excluded: bool) -> Result<()> {
        let tx = self.db.transaction()?;
        for id in ids {
            tx.execute("UPDATE achievements SET excluded = ? WHERE id = ?", params![excluded, id])?;
        }
        Ok(tx.commit()?)
    }

    pub fn set_rarity(&mut self, list: &[(String, f64)]) -> Result<()> {
        let tx = self.db.transaction()?;
        for (id, percent) in list {
            tx.execute("UPDATE achievements SET rarity = ? WHERE id = ?", params![percent, id])?;
        }
        Ok(tx.commit()?)
    }

    /// Writes everything into the main file, so it can be moved.
    pub fn close(self) -> Result<()> {
        self.db.pragma_update(None, "journal_mode", "DELETE")?;
        self.db.close().map_err(|(_, e)| e.into())
    }

    pub fn upsert_player(&self, id: &str, name: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO players (id, name) VALUES (?, ?)
             ON CONFLICT (id) DO UPDATE SET name = excluded.name",
            params![id, name],
        )?;
        Ok(())
    }

    pub fn players(&self) -> Result<Vec<Player>> {
        let mut query = self.db.prepare("SELECT id, name, removed FROM players ORDER BY rowid")?;
        let rows = query
            .query_map([], |r| Ok(Player { id: r.get(0)?, name: r.get(1)?, removed: r.get(2)? }))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn set_removed(&mut self, removed: &[String]) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute("UPDATE players SET removed = 0", [])?;
        for id in removed {
            tx.execute("UPDATE players SET removed = 1 WHERE id = ?", [id])?;
        }
        Ok(tx.commit()?)
    }

    /// Saves everything or nothing. Events that were already saved are skipped, and so are
    /// unlocks from before the room's `since`.
    pub fn save_events(&mut self, player: &str, events: &[Queued]) -> Result<()> {
        let tx = self.db.transaction()?;
        for Queued { id, event } in events {
            match event {
                // The first report wins: a later one can only come from a reset and re-unlock.
                Event::Unlock { achievement, at } => tx.execute(
                    "INSERT OR IGNORE INTO unlocks (player, achievement, at)
                     SELECT ?1, ?2, ?3 WHERE ?3 >= (SELECT since FROM room)",
                    params![player, achievement, at],
                )?,
                Event::Recording { file, action, at, rough } => {
                    let action = serde_json::to_value(action)?;
                    tx.execute(
                        "INSERT OR IGNORE INTO recordings
                             (player, event_id, file, action, at, rough)
                         VALUES (?, ?, ?, ?, ?, ?)",
                        params![player, id, file, action.as_str(), at, rough],
                    )?
                }
                Event::File { file, size, renamed } => {
                    if let Some(name) = renamed {
                        tx.execute(
                            "INSERT OR REPLACE INTO renamed (player, file, name) VALUES (?, ?, ?)",
                            params![player, file, name],
                        )?;
                    }
                    tx.execute(
                        "INSERT OR IGNORE INTO files (player, file, size) VALUES (?, ?, ?)",
                        params![player, file, *size as i64],
                    )?
                }
                // Sent again and again while a game runs, with a later end each time.
                Event::Played { from, to } => tx.execute(
                    "INSERT INTO played (player, start, end) VALUES (?, ?, ?)
                     ON CONFLICT (player, start) DO UPDATE SET end = max(end, excluded.end)",
                    params![player, from, to],
                )?,
            };
        }
        Ok(tx.commit()?)
    }

    /// Unlocks per achievement, earliest first.
    pub fn unlocks(&self) -> Result<BTreeMap<String, Vec<Unlock>>> {
        let mut query =
            self.db.prepare("SELECT player, achievement, at FROM unlocks ORDER BY at, player")?;
        let rows = query.query_map([], |r| {
            Ok(Unlock { player: r.get(0)?, achievement: r.get(1)?, at: r.get(2)? })
        })?;
        let mut grouped: BTreeMap<String, Vec<Unlock>> = BTreeMap::new();
        for unlock in rows {
            let unlock = unlock?;
            grouped.entry(unlock.achievement.clone()).or_default().push(unlock);
        }
        Ok(grouped)
    }

    pub fn has_unlock(&self, player: &str, achievement: &str) -> Result<bool> {
        let sql = "SELECT 1 FROM unlocks WHERE player = ? AND achievement = ?";
        Ok(self.db.prepare_cached(sql)?.exists([player, achievement])?)
    }

    /// Every recording event, in order.
    pub fn recordings(&self) -> Result<Vec<Recorded>> {
        let mut query = self
            .db
            .prepare("SELECT player, file, action, at, rough FROM recordings ORDER BY at, rowid")?;
        let rows = query.query_map([], |r| {
            Ok(Recorded {
                player: r.get(0)?,
                file: r.get(1)?,
                action: match r.get::<_, String>(2)?.as_str() {
                    "start" => RecordingAction::Start,
                    "split" => RecordingAction::Split,
                    "stop" => RecordingAction::Stop,
                    _ => RecordingAction::Crash,
                },
                at: r.get(3)?,
                rough: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Finished files as (player, file, size).
    pub fn files(&self) -> Result<Vec<(String, String, u64)>> {
        let mut query = self.db.prepare("SELECT player, file, size FROM files")?;
        let rows =
            query.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? as u64)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Each player's renamed files as (logged name, new name).
    pub fn renamed(&self) -> Result<BTreeMap<String, Vec<(String, String)>>> {
        let mut query = self.db.prepare("SELECT player, file, name FROM renamed ORDER BY rowid")?;
        let rows = query.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        let mut all: BTreeMap<String, Vec<_>> = BTreeMap::new();
        for row in rows {
            let (player, file, name) = row?;
            all.entry(player).or_default().push((file, name));
        }
        Ok(all)
    }

    /// Time in the game as (player, start, end).
    pub fn played(&self) -> Result<Vec<(String, i64, i64)>> {
        let mut query = self.db.prepare("SELECT player, start, end FROM played ORDER BY start")?;
        let rows = query.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}
