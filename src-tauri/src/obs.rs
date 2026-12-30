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

use crate::naming;
use crate::source_record::Filter;
use crate::wire::Video;

const OUTPUT_EVENTS: u32 = 1 << 6;
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);
const LOADING_TIMEOUT: Duration = Duration::from_secs(60);
const NOT_READY: u64 = 207;
/// Only a safety net for when this app isn't running. Must be longer than any file it leaves
/// between its own splits, which also restart OBS's count.
pub const SPLIT_MINUTES: u32 = 75;
const LOW_SPACE_GB: u64 = 50;
/// What to aim for until the host's own height is known.
const GOOD_HEIGHT: u32 = 1080;
/// OBS's FPSType for a frame rate given as FPSNum and FPSDen.
pub const FRACTIONAL_FPS: u32 = 2;
pub const DATE_FORMAT: &str = "%CCYY-%MM-%DD %hh-%mm-%ss";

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

/// OBS is connected but silent, which a new connection may cure.
#[derive(Debug)]
pub struct NoAnswer(String);

impl std::fmt::Display for NoAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "OBS isn't answering ({}). If this stays, restart OBS.", self.0)
    }
}

impl std::error::Error for NoAnswer {}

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

    let hello = timeout(REPLY_TIMEOUT, read(&mut stream)).await??;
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
    let client = Client { outbox, waiting, next_id: Arc::default() };
    client.wait_until_loaded().await?;
    Ok((client, incoming))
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
    pub video: Option<Video>,
    pub problems: Vec<String>,
    /// Whether `Client::fix` would help.
    pub fixable: bool,
    /// Armed Source Record filters, which record what counts if there are any.
    pub filters: Vec<Filter>,
}

impl Client {
    /// OBS accepts connections before it has loaded, and refuses every request until then.
    async fn wait_until_loaded(&self) -> Result<()> {
        let loaded = async {
            while self.request("GetVersion", Value::Null).await?["requestStatus"]["code"]
                == NOT_READY
            {
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            Ok(())
        };
        timeout(LOADING_TIMEOUT, loaded).await.map_err(|_| NoAnswer("GetVersion".into()))?
    }

    pub(crate) async fn call(&self, request: &str, data: Value) -> Result<Value> {
        let body = self.request(request, data).await?;
        if body["requestStatus"]["result"] != true {
            let comment = body["requestStatus"]["comment"].as_str().unwrap_or("request failed");
            bail!("OBS: {comment} ({request})");
        }
        Ok(body["responseData"].clone())
    }

    async fn request(&self, request: &str, data: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed).to_string();
        let (reply, answer) = oneshot::channel();
        self.waiting.lock().unwrap().insert(id.clone(), reply);
        self.outbox.send(json!({ "op": 6, "d": {
            "requestType": request, "requestId": id, "requestData": data,
        }}))?;
        let body = timeout(REPLY_TIMEOUT, answer).await.map_err(|_| NoAnswer(request.into()))?;
        body.context("OBS closed the connection")
    }

    /// Null if it was never set and has no default.
    pub(crate) async fn raw_setting(&self, category: &str, name: &str) -> Result<Value> {
        let data = json!({ "parameterCategory": category, "parameterName": name });
        Ok(self.call("GetProfileParameter", data).await?["parameterValue"].take())
    }

    async fn setting(&self, category: &str, name: &str) -> Result<String> {
        let value = self.raw_setting(category, name).await?;
        Ok(value.as_str().unwrap_or_default().to_string())
    }

    pub(crate) async fn set(&self, category: &str, name: &str, value: &str) -> Result<()> {
        self.set_raw(category, name, value.into()).await
    }

    /// Null removes it.
    pub(crate) async fn set_raw(&self, category: &str, name: &str, value: Value) -> Result<()> {
        let data = json!({
            "parameterCategory": category, "parameterName": name, "parameterValue": value,
        });
        self.call("SetProfileParameter", data).await?;
        Ok(())
    }

