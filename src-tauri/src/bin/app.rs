#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::Arc;

use achieve_together::app::App;
use achieve_together::update::{Phase, Request};
use achieve_together::{data_dir, init_tls, server, RELAY_URL};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::webview::DownloadEvent;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_updater::{Update, UpdaterExt};
use tokio::sync::mpsc;

const WINDOW: &str = "main";
const TITLE: &str = "Achieve Together";

fn main() {
    achieve_together::reset::worker();
    // WebKitGTK's DMA-BUF renderer hard-crashes with a Wayland protocol error on
    // NVIDIA. Must be set before GTK initialises.
    #[cfg(target_os = "linux")]
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }
    init_tls();

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|handle, _, _| show(handle)))
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|tauri| Ok(tauri::async_runtime::block_on(start(tauri.handle().clone()))?))
        .run(tauri::generate_context!())
        .expect("error while running the app");
}

async fn start(handle: AppHandle) -> anyhow::Result<()> {
    let notices = handle.clone();
    let notify = Arc::new(move |text: &str| {
        if let Err(e) = notices.notification().builder().title(TITLE).body(text).show() {
            eprintln!("could not show a notification: {e}");
        }
    });
    let app = App::start(data_dir(), RELAY_URL, notify)?;
    let listener = server::bind().await?;
    let url = format!("http://{}/", listener.local_addr()?);
    tauri::async_runtime::spawn(server::serve(listener, app.clone()));

    let (requests, incoming) = mpsc::unbounded_channel();
    app.accept_updates(requests);
    tauri::async_runtime::spawn(updates(handle.clone(), app, incoming));

    let in_tray = match tray(&handle) {
        Ok(()) => true,
        Err(e) => {
            eprintln!("no tray icon, closing the window will quit: {e}");
            false
        }
    };
    let window = WebviewWindowBuilder::new(&handle, WINDOW, WebviewUrl::External(url.parse()?))
        .title(TITLE)
        .inner_size(1400.0, 880.0)
        .on_download(|_, event| {
            if let DownloadEvent::Requested { destination, .. } = event {
                let name = destination.file_name().map(|n| n.to_owned()).unwrap_or_default();
                if let Some(folder) = dirs::download_dir() {
                    *destination = folder.join(name);
                }
            }
            true
        })
        .build()?;
    if in_tray {
        let hidden = window.clone();
        window.on_window_event(move |event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = hidden.hide();
            }
        });
    }
    Ok(())
}

fn show(handle: &AppHandle) {
    if let Some(window) = handle.get_webview_window(WINDOW) {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

fn tray(handle: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(handle, "open", "Open", true, None::<&str>)?;
    let quit = MenuItem::with_id(handle, "quit", "Quit", true, None::<&str>)?;
    let mut tray = TrayIconBuilder::new()
        .tooltip(TITLE)
        .menu(&Menu::with_items(handle, &[&open, &quit])?)
        .show_menu_on_left_click(false)
        .on_menu_event(|handle, event| match event.id().as_ref() {
            "quit" => handle.exit(0),
            _ => show(handle),
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show(tray.app_handle());
            }
        });
    if let Some(icon) = handle.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(handle)?;
    Ok(())
}

async fn updates(handle: AppHandle, app: Arc<App>, mut requests: mpsc::UnboundedReceiver<Request>) {
    let mut found = look(&handle).await.ok().flatten();
    if let Some(update) = &found {
        app.set_update(Phase::Found { version: update.version.clone() });
    }
    while let Some(request) = requests.recv().await {
        match request {
            Request::Check => {
                let phase = match look(&handle).await {
                    Ok(Some(update)) => {
                        let version = update.version.clone();
                        found = Some(update);
                        Phase::Found { version }
                    }
                    Ok(None) => Phase::Note { text: "already up to date".into() },
                    Err(e) => Phase::Note { text: format!("update check failed: {e}") },
                };
                app.set_update(phase);
            }
            Request::Install => {
                let Some(update) = &found else { continue };
                app.set_update(Phase::Downloading { percent: 0 });
                let (mut got, mut shown) = (0, 0);
                let progress = |chunk: usize, total: Option<u64>| {
                    got += chunk as u64;
                    let percent = total.filter(|&t| t > 0).map_or(0, |t| got * 100 / t);
                    if percent != shown {
                        shown = percent;
                        app.set_update(Phase::Downloading { percent });
                    }
                };
                let phase = match update.download_and_install(progress, || {}).await {
                    Ok(()) => Phase::Ready,
                    Err(e) => Phase::Note { text: format!("update failed: {e}") },
                };
                app.set_update(phase);
            }
            Request::Restart => handle.restart(),
            Request::Dismiss => app.set_update(Phase::Idle),
        }
    }
}

async fn look(handle: &AppHandle) -> tauri_plugin_updater::Result<Option<Update>> {
    handle.updater()?.check().await
}
