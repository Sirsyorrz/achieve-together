//! Clears this PC's own achievements for one game, through the running Steam client.
//!
//! The interface layouts come from SteamAchievementManager by Rick (gibbed), zlib licence:
//! https://github.com/gibbed/SteamAchievementManager

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};

use crate::steam::{self, Schema};

const WORKER: &str = "--clear-achievements";

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Unlocked {
    pub id: String,
    pub name: String,
    /// Seconds.
    pub at: i64,
    /// Only the game's servers can change it.
    pub protected: bool,
}

#[derive(Debug, Serialize)]
pub struct Plan {
    pub appid: u32,
    pub game: String,
    pub unlocked: Vec<Unlocked>,
}

#[derive(Debug, Serialize)]
pub struct Outcome {
    pub cleared: usize,
    pub failed: Vec<String>,
    /// Where the old unlocks were written down.
    pub saved: PathBuf,
}

/// What a reset would clear. Changes nothing.
pub fn plan(appid: u32) -> Result<Plan> {
    let folder = steam::find_steam().context("Steam was not found.")?;
    let account = steam::current_account(&folder).context("Log in to Steam first.")?;
    let games = steam::installed_games(&folder);
    let game =
        games.into_iter().find(|g| g.appid == appid).context("That game isn't installed.")?;
    let schema = steam::load_schema(&folder, appid)?;
    let times = match std::fs::read(steam::stats_file(&folder, account, appid)) {
        Ok(data) => schema.unlocks(&data)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Default::default(),
        Err(e) => return Err(e).context("Could not read your achievements."),
    };
    Ok(Plan { appid, game: game.name, unlocked: list(&schema, &times) })
}

pub fn list(schema: &Schema, times: &std::collections::BTreeMap<String, i64>) -> Vec<Unlocked> {
    schema
        .achievements()
        .filter_map(|a| {
            Some(Unlocked {
                at: *times.get(&a.id)?,
                id: a.id.clone(),
                name: a.name.clone(),
                protected: a.protected,
            })
        })
        .collect()
}

/// `typed` is the game's name as the player typed it to confirm.
pub fn run(appid: u32, typed: &str, folder: &Path) -> Result<Outcome> {
    let plan = plan(appid)?;
    ensure!(
        typed.trim().to_lowercase() == plan.game.trim().to_lowercase(),
        "Type the game's name exactly to confirm."
    );
    if let Some(running) = steam::first_running() {
        let name = steam::find_steam().and_then(|folder| steam::app_name(&folder, running));
        let name = name.unwrap_or_else(|| format!("app {running}"));
        bail!("Close every game first. Steam says {name} is running.");
    }
    let (protected, clear): (Vec<_>, Vec<_>) = plan.unlocked.iter().partition(|u| u.protected);
    ensure!(!clear.is_empty(), "There is nothing to reset.");

    let saved = save_list(&plan, folder).context("Nothing was reset: could not save the list.")?;
    let ids: Vec<&str> = clear.iter().map(|u| u.id.as_str()).collect();
    let cleared = clear_in_worker(appid, &ids)?;
    let left = clear.iter().filter(|u| !cleared.contains(&u.id));
    let failed: Vec<String> = left.chain(&protected).map(|u| u.name.clone()).collect();
    Ok(Outcome { cleared: cleared.len(), failed, saved })
}

fn save_list(plan: &Plan, folder: &Path) -> Result<PathBuf> {
    let folder = folder.join("resets");
    std::fs::create_dir_all(&folder)?;
    let path = folder.join(format!("{}-{}.json", plan.appid, crate::now_ms() / 1000));
    let mut file = std::fs::File::create_new(&path)?;
    file.write_all(&serde_json::to_vec_pretty(plan)?)?;
    file.sync_all()?;
    Ok(path)
}

#[derive(Debug, Serialize, Deserialize)]
struct Job {
    ids: Vec<String>,
}

/// Steam ties a whole process to one game, so this happens in a short-lived one.
fn clear_in_worker(appid: u32, ids: &[&str]) -> Result<Vec<String>> {
    let job = Job { ids: ids.iter().map(|id| id.to_string()).collect() };
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg(WORKER)
        .env("SteamAppId", appid.to_string())
        .env("SteamGameId", appid.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::hide_console(&mut command);
    let mut worker = command.spawn()?;
    worker.stdin.take().context("no input")?.write_all(&serde_json::to_vec(&job)?)?;
    let output = worker.wait_with_output()?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        bail!("{}", error.lines().last().unwrap_or("Steam did not answer."));
    }
    // Steam prints to the same place, so the answer is the last line.
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(serde_json::from_str(text.lines().last().unwrap_or_default())?)
}

/// Call first in `main`. Does the work and exits if this process was started for it.
pub fn worker() {
    if std::env::args().nth(1).as_deref() != Some(WORKER) {
        return;
    }
    let result = serde_json::from_reader(std::io::stdin())
        .map_err(anyhow::Error::from)
        .and_then(|job: Job| clear(&job.ids));
    match result {
        Ok(cleared) => {
            println!("\n{}", serde_json::to_string(&cleared).unwrap_or_default());
            std::process::exit(0);
        }
        Err(e) => {
            eprintln!("\n{e:#}");
            std::process::exit(1);
        }
    }
}

