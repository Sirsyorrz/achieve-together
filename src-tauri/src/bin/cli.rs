//! Runs the app without its window, for trying things out: achieve-cli [data folder] [relay link]

use std::path::PathBuf;
use std::sync::Arc;

use achieve_together::app::App;
use achieve_together::{data_dir, init_tls, server};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    achieve_together::reset::worker();
    let mut args = std::env::args().skip(1);
    let folder = args.next().map(PathBuf::from).unwrap_or_else(data_dir);
    let relay = args.next();

    init_tls();
    let app = App::start(folder, relay.as_deref(), Arc::new(|text| println!("notice: {text}")))?;
    let listener = server::bind().await?;
    println!("http://{}", listener.local_addr()?);
    tokio::select! {
        result = server::serve(listener, app) => result,
        _ = tokio::signal::ctrl_c() => Ok(()),
    }
}
