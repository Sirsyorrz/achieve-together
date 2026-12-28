//! Talks to OBS on this PC over its built-in WebSocket.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use base64::prelude::{Engine, BASE64_STANDARD};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sysinfo::{Disks, ProcessRefreshKind, ProcessesToUpdate, System};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

const OUTPUT_EVENTS: u32 = 1 << 6;
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);
const SPLIT_MINUTES: &str = "59";
const LOW_SPACE_GB: u64 = 50;
const DEFAULT_NAME: &str = "%CCYY-%MM-%DD %hh-%mm-%ss";

#[derive(Debug, Clone, PartialEq)]
pub struct Access {
    pub port: u16,
    pub password: String,
}

/// Where OBS keeps its WebSocket settings, if OBS has ever run here.
fn config_file() -> Option<PathBuf> {
    let home = dirs::home_dir()?;
    [
        dirs::config_dir()?.join("obs-studio"),
        home.join(".var/app/com.obsproject.Studio/config/obs-studio"),
    ]
    .into_iter()
    .find(|p| p.is_dir())
    .map(|p| p.join("plugin_config/obs-websocket/config.json"))
}

#[derive(Debug, PartialEq)]
pub enum Setup {
    Ready(Access),
    NotInstalled,
    /// OBS would overwrite the change when it closes.
    CloseFirst,
}

/// Reads the WebSocket settings, turning the WebSocket on if OBS is closed.
pub fn prepare() -> Result<Setup> {
    let Some(file) = config_file() else { return Ok(Setup::NotInstalled) };
    let config = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let config: Value = config.unwrap_or_else(|| json!({}));
    if let Some(access) = access(&config) {
        return Ok(Setup::Ready(access));
    }
    if is_open() {
        return Ok(Setup::CloseFirst);
    }
    let config = turn_on(config);
    std::fs::create_dir_all(file.parent().context("no folder")?)?;
    let temporary = file.with_extension("json.new");
    std::fs::write(&temporary, serde_json::to_vec_pretty(&config)?)?;
    std::fs::rename(&temporary, &file)?;
    access(&config).map(Setup::Ready).context("could not turn on the OBS WebSocket")
}

fn access(config: &Value) -> Option<Access> {
    let on = config["server_enabled"].as_bool()?;
    let needs_password = config["auth_required"].as_bool().unwrap_or(true);
    let password = config["server_password"].as_str().unwrap_or_default();
    let port = config["server_port"].as_u64().unwrap_or(4455) as u16;
    (on && (!needs_password || !password.is_empty()))
        .then(|| Access { port, password: password.into() })
}

/// Keeps the user's own port and password if they have them.
pub fn turn_on(mut config: Value) -> Value {
    config["server_enabled"] = true.into();
    config["first_load"] = false.into();
    if config["server_port"].as_u64().is_none() {
        config["server_port"] = 4455.into();
    }
    if config["server_password"].as_str().unwrap_or_default().is_empty() {
        config["auth_required"] = true.into();
        config["server_password"] = crate::random_hex(12).into();
    }
    config
}

fn is_open() -> bool {
    // Unsure counts as open: changing the file under a running OBS would do nothing.
    let Ok(mut system) = System::new() else { return true };
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    let open = system
        .processes()
        .values()
        .any(|p| matches!(p.name().to_str(), Some("obs" | "obs64.exe" | "obs32.exe")));
    open
}

fn auth_reply(password: &str, salt: &str, challenge: &str) -> String {
    let hash = |text: String| BASE64_STANDARD.encode(Sha256::digest(text));
    hash(hash(format!("{password}{salt}")) + challenge)
}

#[derive(Debug, Clone, PartialEq)]
pub enum ObsEvent {
    Started(PathBuf),
    Split(PathBuf),
    Stopped,
}

fn parse_event(body: &Value) -> Option<ObsEvent> {
    let data = &body["eventData"];
    let path = |key: &str| data[key].as_str().map(PathBuf::from);
    match (body["eventType"].as_str()?, data["outputState"].as_str()) {
        ("RecordStateChanged", Some("OBS_WEBSOCKET_OUTPUT_STARTED")) => {
            Some(ObsEvent::Started(path("outputPath")?))
        }
        ("RecordStateChanged", Some("OBS_WEBSOCKET_OUTPUT_STOPPED")) => Some(ObsEvent::Stopped),
        ("RecordFileChanged", _) => Some(ObsEvent::Split(path("newOutputPath")?)),
        _ => None,
    }
}

type Waiting = Arc<Mutex<HashMap<String, oneshot::Sender<Value>>>>;

