//! Achievements a group can reach together, such as opening 1000 packs between everyone.
//!
//! Players send how much they have in total, never what they just added, so a message that
//! arrives twice changes nothing.

use std::collections::BTreeMap;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::store::{Mode, Store, Unlock};

/// Stands in for a player where everyone reached an achievement together.
pub const GROUP: &str = "group";

/// Everything a save says about one player.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Totals {
    pub counts: BTreeMap<String, u64>,
    /// Which cards were ever collected: a bit for each card of a set, as hex.
    pub cards: BTreeMap<String, String>,
}

impl Totals {
    /// The most of both. Loading an older save must not take anything away.
    pub fn merge(&mut self, other: &Totals) {
        for (key, count) in &other.counts {
            let own = self.counts.entry(key.clone()).or_default();
            *own = (*own).max(*count);
        }
        for (set, cards) in &other.cards {
            let own = self.cards.entry(set.clone()).or_default();
            *own = zip(own, cards, |a, b| a | b);
        }
    }

    /// What was added since `base`.
    pub fn since(&self, base: &Totals) -> Totals {
        let count = |key| base.counts.get(key).copied().unwrap_or(0);
        let cards = |set| base.cards.get(set).map_or("", String::as_str);
        Totals {
            counts: self
                .counts
                .iter()
                .map(|(k, n)| (k.clone(), n.saturating_sub(count(k))))
                .collect(),
            cards: self
                .cards
                .iter()
                .map(|(set, own)| (set.clone(), zip(own, cards(set), |a, b| a & !b)))
                .collect(),
        }
    }

    fn collected(&self) -> u64 {
        let digits = self.cards.values().flat_map(|cards| cards.chars());
        digits.filter_map(|c| c.to_digit(16)).map(|d| u64::from(d.count_ones())).sum()
    }

    fn amount(&self, source: Source) -> u64 {
        match source {
            Source::Count(key) => self.counts.get(key).copied().unwrap_or(0),
            Source::Cards => self.collected(),
        }
    }
}

/// Packs yes or no answers into hex, four per digit.
pub fn to_hex(flags: impl IntoIterator<Item = bool>) -> String {
    let flags: Vec<bool> = flags.into_iter().collect();
    let digit = |four: &[bool]| {
        let value = four.iter().enumerate().map(|(i, &on)| u32::from(on) << i).sum();
        char::from_digit(value, 16).unwrap_or('0')
    };
    flags.chunks(4).map(digit).collect()
}

fn zip(a: &str, b: &str, combine: impl Fn(u32, u32) -> u32) -> String {
    let digits = |text: &str| text.chars().map(|c| c.to_digit(16).unwrap_or(0)).collect::<Vec<_>>();
    let (a, b) = (digits(a), digits(b));
    (0..a.len().max(b.len()))
        .map(|i| combine(a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0)) & 15)
        .filter_map(|d| char::from_digit(d, 16))
        .collect()
}

/// What a player's app read from their save.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    /// Tells one shop from another, whatever slot it is saved in.
    pub shop: String,
    /// The shop was started after the player joined, so all of it belongs to the room.
    pub fresh: bool,
    /// When the game saved, on the shared clock.
    pub at: i64,
    pub totals: Totals,
}