fn clear(ids: &[String]) -> Result<Vec<String>> {
    let steam = steam::find_steam().context("Steam was not found.")?;
    let client = SteamClient::connect(&steam)?;
    let mut cleared = Vec::new();
    for id in ids {
        let name = CString::new(id.as_str())?;
        if client.is_unlocked(&name)? && client.clear(&name) {
            cleared.push(id.clone());
        }
    }
    ensure!(client.store(), "Steam did not save the reset.");
    // Leaving at once can cut off the upload.
    std::thread::sleep(Duration::from_secs(2));
    Ok(cleared)
}

type Vtable = *const *const c_void;
type Object = *mut Vtable;

/// Positions in the vtables of SteamClient018 and STEAMUSERSTATS_INTERFACE_VERSION013.
mod slot {
    pub const CREATE_PIPE: usize = 0;
    pub const RELEASE_PIPE: usize = 1;
    pub const CONNECT_USER: usize = 2;
    pub const RELEASE_USER: usize = 4;
    pub const USER_STATS: usize = 13;
    pub const GET_ACHIEVEMENT: usize = 5;
    pub const CLEAR_ACHIEVEMENT: usize = 7;
    pub const STORE_STATS: usize = 9;
}

struct SteamClient {
    client: Object,
    stats: Object,
    pipe: c_int,
    user: c_int,
    _library: libloading::Library,
}

/// Calls a method of one of Steam's C++ objects.
macro_rules! method {
    ($object:expr, $slot:expr, fn($($arg:ty),*) -> $ret:ty) => {
        std::mem::transmute::<*const c_void, unsafe extern "C" fn(Object, $($arg),*) -> $ret>(
            *(*$object).add($slot),
        )
    };
}

impl SteamClient {
    fn connect(steam: &Path) -> Result<Self> {
        type CreateInterface = unsafe extern "C" fn(*const c_char, *mut c_int) -> *mut c_void;
        // SAFETY: this is Steam's own library, and the versioned interface names pin the layouts.
        unsafe {
            let library = load(steam).context("Could not load Steam's client library.")?;
            let create = library.get::<CreateInterface>(b"CreateInterface\0")?;
            let client = create(c"SteamClient018".as_ptr(), std::ptr::null_mut()) as Object;
            ensure!(!client.is_null(), "This version of Steam isn't supported.");
            let pipe = method!(client, slot::CREATE_PIPE, fn() -> c_int)(client);
            ensure!(pipe != 0, "Start Steam first.");
            let user = method!(client, slot::CONNECT_USER, fn(c_int) -> c_int)(client, pipe);
            if user == 0 {
                method!(client, slot::RELEASE_PIPE, fn(c_int) -> bool)(client, pipe);
                bail!("Log in to Steam first.");
            }
            let stats = method!(
                client,
                slot::USER_STATS,
                fn(c_int, c_int, *const c_char) -> *mut c_void
            )(
                client, user, pipe, c"STEAMUSERSTATS_INTERFACE_VERSION013".as_ptr()
            ) as Object;
            // Built before the check so that dropping it disconnects either way.
            let connected = Self { client, stats, pipe, user, _library: library };
            ensure!(!stats.is_null(), "This version of Steam isn't supported.");
            Ok(connected)
        }
    }

    /// Waits for Steam to load the game's achievements the first time.
    fn is_unlocked(&self, name: &CStr) -> Result<bool> {
        for _ in 0..100 {
            let mut unlocked = false;
            // SAFETY: see `connect`.
            let known = unsafe {
                method!(self.stats, slot::GET_ACHIEVEMENT, fn(*const c_char, *mut bool) -> bool)(
                    self.stats,
                    name.as_ptr(),
                    &mut unlocked,
                )
            };
            if known {
                return Ok(unlocked);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        bail!("Steam did not load this game's achievements.")
    }

    fn clear(&self, name: &CStr) -> bool {
        // SAFETY: see `connect`.
        unsafe {
            method!(self.stats, slot::CLEAR_ACHIEVEMENT, fn(*const c_char) -> bool)(
                self.stats,
                name.as_ptr(),
            )
        }
    }

    fn store(&self) -> bool {
        // SAFETY: see `connect`.
        unsafe { method!(self.stats, slot::STORE_STATS, fn() -> bool)(self.stats) }
    }
}

impl Drop for SteamClient {
    fn drop(&mut self) {
        // SAFETY: see `connect`.
        unsafe {
            method!(self.client, slot::RELEASE_USER, fn(c_int, c_int) -> ())(
                self.client,
                self.pipe,
                self.user,
            );
            method!(self.client, slot::RELEASE_PIPE, fn(c_int) -> bool)(self.client, self.pipe);
        }
    }
}

#[cfg(windows)]
unsafe fn load(steam: &Path) -> Result<libloading::Library> {
    use libloading::os::windows::{Library, LOAD_WITH_ALTERED_SEARCH_PATH};
    // It needs other files from Steam's folder. That only works with backslashes.
    let path = steam.join("steamclient64.dll").to_string_lossy().replace('/', "\\");
    Ok(Library::load_with_flags(path, LOAD_WITH_ALTERED_SEARCH_PATH)?.into())
}

#[cfg(not(windows))]
unsafe fn load(steam: &Path) -> Result<libloading::Library> {
    Ok(libloading::Library::new(steam.join("linux64/steamclient.so"))?)
}
