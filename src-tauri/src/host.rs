//! Runs a room: takes in what players send, saves it and keeps every board current.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use tokio::sync::{mpsc, watch};
use tokio::time::{interval, sleep, timeout, MissedTickBehavior};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{self, http::HeaderValue, Message};

use crate::board::{self, Board, Live};
use crate::relay::{self, Incoming, Outgoing, Settings};
use crate::steam::Schema;
use crate::store::{Mode, Room, Store, HOST};
use crate::wire::{FromPlayer, Queued, Status, ToPlayer};

const PING_EVERY: Duration = Duration::from_secs(20);
const DEAD_AFTER: Duration = Duration::from_secs(45);
const MAX_RETRY: Duration = Duration::from_secs(30);
/// Bursts of changes reach shared boards as one update.
const BOARD_DELAY: Duration = Duration::from_millis(250);

pub struct Host {
    relay_url: String,
    store: Mutex<Store>,
    live: Mutex<Live>,
    changed: watch::Sender<()>,
    outbox: Mutex<Option<mpsc::UnboundedSender<Outgoing>>>,
}

impl Host {
    /// Reopens the room in `store`, or creates one if it is empty.
    pub async fn open(
        mut store: Store,
        relay_url: &str,
        appid: u32,
        schema: &Schema,
        host_name: &str,
    ) -> Result<Arc<Self>> {
        match store.room()? {
            Some(room) if room.appid != appid => {
                bail!("this file already holds a room for {}", room.game)
            }
            Some(_) => store.upsert_player(HOST, host_name)?,
            None => {
                let created = relay::create_room(relay_url).await?;
                let room = Room {
                    code: created.code,
                    host_key: created.host_key,
                    appid,
                    game: schema.game.clone(),
                    created_at: crate::now_ms(),
                    mode: Mode::Any,
                    count_earlier: true,
                };
                store.create_room(&room, host_name)?;
            }
        }
        store.sync_achievements(schema.achievements())?;
        Ok(Arc::new(Self {
            relay_url: relay_url.to_string(),
            store: Mutex::new(store),
            live: Mutex::default(),
            changed: watch::Sender::new(()),
            outbox: Mutex::new(None),
        }))
    }

    fn store(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap()
    }