#[derive(Clone)]
pub struct Client {
    outbox: mpsc::UnboundedSender<Value>,
    waiting: Waiting,
    next_id: Arc<AtomicU64>,
}

/// Events come with the local time they arrived. The channel closes when OBS goes away.
pub type Events = mpsc::UnboundedReceiver<(i64, ObsEvent)>;

pub async fn connect(access: &Access) -> Result<(Client, Events)> {
    let url = format!("ws://127.0.0.1:{}", access.port);
    let connecting = tokio_tungstenite::connect_async(url);
    let (socket, _) = timeout(Duration::from_secs(3), connecting).await??;
    let (mut sink, mut stream) = socket.split();

    let hello = read(&mut stream).await?;
    let mut identify = json!({ "rpcVersion": 1, "eventSubscriptions": OUTPUT_EVENTS });
    let auth = &hello["d"]["authentication"];
    if let (Some(salt), Some(challenge)) = (auth["salt"].as_str(), auth["challenge"].as_str()) {
        identify["authentication"] = auth_reply(&access.password, salt, challenge).into();
    }
    sink.send(Message::text(json!({ "op": 1, "d": identify }).to_string())).await?;
    let ready = timeout(REPLY_TIMEOUT, read(&mut stream)).await?;
    ready.map_err(|_| anyhow!("OBS did not accept the WebSocket password"))?;

    let (outbox, mut outgoing) = mpsc::unbounded_channel::<Value>();
    let (events, incoming) = mpsc::unbounded_channel();
    let waiting = Waiting::default();
    let replies = waiting.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                message = outgoing.recv() => {
                    let Some(message) = message else { break };
                    if sink.send(Message::text(message.to_string())).await.is_err() { break }
                }
                message = read(&mut stream) => {
                    let Ok(message) = message else { break };
                    let now = crate::now_ms();
                    let body = &message["d"];
                    if message["op"] == 7 {
                        let id = body["requestId"].as_str().unwrap_or_default();
                        if let Some(reply) = replies.lock().unwrap().remove(id) {
                            let _ = reply.send(body.clone());
                        }
                    } else if let Some(event) = parse_event(body) {
                        if events.send((now, event)).is_err() { break }
                    }
                }
            }
        }
        // Dropping these fails every open request at once.
        replies.lock().unwrap().clear();
    });
    Ok((Client { outbox, waiting, next_id: Arc::default() }, incoming))
}

async fn read<S>(stream: &mut S) -> Result<Value>
where
    S: StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    loop {
        match stream.next().await.context("OBS closed the connection")?? {
            Message::Text(text) => return Ok(serde_json::from_str(&text)?),
            Message::Close(_) => bail!("OBS closed the connection"),
            _ => {}
        }
    }
}

/// A recording that was already running when the app connected.
#[derive(Debug, Clone, PartialEq)]
pub struct Running {
    pub path: PathBuf,
    pub elapsed_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Checkup {
    pub fps: Option<f64>,
    pub problems: Vec<String>,
    /// Whether `Client::fix` would help.
    pub fixable: bool,
}

impl Client {
    async fn call(&self, request: &str, data: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed).to_string();
        let (reply, answer) = oneshot::channel();
        self.waiting.lock().unwrap().insert(id.clone(), reply);
        self.outbox.send(json!({ "op": 6, "d": {
            "requestType": request, "requestId": id, "requestData": data,
        }}))?;
        let body = timeout(REPLY_TIMEOUT, answer).await.context("OBS did not answer")??;
        if body["requestStatus"]["result"] != true {
            bail!("OBS: {}", body["requestStatus"]["comment"].as_str().unwrap_or("request failed"));
        }
        Ok(body["responseData"].clone())
    }

    async fn setting(&self, category: &str, name: &str) -> Result<String> {
        let data = json!({ "parameterCategory": category, "parameterName": name });
        let reply = self.call("GetProfileParameter", data).await?;
        Ok(reply["parameterValue"].as_str().unwrap_or_default().to_string())
    }

    async fn set(&self, category: &str, name: &str, value: &str) -> Result<()> {
        let data = json!({
            "parameterCategory": category, "parameterName": name, "parameterValue": value,
        });
        self.call("SetProfileParameter", data).await?;
        Ok(())
    }

