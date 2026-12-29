//! Follows this PC's own game and OBS, for the host and players alike.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use anyhow::Result;
use tokio::sync::{mpsc, watch, Notify};
use tokio::time::{interval, sleep, Instant, MissedTickBehavior};

use crate::obs::{self, Client, NoAnswer, ObsEvent, Setup};
use crate::steam::{self, Schema};
use crate::wire::{Event, Game, Obs, RecordingAction, Status, Video};

const STEAM_POLL: Duration = Duration::from_millis(250);
const GAME_POLL: Duration = Duration::from_secs(2);
const ACCOUNT_POLL: Duration = Duration::from_secs(5);
const OBS_RETRY: Duration = Duration::from_secs(3);
const OBS_CHECK: Duration = Duration::from_secs(10);
const OBS_CHECK_AGAIN: Duration = Duration::from_secs(3);
/// How often time played is reported, and so the most a crash can lose.
const PLAYED_EVERY: i64 = 5 * 60_000;
/// Starting a recording a little after the game is normal.
const WARN_AFTER: Duration = Duration::from_secs(30);
/// Steam stamps unlocks in whole seconds and a little early.
const FRESH_MS: i64 = 15_000;

/// Where everything this PC notices goes.
pub trait Sink: Send + Sync + 'static {
    /// The shared clock.
    fn now(&self) -> i64;
    /// The room's game, once it is known.
    fn game(&self) -> Option<Game>;
    /// What the host records, for players to match.
    fn host_video(&self) -> Option<Video>;
    fn has_unlock(&self, achievement: &str) -> bool;
    /// Saves these together.
    fn record(&self, events: Vec<Event>);
    fn status(&self, status: Status);
    /// Something the player should see even while in the game.
    fn warn(&self, text: &str);
}

/// Things the app's window needs, beyond what the group sees.
#[derive(Default)]
pub struct Agent {
    status: watch::Sender<Status>,
    client: Mutex<Option<Client>>,
    fixable: Mutex<bool>,
    steam_problem: Mutex<Option<String>>,
    recheck: Notify,
}

impl Agent {
    pub fn client(&self) -> Option<Client> {
        self.client.lock().unwrap().clone()
    }

    pub fn fixable(&self) -> bool {
        *self.fixable.lock().unwrap()
    }

    pub fn status(&self) -> Status {
        let mut status = self.status.borrow().clone();
        status.problems.extend(self.steam_problem.lock().unwrap().clone());
        status
    }

    /// Looks at the OBS settings again now instead of at the next check.
    pub fn recheck(&self) {
        self.recheck.notify_one();
    }

    fn update(&self, change: impl FnOnce(&mut Status)) {
        self.status.send_if_modified(|status| {
            let before = status.clone();
            change(status);
            *status != before
        });
    }

    /// Runs until the task is dropped.
    pub async fn run(self: Arc<Self>, sink: Arc<dyn Sink>) {
        let (chapters, unlocked) = mpsc::unbounded_channel();
        tokio::join!(
            self.follow_steam(&*sink, chapters),
            self.follow_game(&*sink),
            self.follow_obs(&*sink, unlocked),
            self.report(&*sink),
            self.remind(&*sink),
        );
    }

    async fn report(&self, sink: &dyn Sink) {
        let mut changes = self.status.subscribe();
        loop {
            changes.mark_unchanged();
            sink.status(self.status());
            if changes.changed().await.is_err() {
                return;
            }
        }
    }

    /// Warns once each time someone plays without recording.
    async fn remind(&self, sink: &dyn Sink) {
        let mut changes = self.status.subscribe();
        let unrecorded = |s: &Status| s.in_game && s.obs != Obs::Recording;
        loop {
            if changes.wait_for(unrecorded).await.is_err() {
                return;
            }
            let recording = changes.wait_for(|s| !unrecorded(s));
            if tokio::time::timeout(WARN_AFTER, recording).await.is_err() {
                sink.warn("You're in the game but OBS isn't recording.");
                let _ = changes.wait_for(|s| !unrecorded(s)).await;
            }
        }
    }

