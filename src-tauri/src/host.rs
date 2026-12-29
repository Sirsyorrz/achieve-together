//! Runs a room: takes in what players send, saves it and keeps every board current.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::watch;
use tokio::time::sleep;

use crate::agent::Sink;
use crate::board::{self, Board, Live};
use crate::invite::RelayLink;
use crate::link::{Change, Link};
use crate::progress::{self, Progress};
use crate::relay::{self, Incoming, Outgoing, Settings};
use crate::steam::Schema;
use crate::store::{Mode, Room, Store, HOST};
use crate::timeline;
use crate::wire::{Event, FromPlayer, Game, Obs, Queued, Splits, Status, ToPlayer, Video};
use crate::Notify;

/// Bursts of changes reach shared boards as one update.
const BOARD_DELAY: Duration = Duration::from_millis(250);

pub struct Host {
    relay_url: String,
    room: Room,
    /// Where the Resolve script finds the recording log, even while the app is closed.
    sync_file: PathBuf,
    store: Mutex<Store>,
    live: Mutex<Live>,
    /// What this PC recorded at when OBS was last open.
    video: Mutex<Option<Video>>,
    splits: Mutex<Option<Splits>>,
    changed: watch::Sender<()>,
    link: Link,
    notify: Notify,
}

/// Makes a new room on the relay and saves it in `store`.
pub async fn create(
    store: &mut Store,
    relay: &RelayLink,
    appid: u32,
    schema: &Schema,
    game: &str,
    host_name: &str,
    count_existing: bool,
) -> Result<()> {
    let created = relay::create_room(relay).await?;
    let room = Room {
        code: created.code,
        host_key: created.host_key,
        appid,
        game: game.into(),
        created_at: created.created_at,
        since: if count_existing { 0 } else { created.created_at },
        mode: Mode::Any,
        combined: false,
    };
    store.create_room(&room, host_name)?;
    store.sync_achievements(schema.achievements())
}

impl Host {
    pub fn open(
        mut store: Store,
        relay_url: &str,
        schema: Option<&Schema>,
        host_name: &str,
        sync_file: PathBuf,
        notify: Notify,
    ) -> Result<Arc<Self>> {
        let room = store.room()?.context("This file has no room in it.")?;
        store.upsert_player(HOST, host_name)?;
        // Picks up achievements added by a game update.
        if let Some(schema) = schema {
            store.sync_achievements(schema.achievements())?;
        }
        // Whether OBS still records isn't known yet, but the status will tell.
        let splits = host_splits(&store, false)?;
        Ok(Arc::new(Self {
            relay_url: relay_url.to_string(),
            room,
            sync_file,
            store: Mutex::new(store),
            live: Mutex::default(),
            video: Mutex::default(),
            splits: Mutex::new(splits),
            changed: watch::Sender::new(()),
            link: Link::new(0),
            notify,
        }))
    }

    fn store(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap()
    }

