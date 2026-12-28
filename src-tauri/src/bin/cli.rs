//! Runs the host without the desktop window.

use std::path::PathBuf;

use achiv_together::host::Host;
use achiv_together::store::Store;
use achiv_together::{server, steam, RELAY_URL};
use anyhow::{Context, Result};

const USAGE: &str = "usage: achiv-cli <appid> <your name> <data file> [relay url]";

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [appid, name, file, rest @ ..] = args.as_slice() else { anyhow::bail!(USAGE) };
    let appid: u32 = appid.parse().context(USAGE)?;
    let relay = rest.first().map_or(RELAY_URL, String::as_str);

    achiv_together::init_tls();
    let steam = steam::find_steam().context("Steam was not found")?;
    let schema = steam::load_schema(&steam, appid)?;
    let store = Store::open(&PathBuf::from(file))?;
    let host = Host::open(store, relay, appid, &schema, name).await?;
    let listener = server::bind().await?;
    println!("board: http://{}", listener.local_addr()?);
    println!("room code: {}", host.board()?.host.map(|h| h.code).unwrap_or_default());

    tokio::spawn(host.clone().run());
    tokio::select! {
        result = server::serve(listener, host) => result,
        _ = tokio::signal::ctrl_c() => Ok(()),
    }
}
