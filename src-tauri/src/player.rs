//! A player's side of a room: everything is kept until the host confirms it is saved.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use tokio::sync::watch;
use tokio::time::{interval, MissedTickBehavior};

use crate::agent::Sink;
use crate::invite;
use crate::link::{encode, Change, Link};
use crate::progress::Progress;
use crate::wire::{Event, FromPlayer, Game, Queued, Splits, Status, ToPlayer, Video};
use crate::Notify;

const BATCH: usize = 200;
/// Covers a confirmation that got lost on the way.
const RESEND_EVERY: Duration = Duration::from_secs(20);

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS pending (id TEXT PRIMARY KEY, event TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS unlocked (achievement TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS notes (key TEXT PRIMARY KEY, value TEXT NOT NULL);
";

struct Queue {
    db: Connection,
}

impl Queue {
    fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "FULL")?;
        db.execute_batch(SCHEMA)?;
        Ok(Self { db })
    }

    fn add(&mut self, events: &[Event]) -> Result<()> {
        let tx = self.db.transaction()?;
        for event in events {
            tx.execute(
                "INSERT INTO pending (id, event) VALUES (?, ?)",
                params![crate::random_hex(8), serde_json::to_string(event)?],
            )?;
            if let Event::Unlock { achievement, .. } = event {
                tx.execute("INSERT OR IGNORE INTO unlocked VALUES (?)", [achievement])?;
            }
        }
        Ok(tx.commit()?)
    }

    fn pending(&self) -> Result<Vec<Queued>> {
        let mut query = self.db.prepare_cached("SELECT id, event FROM pending ORDER BY rowid")?;
        let rows = query.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        rows.map(|row| {
            let (id, event) = row?;
            Ok(Queued { id, event: serde_json::from_str(&event)? })
        })
        .collect()
    }

    fn count(&self) -> Result<usize> {
        Ok(self.db.query_row("SELECT count(*) FROM pending", [], |r| r.get::<_, i64>(0))? as usize)
    }

    fn forget(&mut self, ids: &[String]) -> Result<()> {
        let tx = self.db.transaction()?;
        for id in ids {
            tx.execute("DELETE FROM pending WHERE id = ?", [id])?;
        }
        Ok(tx.commit()?)
    }

    fn has_unlock(&self, achievement: &str) -> Result<bool> {
        let sql = "SELECT 1 FROM unlocked WHERE achievement = ?";
        Ok(self.db.prepare_cached(sql)?.exists([achievement])?)
    }

    fn note(&self, key: &str) -> Option<String> {
        let sql = "SELECT value FROM notes WHERE key = ?";
        self.db.query_row(sql, [key], |r| r.get(0)).optional().ok().flatten()
    }

    fn set_note(&self, key: &str, value: &str) -> Result<()> {
        self.db.execute("INSERT OR REPLACE INTO notes VALUES (?, ?)", [key, value])?;
        Ok(())
    }
}

#[derive(Debug, Clone, Default)]
pub struct View {
    pub connected: bool,
    pub host_online: bool,
    /// Why the room won't let this player in.
    pub refused: Option<String>,
    pub game: Option<Game>,
}

pub struct Player {
    relay_url: String,
    pub code: String,
    queue: Mutex<Queue>,
    link: Link,
    view: watch::Sender<View>,
    status: Mutex<Status>,
    host_video: Mutex<Option<Video>>,
    splits: Mutex<Option<Splits>>,
    notify: Notify,
}

impl Player {
    pub fn open(file: &Path, relay_url: &str, code: &str, notify: Notify) -> Result<Arc<Self>> {
        let queue = Queue::open(file)?;
        // Known from last time, so tracking works before the host is back.
        let game = queue.note("game").and_then(|g| serde_json::from_str(&g).ok());
        let offset = queue.note("clock").and_then(|o| o.parse().ok()).unwrap_or(0);
        Ok(Arc::new(Self {
            relay_url: relay_url.into(),
            code: code.into(),
            queue: Mutex::new(queue),
            link: Link::new(offset),
            view: watch::Sender::new(View { game, ..View::default() }),
            status: Mutex::default(),
            host_video: Mutex::default(),
            splits: Mutex::default(),
            notify,
        }))
    }

