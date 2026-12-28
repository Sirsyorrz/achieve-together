//! The host's SQLite file: one room and everything that happened in it.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::steam::Achievement;
use crate::wire::{Event, Queued};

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
    count_earlier INTEGER NOT NULL DEFAULT 1
);
CREATE TABLE achievements (
    id TEXT PRIMARY KEY,
    position INTEGER NOT NULL,
    name TEXT NOT NULL,
    description TEXT NOT NULL,
    icon TEXT NOT NULL,
    protected INTEGER NOT NULL,
    excluded INTEGER NOT NULL DEFAULT 0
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
    PRIMARY KEY (player, event_id)
);
PRAGMA user_version = 1;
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
    pub mode: Mode,
    /// Whether unlocks from before the room existed count.
    pub count_earlier: bool,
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
        if version == 0 {
            db.execute_batch(&format!("BEGIN; {SCHEMA} COMMIT;"))?;
        }
        Ok(Self { db })
    }

    pub fn room(&self) -> Result<Option<Room>> {
        let sql = "SELECT code, host_key, appid, game, created_at, mode, count_earlier FROM room";
        let row = self.db.query_row(sql, [], |r| {
            Ok(Room {
                code: r.get(0)?,
                host_key: r.get(1)?,
                appid: r.get(2)?,
                game: r.get(3)?,
                created_at: r.get(4)?,
                mode: if r.get::<_, String>(5)? == "all" { Mode::All } else { Mode::Any },
                count_earlier: r.get(6)?,
            })
        });
        Ok(row.optional()?)
    }

    pub fn create_room(&self, room: &Room, host_name: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO room (id, code, host_key, appid, game, created_at)
             VALUES (1, ?, ?, ?, ?, ?)",
            params![room.code, room.host_key, room.appid, room.game, room.created_at],
        )?;
        self.set_options(room.mode, room.count_earlier)?;
        self.upsert_player(HOST, host_name)
    }

    pub fn set_options(&self, mode: Mode, count_earlier: bool) -> Result<()> {
        let mode = if mode == Mode::All { "all" } else { "any" };
        self.db
            .execute("UPDATE room SET mode = ?, count_earlier = ?", params![mode, count_earlier])?;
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

    /// Returns whether each achievement is left out of the goal.
    pub fn achievements(&self) -> Result<Vec<(Achievement, bool)>> {
        let mut query = self.db.prepare(
            "SELECT id, name, description, icon, protected, excluded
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
            Ok((achievement, r.get(5)?))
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

    /// Saves everything or nothing. Events that were already saved are skipped.
    pub fn save_events(&mut self, player: &str, events: &[Queued]) -> Result<()> {
        let tx = self.db.transaction()?;
        for Queued { id, event } in events {
            match event {
                // The first report wins: a later one can only come from a reset and re-unlock.
                Event::Unlock { achievement, at } => tx.execute(
                    "INSERT OR IGNORE INTO unlocks (player, achievement, at) VALUES (?, ?, ?)",
                    params![player, achievement, at],
                )?,
                Event::Recording { file, action, at } => {
                    let action = serde_json::to_value(action)?;
                    tx.execute(
                        "INSERT OR IGNORE INTO recordings (player, event_id, file, action, at)
                         VALUES (?, ?, ?, ?, ?)",
                        params![player, id, file, action.as_str(), at],
                    )?
                }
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
}