/// What the host keeps for a player.
#[derive(Debug, Clone)]
pub struct Saved {
    pub player: String,
    pub shop: String,
    pub at: i64,
    pub totals: Totals,
    /// What the player had before the room, if that doesn't count.
    pub base: Totals,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Source {
    /// Everyone's numbers are added up.
    Count(&'static str),
    /// Different cards across the group. Two players with the same card have one.
    Cards,
}

#[derive(Debug)]
pub struct Goal {
    pub achievement: &'static str,
    pub source: Source,
    pub target: u64,
}

const fn goal(achievement: &'static str, source: Source, target: u64) -> Goal {
    Goal { achievement, source, target }
}

pub const CARD_SHOP: u32 = 3070070;

const CARD_SHOP_GOALS: [Goal; 19] = [
    goal("ACH_OpenPack1", Source::Count("packs"), 100),
    goal("ACH_OpenPack2", Source::Count("packs"), 1000),
    goal("ACH_OpenPack3", Source::Count("packs"), 10_000),
    goal("ACH_OpenPack4", Source::Count("packs"), 25_000),
    goal("ACH_CustomerPlay1", Source::Count("played"), 100),
    goal("ACH_CustomerPlay2", Source::Count("played"), 1500),
    goal("ACH_CustomerPlay3", Source::Count("played"), 5000),
    goal("ACH_Checkout", Source::Count("checkouts"), 1000),
    goal("ACH_SmellyClean1", Source::Count("cleaned"), 100),
    goal("ACH_SmellyClean2", Source::Count("cleaned"), 500),
    goal("ACH_GradingGem1", Source::Count("gemMint"), 10),
    goal("ACH_GradingGem2", Source::Count("gemMint"), 100),
    goal("ACH_GradingGem3", Source::Count("gemMint"), 500),
    goal("ACH_TCGDuel", Source::Count("duels"), 50),
    goal("ACH_CardCollector1", Source::Cards, 100),
    goal("ACH_CardCollector2", Source::Cards, 500),
    goal("ACH_CardCollector3", Source::Cards, 1500),
    goal("ACH_CardCollector4", Source::Cards, 2500),
    goal("ACH_CardCollector5", Source::Cards, 4000),
];

/// What can be reached together in a game. Empty for most.
pub fn goals(appid: u32) -> &'static [Goal] {
    match appid {
        CARD_SHOP => &CARD_SHOP_GOALS,
        _ => &[],
    }
}

/// How far the group is with one achievement.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Shared {
    pub total: u64,
    pub target: u64,
    /// Counts different cards, so the shares can add up to more than the total.
    pub distinct: bool,
    /// Only players whose save was read.
    pub shares: Vec<Share>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Share {
    pub player: String,
    pub amount: u64,
}

/// Progress per achievement. Empty unless the room counts together.
pub fn shared(store: &Store) -> Result<BTreeMap<&'static str, Shared>> {
    let Some(room) = store.room()?.filter(|r| r.combined && r.mode == Mode::Any) else {
        return Ok(BTreeMap::new());
    };
    let saved = store.progress()?;
    let own: Vec<(&str, Totals)> =
        saved.iter().map(|s| (s.player.as_str(), s.totals.since(&s.base))).collect();
    let mut everyone = Totals::default();
    for (_, totals) in &own {
        everyone.merge(totals);
    }
    let one = |goal: &Goal| {
        let shares: Vec<Share> = own
            .iter()
            .map(|(player, t)| Share { player: (*player).into(), amount: t.amount(goal.source) })
            .collect();
        let total = match goal.source {
            Source::Count(_) => shares.iter().map(|s| s.amount).sum(),
            Source::Cards => everyone.collected(),
        };
        let distinct = goal.source == Source::Cards;
        (goal.achievement, Shared { total, target: goal.target, distinct, shares })
    };
    Ok(goals(room.appid).iter().map(one).collect())
}

/// Every unlock per achievement, earliest first, with the group in front where it was first.
pub fn unlocks(store: &Store) -> Result<BTreeMap<String, Vec<Unlock>>> {
    let mut unlocks = store.unlocks()?;
    let shared = shared(store)?;
    for (id, at) in store.reached()? {
        if shared.contains_key(id.as_str()) {
            credit(unlocks.entry(id.clone()).or_default(), &id, at);
        }
    }
    Ok(unlocks)
}

/// Writes down what the group has now reached. Must run after anything `shared` depends on changed.
pub fn refresh(store: &mut Store, now: i64) -> Result<()> {
    let shared = shared(store)?;
    if shared.is_empty() {
        return Ok(());
    }
    let latest = store.progress()?.iter().map(|s| s.at).max().unwrap_or(now).min(now);
    let reached = shared.iter().filter(|(_, s)| s.total >= s.target).map(|(id, _)| *id).collect();
    store.set_reached(&reached, latest)
}

fn credit(unlocks: &mut Vec<Unlock>, achievement: &str, at: i64) {
    if unlocks.first().is_none_or(|u| at < u.at) {
        unlocks.insert(0, Unlock { player: GROUP.into(), achievement: achievement.into(), at });
    }
}
