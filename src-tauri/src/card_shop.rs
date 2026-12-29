//! Reads TCG Card Shop Simulator's saves. Never writes to them.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};
use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::progress::{to_hex, Totals};

const FOLDER: &str = "AppData/LocalLow/OPNeonGames/Card Shop Simulator";
/// 0 is the autosave of whichever shop is being played, the others are saved by hand.
const SLOTS: std::ops::Range<u8> = 0..4;
/// The game's names for what is counted, and ours.
const COUNTS: [(&str, &str); 6] = [
    ("cardPackOpened", "packs"),
    ("customerPlayed", "played"),
    ("manualCheckoutCount", "checkouts"),
    ("smellyCustomerCleaned", "cleaned"),
    ("gemMintCardObtained", "gemMint"),
    ("duelWinCount", "duels"),
];

#[derive(Debug, Clone, PartialEq)]
pub struct File {
    pub path: PathBuf,
    pub modified: SystemTime,
    pub len: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Save {
    pub shop: String,
    pub name: String,
    pub totals: Totals,
}

/// The saves on this PC, newest first.
pub fn files() -> Vec<File> {
    let mut found: Vec<File> = folders()
        .iter()
        .flat_map(|folder| SLOTS.map(|n| folder.join(format!("savedGames_Release{n}.json"))))
        .filter_map(|path| {
            let meta = std::fs::metadata(&path).ok()?;
            Some(File { path, modified: meta.modified().ok()?, len: meta.len() })
        })
        .collect();
    found.sort_by_key(|f| std::cmp::Reverse(f.modified));
    found
}

#[cfg(windows)]
fn folders() -> Vec<PathBuf> {
    dirs::home_dir().map(|home| home.join(FOLDER)).into_iter().collect()
}

#[cfg(not(windows))]
fn folders() -> Vec<PathBuf> {
    use crate::{progress::CARD_SHOP, steam};
    let user = format!("steamapps/compatdata/{CARD_SHOP}/pfx/drive_c/users/steamuser/{FOLDER}");
    let steam = steam::find_steam();
    steam
        .iter()
        .flat_map(|s| steam::library_folders(s))
        .map(|library| library.join(&user))
        .collect()
}

/// The file is copied into memory first, so it is only open for a moment. Windows could refuse
/// to let the game save while someone else has the file open.
pub fn read(path: &Path) -> Result<Save> {
    let data = std::fs::read(path)?;
    parse(&data).with_context(|| format!("could not understand {}", path.display()))
}

pub fn parse(data: &[u8]) -> Result<Save> {
    let raw: Raw = serde_json::from_slice(data)?;
    let lifetime = raw.lifetime.context("no lifetime numbers")?;
    // The game rolls every card's price when a shop is started.
    let prices = raw.prices.context("no card prices")?;
    let rolled: Vec<&Value> = prices.iter().map(|p| &p["generatedMarketPrice"]).collect();
    let digest = Sha256::digest(serde_json::to_vec(&rolled)?);
    let count = |theirs: &str| lifetime[theirs].as_f64().unwrap_or(0.0).max(0.0) as u64;
    Ok(Save {
        shop: digest[..8].iter().map(|b| format!("{b:02x}")).collect(),
        name: raw.name.filter(|n| !n.is_empty()).unwrap_or_else(|| "Unnamed shop".into()),
        totals: Totals {
            counts: COUNTS.iter().map(|(theirs, ours)| (ours.to_string(), count(theirs))).collect(),
            cards: raw.cards.into_iter().collect(),
        },
    })
}

/// The few parts of a save that matter. The rest is skipped without being kept in memory.
#[derive(Default)]
struct Raw {
    name: Option<String>,
    lifetime: Option<Value>,
    prices: Option<Vec<Value>>,
    /// For each set, the cards ever collected. Selling the last copy doesn't undo it.
    cards: Vec<(String, String)>,
}

impl<'de> Deserialize<'de> for Raw {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Parts;
        impl<'de> Visitor<'de> for Parts {
            type Value = Raw;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a save")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Raw, A::Error> {
                let mut raw = Raw::default();
                while let Some(key) = map.next_key::<String>()? {
                    if let Some(set) = key.strip_prefix("m_IsCardCollectedList") {
                        let flags: Vec<Value> = map.next_value()?;
                        let on =
                            |v: &Value| v.as_bool().unwrap_or(v.as_f64().is_some_and(|n| n > 0.0));
                        raw.cards.push((set.to_string(), to_hex(flags.iter().map(on))));
                        continue;
                    }
                    match key.as_str() {
                        "m_PlayerName" => raw.name = map.next_value()?,
                        "m_GameReportDataCollectPermanent" => raw.lifetime = map.next_value()?,
                        "m_GenCardMarketPriceList" => raw.prices = map.next_value()?,
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(raw)
            }
        }
        deserializer.deserialize_map(Parts)
    }
}
