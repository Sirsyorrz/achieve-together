//! Serves the board to the host's own browser.

use std::convert::Infallible;
use std::net::Ipv4Addr;
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream::{self, Stream};
use rust_embed::RustEmbed;
use serde::Deserialize;
use tokio::net::TcpListener;

use crate::host::Host;
use crate::store::Mode;

const PORTS: std::ops::Range<u16> = 4210..4220;

#[derive(RustEmbed)]
#[folder = "../dist"]
#[allow_missing = true]
struct Assets;

type Shared = State<Arc<Host>>;

/// Uses the first free port, so a second copy or another program doesn't block the board.
pub async fn bind() -> Result<TcpListener> {
    for port in PORTS {
        if let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
            return Ok(listener);
        }
    }
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.context("no free port for the board")
}

pub async fn serve(listener: TcpListener, host: Arc<Host>) -> Result<()> {
    Ok(axum::serve(listener, router(host)).await?)
}

pub fn router(host: Arc<Host>) -> Router {
    Router::new()
        .route("/api/board", get(updates))
        .route("/api/mode", post(mode))
        .route("/api/save", get(save))
        .route("/api/exclude", post(exclude))
        .route("/api/lock", post(lock))
        .route("/api/remove", post(remove))
        .route("/api/share", post(share))
        .fallback(asset)
        .layer(middleware::from_fn(only_this_pc))
        .with_state(host)
}

/// Other websites open in the host's browser can reach localhost too. They can't fake these
/// headers, so checking them keeps such sites from reading or changing the room.
async fn only_this_pc(request: Request, next: Next) -> Response {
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

async fn updates(State(host): Shared) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let mut changes = host.changes();
    changes.mark_changed();
    let events = stream::unfold((host, changes), |(host, mut changes)| async move {
        changes.changed().await.ok()?;
        let event = match host.board().and_then(|b| Ok(Event::default().json_data(b)?)) {
            Ok(event) => event,
            Err(e) => Event::default().event("problem").data(e.to_string()),
        };
        Some((Ok(event), (host, changes)))
    });
    Sse::new(events).keep_alive(KeepAlive::default())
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
struct NewMode {
    mode: Mode,
}

async fn mode(State(host): Shared, Json(m): Json<NewMode>) -> Done {
    done(host.set_mode(m.mode))
}

/// The board as one file that opens anywhere, with the page and its data inside.
async fn save(State(host): Shared) -> Result<Response, Failure> {
    let board = serde_json::to_string(&host.board()?.shared()).map_err(anyhow::Error::from)?;
    let page = standalone(&board).context("the board page is missing from this build")?;
    let headers = [
        (header::CONTENT_TYPE, "text/html; charset=utf-8"),
        (header::CONTENT_DISPOSITION, "attachment; filename=\"achiv-together.html\""),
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
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"UTF-8\"><title>Achiv Together</title>\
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

async fn exclude(State(host): Shared, Json(e): Json<Exclude>) -> Done {
    done(host.set_excluded(&e.ids, e.excluded))
}

#[derive(Deserialize)]
struct Switch {
    on: bool,
}

async fn lock(State(host): Shared, Json(s): Json<Switch>) -> Done {
    done(host.set_locked(s.on))
}

async fn share(State(host): Shared, Json(s): Json<Switch>) -> Done {
    done(host.set_shared(s.on))
}

#[derive(Deserialize)]
struct Remove {
    id: String,
    removed: bool,
}

async fn remove(State(host): Shared, Json(r): Json<Remove>) -> Done {
    done(host.set_removed(r.id, r.removed))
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
