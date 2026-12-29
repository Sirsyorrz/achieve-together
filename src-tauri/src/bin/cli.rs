//! Runs the app without its window, for trying things out: achieve-cli [data folder] [relay url]

use std::path::PathBuf;
use std::sync::Arc;

use achieve_together::app::App;
use achieve_together::{data_dir, init_tls, server, RELAY_URL};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    achieve_together::reset::worker();
    let mut args = std::env::args().skip(1);
    let folder = args.next().map(PathBuf::from).unwrap_or_else(data_dir);
    let relay = args.next().unwrap_or_else(|| RELAY_URL.into());

    init_tls();
    let app = App::start(folder, &relay, Arc::new(|text| println!("notice: {text}")))?;
    let listener = server::bind().await?;
    println!("http://{}", listener.local_addr()?);
    tokio::select! {
        result = server::serve(listener, app) => result,
        _ = tokio::signal::ctrl_c() => Ok(()),
    }
}