    fn live(&self) -> MutexGuard<'_, Live> {
        self.live.lock().unwrap()
    }

    fn notify(&self) {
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

    pub fn set_options(&self, mode: Mode, count_earlier: bool) -> Result<()> {
        self.store().set_options(mode, count_earlier)?;
        self.notify();
        Ok(())
    }

    pub fn set_excluded(&self, ids: &[String], excluded: bool) -> Result<()> {
        self.store().set_excluded(ids, excluded)?;
        self.notify();
        Ok(())
    }

    /// Room controls live on the relay, which answers with the new settings.
    pub fn set_locked(&self, locked: bool) -> Result<()> {
        if !locked {
            return self.send(Outgoing::Unlock);
        }
        let players = self.store().players()?;
        let known = players.into_iter().filter(|p| !p.removed && p.id != HOST).map(|p| p.id);
        self.send(Outgoing::Lock { allow: known.collect() })
    }

    pub fn set_removed(&self, id: String, removed: bool) -> Result<()> {
        if id == HOST {
            bail!("the host can't be removed");
        }
        self.send(if removed { Outgoing::Remove { id } } else { Outgoing::Restore { id } })
    }

    pub fn set_shared(&self, on: bool) -> Result<()> {
        self.send(Outgoing::Share { on })
    }

    /// Saves events from the host's own game and OBS.
    pub fn save_own(&self, events: &[Queued]) -> Result<()> {
        self.save(HOST, events)
    }

    pub fn set_own_status(&self, status: Status) {
        self.live().online.insert(HOST.into(), status);
        self.notify();
    }

    fn save(&self, player: &str, events: &[Queued]) -> Result<()> {
        self.store().save_events(player, events)?;
        self.notify();
        Ok(())
    }

    fn send(&self, message: Outgoing) -> Result<()> {
        let outbox = self.outbox.lock().unwrap();
        let sent = outbox.as_ref().and_then(|o| o.send(message).ok());
        sent.context("not connected to the relay, try again in a moment")
    }

    fn send_data(&self, to: &str, data: &impl Serialize) -> Result<()> {
        self.send(Outgoing::Send { to: to.into(), data: serde_json::to_value(data)? })
    }

    fn handle(&self, message: Incoming) -> Result<()> {
        match message {
            Incoming::Welcome { players, settings } => {
                {
                    let mut live = self.live();
                    live.connected = true;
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
            Incoming::Message { from, data } => {
                let Ok(message) = serde_json::from_value::<FromPlayer>(data) else {
                    eprintln!("ignored a message from {from}, is their app a newer version?");
                    return Ok(());
                };
                match message {
                    FromPlayer::Events { events } => {
                        self.save(&from, &events)?;
                        let ids = events.into_iter().map(|e| e.id).collect();
                        self.send_data(&from, &ToPlayer::Saved { ids })?;
                    }
                    FromPlayer::Status { status } => {
                        self.live().online.insert(from, status);
                    }
                }
            }
            // A player or viewer can leave just before something is sent to them.
            Incoming::Error { error } if error == "unknown-target" => return Ok(()),
            Incoming::Error { error } => eprintln!("relay: {error}"),
        }
        self.notify();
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
        let room = self.store().room()?.context("no room yet")?;
        self.send_data(&player.id, &ToPlayer::Game { appid: room.appid, name: room.game })
    }

    /// Stays connected to the relay until the app closes.
    pub async fn run(self: Arc<Self>) {
        let mut retry = Duration::from_secs(1);
        loop {
            let result = self.connect().await;
            if self.live().connected {
                retry = Duration::from_secs(1);
            }
            *self.outbox.lock().unwrap() = None;
            {
                let mut live = self.live();
                live.connected = false;
                live.online.retain(|id, _| id == HOST);
            }
            self.notify();
            if let Err(e) = result {
                eprintln!("relay connection lost: {e:#}");
            }
            sleep(retry).await;
            retry = (retry * 2).min(MAX_RETRY);
        }
    }

    async fn connect(&self) -> Result<()> {
        let room = self.store().room()?.context("no room yet")?;
        let url = format!("{}/rooms/{}/ws", self.relay_url.replacen("http", "ws", 1), room.code);
        let mut request = url.into_client_request()?;
        let auth = HeaderValue::from_str(&format!("achiv, host.{}", room.host_key))?;
        request.headers_mut().insert("Sec-WebSocket-Protocol", auth);
        let (socket, _) =
            timeout(Duration::from_secs(15), tokio_tungstenite::connect_async(request)).await??;
        let (mut sink, mut stream) = socket.split();

        let (outbox, mut outgoing) = mpsc::unbounded_channel();
        *self.outbox.lock().unwrap() = Some(outbox);
        let mut changes = self.changes();
        let mut ping = interval(PING_EVERY);
        ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut last_heard = tokio::time::Instant::now();
        let mut board_due = None;

        loop {
            tokio::select! {
                incoming = stream.next() => {
                    last_heard = tokio::time::Instant::now();
                    match incoming.context("the relay closed the connection")?? {
                        Message::Text(text) if text == "pong" => {}
                        Message::Text(text) => match serde_json::from_str(&text) {
                            Ok(message) => self.handle(message)?,
                            Err(e) => eprintln!("unexpected message from the relay: {e}"),
                        },
                        Message::Close(frame) => {
                            let reason = frame.map(|f| f.reason.to_string()).unwrap_or_default();
                            bail!("the relay closed the connection {reason}");
                        }
                        _ => {}
                    }
                }
                Some(message) = outgoing.recv() => {
                    sink.send(Message::text(serde_json::to_string(&message)?)).await?;
                }
                _ = ping.tick() => {
                    if last_heard.elapsed() > DEAD_AFTER {
                        return Err(tungstenite::Error::ConnectionClosed.into());
                    }
                    sink.send(Message::text("ping")).await?;
                }
                Ok(()) = changes.changed() => {
                    if self.live().link.is_some() && board_due.is_none() {
                        board_due = Some(tokio::time::Instant::now() + BOARD_DELAY);
                    }
                }
                () = async { tokio::time::sleep_until(board_due.unwrap()).await },
                    if board_due.is_some() =>
                {
                    board_due = None;
                    self.send_data("viewers", &self.board()?.shared())?;
                }
            }
        }
    }
}
