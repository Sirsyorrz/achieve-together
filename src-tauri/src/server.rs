//! Serves the app's pages to this PC, for its window and for a browser.

use std::convert::Infallible;
use std::net::Ipv4Addr;
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::extract::{self, Path, State};
use axum::http::{header, HeaderMap, Method, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream::{self, Stream};
use rust_embed::RustEmbed;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::app::{App, PastRoom, View};
use crate::reset;
use crate::steam::{self, InstalledGame};
use crate::store::Mode;
use crate::update::Request;

const PORTS: std::ops::Range<u16> = 4210..4220;

#[derive(RustEmbed)]
#[folder = "../dist"]
#[allow_missing = true]
struct Assets;

type Shared = State<Arc<App>>;

/// Uses the first free port, so a second copy or another program doesn't block the board.
pub async fn bind() -> Result<TcpListener> {
    for port in PORTS {
        if let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
            return Ok(listener);
        }
    }
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.context("no free port for the board")
}

pub async fn serve(listener: TcpListener, app: Arc<App>) -> Result<()> {
    Ok(axum::serve(listener, router(app)).await?)
}

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/api/app", get(app_updates))
        .route("/api/games", get(games))
        .route("/api/rooms", get(rooms))
        .route("/api/create", post(create))
        .route("/api/reopen", post(reopen))
        .route("/api/delete", post(delete))
        .route("/api/join", post(join))
        .route("/api/relay", post(relay))
        .route("/api/leave", post(leave))
        .route("/api/update", post(update))
        .route("/api/reset", post(reset))
        .route("/api/reset/{appid}", get(reset_plan))
        .route("/api/install-resolve", post(install_resolve))
        .route("/api/fix-obs", post(fix_obs))
        .route("/api/name-files", get(files_named).post(name_files))
        .route("/api/board", get(updates))
        .route("/api/mode", post(mode))
        .route("/api/combined", post(combined))
        .route("/api/switch-shop", post(switch_shop))
        .route("/api/save", get(save))
        .route("/api/exclude", post(exclude))
        .route("/api/lock", post(lock))
        .route("/api/remove", post(remove))
        .route("/api/share", post(share))
        .fallback(asset)
        .layer(middleware::from_fn(only_this_pc))
        .with_state(app)
}

/// Other websites open in the host's browser can reach localhost too. They can't fake these
/// headers, so checking them keeps such sites from reading or changing the room.
async fn only_this_pc(request: extract::Request, next: Next) -> Response {
    if allowed(request.method(), request.headers()) {
        next.run(request).await
    } else {
        StatusCode::FORBIDDEN.into_response()
    }
}

fn allowed(method: &Method, headers: &HeaderMap) -> bool {
    let text = |name| headers.get(name).and_then(|v| v.to_str().ok());
    let Some(host) = text(header::HOST) else { return false };
    let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
    if name != "localhost" && name != "127.0.0.1" {
        return false;
    }
    match text(header::ORIGIN) {
        Some(origin) => origin == format!("http://{host}"),
        None => method == Method::GET,
    }
}

/// Sends `read`'s answer now and after every change.
fn follow<T: Serialize>(
    mut changes: watch::Receiver<()>,
    read: impl Fn() -> Result<T> + Send + 'static,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    changes.mark_changed();
    let events = stream::unfold((changes, read), |(mut changes, read)| async move {
        changes.changed().await.ok()?;
        let event = match read().and_then(|value| Ok(Event::default().json_data(value)?)) {
            Ok(event) => event,
            Err(e) => Event::default().event("problem").data(e.to_string()),
        };
        Some((Ok(event), (changes, read)))
    });
    Sse::new(events).keep_alive(KeepAlive::default())
}

async fn app_updates(State(app): Shared) -> impl IntoResponse {
    follow(app.changes(), move || Ok::<View, _>(app.view()))
}

async fn updates(State(app): Shared) -> Result<impl IntoResponse, Failure> {
    let host = app.host()?;
    // An open page must not keep a closed room's file open.
    let room = Arc::downgrade(&host);
    Ok(follow(host.changes(), move || room.upgrade().context("This room is closed.")?.board()))
}

async fn games() -> Json<Vec<InstalledGame>> {
    let list = || steam::find_steam().map(|s| steam::installed_games(&s)).unwrap_or_default();
    Json(tokio::task::spawn_blocking(list).await.unwrap_or_default())
}

async fn rooms(State(app): Shared) -> Json<Vec<PastRoom>> {
    Json(app.past_rooms())
}

struct Failure(anyhow::Error);

impl From<anyhow::Error> for Failure {
    fn from(e: anyhow::Error) -> Self {
        Self(e)
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (StatusCode::CONFLICT, self.0.to_string()).into_response()
    }
}

type Done = Result<StatusCode, Failure>;