    fn live(&self) -> MutexGuard<'_, Live> {
        self.live.lock().unwrap()
    }

    fn changed(&self) {
        self.changed.send_replace(());
    }

    /// Wakes whenever the board changed.
    pub fn changes(&self) -> watch::Receiver<()> {
        self.changed.subscribe()
    }

    pub fn board(&self) -> Result<Board> {
        let live = self.live().clone();
        board::build(&self.store(), &live, &self.relay_url)
    }

    /// Runs `read` on the room's saved data.
    pub fn with_store<T>(&self, read: impl FnOnce(&Store) -> Result<T>) -> Result<T> {
        read(&self.store())
    }

    pub fn room(&self) -> &Room {
        &self.room
    }

    pub fn set_mode(&self, mode: Mode) -> Result<()> {
        self.store().set_mode(mode)?;
        self.recount()
    }

    pub fn set_combined(&self, on: bool) -> Result<()> {
        self.store().set_combined(on)?;
        self.recount()
    }

    fn save_progress(&self, player: &str, progress: &Progress) -> Result<()> {
        self.store().save_progress(player, progress)?;
        self.recount()
    }

    fn recount(&self) -> Result<()> {
        progress::refresh(&mut self.store(), self.link.now())?;
        self.changed();
        Ok(())
    }

    pub fn set_excluded(&self, ids: &[String], excluded: bool) -> Result<()> {
        self.store().set_excluded(ids, excluded)?;
        self.changed();
        Ok(())
    }

    pub fn set_rarity(&self, list: &[(String, f64)]) -> Result<()> {
        self.store().set_rarity(list)?;
        self.changed();
        Ok(())
    }

    /// Room controls live on the relay, which answers with the new settings.
    pub fn set_locked(&self, locked: bool) -> Result<()> {
        if !locked {
            return self.link.send(&Outgoing::Unlock);
        }
        let players = self.store().players()?;
        let known = players.into_iter().filter(|p| !p.removed && p.id != HOST).map(|p| p.id);
        self.link.send(&Outgoing::Lock { allow: known.collect() })
    }

    pub fn set_removed(&self, id: String, removed: bool) -> Result<()> {
        if id == HOST {
            bail!("The host can't be removed.");
        }
        self.link.send(&if removed { Outgoing::Remove { id } } else { Outgoing::Restore { id } })
    }

    pub fn set_shared(&self, on: bool) -> Result<()> {
        self.link.send(&Outgoing::Share { on })
    }

    fn save(&self, player: &str, events: &[Queued]) -> Result<()> {
        self.store().save_events(player, events)?;
        self.changed();
        Ok(())
    }

    fn send_data(&self, to: &str, data: &impl Serialize) -> Result<()> {
        self.link.send(&Outgoing::Send { to: to.into(), data: serde_json::to_value(data)? })
    }

    fn handle(&self, message: Value) -> Result<()> {
        match serde_json::from_value(message)? {
            Incoming::Welcome { players, settings } => {
                {
                    let mut live = self.live();
                    live.connected = true;
                    live.problem = None;
                    live.online.retain(|id, _| id == HOST);
                }
                self.apply(settings)?;
                for player in players {
                    self.joined(player)?;
                }
            }
            Incoming::Settings { settings } => self.apply(settings)?,
            Incoming::Joined(player) => self.joined(player)?,
            Incoming::Left(player) => {
                self.live().online.remove(&player.id);
            }
            Incoming::Viewer { id } => return self.send_data(&id, &self.board()?.shared()),
            Incoming::Message { from, data } => match serde_json::from_value(data) {
                Ok(FromPlayer::Events { events }) => {
                    self.save(&from, &events)?;
                    let ids = events.into_iter().map(|e| e.id).collect();
                    return self.send_data(&from, &ToPlayer::Saved { ids });
                }
                Ok(FromPlayer::Status { status }) => {
                    self.live().online.insert(from, status);
                }
                Ok(FromPlayer::Progress { progress }) => {
                    return self.save_progress(&from, &progress);
                }
                Err(e) => {
                    eprintln!("ignored a message from {from}, is their app a newer version? {e}");
                    return Ok(());
                }
            },
            // A player or viewer can leave just before something is sent to them.
            Incoming::Error { error } if error == "unknown-target" => return Ok(()),
            Incoming::Error { error } => eprintln!("relay: {error}"),
        }
        self.changed();
        Ok(())
    }

    fn apply(&self, settings: Settings) -> Result<()> {
        self.store().set_removed(&settings.removed)?;
        let mut live = self.live();
        live.locked = settings.locked;
        live.link = settings.link;
        Ok(())
    }

    fn joined(&self, player: relay::Member) -> Result<()> {
        self.store().upsert_player(&player.id, &player.name)?;
        self.live().online.entry(player.id.clone()).or_default();
        self.send_data(&player.id, &ToPlayer::Game(self.game_info()))?;
        let splits = *self.splits.lock().unwrap();
        if let Some(splits) = splits {
            self.send_data(&player.id, &ToPlayer::Splits(splits))?;
        }
        let video = *self.video.lock().unwrap();
        video.map_or(Ok(()), |video| self.send_data(&player.id, &ToPlayer::HostVideo { video }))
    }

    fn refresh_splits(&self) {
        if let Err(e) = self.update_splits() {
            eprintln!("could not work out when to split recordings: {e:#}");
        }
    }

    fn update_splits(&self) -> Result<()> {
        let recording = self.live().online.get(HOST).is_some_and(|s| s.obs == Obs::Recording);
        let splits = {
            let store = self.store();
            let splits = host_splits(&store, recording)?;
            store.set_note("splits", &serde_json::to_string(&splits)?)?;
            splits
        };
        let before = std::mem::replace(&mut *self.splits.lock().unwrap(), splits);
        if let Some(splits) = splits.filter(|_| splits != before) {
            // While offline this fails, but everyone gets it when they connect.
            let _ = self.send_data("players", &ToPlayer::Splits(splits));
        }
        Ok(())
    }

    fn game_info(&self) -> Game {
        Game { appid: self.room.appid, name: self.room.game.clone(), since: self.room.since }
    }

    fn change(&self, change: Change) {
        match change {
            Change::Message(message) => {
                if let Err(e) = self.handle(message) {
                    eprintln!("could not handle a message: {e:#}");
                }
            }
            Change::Down(problem) => {
                {
                    let mut live = self.live();
                    live.connected = false;
                    live.problem = problem;
                    live.online.retain(|id, _| id == HOST);
                }
                self.changed();
            }
        }
    }

    /// Runs the room until the task is dropped.
    pub async fn run(self: Arc<Self>) {
        let url = format!("{}/rooms/{}/ws", self.relay_url, self.room.code);
        let auth = format!("host.{}", self.room.host_key);
        tokio::join!(self.link.run(&url, &auth, |change| self.change(change)), self.publish());
    }

    fn write_sync_file(&self) -> Result<()> {
        let data = serde_json::to_vec(&timeline::sync_log(&self.store())?)?;
        if std::fs::read(&self.sync_file).is_ok_and(|old| old == data) {
            return Ok(());
        }
        let temporary = self.sync_file.with_extension("new");
        std::fs::write(&temporary, data)?;
        Ok(std::fs::rename(&temporary, &self.sync_file)?)
    }

    /// Keeps the shared board and the Resolve file current.
    async fn publish(&self) {
        let mut changes = self.changes();
        changes.mark_changed();
        while changes.changed().await.is_ok() {
            sleep(BOARD_DELAY).await;
            changes.borrow_and_update();
            if let Err(e) = self.write_sync_file() {
                eprintln!("could not write {}: {e:#}", self.sync_file.display());
            }
            let shared = {
                let live = self.live();
                live.connected && live.link.is_some()
            };
            if !shared {
                continue;
            }
            // Viewers get the current board when they connect, so a miss here fixes itself.
            if let Err(e) = self.board().and_then(|b| self.send_data("viewers", &b.shared())) {
                eprintln!("could not update the shared board: {e:#}");
            }
        }
    }
}