    pub fn invite(&self) -> String {
        invite::make(&self.relay_url, &self.code)
    }

    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap()
    }

    pub fn view(&self) -> View {
        self.view.borrow().clone()
    }

    pub fn changes(&self) -> watch::Receiver<View> {
        self.view.subscribe()
    }

    /// How many events the host hasn't confirmed yet.
    pub fn waiting(&self) -> usize {
        self.queue().count().unwrap_or(0)
    }

    pub async fn run(self: Arc<Self>, token: &str, name: &str) {
        let url = format!("{}/rooms/{}/ws?name={}", self.relay_url, self.code, encode(name));
        let auth = format!("player.{token}");
        let resend = async {
            let mut timer = interval(RESEND_EVERY);
            timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                timer.tick().await;
                self.flush();
                let _ = self.queue().set_note("clock", &self.link.offset().to_string());
            }
        };
        tokio::join!(self.link.run(&url, &auth, |change| self.change(change)), resend);
    }

    fn change(&self, change: Change) {
        match change {
            Change::Down(refused) => self.view.send_modify(|v| {
                v.connected = false;
                v.host_online = false;
                v.refused = refused;
            }),
            Change::Message(message) => {
                if let Err(e) = self.handle(message) {
                    eprintln!("could not handle a message: {e:#}");
                }
            }
        }
    }

    fn handle(&self, message: Value) -> Result<()> {
        let online = match message["type"].as_str() {
            Some("welcome") => {
                self.view.send_modify(|v| {
                    v.connected = true;
                    v.refused = None;
                });
                message["hostOnline"].as_bool()
            }
            Some("host") => message["online"].as_bool(),
            Some("message") => return self.take(serde_json::from_value(message["data"].clone())?),
            _ => return Ok(()),
        };
        let online = online.unwrap_or(false);
        self.view.send_modify(|v| v.host_online = online);
        if online {
            let status = self.status.lock().unwrap().clone();
            self.send(&FromPlayer::Status { status });
            self.send_progress();
            self.flush();
        }
        Ok(())
    }

    fn take(&self, message: ToPlayer) -> Result<()> {
        match message {
            ToPlayer::Game(game) => {
                self.queue().set_note("game", &serde_json::to_string(&game)?)?;
                self.view.send_modify(|v| v.game = Some(game));
            }
            ToPlayer::HostVideo { video } => *self.host_video.lock().unwrap() = Some(video),
            ToPlayer::Splits(splits) => *self.splits.lock().unwrap() = Some(splits),
            ToPlayer::Saved { ids } => {
                self.queue().forget(&ids)?;
                self.view.send_modify(|_| {});
            }
        }
        Ok(())
    }

    fn send(&self, data: &FromPlayer) {
        // Failing is fine: events stay queued, and the status is sent again on connecting.
        let _ = self.link.send(&json!({ "type": "send", "data": data }));
    }

    /// The host may have been closed, or a version that didn't know about this.
    fn send_progress(&self) {
        let latest = self.queue().note("progress");
        if let Some(progress) = latest.and_then(|p| serde_json::from_str(&p).ok()) {
            self.send(&FromPlayer::Progress { progress });
        }
    }

    fn flush(&self) {
        if !self.view.borrow().host_online {
            return;
        }
        let pending = self.queue().pending().unwrap_or_default();
        for events in pending.chunks(BATCH) {
            self.send(&FromPlayer::Events { events: events.to_vec() });
        }
    }
}

impl Sink for Player {
    fn now(&self) -> i64 {
        self.link.now()
    }

    fn game(&self) -> Option<Game> {
        self.view.borrow().game.clone()
    }

    fn host_video(&self) -> Option<Video> {
        *self.host_video.lock().unwrap()
    }

    fn splits(&self) -> Option<Splits> {
        *self.splits.lock().unwrap()
    }

    fn has_unlock(&self, achievement: &str) -> bool {
        self.queue().has_unlock(achievement).unwrap_or(false)
    }

    fn record(&self, events: Vec<Event>) {
        if let Err(e) = self.queue().add(&events) {
            eprintln!("could not save {events:?}: {e:#}");
        }
        self.view.send_modify(|_| {});
        self.flush();
    }

    fn status(&self, status: Status) {
        *self.status.lock().unwrap() = status.clone();
        self.view.send_modify(|_| {});
        self.send(&FromPlayer::Status { status });
    }

    fn progress(&self, progress: Progress) {
        let saved = serde_json::to_string(&progress).map_err(Into::into);
        if let Err(e) = saved.and_then(|text| self.set_note("progress", &text)) {
            eprintln!("could not keep progress: {e:#}");
        }
        self.send(&FromPlayer::Progress { progress });
    }

    fn note(&self, key: &str) -> Option<String> {
        self.queue().note(key)
    }

    fn set_note(&self, key: &str, value: &str) -> Result<()> {
        self.queue().set_note(key, value)
    }

    fn warn(&self, text: &str) {
        (self.notify)(text);
    }
}