fn done(result: Result<()>) -> Done {
    result?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Create {
    name: String,
    appid: u32,
    #[serde(default)]
    count_existing: bool,
}

async fn create(State(app): Shared, Json(c): Json<Create>) -> Done {
    done(app.create(&c.name, c.appid, c.count_existing).await)
}

#[derive(Deserialize)]
struct Hosted {
    code: String,
}

async fn reopen(State(app): Shared, Json(r): Json<Hosted>) -> Done {
    done(app.reopen(&r.code).await)
}

async fn delete(State(app): Shared, Json(r): Json<Hosted>) -> Done {
    done(app.delete(&r.code).await)
}

#[derive(Deserialize)]
struct Join {
    name: String,
    invite: String,
}

async fn join(State(app): Shared, Json(j): Json<Join>) -> Done {
    done(app.join(&j.name, &j.invite).await)
}

#[derive(Deserialize)]
struct Relay {
    link: String,
}

async fn relay(State(app): Shared, Json(r): Json<Relay>) -> Done {
    done(app.set_relay(&r.link))
}

async fn leave(State(app): Shared) -> Done {
    done(app.leave().await)
}

#[derive(Deserialize)]
struct Update {
    request: Request,
}

async fn update(State(app): Shared, Json(u): Json<Update>) -> Done {
    done(app.ask_update(u.request))
}

/// Runs slow work without holding up everything else.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<Json<T>, Failure> {
    let result = tokio::task::spawn_blocking(work).await.map_err(anyhow::Error::from)?;
    Ok(Json(result?))
}

async fn reset_plan(Path(appid): Path<u32>) -> Result<Json<reset::Plan>, Failure> {
    blocking(move || reset::plan(appid)).await
}

#[derive(Deserialize)]
struct Reset {
    appid: u32,
    typed: String,
}

async fn reset(State(app): Shared, Json(r): Json<Reset>) -> Result<Json<reset::Outcome>, Failure> {
    blocking(move || app.reset(r.appid, &r.typed)).await
}

async fn install_resolve(State(app): Shared) -> Result<Json<String>, Failure> {
    blocking(move || app.install_resolve()).await
}

async fn fix_obs(State(app): Shared) -> Done {
    done(app.fix_obs().await)
}

async fn files_named(State(app): Shared) -> Result<Json<bool>, Failure> {
    Ok(Json(app.files_named().await?))
}

async fn name_files(State(app): Shared, Json(s): Json<Switch>) -> Done {
    done(app.name_files(s.on).await)
}

#[derive(Deserialize)]
struct NewMode {
    mode: Mode,
}

async fn mode(State(app): Shared, Json(m): Json<NewMode>) -> Done {
    done(app.host()?.set_mode(m.mode))
}

/// The board as one file that opens anywhere, with the page and its data inside.
async fn save(State(app): Shared) -> Result<Response, Failure> {
    let board =
        serde_json::to_string(&app.host()?.board()?.shared()).map_err(anyhow::Error::from)?;
    let page = standalone(&board).context("the board page is missing from this build")?;
    let headers = [
        (header::CONTENT_TYPE, "text/html; charset=utf-8"),
        (header::CONTENT_DISPOSITION, "attachment; filename=\"achieve-together.html\""),
    ];
    Ok((headers, page).into_response())
}

fn standalone(board: &str) -> Option<String> {
    let (mut script, mut style) = (String::new(), String::new());
    for name in Assets::iter() {
        let target = match name.rsplit_once('.')?.1 {
            "js" => &mut script,
            "css" => &mut style,
            _ => continue,
        };
        target.push_str(std::str::from_utf8(&Assets::get(&name)?.data).ok()?);
    }
    // "</script" inside a string would end the tag early.
    let (board, script) = (board.replace('<', "\\u003c"), script.replace("</script", "<\\/script"));
    Some(format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"UTF-8\"><title>Achieve Together</title>\
         <style>{style}</style></head><body><div id=\"root\"></div>\
         <script>window.savedBoard={{at:{at},board:{board}}}</script>\
         <script type=\"module\">{script}</script></body></html>",
        at = crate::now_ms(),
    ))
}

#[derive(Deserialize)]
struct Exclude {
    ids: Vec<String>,
    excluded: bool,
}

async fn exclude(State(app): Shared, Json(e): Json<Exclude>) -> Done {
    done(app.host()?.set_excluded(&e.ids, e.excluded))
}

#[derive(Deserialize)]
struct Switch {
    on: bool,
}

async fn combined(State(app): Shared, Json(s): Json<Switch>) -> Done {
    done(app.host()?.set_combined(s.on))
}

async fn switch_shop(State(app): Shared) -> Done {
    app.switch_shop();
    done(Ok(()))
}

async fn lock(State(app): Shared, Json(s): Json<Switch>) -> Done {
    done(app.host()?.set_locked(s.on))
}

async fn share(State(app): Shared, Json(s): Json<Switch>) -> Done {
    done(app.host()?.set_shared(s.on))
}

#[derive(Deserialize)]
struct Remove {
    id: String,
    removed: bool,
}

async fn remove(State(app): Shared, Json(r): Json<Remove>) -> Done {
    done(app.host()?.set_removed(r.id, r.removed))
}

async fn asset(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    match Assets::get(path) {
        Some(file) => {
            let kind = file.metadata.mimetype().to_string();
            ([(header::CONTENT_TYPE, kind)], file.data).into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}
