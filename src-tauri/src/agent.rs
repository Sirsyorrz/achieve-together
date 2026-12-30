//! Follows this PC's own game and OBS, for the host and players alike.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch, Notify};
use tokio::time::{interval, sleep, Instant, MissedTickBehavior};

use crate::card_shop::{self, File, Save};
use crate::naming::{self, Names};
use crate::obs::{self, Client, NoAnswer, ObsEvent, Setup};
use crate::progress::{Progress, CARD_SHOP};
use crate::source_record::{self, Active, Filter, Watch};
use crate::steam::{self, Schema};
use crate::wire::{Event, Game, Obs, RecordingAction, Splits, Status, Video};

const STEAM_POLL: Duration = Duration::from_millis(250);
const GAME_POLL: Duration = Duration::from_secs(2);
const ACCOUNT_POLL: Duration = Duration::from_secs(5);
const SAVE_POLL: Duration = Duration::from_secs(5);
/// Leaves a save alone until the game is surely done writing it.
const SAVE_SETTLE: Duration = Duration::from_secs(10);
const OBS_RETRY: Duration = Duration::from_secs(3);
const OBS_CHECK: Duration = Duration::from_secs(10);
const OBS_CHECK_AGAIN: Duration = Duration::from_secs(3);
const SPLIT_POLL: Duration = Duration::from_millis(250);
/// Hearing about a split time later than this, it's too late to line up with the others.
const SPLIT_LATE_MS: i64 = 30_000;
/// How often Source Record is looked at, which doesn't say when anything happens.
const SOURCE_POLL: Duration = Duration::from_millis(500);
/// How long after OBS's own recording Source Record may start, if it follows it.
const SOURCE_START: Duration = Duration::from_secs(3);
const NAME_POLL: Duration = Duration::from_secs(5);
/// Files that stay missing this long are only looked for now and then.
const NAME_PATIENCE: i64 = 10 * 60_000;
const NAME_RETRY: Duration = Duration::from_secs(10 * 60);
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
    /// When to go on in a new file, once the host has recorded.
    fn splits(&self) -> Option<Splits>;
    fn has_unlock(&self, achievement: &str) -> bool;
    /// Saves these together.
    fn record(&self, events: Vec<Event>);
    fn status(&self, status: Status);
    /// What this player's save adds to the group.
    fn progress(&self, progress: Progress);
    /// Small things to remember for this room.
    fn note(&self, key: &str) -> Option<String>;
    fn set_note(&self, key: &str, value: &str) -> Result<()>;
    /// Something the player should see even while in the game.
    fn warn(&self, text: &str);
}

/// Which of this player's shops counts for the room.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Shops {
    /// The ones that were there before the room.
    old: Vec<String>,
    counted: Option<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ShopView {
    pub counted: String,
    /// The shop being played, if it is a different one.
    pub other: Option<String>,
}

/// Things the app's window needs, beyond what the group sees.
#[derive(Default)]
pub struct Agent {
    player: String,
    /// Whether to put the player's name in recording file names without being asked.
    name_files: AtomicBool,
    names: Mutex<Names>,
    status: watch::Sender<Status>,
    client: Mutex<Option<Client>>,
    fixable: Mutex<bool>,
    steam_problem: Mutex<Option<String>>,
    recheck: Notify,
    shop: Mutex<Option<ShopView>>,
    switch_shop: Notify,
}

impl Agent {
    pub fn new(player: &str, name_files: bool) -> Self {
        Self { player: player.into(), name_files: name_files.into(), ..Self::default() }
    }

    pub fn set_name_files(&self, on: bool) {
        self.name_files.store(on, Ordering::Relaxed);
    }

    fn change_names(&self, sink: &dyn Sink, change: impl FnOnce(&mut Names)) {
        let mut names = self.names.lock().unwrap();
        let before = names.clone();
        change(&mut names);
        if *names == before {
            return;
        }
        let saved = serde_json::to_string(&*names).map_err(Into::into);
        if let Err(e) = saved.and_then(|text| sink.set_note("names", &text)) {
            eprintln!("could not remember which files to rename: {e:#}");
        }
    }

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