    /// The part of OBS's settings that holds the recording options in use.
    pub(crate) async fn section(&self) -> Result<&'static str> {
        let advanced = self.setting("Output", "Mode").await? == "Advanced";
        Ok(if advanced { "AdvOut" } else { "SimpleOutput" })
    }

    pub(crate) async fn video(&self) -> Result<Screen> {
        let video = self.call("GetVideoSettings", Value::Null).await?;
        let number = |key: &str| {
            let value = video[key].as_u64().with_context(|| format!("OBS sent no {key}"))?;
            Ok::<_, anyhow::Error>(u32::try_from(value)?)
        };
        let output = (number("outputWidth")?, number("outputHeight")?);
        let rescaled = self.rescaled().await?;
        let (width, height) = rescaled.unwrap_or(output);
        Ok(Screen {
            canvas: (number("baseWidth")?, number("baseHeight")?),
            output,
            rescaled: rescaled.is_some(),
            recorded: Video {
                width,
                height,
                fps_num: number("fpsNumerator")?,
                fps_den: number("fpsDenominator")?,
            },
        })
    }

    /// What `screen` becomes when OBS restarts, if its video settings were changed since it opened.
    pub(crate) async fn planned(&self, screen: &Screen) -> Result<Screen> {
        let mut planned = screen.clone();
        let mut numbers = [0; 5];
        for (number, name) in
            numbers.iter_mut().zip(["OutputCX", "OutputCY", "FPSType", "FPSNum", "FPSDen"])
        {
            *number = self.setting("Video", name).await?.parse::<u32>().unwrap_or(0);
        }
        let [width, height, fps_type, fps_num, fps_den] = numbers;
        if width > 0 && height > 0 {
            // OBS rounds sizes down like this.
            planned.output = (width & !3, height & !1);
            if !planned.rescaled {
                (planned.recorded.width, planned.recorded.height) = planned.output;
            }
        }
        if fps_type == FRACTIONAL_FPS && fps_num > 0 && fps_den > 0 {
            (planned.recorded.fps_num, planned.recorded.fps_den) = (fps_num, fps_den);
        }
        Ok(planned)
    }

    /// The size recordings are changed to, which only advanced settings can do.
    async fn rescaled(&self) -> Result<Option<(u32, u32)>> {
        if self.section().await? != "AdvOut" {
            return Ok(None);
        }
        let filter = self.setting("AdvOut", "RecRescaleFilter").await?;
        if matches!(filter.as_str(), "" | "0") {
            return Ok(None);
        }
        Ok(parse_size(&self.setting("AdvOut", "RecRescaleRes").await?))
    }

    async fn tallest_monitor(&self) -> Result<Option<(u32, u32)>> {
        let reply = self.call("GetMonitorList", Value::Null).await?;
        let monitors = reply["monitors"].as_array().into_iter().flatten();
        let sizes = monitors.filter_map(|m| {
            Some((m["monitorWidth"].as_u64()? as u32, m["monitorHeight"].as_u64()? as u32))
        });
        Ok(sizes.max_by_key(|size| size.1))
    }

    pub async fn add_chapter(&self, name: &str) -> Result<()> {
        self.call("CreateRecordChapter", json!({ "chapterName": name })).await?;
        Ok(())
    }

    /// Goes on in a new file at the next keyframe. False if paused, when OBS can't.
    pub async fn split(&self) -> Result<bool> {
        let status = self.call("GetRecordStatus", Value::Null).await?;
        if status["outputPaused"] == true {
            return Ok(false);
        }
        self.call("SplitRecordFile", Value::Null).await?;
        Ok(true)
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

    /// `host` is what the host records, if this PC should match it.
    pub async fn check(&self, host: Option<Video>, player: &str) -> Result<Checkup> {
        let mut found = Checkup::default();
        let version = self.call("GetVersion", Value::Null).await?;
        let version = version["obsVersion"].as_str().unwrap_or_default().to_string();
        let number = |i| version.split('.').nth(i).and_then(|n| n.parse::<u32>().ok());
        if (number(0), number(1)) < (Some(30), Some(2)) {
            found.problems.push(format!("OBS {version} is too old. Update it to 30.2 or newer."));
            return Ok(found);
        }

        found.filters = self.source_record_filters().await?;
        // Even the ones that are off, because turning one on can start it, and then it's too late.
        if found.filters.iter().any(|f| !f.is_set_up(player)) {
            found.problems.push(
                "The Source Record filter isn't set up to split and name recordings with the \
                 host."
                    .into(),
            );
        }
        found.filters.retain(|f| f.armed);
        if !found.filters.is_empty() {
            return self.check_source_record(host, found).await;
        }

        let screen = self.video().await?;
        found.video = Some(screen.recorded);
        let planned = self.planned(&screen).await?;
        found.problems.extend(planned.problems(host));
        found.fixable = !found.problems.is_empty();
        found.problems.extend(restart_problem(&screen, &planned));
        if screen.canvas.1 < GOOD_HEIGHT {
            // Not fixed for them, because it would move everything in their scenes.
            let monitor = self.tallest_monitor().await.ok().flatten();
            if let Some((width, height)) = monitor.filter(|m| m.1 >= GOOD_HEIGHT) {
                found.problems.push(format!(
                    "OBS's canvas is only {}x{}, but your screen is {width}x{height}. \
                     Change the Base Resolution in OBS under Settings > Video.",
                    screen.canvas.0, screen.canvas.1
                ));
            }
        }

        if !self.files_named(player).await? {
            found
                .problems
                .push("Recording file names don't have the player's name in them.".into());
            found.fixable = true;
        }

        let section = self.section().await?;
        if section == "AdvOut" && self.setting(section, "RecType").await? == "FFmpeg" {
            found.problems.push(
                "OBS uses a custom recording type, which can't have chapter markers. In OBS, set \
                 Settings > Output > Recording > Type to Standard."
                    .into(),
            );
            return Ok(found);
        }
        if section == "SimpleOutput" {
            // Not fixed for them, because advanced mode has its own folder, encoder and quality.
            found.problems.push(
                "OBS can't split recordings with the host in Simple output mode, so you'll get one \
                 long file. In OBS, set Settings > Output > Output Mode to Advanced, then check \
                 the path and encoder in its Recording tab."
                    .into(),
            );
            let quality = self.setting(section, "RecQuality").await?;
            if let Some(why) = quality_problem(&quality) {
                found.problems.push(format!(
                    "{why} In OBS, set Settings > Output > Recording Quality to High Quality."
                ));
            }
        }
        if self.setting(section, "RecFormat2").await? != "hybrid_mp4" {
            found.problems.push("OBS isn't recording as Hybrid MP4.".into());
            found.fixable = true;
        } else if self.recorder().await?.is_some_and(|(_, kind)| kind != "mp4_output") {
            // Until it restarts, OBS writes plain MP4 files, which a crash would ruin.
            found.problems.push("Restart OBS to finish switching to Hybrid MP4.".into());
        }
        if section == "AdvOut" && !self.splits_set_up().await? {
            found.problems.push("OBS isn't set up to split recordings with the host.".into());
            found.fixable = true;
        }

        found.problems.extend(space_problem(&self.record_folder().await?));
        Ok(found)
    }

    async fn record_folder(&self) -> Result<String> {
        let folder = self.call("GetRecordDirectory", Value::Null).await?;
        Ok(folder["recordDirectory"].as_str().unwrap_or_default().to_string())
    }

    /// The size is that of the recorded source, so only the frame rate has to match.
    async fn check_source_record(
        &self,
        host: Option<Video>,
        mut found: Checkup,
    ) -> Result<Checkup> {
        let screen = self.video().await?;
        let planned = self.planned(&screen).await?;
        let mut video = screen.recorded;
        if let Some((width, height)) =
            self.source_recording(&found.filters).await?.and_then(|active| active.size)
        {
            video = Video { width, height, ..video };
        }
        found.video = Some(video);
        found.problems.extend(fps_problem(planned.recorded, host));
        found.fixable = !found.problems.is_empty();
        found.problems.extend(restart_problem(&screen, &planned));
        if found.filters.iter().any(Filter::is_custom) {
            found.problems.push(
                "The Source Record filter uses a custom FFmpeg output, which can't be split. \
                 Turn that off in the filter."
                    .into(),
            );
        }
        let folder = match found.filters.iter().find_map(Filter::folder) {
            Some(folder) => folder.to_string(),
            None => self.record_folder().await?,
        };
        found.problems.extend(space_problem(&folder));
        Ok(found)
    }

    async fn splits_set_up(&self) -> Result<bool> {
        Ok(self.setting("AdvOut", "RecSplitFile").await? == "true"
            && self.setting("AdvOut", "RecSplitFileType").await? == "Time"
            && self.setting("AdvOut", "RecSplitFileTime").await? == SPLIT_MINUTES.to_string())
    }

    /// Puts the player's name in front of recording file names, or takes it away again.
    pub async fn name_files(&self, player: Option<&str>) -> Result<()> {
        let format = player.map(file_name_format).unwrap_or_else(|| DATE_FORMAT.into());
        self.set("Output", "FilenameFormatting", &format).await
    }

    /// Adds the player's name unless someone chose their own file names.
    pub async fn name_files_by_default(&self, player: &str) -> Result<()> {
        if self.setting("Output", "FilenameFormatting").await? == DATE_FORMAT {
            self.name_files(Some(player)).await?;
        }
        Ok(())
    }

    pub async fn files_named(&self, player: &str) -> Result<bool> {
        Ok(self.setting("Output", "FilenameFormatting").await? == file_name_format(player))
    }
}

