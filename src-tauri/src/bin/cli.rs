//! Runs the app without its window, for trying things out: achiv-cli [data folder] [relay url]

use std::path::PathBuf;
use std::sync::Arc;

use achiv_together::app::App;
use achiv_together::{data_dir, init_tls, server, RELAY_URL};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    achiv_together::reset::worker();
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