    pub fn shop(&self) -> Option<ShopView> {
        self.shop.lock().unwrap().clone()
    }

    /// Counts the shop being played now instead of the one before.
    pub fn switch_shop(&self) {
        self.switch_shop.notify_one();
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
        let names = sink.note("names").and_then(|n| serde_json::from_str(&n).ok());
        *self.names.lock().unwrap() = names.unwrap_or_default();
        let (chapters, unlocked) = mpsc::unbounded_channel();
        tokio::join!(
            self.follow_steam(&*sink, chapters),
            self.follow_game(&*sink),
            self.follow_saves(&*sink),
            self.follow_obs(&*sink, unlocked),
            self.name_finished(&*sink),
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

    async fn follow_saves(&self, sink: &dyn Sink) {
        let mut seen: Option<File> = None;
        loop {
            let switch = tokio::select! {
                () = sleep(SAVE_POLL) => false,
                () = self.switch_shop.notified() => true,
            };
            if sink.game().is_none_or(|g| g.appid != CARD_SHOP) {
                continue;
            }
            let known = sink.note("shops").and_then(|s| serde_json::from_str(&s).ok());
            let (last, first_look) = (if switch { None } else { seen.clone() }, known.is_none());
            let look = move || look_for_saves(last.as_ref(), first_look);
            let Ok(Some(found)) = tokio::task::spawn_blocking(look).await else { continue };
            let mut shops = known.unwrap_or(Shops { old: found.shops, counted: None });
            if let Some((file, save)) = found.newest {
                seen = Some(file.clone());
                if let Some(save) = save {
                    self.count_shop(sink, &mut shops, &file, save, switch);
                }
            }
            let saved = serde_json::to_string(&shops).map_err(Into::into);
            if let Err(e) = saved.and_then(|text| sink.set_note("shops", &text)) {
                eprintln!("could not remember which shop counts: {e:#}");
            }
        }
    }

    fn count_shop(
        &self,
        sink: &dyn Sink,
        shops: &mut Shops,
        file: &File,
        save: Save,
        switch: bool,
    ) {
        if switch || shops.counted.is_none() {
            shops.counted = Some((save.shop.clone(), save.name.clone()));
        }
        let Some((counted, name)) = &mut shops.counted else { return };
        let same = *counted == save.shop;
        if same {
            name.clone_from(&save.name);
        }
        let view = ShopView { counted: name.clone(), other: (!same).then_some(save.name) };
        *self.shop.lock().unwrap() = Some(view);
        self.status.send_modify(|_| {});
        if same {
            let age = file.modified.elapsed().map_or(0, |d| d.as_millis() as i64);
            sink.progress(Progress {
                fresh: !shops.old.contains(&save.shop),
                shop: save.shop,
                at: sink.now() - age,
                totals: save.totals,
            });
        }
    }

    async fn name_finished(&self, sink: &dyn Sink) {
        let mut next_retry = Instant::now();
        loop {
            sleep(NAME_POLL).await;
            let now = sink.now();
            self.change_names(sink, |names| names.update(sink.splits(), now));
            let retry = Instant::now() >= next_retry;
            if retry {
                next_retry = Instant::now() + NAME_RETRY;
            }
            let Some(game) = sink.game() else { continue };
            let due = self.names.lock().unwrap().due(now);
            for file in due {
                let waited = now - file.ended.unwrap_or(now);
                let Some(label) = file.label.filter(|_| retry || waited < NAME_PATIENCE) else {
                    continue;
                };
                let name = [&naming::safe(&self.player), &naming::safe(&game.name), &label];
                let name = name.map(String::as_str).join(" ");
                let began = SystemTime::now() - Duration::from_millis((now - file.began) as u64);
                let path = file.path.clone();
                // Scripts only move OBS's own recording, which can have the same time in its name.
                let moved = !naming::is_named(&path, &source_record::file_prefix(&self.player));
                let work = move || naming::rename(&path, &name, began, moved);
                match tokio::task::spawn_blocking(work).await {
                    Ok(Ok(Some(new))) => {
                        sink.record(vec![Event::File {
                            file: file_name(&file.path),
                            size: std::fs::metadata(&new).map_or(0, |m| m.len()),
                            renamed: Some(file_name(&new)),
                        }]);
                        self.change_names(sink, |n| n.pending.retain(|f| f.path != file.path));
                    }
                    Ok(Ok(None)) => {}
                    // Windows refuses while something has the file open.
                    Ok(Err(e)) => eprintln!("could not rename {}: {e:#}", file.path.display()),
                    Err(e) => eprintln!("could not rename {}: {e}", file.path.display()),
                }
            }
        }
    }

    async fn follow_obs(&self, sink: &dyn Sink, mut unlocked: mpsc::UnboundedReceiver<String>) {
        let mut last_file = None;
        loop {
            let problem = match tokio::task::spawn_blocking(obs::prepare).await {
                Ok(Ok(Setup::Ready(access))) => match obs::connect(&access).await {
                    Ok((client, events)) => {
                        *self.client.lock().unwrap() = Some(client.clone());
                        let session = Session {
                            agent: self,
                            sink,
                            client,
                            current: None,
                            recording: PathBuf::new(),
                            file_began: 0,
                            split_seen: None,
                            split_due: false,
                            filters: Vec::new(),
                            source: None,
                            main: false,
                            held: None,
                        };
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

struct Found {
    /// Only filled in on the first look.
    shops: Vec<String>,
    /// No save if the file made no sense.
    newest: Option<(File, Option<Save>)>,
}

/// Nothing if there is nothing new, or if the game may still be saving.
fn look_for_saves(seen: Option<&File>, first_look: bool) -> Option<Found> {
    let files = card_shop::files();
    let newest = files.first();
    if !first_look && (newest.is_none() || newest == seen) {
        return None;
    }
    if newest.is_some_and(|f| f.modified.elapsed().is_ok_and(|age| age < SAVE_SETTLE)) {
        return None;
    }
    let mut saves = Vec::new();
    for file in files.into_iter().take(if first_look { usize::MAX } else { 1 }) {
        match card_shop::read(&file.path) {
            Ok(save) => saves.push((file, Some(save))),
            // In use. Try again on the next look.
            Err(e) if e.is::<std::io::Error>() => return None,
            Err(e) => {
                eprintln!("{e:#}");
                saves.push((file, None));
            }
        }
    }
    let shops = saves.iter().filter_map(|(_, s)| Some(s.as_ref()?.shop.clone())).collect();
    Some(Found { shops, newest: saves.into_iter().next() })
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
    /// The first file of the recording.
    recording: PathBuf,
    file_began: i64,
    /// The last split time that was looked at.
    split_seen: Option<i64>,
    split_due: bool,
    /// Source Record filters. What they record counts instead of OBS's own recording.
    filters: Vec<Filter>,
    source: Option<(Active, Watch)>,
    /// Whether OBS's own recording runs.
    main: bool,
    /// The start of OBS's own recording, until it's clear whether Source Record starts too.
    held: Option<(Instant, PathBuf, i64)>,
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
        if self.agent.name_files.load(Ordering::Relaxed) {
            if let Err(e) = self.client.name_files_by_default(&self.agent.player).await {
                eprintln!("could not set recording file names: {e:#}");
            }
        }
        let mut running = self.client.running().await.unwrap_or_else(|e| {
            eprintln!("could not ask OBS about a running recording: {e:#}");
            None
        });
        self.main = running.is_some();
        self.filters = self.client.source_record_filters().await.unwrap_or_else(|e| {
            eprintln!("could not look for Source Record: {e:#}");
            Vec::new()
        });
        if let Ok(Some(active)) = self.client.source_recording(&self.filters).await {
            running = Some(active.running.clone());
            let watch = Watch::new(&active.running.path, &self.agent.player);
            self.source = Some((active, watch));
        }
        if let Some(running) = running {
            let at = self.sink.now() - running.elapsed_ms;
            // Only this app lost touch, and the start is already logged.
            if last_file.as_ref() != Some(&running.path) {
                self.record(&running.path, RecordingAction::Start, at, true);
            }
            let known = self.agent.names.lock().unwrap().open_file_of(&running.path).cloned();
            self.recording.clone_from(&running.path);
            self.begin(running.path, at);
            // OBS only knows about the first file, and there may have been splits since.
            self.file_began = self.sink.now();
            if let Some(file) = known {
                self.current = Some(file.path);
                self.file_began = file.began;
            } else if let Some(path) = &self.current {
                self.expect_name(path, at);
            }
        }
        let current = self.current.as_deref();
        self.agent.change_names(self.sink, |names| names.end_others(current));
        let mut check = interval(OBS_CHECK);
        check.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut split = interval(SPLIT_POLL);
        split.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut source = interval(SOURCE_POLL);
        source.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    Some((arrived, event)) => {
                        self.handle_main(event, self.sink.now() - (crate::now_ms() - arrived));
                        check.reset_immediately();
                    }
                    None => break,
                },
                Some(name) = unlocked.recv() => {
                    if self.current.is_some() {
                        if let Err(e) = self.add_chapter(&name).await {
                            eprintln!("no chapter marker for {name}: {e:#}");
                        }
                    }
                }
                _ = split.tick(), if self.current.is_some() => self.split_on_time().await,
                _ = source.tick(), if self.watches_source() => {
                    self.follow_source().await;
                }
                _ = self.agent.recheck.notified() => check.reset_immediately(),
                _ = check.tick() => match self.client.check(self.sink.host_video(), &self.agent.player).await {
                    Ok(found) => {
                        self.filters = found.filters;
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
            let now = self.sink.now();
            self.record(path, RecordingAction::Crash, now, false);
            self.finished(path, now);
        }
        self.current
    }

    /// OBS's own recording, which doesn't count while Source Record records.
    fn handle_main(&mut self, event: ObsEvent, at: i64) {
        self.main = event != ObsEvent::Stopped;
        if self.source.is_some() {
            return;
        }
        match event {
            ObsEvent::Started(path) if !self.filters.is_empty() => {
                self.held = Some((Instant::now() + SOURCE_START, path, at));
            }
            event => {
                self.release_held();
                self.handle(event, at);
            }
        }
    }

    fn watches_source(&self) -> bool {
        !self.filters.is_empty() || self.source.is_some() || self.held.is_some()
    }

    fn release_held(&mut self) {
        if let Some((_, path, at)) = self.held.take() {
            self.handle(ObsEvent::Started(path), at);
        }
    }

    async fn follow_source(&mut self) {
        let found = match self.client.source_recording(&self.filters).await {
            Ok(found) => found,
            Err(e) => {
                eprintln!("could not look at Source Record: {e:#}");
                return;
            }
        };
        let now = self.sink.now();
        let same = match (&found, &self.source) {
            (Some(new), Some((old, _))) => new.running.path == old.running.path,
            (new, old) => new.is_none() && old.is_none(),
        };
        if !same {
            self.source = None;
            if self.current.is_some() {
                self.handle(ObsEvent::Stopped, now);
            }
            if let Some(active) = found {
                self.held = None;
                let path = active.running.path.clone();
                let watch = Watch::new(&path, &self.agent.player);
                let at = now - active.running.elapsed_ms;
                self.source = Some((active, watch));
                self.start(path, at, true);
            } else if self.main {
                self.agent.update(|s| s.obs = Obs::Recording);
            }
        } else if let Some((_, watch)) = &mut self.source {
            for path in watch.new_files() {
                self.handle(ObsEvent::Split(path), now);
            }
        } else if self.held.as_ref().is_some_and(|(until, ..)| Instant::now() >= *until) {
            self.release_held();
        }
    }

    async fn add_chapter(&self, name: &str) -> Result<()> {
        let Some((active, _)) = &self.source else { return self.client.add_chapter(name).await };
        if self.main {
            let _ = self.client.add_chapter(name).await;
        }
        self.client.add_source_chapter(&active.source, name).await
    }

    /// False if OBS can't split right now.
    async fn split(&self) -> Result<bool> {
        let Some((active, _)) = &self.source else { return self.client.split().await };
        self.client.split_source(&active.source).await?;
        if self.main {
            // Only keeps the other recording's files as short.
            let _ = self.client.split().await;
        }
        Ok(true)
    }

    async fn split_on_time(&mut self) {
        let now = self.sink.now();
        let splits = self.sink.splits();
        if let Some((splits, time)) = splits.and_then(|s| Some((s, s.latest(now)?))) {
            if self.split_seen.replace(time) != Some(time) && now - time < SPLIT_LATE_MS {
                self.split_due = splits.applies(time, self.file_began);
            }
        }
        if !self.split_due {
            return;
        }
        match self.split().await {
            // Stays due until the recording goes on.
            Ok(false) => {}
            Ok(true) => self.split_due = false,
            // OBS sometimes refuses once for no clear reason.
            Err(_) if self.split_seen.is_some_and(|time| now - time < SPLIT_LATE_MS) => {}
            Err(e) => {
                eprintln!("could not split the recording: {e:#}");
                self.split_due = false;
            }
        }
    }

    fn handle(&mut self, event: ObsEvent, at: i64) {
        match event {
            ObsEvent::Started(path) => {
                self.start(path, at, false);
            }
            ObsEvent::Split(path) => {
                self.record(&path, RecordingAction::Split, at, false);
                self.file_began = at;
                self.split_due = false;
                self.expect_name(&path, at);
                if let Some(done) = self.current.replace(path) {
                    self.finished(&done, at);
                }
            }
            ObsEvent::Stopped => {
                if let Some(path) = self.current.take() {
                    self.record(&path, RecordingAction::Stop, at, false);
                    self.finished(&path, at);
                }
                self.agent.update(|s| {
                    s.obs = Obs::Idle;
                    s.recording_since = None;
                });
            }
        }
    }

    fn start(&mut self, path: PathBuf, at: i64, rough: bool) {
        self.record(&path, RecordingAction::Start, at, rough);
        self.recording.clone_from(&path);
        self.expect_name(&path, at);
        self.begin(path, at);
    }

    fn begin(&mut self, path: PathBuf, at: i64) {
        self.current = Some(path);
        self.file_began = at;
        self.split_seen = None;
        self.split_due = false;
        self.agent.update(|s| {
            s.obs = Obs::Recording;
            s.recording_since = Some(at);
        });
    }

    fn record(&self, path: &Path, action: RecordingAction, at: i64, rough: bool) {
        self.sink.record(vec![Event::Recording { file: file_name(path), action, at, rough }]);
    }

    /// Has a new file renamed once it's finished.
    fn expect_name(&self, path: &Path, at: i64) {
        if naming::is_named_after(path, &self.agent.player) {
            self.agent.change_names(self.sink, |names| names.add(path, &self.recording, at));
        }
    }

    fn finished(&self, path: &Path, at: i64) {
        self.agent.change_names(self.sink, |names| names.end(path, at));
        if let Ok(meta) = std::fs::metadata(path) {
            self.sink.record(vec![Event::File {
                file: file_name(path),
                size: meta.len(),
                renamed: None,
            }]);
        }
    }
}

/// OBS uses forward slashes on Windows too.
fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}