/// The sizes OBS works with.
#[derive(Debug, Clone, PartialEq)]
pub struct Screen {
    pub canvas: (u32, u32),
    pub output: (u32, u32),
    /// Recordings have their own size instead of `output`.
    pub rescaled: bool,
    pub recorded: Video,
}

type Fixed = ((u32, u32), (u32, u32), bool);

impl Screen {
    /// As tall as the host's recordings, or as tall as this canvas allows, in its own shape.
    pub fn wanted_size(&self, host: Option<Video>) -> (u32, u32) {
        let (width, height) = self.canvas;
        let target = host.map_or(GOOD_HEIGHT, |h| h.height);
        if height <= target {
            return self.canvas;
        }
        // Video sizes have to be even.
        let scaled = f64::from(width) * f64::from(target) / f64::from(height);
        ((scaled / 2.0).round() as u32 * 2, target)
    }

    fn too_small(&self, host: Option<Video>) -> bool {
        self.recorded.height < self.wanted_size(host).1
    }

    /// The size and frame rate that solve `problems`, and whether recordings have to stop having
    /// their own size for it. Nothing if all is well.
    pub fn fixed(&self, host: Option<Video>, fps_only: bool) -> Option<Fixed> {
        let too_small = !fps_only && self.too_small(host);
        if !too_small && fps_problem(self.recorded, host).is_none() {
            return None;
        }
        let wanted = self.wanted_size(host);
        let size = if too_small && self.output.1 < wanted.1 { wanted } else { self.output };
        let rate = host.unwrap_or(self.recorded);
        Some((size, (rate.fps_num, rate.fps_den), too_small && self.rescaled))
    }