    /// The part of OBS's settings that holds the recording options in use.
    async fn section(&self) -> Result<&'static str> {
        let advanced = self.setting("Output", "Mode").await? == "Advanced";
        Ok(if advanced { "AdvOut" } else { "SimpleOutput" })
    }

    pub async fn add_chapter(&self, name: &str) -> Result<()> {
        self.call("CreateRecordChapter", json!({ "chapterName": name })).await?;
        Ok(())
    }

    /// The output that writes recordings, as (name, kind).
    async fn recorder(&self) -> Result<Option<(String, String)>> {
        let reply = self.call("GetOutputList", Value::Null).await?;
        let outputs = reply["outputs"].as_array().cloned().unwrap_or_default();
        Ok(outputs.iter().find_map(|o| {
            let name = o["outputName"].as_str()?;
            let kind = o["outputKind"].as_str()?;
            name.ends_with("_file_output").then(|| (name.to_string(), kind.to_string()))
        }))
    }

    pub async fn running(&self) -> Result<Option<Running>> {
        let status = self.call("GetRecordStatus", Value::Null).await?;
        if status["outputActive"] != true {
            return Ok(None);
        }
        let (name, _) = self.recorder().await?.context("no recording output")?;
        let settings = self.call("GetOutputSettings", json!({ "outputName": name })).await?;
        let path = settings["outputSettings"]["path"].as_str().context("no recording path")?;
        let elapsed_ms = status["outputDuration"].as_f64().unwrap_or(0.0) as i64;
        Ok(Some(Running { path: path.into(), elapsed_ms }))
    }

    pub async fn check(&self) -> Result<Checkup> {
        let mut found = Checkup::default();
        let version = self.call("GetVersion", Value::Null).await?;
        let version = version["obsVersion"].as_str().unwrap_or_default().to_string();
        let number = |i| version.split('.').nth(i).and_then(|n| n.parse::<u32>().ok());
        if (number(0), number(1)) < (Some(30), Some(2)) {
            found.problems.push(format!("OBS {version} is too old. Update it to 30.2 or newer."));
            return Ok(found);
        }

        let video = self.call("GetVideoSettings", Value::Null).await?;
        let (fps, per) = (video["fpsNumerator"].as_f64(), video["fpsDenominator"].as_f64());
        found.fps = fps.zip(per).map(|(fps, per)| (fps / per * 100.0).round() / 100.0);

        let section = self.section().await?;
        if self.setting(section, "RecFormat2").await? != "hybrid_mp4" {
            found.problems.push("OBS isn't recording as Hybrid MP4.".into());
            found.fixable = true;
        } else if self.recorder().await?.is_some_and(|(_, kind)| kind != "mp4_output") {
            // Until it restarts, OBS writes plain MP4 files, which a crash would ruin.
            found.problems.push("Restart OBS to finish switching to Hybrid MP4.".into());
        }
        if section == "AdvOut" && self.setting(section, "RecSplitFile").await? != "true" {
            found.problems.push("OBS isn't splitting long recordings into hourly files.".into());
            found.fixable = true;
        }

        let folder = self.call("GetRecordDirectory", Value::Null).await?;
        let folder = folder["recordDirectory"].as_str().unwrap_or_default().to_string();
        if let Some(free) = free_gb(Path::new(&folder)).filter(|&gb| gb < LOW_SPACE_GB) {
            found.problems.push(format!("Only {free} GB is free where OBS records."));
        }
        Ok(found)
    }

    /// Applies the recording settings everyone needs.
    pub async fn fix(&self) -> Result<()> {
        let status = self.call("GetRecordStatus", Value::Null).await?;
        if status["outputActive"] == true {
            bail!("Stop recording first.");
        }
        let section = self.section().await?;
        self.set(section, "RecFormat2", "hybrid_mp4").await?;
        if section == "AdvOut" {
            self.set(section, "RecSplitFile", "true").await?;
            self.set(section, "RecSplitFileType", "Time").await?;
            self.set(section, "RecSplitFileTime", SPLIT_MINUTES).await?;
        }
        Ok(())
    }

    /// Puts the player's name in front of recording file names, or takes it away again.
    pub async fn name_files(&self, player: Option<&str>) -> Result<()> {
        let format = player.map(file_name_format).unwrap_or_else(|| DEFAULT_NAME.into());
        self.set("Output", "FilenameFormatting", &format).await
    }

    pub async fn files_named(&self, player: &str) -> Result<bool> {
        Ok(self.setting("Output", "FilenameFormatting").await? == file_name_format(player))
    }
}

/// `%` starts a code in OBS, and the rest can't be in Windows file names.
fn file_name_format(player: &str) -> String {
    let safe: String =
        player.chars().filter(|c| !c.is_control() && !r#"%\/:*?"<>|"#.contains(*c)).collect();
    format!("{} {DEFAULT_NAME}", safe.trim()).trim().to_string()
}

fn free_gb(folder: &Path) -> Option<u64> {
    let disks = Disks::new_with_refreshed_list().ok()?;
    let disk = disks
        .iter()
        .filter(|d| folder.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().components().count())?;
    Some(disk.available_space() / 1_000_000_000)
}
