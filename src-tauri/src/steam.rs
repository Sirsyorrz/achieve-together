//! Reads achievements from Steam's local files.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Node(BTreeMap<String, Value>),
    Text(String),
    Int(i64),
}

impl Value {
    fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Node(map) => map.get(key),
            _ => None,
        }
    }

    fn entries(&self) -> impl Iterator<Item = (&String, &Value)> {
        match self {
            Value::Node(map) => Some(map.iter()),
            _ => None,
        }
        .into_iter()
        .flatten()
    }

    fn text(&self) -> Option<&str> {
        match self {
            Value::Text(s) => Some(s),
            _ => None,
        }
    }

    fn int(&self) -> Option<i64> {
        match self {
            Value::Int(n) => Some(*n),
            Value::Text(s) => s.parse().ok(),
            Value::Node(_) => None,
        }
    }

    /// Names are either plain text or one entry per language.
    fn localized(&self) -> &str {
        self.text().or_else(|| self.get("english")?.text()).unwrap_or("")
    }
}

/// Parses Valve's binary KeyValues.
pub fn parse_kv(data: &[u8]) -> Result<Value> {
    Parser { data, pos: 0 }.node()
}

struct Parser<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn take(&mut self, len: usize) -> Result<&[u8]> {
        let bytes = self.data.get(self.pos..self.pos + len).context("file is cut short")?;
        self.pos += len;
        Ok(bytes)
    }

    fn string(&mut self) -> Result<String> {
        let rest = &self.data[self.pos..];
        let len = rest.iter().position(|&b| b == 0).context("file is cut short")?;
        let text = String::from_utf8_lossy(&rest[..len]).into_owned();
        self.pos += len + 1;
        Ok(text)
    }

    fn node(&mut self) -> Result<Value> {
        let mut map = BTreeMap::new();
        loop {
            let kind = self.take(1)?[0];
            if kind == 8 {
                return Ok(Value::Node(map));
            }
            let key = self.string()?;
            let value = match kind {
                0 => self.node()?,
                1 => Value::Text(self.string()?),
                // Includes floats, pointers and colours, whose values are never used here.
                2 | 3 | 4 | 6 => Value::Int(i32::from_le_bytes(self.take(4)?.try_into()?).into()),
                7 | 10 => Value::Int(i64::from_le_bytes(self.take(8)?.try_into()?)),
                other => bail!("unknown KeyValues type {other}"),
            };
            map.insert(key, value);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Achievement {
    pub id: String,
    pub name: String,
    pub description: String,
    pub icon: String,
    /// Only the game's own servers can unlock it.
    pub protected: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Schema {
    pub game: String,
    /// Keyed by (stat id, bit), which is how the unlock file refers to them.
    achievements: BTreeMap<(u32, u32), Achievement>,
}

impl Schema {
    pub fn parse(data: &[u8]) -> Result<Self> {
        let root = parse_kv(data)?;
        let (_, app) = root.entries().next().context("empty schema")?;
        let mut achievements = BTreeMap::new();
        for (stat_id, stat) in app.get("stats").into_iter().flat_map(Value::entries) {
            for (bit, info) in stat.get("bits").into_iter().flat_map(Value::entries) {
                let display = |key| {
                    let value = info.get("display").and_then(|d| d.get(key));
                    value.map(Value::localized).unwrap_or("").to_string()
                };
                let Some(id) = info.get("name").and_then(Value::text) else { continue };
                let achievement = Achievement {
                    id: id.to_string(),
                    name: Some(display("name")).filter(|n| !n.is_empty()).unwrap_or(id.into()),
                    description: display("desc"),
                    icon: display("icon"),
                    protected: info.get("permission").and_then(Value::int).unwrap_or(0) != 0,
                };
                achievements.insert((stat_id.parse()?, bit.parse()?), achievement);
            }
        }
        let game = app.get("gamename").map(Value::localized).unwrap_or("").to_string();
        Ok(Self { game, achievements })
    }

    pub fn achievements(&self) -> impl Iterator<Item = &Achievement> {
        self.achievements.values()
    }

    pub fn name_of(&self, id: &str) -> String {
        let found = self.achievements().find(|a| a.id == id);
        found.map_or(id, |a| &a.name).to_string()
    }

    /// Unlocked achievement ids and their unlock times in seconds.
    pub fn unlocks(&self, stats: &[u8]) -> Result<BTreeMap<String, i64>> {
        let root = parse_kv(stats)?;
        let mut found = BTreeMap::new();
        for (stat_id, stat) in root.get("cache").into_iter().flat_map(Value::entries) {
            let Some(times) = stat.get("AchievementTimes") else { continue };
            // Clearing an achievement keeps its old time, so the time alone proves nothing.
            let bits = stat.get("data").and_then(Value::int).unwrap_or(0);
            for (bit, time) in times.entries() {
                let bit: u32 = bit.parse()?;
                if bits.checked_shr(bit).unwrap_or(0) & 1 == 0 {
                    continue;
                }
                if let Some(a) = self.achievements.get(&(stat_id.parse()?, bit)) {
                    found.insert(a.id.clone(), time.int().unwrap_or(0));
                }
            }
        }
        Ok(found)
    }
}

pub fn find_steam() -> Option<PathBuf> {
    candidates().into_iter().find(|p| p.join("appcache/stats").is_dir())
}

#[cfg(windows)]
fn candidates() -> Vec<PathBuf> {
    let registry = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey(r"Software\Valve\Steam")
        .and_then(|key| key.get_value::<String, _>("SteamPath"));
    let mut found: Vec<PathBuf> = registry.into_iter().map(PathBuf::from).collect();
    found.push(PathBuf::from(r"C:\Program Files (x86)\Steam"));
    found
}

#[cfg(not(windows))]
fn candidates() -> Vec<PathBuf> {
    let home = dirs::home_dir().unwrap_or_default();
    [".local/share/Steam", ".steam/steam", ".var/app/com.valvesoftware.Steam/.local/share/Steam"]
        .map(|p| home.join(p))
        .into()
}

/// The part of an account's id that its file names use.
fn account_id(steam_id: u64) -> u32 {
    steam_id as u32
}

/// The account that logged in last. PCs can hold files for several.
pub fn current_account(steam: &Path) -> Option<u32> {
    parse_logins(&std::fs::read_to_string(steam.join("config/loginusers.vdf")).ok()?)
}

pub fn parse_logins(text: &str) -> Option<u32> {
    let mut account = None;
    let mut newest: Option<(u64, u32)> = None;
    for line in text.lines() {
        let words: Vec<&str> = line.split('"').skip(1).step_by(2).collect();
        match words[..] {
            [id] => account = id.parse().ok().map(account_id).or(account),
            [key, value] if key.eq_ignore_ascii_case("timestamp") => {
                let time = value.parse().unwrap_or(0);
                if let Some(account) = account {
                    newest = newest.max(Some((time, account)));
                }
            }
            _ => {}
        }
    }
    newest.map(|(_, account)| account)
}

pub fn stats_file(steam: &Path, account: u32, appid: u32) -> PathBuf {
    steam.join(format!("appcache/stats/UserGameStats_{account}_{appid}.bin"))
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InstalledGame {
    pub appid: u32,
    pub name: String,
}

pub fn library_folders(steam: &Path) -> Vec<PathBuf> {
    let list = std::fs::read_to_string(steam.join("steamapps/libraryfolders.vdf"));
    let mut folders = vec![steam.to_path_buf()];
    folders.extend(values(&list.unwrap_or_default(), "path").map(PathBuf::from));
    folders
}

/// The name of anything installed through Steam, with or without achievements.
pub fn app_name(steam: &Path, appid: u32) -> Option<String> {
    library_folders(steam).iter().find_map(|folder| {
        let manifest = folder.join(format!("steamapps/appmanifest_{appid}.acf"));
        let name = values(&std::fs::read_to_string(manifest).ok()?, "name").next();
        name
    })
}

/// Installed games that have achievements, by name.
pub fn installed_games(steam: &Path) -> Vec<InstalledGame> {
    let mut games: Vec<InstalledGame> = library_folders(steam)
        .iter()
        .filter_map(|folder| std::fs::read_dir(folder.join("steamapps")).ok())
        .flat_map(|entries| entries.flatten())
        .filter(|e| e.file_name().to_string_lossy().starts_with("appmanifest_"))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|text| {
            let appid = values(&text, "appid").next()?.parse().ok()?;
            let name = values(&text, "name").next()?;
            let schema = load_schema(steam, appid).ok()?;
            schema.achievements().next()?;
            Some(InstalledGame { appid, name })
        })
        .collect();
    games.sort_by_key(|g| g.name.to_lowercase());
    games.dedup();
    games
}

/// Every value of `key` in one of Steam's text files.
fn values<'a>(text: &'a str, key: &'a str) -> impl Iterator<Item = String> + 'a {
    text.lines().filter_map(move |line| {
        let words: Vec<&str> = line.split('"').skip(1).step_by(2).collect();
        match words[..] {
            [k, v] if k == key => Some(v.replace("\\\\", "\\")),
            _ => None,
        }
    })
}

#[cfg(windows)]
pub fn is_running(appid: u32) -> bool {
    running_games().any(|id| id == appid)
}

#[cfg(windows)]
pub fn first_running() -> Option<u32> {
    running_games().next()
}

#[cfg(windows)]
fn running_games() -> impl Iterator<Item = u32> {
    let apps = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey(r"Software\Valve\Steam\Apps");
    apps.into_iter().flat_map(|apps| {
        let ids: Vec<String> = apps.enum_keys().flatten().collect();
        ids.into_iter().filter_map(move |id| {
            let running = apps.open_subkey(&id).ok()?.get_value::<u32, _>("Running").ok()?;
            (running != 0).then(|| id.parse().ok()).flatten()
        })
    })
}

#[cfg(not(windows))]
pub fn is_running(appid: u32) -> bool {
    running_games().any(|id| id == appid)
}

#[cfg(not(windows))]
pub fn first_running() -> Option<u32> {
    running_games().next()
}

/// Steam starts every game through a helper whose arguments name the game.
#[cfg(not(windows))]
fn running_games() -> impl Iterator<Item = u32> {
    std::fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|p| {
        let args = std::fs::read(p.path().join("cmdline")).ok()?;
        let mut args = args.split(|&b| b == 0);
        args.find(|a| *a == b"SteamLaunch")?;
        std::str::from_utf8(args.next()?.strip_prefix(b"AppId=")?).ok()?.parse().ok()
    })
}

pub fn schema_file(steam: &Path, appid: u32) -> PathBuf {
    steam.join(format!("appcache/stats/UserGameStatsSchema_{appid}.bin"))
}

pub fn load_schema(steam: &Path, appid: u32) -> Result<Schema> {
    let data = std::fs::read(schema_file(steam, appid)).context(
        "Steam has no achievement list for this game yet. Start the game once, then try again.",
    )?;
    Schema::parse(&data)
}

/// Percent of all players on Steam who have each achievement. Needs no account or key.
pub async fn global_percentages(appid: u32) -> Result<Vec<(String, f64)>> {
    let url = format!(
        "https://api.steampowered.com/ISteamUserStats/GetGlobalAchievementPercentagesForApp/v2/\
         ?gameid={appid}"
    );
    let reply = reqwest::get(url).await?.error_for_status()?;
    let reply: serde_json::Value = reply.json().await?;
    let list = reply["achievementpercentages"]["achievements"].as_array().context("no list")?;
    let percent = |v: &serde_json::Value| v.as_f64().or_else(|| v.as_str()?.parse().ok());
    Ok(list
        .iter()
        .filter_map(|a| Some((a["name"].as_str()?.to_string(), percent(&a["percent"])?)))
        .collect())
}