    /// Problems that `Client::fix` solves.
    pub fn problems(&self, host: Option<Video>) -> Vec<String> {
        let mut problems = Vec::new();
        let Video { width, height, .. } = self.recorded;
        if self.too_small(host) {
            let (w, h) = self.wanted_size(host);
            problems.push(format!("OBS records at {width}x{height}, but could at {w}x{h}."));
        }
        problems.extend(fps_problem(self.recorded, host));
        problems
    }
}

fn fps_problem(video: Video, host: Option<Video>) -> Option<String> {
    let fps = video.fps();
    let host = host.map(|h| h.fps()).filter(|&h| h != fps)?;
    Some(format!("OBS records at {fps} fps, the host at {host} fps."))
}

fn restart_problem(now: &Screen, planned: &Screen) -> Option<String> {
    let changed = now != planned;
    changed.then(|| "Restart OBS to finish changing its size or frame rate.".into())
}

fn space_problem(folder: &str) -> Option<String> {
    let free = free_gb(Path::new(folder)).filter(|&gb| gb < LOW_SPACE_GB)?;
    Some(format!("Only {free} GB is free where OBS records."))
}

fn parse_size(text: &str) -> Option<(u32, u32)> {
    let (width, height) = text.split_once('x')?;
    Some((width.trim().parse().ok()?, height.trim().parse().ok()?))
}

/// Only for OBS's simple output mode.
fn quality_problem(quality: &str) -> Option<&'static str> {
    match quality {
        "Stream" => Some("OBS records at streaming quality, which looks blurry."),
        "Lossless" => Some("OBS records lossless, which makes huge files without chapter markers."),
        _ => None,
    }
}

pub fn file_name_format(player: &str) -> String {
    format!("{} {DATE_FORMAT}", naming::safe(player)).trim().to_string()
}

fn free_gb(folder: &Path) -> Option<u64> {
    let disks = Disks::new_with_refreshed_list().ok()?;
    let disk = disks
        .iter()
        .filter(|d| folder.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().components().count())?;
    Some(disk.available_space() / 1_000_000_000)
}