fn host_splits(store: &Store, recording: bool) -> Result<Option<Splits>> {
    let known = store.note("splits").and_then(|s| serde_json::from_str(&s).ok()).flatten();
    Ok(timeline::splits(&timeline::recordings(&store.recordings()?), known, recording))
}

/// The host's own game and OBS go straight into the file.
impl Sink for Host {
    fn now(&self) -> i64 {
        self.link.now()
    }

    fn game(&self) -> Option<Game> {
        Some(self.game_info())
    }

    /// The others match the host, not the other way round.
    fn host_video(&self) -> Option<Video> {
        None
    }

    fn splits(&self) -> Option<Splits> {
        *self.splits.lock().unwrap()
    }

    fn has_unlock(&self, achievement: &str) -> bool {
        self.store().has_unlock(HOST, achievement).unwrap_or(false)
    }

    fn record(&self, events: Vec<Event>) {
        let recording = events.iter().any(|e| matches!(e, Event::Recording { .. }));
        let queued: Vec<_> =
            events.into_iter().map(|event| Queued { id: crate::random_hex(8), event }).collect();
        if let Err(e) = self.save(HOST, &queued) {
            eprintln!("could not save {queued:?}: {e:#}");
        }
        if recording {
            self.refresh_splits();
        }
    }

    fn status(&self, status: Status) {
        if let Some(video) = status.video {
            if self.video.lock().unwrap().replace(video) != Some(video) {
                // While offline this fails, but everyone gets it when they connect.
                let _ = self.send_data("players", &ToPlayer::HostVideo { video });
            }
        }
        let obs = status.obs;
        let before = self.live().online.insert(HOST.into(), status);
        if before.is_none_or(|b| b.obs != obs) {
            self.refresh_splits();
        }
        self.changed();
    }

    fn progress(&self, progress: Progress) {
        if let Err(e) = self.save_progress(HOST, &progress) {
            eprintln!("could not save progress: {e:#}");
        }
    }

    fn note(&self, key: &str) -> Option<String> {
        self.store().note(key)
    }

    fn set_note(&self, key: &str, value: &str) -> Result<()> {
        self.store().set_note(key, value)
    }

    fn warn(&self, text: &str) {
        (self.notify)(text);
    }
}
