//! What the app is doing on this PC: nothing yet, hosting a room, or playing in one.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::sleep;

use crate::agent::{Agent, Sink};
use crate::fixes::{self, Change};
use crate::host::{self, Host};
use crate::invite::{self, RelayLink};
use crate::link::check_name;
use crate::player::Player;
use crate::relay;
use crate::steam;
use crate::store::Store;
use crate::update::{Phase, Request};
use crate::wire::Status;
use crate::Notify;
use crate::{reset, resolve};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Config {
    name: String,
    /// Identifies this PC to rooms. Anyone who has it can pose as this player.
    token: String,
    room: Option<Current>,
    /// The relay link this PC hosts with.
    relay: Option<String>,
    /// The relay address each room is on, by room code.
    relays: BTreeMap<String, String>,
    /// Rooms joined before each relay got its own token. They know this player by the plain one.
    plain_token: BTreeSet<String>,
    /// The player doesn't want their name in recording file names.
    unnamed_files: bool,
    /// What the fix button changed in OBS, to put back later.
    obs_changes: Vec<Change>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", content = "code", rename_all = "camelCase")]
enum Current {
    Host(String),
    Player(String),
}

#[derive(Clone)]
enum Role {
    None,
    Host(Arc<Host>),
    Player(Arc<Player>),
}

struct Running {
    role: Role,
    agent: Arc<Agent>,
    /// Dropping these stops them.
    _tasks: JoinSet<()>,
}

pub struct App {
    folder: PathBuf,
    notify: Notify,
    config: Mutex<Config>,
    running: Mutex<Running>,
    /// Held while switching rooms, so two clicks can't start two.
    switching: tokio::sync::Mutex<()>,
    changed: watch::Sender<()>,
    update: Mutex<Phase>,
    updater: Mutex<Option<mpsc::UnboundedSender<Request>>>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct View {
    version: &'static str,
    name: String,
    role: &'static str,
    status: Status,
    /// Whether the app can fix the OBS problems itself.
    fixable: bool,
    /// Whether the app changed OBS settings that it can put back.
    revertable: bool,
    update: Phase,
    /// The address this PC hosts on, without the password.
    relay: Option<String>,
    /// The room's game, if there is one.
    appid: Option<u32>,
    player: Option<PlayerView>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PlayerView {
    code: String,
    invite: String,
    game: Option<String>,
    connected: bool,
    host_online: bool,
    refused: Option<String>,
    waiting: usize,
}

#[derive(Debug, Serialize)]
pub struct PastRoom {
    code: String,
    invite: Option<String>,
    game: String,
}

impl App {
    /// Reopens the room that was open last time.
    pub fn start(folder: PathBuf, relay: Option<&str>, notify: Notify) -> Result<Arc<Self>> {
        std::fs::create_dir_all(folder.join("rooms"))
            .with_context(|| format!("could not create {}", folder.display()))?;
        let mut config: Config = match std::fs::read(folder.join("config.json")) {
            Ok(data) => serde_json::from_slice(&data).unwrap_or_default(),
            Err(_) => Config::default(),
        };
        if config.token.is_empty() {
            config.token = crate::random_hex(32);
        }
        if let Some(link) = relay {
            RelayLink::parse(link)?;
            config.relay = Some(link.into());
        }
        let room = config.room.clone();
        let app = Arc::new(Self {
            folder,
            notify,
            config: Mutex::new(config),
            running: Mutex::new(Running::idle()),
            switching: tokio::sync::Mutex::default(),
            changed: watch::Sender::new(()),
            update: Mutex::default(),
            updater: Mutex::default(),
        });
        app.save_config()?;
        let reopened = match room {
            Some(Current::Host(code)) => app.open_host(&code),
            Some(Current::Player(code)) => app.open_player(&code),
            None => Ok(()),
        };
        if let Err(e) = reopened {
            eprintln!("could not reopen the last room: {e:#}");
        }
        Ok(app)
    }

    fn config(&self) -> MutexGuard<'_, Config> {
        self.config.lock().unwrap()
    }

    fn save_config(&self) -> Result<()> {
        let data = serde_json::to_vec_pretty(&*self.config())?;
        let file = self.folder.join("config.json");
        let temporary = self.folder.join("config.json.new");
        std::fs::write(&temporary, data)?;
        Ok(std::fs::rename(temporary, file)?)
    }

    fn remember(&self, room: Option<Current>) -> Result<()> {
        self.config().room = room;
        self.save_config()
    }

    fn set_name(&self, name: &str) -> Result<()> {
        self.config().name = check_name(name)?;
        self.save_config()
    }

    pub fn set_relay(&self, link: &str) -> Result<()> {
        RelayLink::parse(link)?;
        self.config().relay = Some(link.trim().into());
        self.save_config()?;
        self.changed.send_replace(());
        Ok(())
    }

    fn relay_link(&self) -> Result<RelayLink> {
        let link = self.config().relay.clone().context("Add a relay link before hosting.")?;
        RelayLink::parse(&link)
    }

    /// Rooms from before relays could be chosen aren't listed, and are on the host's own.
    fn relay_of(&self, code: &str) -> Result<String> {
        let known = self.config().relays.get(code).cloned();
        known.map_or_else(|| Ok(self.relay_link()?.url), Ok)
    }

    fn set_relay_of(&self, code: &str, url: &str) {
        self.config().relays.insert(code.into(), url.into());
    }

    fn player_file(&self, code: &str) -> PathBuf {
        self.folder.join("rooms").join(format!("player-{code}.db"))
    }

    fn host_file(&self, code: &str) -> PathBuf {
        self.folder.join("rooms").join(format!("{code}.db"))
    }

    fn role(&self) -> Role {
        self.running.lock().unwrap().role.clone()
    }

    fn agent(&self) -> Arc<Agent> {
        self.running.lock().unwrap().agent.clone()
    }

    pub fn host(&self) -> Result<Arc<Host>> {
        match self.role() {
            Role::Host(host) => Ok(host),
            _ => bail!("You aren't hosting a room."),
        }
    }

    /// Wakes whenever `view` changed.
    pub fn changes(&self) -> watch::Receiver<()> {
        self.changed.subscribe()
    }

    pub fn view(&self) -> View {
        let agent = self.agent();
        let (role, status, player) = match self.role() {
            Role::None => ("none", Status::default(), None),
            Role::Host(_) => ("host", agent.status(), None),
            Role::Player(player) => {
                let view = player.view();
                let view = PlayerView {
                    code: player.code.clone(),
                    invite: player.invite(),
                    game: view.game.map(|g| g.name),
                    connected: view.connected,
                    host_online: view.host_online,
                    refused: view.refused,
                    waiting: player.waiting(),
                };
                ("player", agent.status(), Some(view))
            }
        };
        let appid = match self.role() {
            Role::None => None,
            Role::Host(host) => Some(host.room().appid),
            Role::Player(player) => player.view().game.map(|g| g.appid),
        };
        let revertable = !self.config().obs_changes.is_empty();
        View {
            appid,
            relay: self.relay_link().ok().map(|r| invite::short(&r.url).into()),
            version: env!("CARGO_PKG_VERSION"),
            name: self.config().name.clone(),
            role,
            status,
            fixable: agent.fixable(),
            revertable,
            update: self.update.lock().unwrap().clone(),
            player,
        }
    }

    /// Rooms this PC has hosted, newest first.
    pub fn past_rooms(&self) -> Vec<PastRoom> {
        let entries = std::fs::read_dir(self.folder.join("rooms")).into_iter().flatten().flatten();
        let files = entries.map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "db"));
        let mut rooms: Vec<_> = files
            .filter(|p| !p.file_name().unwrap_or_default().to_string_lossy().starts_with("player-"))
            .filter_map(|p| Store::open(&p).ok()?.room().ok()?)
            .collect();
        rooms.sort_by_key(|r| std::cmp::Reverse(r.created_at));
        rooms
            .into_iter()
            .map(|r| PastRoom {
                invite: self.relay_of(&r.code).ok().map(|url| invite::make(&url, &r.code)),
                code: r.code,
                game: r.game,
            })
            .collect()
    }

    pub async fn create(
        self: &Arc<Self>,
        name: &str,
        appid: u32,
        count_existing: bool,
    ) -> Result<()> {
        let _guard = self.switching.lock().await;
        self.set_name(name)?;
        let relay = self.relay_link()?;
        let folder = steam::find_steam().context("Steam was not found.")?;
        let schema = steam::load_schema(&folder, appid)?;
        let games = steam::installed_games(&folder);
        let game = games.into_iter().find(|g| g.appid == appid).map(|g| g.name);
        let game = game.unwrap_or_else(|| schema.game.clone());

        // The file is named after the room, which the relay hasn't named yet.
        let temporary = self.folder.join("rooms/new-room.tmp");
        remove_database(&temporary)?;
        let mut store = Store::open(&temporary)?;
        host::create(&mut store, &relay, appid, &schema, &game, name.trim(), count_existing)
            .await?;
        let code = store.room()?.context("the room was not saved")?.code;
        store.close()?;
        std::fs::rename(&temporary, self.host_file(&code))?;
        self.set_relay_of(&code, &relay.url);
        self.open_host(&code)
    }

    pub async fn reopen(self: &Arc<Self>, code: &str) -> Result<()> {
        let _guard = self.switching.lock().await;
        if !self.past_rooms().iter().any(|r| r.code == code) {
            bail!("That room isn't on this PC.");
        }
        self.open_host(code)
    }

    /// Deletes a hosted room here and on the relay, so nobody can join it any more.
    pub async fn delete(&self, code: &str) -> Result<()> {
        let _guard = self.switching.lock().await;
        if !self.past_rooms().iter().any(|r| r.code == code) {
            bail!("That room isn't on this PC.");
        }
        if self.config().room == Some(Current::Host(code.into())) {
            bail!("Close the room before deleting it.");
        }
        let file = self.host_file(code);
        // The relay goes first: without the key in this file it could never be deleted there.
        let room = Store::open(&file)?.room()?.context("This file has no room in it.")?;
        relay::delete_room(&self.relay_of(code)?, code, &room.host_key).await?;
        // Windows can't delete open files, and a room closed just now takes a moment to let go.
        for _ in 0..30 {
            if remove_database(&file).is_ok() {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
        remove_database(&file)?;
        remove_file(&file.with_extension("sync.json"))?;
        self.config().relays.remove(code);
        self.save_config()
    }

    pub async fn join(self: &Arc<Self>, name: &str, invite: &str) -> Result<()> {
        let _guard = self.switching.lock().await;
        self.set_name(name)?;
        let (relay_url, code) = invite::parse(invite)?;
        // 0.1.1 left a file for the room, but didn't note its relay.
        if self.player_file(&code).exists() && !self.config().relays.contains_key(&code) {
            self.config().plain_token.insert(code.clone());
        }
        self.set_relay_of(&code, &relay_url);
        self.open_player(&code)
    }

    pub async fn leave(self: &Arc<Self>) -> Result<()> {
        let _guard = self.switching.lock().await;
        self.remember(None)?;
        *self.running.lock().unwrap() = Running::idle();
        self.changed.send_replace(());
        Ok(())
    }

    fn open_host(self: &Arc<Self>, code: &str) -> Result<()> {
        let relay_url = self.relay_of(code)?;
        let store = Store::open(&self.host_file(code))?;
        let appid = store.room()?.context("This file has no room in it.")?.appid;
        let schema = steam::find_steam().and_then(|s| steam::load_schema(&s, appid).ok());
        let name = self.config().name.clone();
        let host = Host::open(
            store,
            &relay_url,
            schema.as_ref(),
            &name,
            self.host_file(code).with_extension("sync.json"),
            self.notify.clone(),
        )?;
        self.set_relay_of(code, &relay_url);
        self.remember(Some(Current::Host(code.into())))?;
        let agent = Arc::new(Agent::new(&name, !self.config().unnamed_files));
        let mut tasks = JoinSet::new();
        tasks.spawn(host.clone().run());
        tasks.spawn(agent.clone().run(host.clone()));
        tasks.spawn(relay_changes(self.clone(), host.changes()));
        self.switch(Role::Host(host.clone()), agent, tasks);
        self.look_up_rarity(&host);
        Ok(())
    }

    fn open_player(self: &Arc<Self>, code: &str) -> Result<()> {
        let file = self.player_file(code);
        let known = self.config().relays.get(code).cloned();
        let relay_url = known.context("Paste the invite again to rejoin this room.")?;
        let player = Player::open(&file, &relay_url, code, self.notify.clone())?;
        self.remember(Some(Current::Player(code.into())))?;
        let config = self.config().clone();
        let token = if config.plain_token.contains(code) {
            config.token.clone()
        } else {
            invite::token_for(&relay_url, &config.token)
        };
        let agent = Arc::new(Agent::new(&config.name, !config.unnamed_files));
        let mut tasks = JoinSet::new();
        let running = player.clone();
        tasks.spawn(async move { running.run(&token, &config.name).await });
        tasks.spawn(agent.clone().run(player.clone()));
        tasks.spawn(relay_changes(self.clone(), player.changes()));
        self.switch(Role::Player(player), agent, tasks);
        Ok(())
    }

    fn switch(&self, role: Role, agent: Arc<Agent>, tasks: JoinSet<()>) {
        *self.running.lock().unwrap() = Running { role, agent, _tasks: tasks };
        self.changed.send_replace(());
    }

    /// How many players worldwide have each achievement. Only a nice extra, so it may fail.
    fn look_up_rarity(&self, host: &Arc<Host>) {
        let (appid, room) = (host.room().appid, Arc::downgrade(host));
        tokio::spawn(async move {
            match steam::global_percentages(appid).await {
                Ok(list) => {
                    let Some(host) = room.upgrade() else { return };
                    if let Err(e) = host.set_rarity(&list) {
                        eprintln!("could not save rarity: {e:#}");
                    }
                }
                Err(e) => eprintln!("could not look up rarity: {e:#}"),
            }
        });
    }

    /// Called by the desktop window, which can install updates.
    pub fn accept_updates(&self, requests: mpsc::UnboundedSender<Request>) {
        *self.updater.lock().unwrap() = Some(requests);
    }

    pub fn set_update(&self, phase: Phase) {
        *self.update.lock().unwrap() = phase;
        self.changed.send_replace(());
    }

    pub fn ask_update(&self, request: Request) -> Result<()> {
        let updater = self.updater.lock().unwrap();
        let sent = updater.as_ref().and_then(|u| u.send(request).ok());
        sent.context("This copy can't update itself.")
    }

    pub fn reset(&self, appid: u32, typed: &str) -> Result<reset::Outcome> {
        reset::run(appid, typed, &self.folder)
    }

    pub fn install_resolve(&self) -> Result<String> {
        resolve::install(&self.folder)
    }

    pub async fn fix_obs(&self) -> Result<()> {
        let host = match self.role() {
            Role::Player(player) => player.host_video(),
            _ => None,
        };
        let name = self.config().name.clone();
        let _guard = self.switching.lock().await;
        let mut changes = self.config().obs_changes.clone();
        let fixed = self.obs()?.fix(host, &name, &mut changes).await;
        self.keep_changes(changes)?;
        fixed?;
        self.remember_naming(true)
    }

    /// Also works without a room, for whoever leaves first and thinks of this later.
    pub async fn revert_obs(&self) -> Result<()> {
        let _guard = self.switching.lock().await;
        let mut changes = self.config().obs_changes.clone();
        let (client, _events) = match self.agent().client() {
            Some(client) => (client, None),
            None => fixes::connect().await.map(|(client, events)| (client, Some(events)))?,
        };
        // Or the name would be back in the file names the next time OBS opens.
        self.remember_naming(false)?;
        let reverted = client.revert(&mut changes).await;
        self.keep_changes(changes)?;
        reverted
    }

    fn keep_changes(&self, changes: Vec<Change>) -> Result<()> {
        self.config().obs_changes = changes;
        self.save_config()?;
        self.agent().recheck();
        self.changed.send_replace(());
        Ok(())
    }

    pub async fn name_files(&self, on: bool) -> Result<()> {
        let name = self.config().name.clone();
        self.obs()?.name_files(on.then_some(name.as_str())).await?;
        self.agent().recheck();
        self.remember_naming(on)
    }

    fn remember_naming(&self, on: bool) -> Result<()> {
        self.agent().set_name_files(on);
        self.config().unnamed_files = !on;
        self.save_config()
    }

    pub async fn files_named(&self) -> Result<bool> {
        let name = self.config().name.clone();
        self.obs()?.files_named(&name).await
    }

    fn obs(&self) -> Result<crate::obs::Client> {
        self.agent().client().context("Open OBS first.")
    }
}

impl Running {
    fn idle() -> Self {
        Self { role: Role::None, agent: Arc::default(), _tasks: JoinSet::new() }
    }
}

async fn relay_changes<T>(app: Arc<App>, mut changes: watch::Receiver<T>) {
    while changes.changed().await.is_ok() {
        app.changed.send_replace(());
    }
}

fn remove_database(path: &Path) -> Result<()> {
    for end in ["-wal", "-shm", ""] {
        let mut file = path.as_os_str().to_owned();
        file.push(end);
        remove_file(Path::new(&file))?;
    }
    Ok(())
}

fn remove_file(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("Could not delete {}", path.display()))
        }
        _ => Ok(()),
    }
}