    async fn follow_steam(&self, sink: &dyn Sink, chapters: mpsc::UnboundedSender<String>) {
        let mut watcher: Option<Watcher> = None;
        let mut next_look = Instant::now();
        loop {
            sleep(STEAM_POLL).await;
            let Some(game) = sink.game() else { continue };
            if Instant::now() >= next_look {
                next_look = Instant::now() + ACCOUNT_POLL;
                let problem = look_for_steam(&mut watcher, game.appid).err();
                let problem = problem.map(|e| format!("{e:#}"));
                let changed = {
                    let mut known = self.steam_problem.lock().unwrap();
                    std::mem::replace(&mut *known, problem.clone()) != problem
                };
                if changed {
                    self.status.send_modify(|_| {});
                }
            }
            let Some(watcher) = &mut watcher else { continue };
            let live = std::mem::replace(&mut watcher.primed, true);
            let Some(unlocks) = watcher.poll() else { continue };
            let mut found = Vec::new();
            for (achievement, seconds) in unlocks {
                let unlocked = seconds * 1000;
                if unlocked < game.since || sink.has_unlock(&achievement) {
                    continue;
                }
                let now = sink.now();
                let fresh = live && (now - unlocked).abs() < FRESH_MS;
                // Steam has no time for some very old unlocks.
                found.push(Event::Unlock {
                    at: if fresh || seconds == 0 { now } else { unlocked },
                    achievement: achievement.clone(),
                });
                if fresh {
                    let _ = chapters.send(watcher.schema.name_of(&achievement));
                }
            }
            if !found.is_empty() {
                sink.record(found);
            }
        }
    }

    async fn follow_game(&self, sink: &dyn Sink) {
        let mut playing: Option<i64> = None;
        loop {
            let running = sink.game().is_some_and(|g| steam::is_running(g.appid));
            self.update(|s| s.in_game = running);
            let now = sink.now();
            match playing {
                None if running => playing = Some(now),
                Some(from) if !running || now - from >= PLAYED_EVERY => {
                    sink.record(vec![Event::Played { from, to: now }]);
                    playing = running.then_some(now);
                }
                _ => {}
            }
            sleep(GAME_POLL).await;
        }
    }

    async fn follow_obs(&self, sink: &dyn Sink, mut unlocked: mpsc::UnboundedReceiver<String>) {
        let mut last_file = None;
        loop {
            let problem = match tokio::task::spawn_blocking(obs::prepare).await {
                Ok(Ok(Setup::Ready(access))) => match obs::connect(&access).await {
                    Ok((client, events)) => {
                        *self.client.lock().unwrap() = Some(client.clone());
                        let session = Session { agent: self, sink, client, current: None };
                        last_file = session.run(events, &mut unlocked, last_file).await;
                        *self.client.lock().unwrap() = None;
                        *self.fixable.lock().unwrap() = false;
                        None
                    }
                    Err(e) if e.is::<NoAnswer>() || e.to_string().contains("password") => {
                        eprintln!("could not connect to OBS: {e:#}");
                        Some(e.to_string())
                    }
                    Err(_) => None,
                },
                Ok(Ok(Setup::CloseFirst)) => Some(
                    "Close OBS once and open it again, so this app can connect to it.".to_string(),
                ),
                Ok(Ok(Setup::NotInstalled)) => {
                    Some("OBS was not found. Install it and open it once.".to_string())
                }
                Ok(Err(e)) => Some(format!("Could not set up OBS: {e:#}")),
                Err(e) => Some(e.to_string()),
            };
            self.update(|s| {
                s.obs = Obs::Closed;
                s.recording_since = None;
                s.video = None;
                s.problems = problem.into_iter().collect();
            });
            // Unlocks that arrive while OBS is closed don't belong in a later recording.
            while unlocked.try_recv().is_ok() {}
            sleep(OBS_RETRY).await;
        }
    }
}

fn look_for_steam(watcher: &mut Option<Watcher>, appid: u32) -> Result<()> {
    let steam = steam::find_steam().ok_or_else(|| anyhow::anyhow!("Steam was not found."))?;
    let account = steam::current_account(&steam)
        .ok_or_else(|| anyhow::anyhow!("Log in to Steam so achievements can be read."))?;
    let file = steam::stats_file(&steam, account, appid);
    let schema_file = steam::schema_file(&steam, appid);
    let schema_time = std::fs::metadata(&schema_file).and_then(|m| m.modified()).ok();
    let current = watcher.as_ref().map(|w| (&w.file, w.schema_time));
    if current != Some((&file, schema_time)) || schema_time.is_none() {
        *watcher = None;
        let schema = steam::load_schema(&steam, appid)?;
        *watcher = Some(Watcher { file, schema, schema_time, stamp: None, primed: false });
    }
    Ok(())
}

struct Watcher {
    file: PathBuf,
    schema: Schema,
    schema_time: Option<SystemTime>,
    stamp: Option<(SystemTime, u64)>,
    /// Looked at least once, so whatever shows up next is new. The file may not exist yet.
    primed: bool,
}

