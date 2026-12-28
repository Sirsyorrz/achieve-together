//! What the host and the relay say to each other. Message shapes match relay/src/protocol.ts.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Settings {
    pub locked: bool,
    pub removed: Vec<String>,
    pub link: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Member {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Incoming {
    Welcome { players: Vec<Member>, settings: Settings },
    Settings { settings: Settings },
    Joined(Member),
    Left(Member),
    Viewer { id: String },
    Message { from: String, data: Value },
    Error { error: String },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Outgoing {
    Send { to: String, data: Value },
    Lock { allow: Vec<String> },
    Unlock,
    Remove { id: String },
    Restore { id: String },
    Share { on: bool },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Created {
    pub code: String,
    pub host_key: String,
    pub created_at: i64,
}

pub async fn create_room(relay_url: &str) -> Result<Created> {
    let response = reqwest::Client::new()
        .post(format!("{relay_url}/rooms"))
        .send()
        .await
        .context("Could not reach the relay, check your internet connection")?;
    if !response.status().is_success() {
        bail!("The relay could not create a room ({})", response.status());
    }
    Ok(response.json().await?)
}
