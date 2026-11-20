//! horaed — the Horae daemon. Started and stopped by `horae start` / `horae stop`.
//!
//! Opens every configured soul's queue (files + graph), starts the image
//! workers, and serves the routes in `http.rs`.

use std::sync::Arc;

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        eprintln!("horaed: {e:#}");
        std::process::exit(1);
    }
}

async fn run() -> anyhow::Result<()> {
    let cfg = horae2::config::load()?;
    let index = horae2::query_index().map_err(anyhow::Error::msg)?;
    let (properties, classes) = index.len();
    eprintln!("horaed {} (pid {}): query index built: {properties} properties and {classes} classes",
        env!("CARGO_PKG_VERSION"), std::process::id());

    let mut souls = Vec::new();
    for root in &cfg.souls {
        match horae2::soul::Soul::open(root) {
            Ok(s) => souls.push(Arc::new(s)),
            Err(e) => eprintln!("horaed: {} not opened: {e:#}", root.display()),
        }
    }
    if souls.is_empty() {
        anyhow::bail!("no soul opened; list soul folders under souls = [...] in {}", horae2::config::path().display());
    }
    let mut names: Vec<String> = souls.iter().map(|s| s.pan_store()).collect();
    names.sort();
    if names.windows(2).any(|w| w[0] == w[1]) {
        anyhow::bail!("two soul folders name the same org/store; refusing to start");
    }
    let mut ids: Vec<&str> = souls.iter().map(|s| s.id.as_str()).collect();
    ids.sort();
    if ids.windows(2).any(|w| w[0] == w[1]) {
        anyhow::bail!("two soul folders are copies of one repository; refusing to start");
    }

    horae2::worker::spawn(cfg.clone(), souls.clone());

    let keyring = match cfg.identity.as_str() {
        "off" => tessera::Keyring::Off,
        "subtexture" => {
            let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
            tessera::Keyring::subtexture_in_home(&home)
        }
        other => anyhow::bail!("identity = {other:?}: expected \"subtexture\" or \"off\""),
    };
    eprintln!("horaed: identity {}", keyring.provider_name());
    let app = Arc::new(horae2::http::App { souls, index, keyring, started: horae2::item::now() });
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", cfg.port)).await?;
    eprintln!("horaed: listening on http://127.0.0.1:{} (deliver to pand: {})", cfg.port, if cfg.deliver { "on" } else { "off" });
    axum::serve(listener, horae2::http::router(app))
        .with_graceful_shutdown(async {
            let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal");
            tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
            eprintln!("horaed: stopping");
        })
        .await?;
    Ok(())
}