impl Watcher {
    /// Every unlock in the file, if it changed since the last call.
    fn poll(&mut self) -> Option<BTreeMap<String, i64>> {
        let meta = std::fs::metadata(&self.file).ok()?;
        let stamp = (meta.modified().ok()?, meta.len());
        if self.stamp == Some(stamp) {
            return None;
        }
        // Steam may be halfway through writing. The stamp stays old, so the next poll retries.
        let unlocks = self.schema.unlocks(&std::fs::read(&self.file).ok()?).ok()?;
        self.stamp = Some(stamp);
        Some(unlocks)
    }
}

/// One connection to OBS.
struct Session<'a> {
    agent: &'a Agent,
    sink: &'a dyn Sink,
    client: Client,
    current: Option<PathBuf>,
}

impl Session<'_> {
    /// Returns the file that was being recorded when OBS went away.
    async fn run(
        mut self,
        mut events: obs::Events,
        unlocked: &mut mpsc::UnboundedReceiver<String>,
        last_file: Option<PathBuf>,
    ) -> Option<PathBuf> {
        self.agent.update(|s| {
            s.obs = Obs::Idle;
            s.problems.clear();
        });
        let running = self.client.running().await.unwrap_or_else(|e| {
            eprintln!("could not ask OBS about a running recording: {e:#}");
            None
        });
        if let Some(running) = running {
            let at = self.sink.now() - running.elapsed_ms;
            // Only this app lost touch, and the start is already logged.
            if last_file.as_ref() != Some(&running.path) {
                self.record(&running.path, RecordingAction::Start, at, true);
            }
            self.begin(running.path, at);
        }
        let mut check = interval(OBS_CHECK);
        check.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    Some((arrived, event)) => {
                        self.handle(event, self.sink.now() - (crate::now_ms() - arrived));
                        check.reset_immediately();
                    }
                    None => break,
                },
                Some(name) = unlocked.recv() => {
                    if self.current.is_some() {
                        if let Err(e) = self.client.add_chapter(&name).await {
                            eprintln!("no chapter marker for {name}: {e:#}");
                        }
                    }
                }
                _ = self.agent.recheck.notified() => check.reset_immediately(),
                _ = check.tick() => match self.client.check(self.sink.host_video()).await {
                    Ok(found) => {
                        *self.agent.fixable.lock().unwrap() = found.fixable;
                        self.agent.update(|s| {
                            s.video = found.video;
                            s.problems = found.problems;
                        });
                    }
                    Err(e) => {
                        eprintln!("could not check OBS: {e:#}");
                        // Leaving during a recording would log it as a crash.
                        if e.is::<NoAnswer>() && self.current.is_none() {
                            break;
                        }
                        check.reset_after(OBS_CHECK_AGAIN);
                    }
                }
            }
        }
        // OBS always reports a normal stop, so silence means it crashed.
        if let Some(path) = &self.current {
            self.record(path, RecordingAction::Crash, self.sink.now(), false);
            self.finished(path);
        }
        self.current
    }

    fn handle(&mut self, event: ObsEvent, at: i64) {
        match event {
            ObsEvent::Started(path) => {
                self.record(&path, RecordingAction::Start, at, false);
                self.begin(path, at);
            }
            ObsEvent::Split(path) => {
                self.record(&path, RecordingAction::Split, at, false);
                if let Some(done) = self.current.replace(path) {
                    self.finished(&done);
                }
            }
            ObsEvent::Stopped => {
                if let Some(path) = self.current.take() {
                    self.record(&path, RecordingAction::Stop, at, false);
                    self.finished(&path);
                }
                self.agent.update(|s| {
                    s.obs = Obs::Idle;
                    s.recording_since = None;
                });
            }
        }
    }

    fn begin(&mut self, path: PathBuf, at: i64) {
        self.current = Some(path);
        self.agent.update(|s| {
            s.obs = Obs::Recording;
            s.recording_since = Some(at);
        });
    }

    fn record(&self, path: &Path, action: RecordingAction, at: i64, rough: bool) {
        self.sink.record(vec![Event::Recording { file: file_name(path), action, at, rough }]);
    }

    fn finished(&self, path: &Path) {
        if let Ok(meta) = std::fs::metadata(path) {
            self.sink.record(vec![Event::File { file: file_name(path), size: meta.len() }]);
        }
    }
}

/// OBS uses forward slashes on Windows too.
fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}
