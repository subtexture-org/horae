//! horaed — the Horae daemon. Started and stopped by `horae start` / `horae stop`.
//!
//! Starts the workers and serves the routes in `http.rs` at once, then opens
//! each squaddie's queue (files + graph) as Syrinx's squad list names it.
//! Syrinx being down delays which souls are served, never the start.

use std::sync::Arc;

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        eprintln!("horaed: {e:#}");
        std::process::exit(1);
    }
}

async fn run() -> anyhow::Result<()> {
    let cfg = horae::config::load()?;
    let config = horae::config::path();
    if config.exists() {
        eprintln!("horaed: config {}", config.display());
    } else {
        eprintln!("horaed: no config at {}, running on defaults", config.display());
    }
    let index = horae::query_index().map_err(anyhow::Error::msg)?;
    let (properties, classes) = index.len();
    eprintln!("horaed {} (pid {}): query index built: {properties} properties and {classes} classes",
        env!("CARGO_PKG_VERSION"), std::process::id());

    // Souls arrive from Syrinx whenever it answers; horaed does not wait for it.
    let souls = horae::soul::Souls::default();
    tokio::spawn(follow_squad(cfg.syrinx_url.clone(), souls.clone()));

    horae::worker::spawn(cfg.clone(), souls.clone());

    let keyring = match cfg.identity.as_str() {
        "off" => tessera::Keyring::Off,
        "subtexture" => tessera::Keyring::subtexture_at(horae::paths().jwks_file()),
        other => anyhow::bail!("identity = {other:?}: expected \"subtexture\" or \"off\""),
    };
    eprintln!("horaed: identity {}", keyring.provider_name());
    let app = Arc::new(horae::http::App { souls, index, keyring, started: horae::item::now() });
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", cfg.port)).await?;
    eprintln!("horaed: listening on http://127.0.0.1:{} (deliver to pand: {})", cfg.port, if cfg.deliver { "on" } else { "off" });
    axum::serve(listener, horae::http::router(app))
        .with_graceful_shutdown(async {
            let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal");
            tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
            eprintln!("horaed: stopping");
        })
        .await?;
    Ok(())
}

/// Asks Syrinx's `GET /squad` for the squaddies' folders: every 5 seconds
/// until it first answers, then every minute, opening any soul not yet open.
async fn follow_squad(syrinx: String, souls: horae::soul::Souls) {
    let url = format!("{}/squad", syrinx.trim_end_matches('/'));
    let mut answered = false;
    let mut said_down = false;
    loop {
        match read_squad(&url).await {
            Ok(folders) => {
                if !answered {
                    eprintln!("horaed: Syrinx names {} squaddie(s)", folders.len());
                }
                answered = true;
                said_down = false;
                // Compared as Soul::open keeps them: with links resolved.
                let folders = folders.into_iter().map(|r| r.canonicalize().unwrap_or(r));
                for root in folders.filter(|r| !souls.has_folder(r)) {
                    let opened = tokio::task::spawn_blocking({
                        let root = root.clone();
                        move || horae::soul::Soul::open(&root)
                    }).await.map_err(anyhow::Error::from).and_then(|r| r);
                    match opened.and_then(|s| { let store = s.pan_store(); souls.add(s).map(|_| store) }) {
                        Ok(store) => eprintln!("horaed: serving {store} from {}", root.display()),
                        Err(e) => eprintln!("horaed: {} not opened: {e:#}", root.display()),
                    }
                }
            }
            Err(e) if !said_down => {
                eprintln!("horaed: Syrinx squad list at {url} not read ({e}); serving {} soul(s), asking again quietly", souls.list().len());
                said_down = true;
            }
            Err(_) => {}
        }
        let wait = if answered { 60 } else { 5 };
        tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
    }
}

async fn read_squad(url: &str) -> Result<Vec<std::path::PathBuf>, String> {
    let url = url.to_string();
    tokio::task::spawn_blocking(move || -> Result<Vec<std::path::PathBuf>, String> {
        let v: serde_json::Value = reqwest::blocking::Client::new().get(&url)
            .timeout(std::time::Duration::from_secs(10)).send().map_err(|e| e.to_string())?
            .error_for_status().map_err(|e| e.to_string())?.json().map_err(|e| e.to_string())?;
        let list = v.get("squad").and_then(|s| s.as_array()).ok_or("no squad list in the answer")?;
        Ok(list.iter().filter_map(|s| s.get("folder")?.as_str().map(std::path::PathBuf::from)).collect())
    }).await.unwrap_or_else(|e| Err(e.to_string()))
}
