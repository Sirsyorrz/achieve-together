//! The board as the web page sees it.

use std::collections::HashMap;

use anyhow::{Context, Result};
use serde::Serialize;

use crate::progress::{self, Shared, GROUP};
use crate::store::{Listed, Mode, Store, HOST};
use crate::timeline::{self, Session};
use crate::wire::Status;

/// What is only known while the app runs.
#[derive(Debug, Clone, Default)]
pub struct Live {
    pub connected: bool,
    /// Why the relay won't let the host in, if it won't.
    pub problem: Option<String>,
    pub locked: bool,
    pub link: Option<String>,
    /// Players whose app is connected.
    pub online: HashMap<String, Status>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Board {
    pub appid: u32,
    pub game: String,
    pub mode: Mode,
    pub created_at: i64,
    pub done: usize,
    pub total: usize,
    pub players: Vec<PlayerView>,
    pub busiest_session: Option<Session>,
    pub achievements: Vec<AchievementView>,
    /// Missing on the shared board, which also makes that one view-only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<HostView>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostView {
    pub code: String,
    pub invite: String,
    pub connected: bool,
    pub problem: Option<String>,
    pub locked: bool,
    pub share_url: Option<String>,
    /// Missing if the game has nothing that can be added up.
    pub combined: Option<bool>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerView {
    pub id: String,
    pub name: String,
    pub removed: bool,
    /// Missing while the player's app is offline.
    pub status: Option<Status>,
    /// Milliseconds.
    pub played: i64,
    pub recorded: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AchievementView {
    pub id: String,
    pub name: String,
    pub description: String,
    pub icon: String,
    pub excluded: bool,
    pub rarity: Option<f64>,
    pub done_at: Option<i64>,
    /// Only the first one if that's all the group needs.
    pub unlocks: Vec<UnlockView>,
    /// Set where everyone's numbers are added up.
    pub shared: Option<Shared>,
    /// Who got it on Steam after the group reached it together.
    pub steam: Option<UnlockView>,
}

#[derive(Debug, Serialize)]
pub struct UnlockView {
    pub player: String,
    pub at: i64,
}

pub fn build(store: &Store, live: &Live, relay_url: &str) -> Result<Board> {
    let room = store.room()?.context("no room yet")?;
    let invite = crate::invite::make(relay_url, &room.code);
    let players = store.players()?;
    let needed: Vec<&str> = players.iter().filter(|p| !p.removed).map(|p| p.id.as_str()).collect();
    let mut unlocks = progress::unlocks(store)?;
    let mut shared = progress::shared(store)?;

    let mut achievements = Vec::new();
    for Listed { achievement: a, excluded, rarity } in store.achievements()? {
        let mut unlocks: Vec<UnlockView> = unlocks
            .remove(&a.id)
            .unwrap_or_default()
            .into_iter()
            .map(|u| UnlockView { player: u.player, at: u.at })
            .collect();
        let done_at = match room.mode {
            Mode::Any => unlocks.first().map(|u| u.at),
            // Done when the last of the current players got it.
            Mode::All => needed
                .iter()
                .map(|id| unlocks.iter().find(|u| u.player == *id).map(|u| u.at))
                .collect::<Option<Vec<_>>>()
                .and_then(|times| times.into_iter().max()),
        };
        let mut steam = None;
        if room.mode == Mode::Any {
            let mut rest = unlocks.split_off(unlocks.len().min(1)).into_iter();
            steam = rest.next().filter(|_| unlocks[0].player == GROUP);
        }
        achievements.push(AchievementView {
            icon: icon_url(room.appid, &a.icon),
            shared: shared.remove(a.id.as_str()),
            steam,
            id: a.id,
            name: a.name,
            description: a.description,
            excluded,
            rarity,
            done_at,
            unlocks,
        });
    }

    let played = store.played()?;
    let recordings = timeline::recordings(&store.recordings()?);
    let recorded = timeline::recorded_time(&recordings);
    let first_unlocks =
        achievements.iter().filter(|a| !a.excluded).filter_map(|a| a.unlocks.first());
    let busiest_session = timeline::busiest_session(&played, first_unlocks.map(|u| u.at));

    let goal = achievements.iter().filter(|a| !a.excluded);
    Ok(Board {
        appid: room.appid,
        game: room.game,
        mode: room.mode,
        created_at: room.created_at,
        total: goal.clone().count(),
        done: goal.filter(|a| a.done_at.is_some()).count(),
        players: players
            .into_iter()
            .map(|p| PlayerView {
                status: live.online.get(&p.id).cloned(),
                played: played
                    .iter()
                    .filter(|(id, ..)| *id == p.id)
                    .map(|(_, from, to)| to - from)
                    .sum(),
                recorded: recorded.get(p.id.as_str()).copied().unwrap_or(0),
                id: p.id,
                name: p.name,
                removed: p.removed,
            })
            .collect(),
        busiest_session,
        achievements,
        host: Some(HostView {
            combined: (!progress::goals(room.appid).is_empty()).then_some(room.combined),
            code: room.code,
            connected: live.connected,
            invite,
            problem: live.problem.clone(),
            locked: live.locked,
            share_url: live.link.as_ref().map(|link| format!("{relay_url}/board/{link}")),
        }),
    })
}

impl Board {
    /// The version for people with the shared link: no room code and no removed players.
    pub fn shared(mut self) -> Self {
        self.host = None;
        self.players.retain(|p| !p.removed || p.id == HOST);
        self
    }
}

fn icon_url(appid: u32, icon: &str) -> String {
    if icon.is_empty() {
        return String::new();
    }
    // The older steamcommunity/public addresses lack the icons of some newer games.
    format!("https://shared.fastly.steamstatic.com/community_assets/images/apps/{appid}/{icon}")
}
