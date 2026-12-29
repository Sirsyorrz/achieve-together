//! The connection to the relay, shared by the host's and the players' side.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio::time::{interval, sleep, timeout, Instant, MissedTickBehavior};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{self, http::HeaderValue, Message};

use crate::now_ms;

const PING_EVERY: Duration = Duration::from_secs(20);
const DEAD_AFTER: Duration = Duration::from_secs(45);
const MAX_RETRY: Duration = Duration::from_secs(30);
/// Clock samples come in quick bursts, and the one with the shortest round trip wins.
const CLOCK_BURST: usize = 8;
const CLOCK_GAP: Duration = Duration::from_millis(250);
const CLOCK_EVERY: Duration = Duration::from_secs(300);
/// The relay's close code when the same person connects again.
const REPLACED: u16 = 4001;

pub enum Change {
    Message(Value),
    /// Why, in plain words, if it's something the user should know.
    Down(Option<String>),
}

pub struct Link {
    outbox: Mutex<Option<mpsc::UnboundedSender<Value>>>,
    /// Shared clock minus this PC's clock.
    offset: AtomicI64,
    stopped: AtomicBool,
}

enum End {
    Lost(anyhow::Error),
    Refused(String),
    Replaced,
}

impl<E: Into<anyhow::Error>> From<E> for End {
    fn from(e: E) -> Self {
        Self::Lost(e.into())
    }
}

impl Link {
    pub fn new(offset: i64) -> Self {
        Self {
            outbox: Mutex::new(None),
            offset: AtomicI64::new(offset),
            stopped: AtomicBool::new(false),
        }
    }

    pub fn offset(&self) -> i64 {
        self.offset.load(Ordering::Relaxed)
    }

    /// The time on the clock everyone in the room shares.
    pub fn now(&self) -> i64 {
        now_ms() + self.offset()
    }

    pub fn send(&self, message: &impl Serialize) -> Result<()> {
        let message = serde_json::to_value(message)?;
        let outbox = self.outbox.lock().unwrap();
        let sent = outbox.as_ref().and_then(|o| o.send(message).ok());
        sent.context("Not connected right now, try again in a moment.")
    }

    /// Stays connected until the task is dropped. `on_change` hears everything but clock replies.
    pub async fn run(&self, url: &str, auth: &str, on_change: impl Fn(Change)) {
        let mut retry = Duration::from_secs(1);
        while !self.stopped.load(Ordering::Relaxed) {
            let started = Instant::now();
            let end = self.connect(url, auth, &on_change).await;
            *self.outbox.lock().unwrap() = None;
            if started.elapsed() > MAX_RETRY {
                retry = Duration::from_secs(1);
            }
            match end {
                End::Lost(e) => {
                    eprintln!("relay connection lost: {e:#}");
                    on_change(Change::Down(None));
                }
                End::Refused(reason) => {
                    on_change(Change::Down(Some(reason)));
                    retry = MAX_RETRY;
                }
                End::Replaced => {
                    let reason =
                        "This room was opened somewhere else. Restart the app to use it here.";
                    on_change(Change::Down(Some(reason.into())));
                    // Reconnecting would throw the other one out, and so on forever.
                    self.stopped.store(true, Ordering::Relaxed);
                }
            }
            sleep(retry).await;
            retry = (retry * 2).min(MAX_RETRY);
        }
    }

    async fn connect(&self, url: &str, auth: &str, on_change: &impl Fn(Change)) -> End {
        match self.session(url, auth, on_change).await {
            Ok(never) => match never {},
            Err(end) => end,
        }
    }

    async fn session(
        &self,
        url: &str,
        auth: &str,
        on_change: &impl Fn(Change),
    ) -> Result<std::convert::Infallible, End> {
        let mut request = url.replacen("http", "ws", 1).into_client_request()?;
        let auth = HeaderValue::from_str(&format!("achieve, {auth}"))?;
        request.headers_mut().insert("Sec-WebSocket-Protocol", auth);
        let connecting = tokio_tungstenite::connect_async(request);
        let (socket, _) = match timeout(Duration::from_secs(15), connecting).await? {
            Ok(connected) => connected,
            Err(tungstenite::Error::Http(response)) if response.status().is_client_error() => {
                let body = response.body().as_deref().unwrap_or_default();
                return Err(End::Refused(explain(body)));
            }
            Err(e) => return Err(e.into()),
        };
        let (mut sink, mut stream) = socket.split();
        let (outbox, mut outgoing) = mpsc::unbounded_channel();
        *self.outbox.lock().unwrap() = Some(outbox);

        let mut ping = interval(PING_EVERY);
        ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut last_heard = Instant::now();
        let mut samples: Vec<(i64, i64)> = Vec::new();
        let mut next_sample = Instant::now();

        loop {
            tokio::select! {
                incoming = stream.next() => {
                    last_heard = Instant::now();
                    match incoming.context("the relay closed the connection")?? {
                        Message::Text(text) if text == "pong" => {}
                        Message::Text(text) => {
                            let received = now_ms();
                            let message: Value = serde_json::from_str(&text)?;
                            if message["type"] != "time" {
                                on_change(Change::Message(message));
                                continue;
                            }
                            let (Some(sent), Some(server)) =
                                (message["sent"].as_i64(), message["server"].as_i64())
                            else { continue };
                            samples.push((received - sent, server - (sent + received) / 2));
                            if samples.len() == CLOCK_BURST {
                                let (_, offset) = samples.iter().min().copied().unwrap_or_default();
                                self.offset.store(offset, Ordering::Relaxed);
                                samples.clear();
                                next_sample = Instant::now() + CLOCK_EVERY;
                            }
                        }
                        Message::Close(Some(frame)) if u16::from(frame.code) == REPLACED => {
                            return Err(End::Replaced);
                        }
                        Message::Close(_) => {
                            return Err(anyhow::anyhow!("the relay closed the connection").into());
                        }
                        _ => {}
                    }
                }
                Some(message) = outgoing.recv() => {
                    sink.send(Message::text(message.to_string())).await?;
                }
                _ = tokio::time::sleep_until(next_sample) => {
                    let sent = json!({ "type": "time", "sent": now_ms() });
                    sink.send(Message::text(sent.to_string())).await?;
                    next_sample = Instant::now() + CLOCK_GAP;
                }
                _ = ping.tick() => {
                    if last_heard.elapsed() > DEAD_AFTER {
                        return Err(tungstenite::Error::ConnectionClosed.into());
                    }
                    sink.send(Message::text("ping")).await?;
                }
            }
        }
    }
}

fn explain(body: &[u8]) -> String {
    let error: Value = serde_json::from_slice(body).unwrap_or_default();
    match error["error"].as_str().unwrap_or_default() {
        "no-such-room" => "There is no room with this code.",
        "removed" => "The host removed you from this room.",
        "locked" => "The host locked this room, so new players can't join.",
        "room-full" => "This room is full.",
        "wrong-key" => "This PC is not the host of this room.",
        "slow-down" => "Too many attempts, trying again shortly.",
        "bad-name" => "Your name can be up to 32 characters.",
        _ => "The room refused the connection. Try updating the app.",
    }
    .into()
}

/// Checks the parts of a name the relay would refuse, before anything is saved.
pub fn check_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.encode_utf16().count() > 32 {
        bail!("Enter a name of up to 32 characters.");
    }
    Ok(name.into())
}

pub fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}
