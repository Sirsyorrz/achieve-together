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

pub fn load_schema(steam: &Path, appid: u32) -> Result<Schema> {
    let path = steam.join(format!("appcache/stats/UserGameStatsSchema_{appid}.bin"));
    let data = std::fs::read(&path).with_context(|| {
        format!("Steam has no achievement list for game {appid} yet. Start the game once first")
    })?;
    Schema::parse(&data)
}
