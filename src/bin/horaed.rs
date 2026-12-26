//! horaed — the Horae daemon. Started and stopped by `horae daemon` (`horae start` / `horae stop`).
//!
//! Starts the workers and serves the routes in `http.rs` at once, then opens
//! each soul's queue (files + graph) from `stores.toml` and Syrinx's squad
//! list. Syrinx being down delays only souls not yet in `stores.toml`, never
//! the start.

use horae::service_token::ServiceToken;
use std::collections::HashSet;
use std::path::PathBuf;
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

    let service_token = ServiceToken::horaed();

    // Souls arrive from stores.toml immediately and from Syrinx whenever it answers.
    let souls = horae::soul::Souls::default();
    tokio::spawn(follow_squad(cfg.syrinx_url.clone(), souls.clone(), service_token.clone()));

    horae::worker::spawn_with_token(cfg.clone(), souls.clone(), service_token);

    let keyring = match cfg.identity.as_str() {
        "off" => tessera::Keyring::Off,
        "subtexture" => tessera::Keyring::subtexture_at(horae::paths().jwks_file()),
        other => anyhow::bail!("identity = {other:?}: expected \"subtexture\" or \"off\""),
    };
    eprintln!("horaed: identity {}", keyring.provider_name());
    let gate = horae::access::Gate::default();
    eprintln!("horaed: auth mode {}", gate.mode().as_str());
    let app = Arc::new(horae::http::App {
        souls,
        index,
        keyring,
        gate,
        started: horae::item::now(),
        port: cfg.port,
        cloud_models: cfg.cloud_models.clone(),
        sizes: cfg.sizes.clone(),
    });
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

async fn open_folders(
    folders: impl IntoIterator<Item = PathBuf>,
    souls: &horae::soul::Souls,
    warned: &mut HashSet<PathBuf>,
) {
    let mut seen = HashSet::new();
    for raw in folders {
        let root = raw.canonicalize().unwrap_or(raw);
        if !seen.insert(root.clone()) || souls.has_folder(&root) {
            continue;
        }
        let opened = tokio::task::spawn_blocking({
            let root = root.clone();
            move || horae::soul::Soul::open(&root)
        }).await.map_err(anyhow::Error::from).and_then(|r| r);
        match opened.and_then(|s| { let store = s.pan_store(); souls.add(s).map(|_| store) }) {
            Ok(store) => {
                warned.remove(&root);
                eprintln!("horaed: serving {store} from {}", root.display());
            }
            Err(e) => {
                if warned.insert(root.clone()) {
                    eprintln!("horaed: {} not opened: {e:#}", root.display());
                }
            }
        }
    }
}

/// Reads `stores.toml` and asks Syrinx's `GET /squad` for the squaddies'
/// folders: every 5 seconds until Syrinx first answers, then every minute,
/// opening any soul not yet open.
async fn follow_squad(syrinx: String, souls: horae::soul::Souls, service: ServiceToken) {
    let url = format!("{}/squad", syrinx.trim_end_matches('/'));
    let mut answered = false;
    let mut said_down = false;
    let mut warned = HashSet::new();
    loop {
        let registered = horae::config::registered_stores(&horae::paths());
        open_folders(registered, &souls, &mut warned).await;

        match read_squad(&url, &service).await {
            Ok(folders) => {
                if !answered {
                    eprintln!("horaed: Syrinx names {} squaddie(s)", folders.len());
                }
                answered = true;
                said_down = false;
                open_folders(folders, &souls, &mut warned).await;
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

async fn read_squad(url: &str, service: &ServiceToken) -> Result<Vec<PathBuf>, String> {
    let url = url.to_string();
    let service = service.clone();
    tokio::task::spawn_blocking(move || -> Result<Vec<PathBuf>, String> {
        let client = reqwest::blocking::Client::new();
        let resp = service
            .send_blocking(|| client.get(&url).timeout(std::time::Duration::from_secs(10)))
            .map_err(|e| e.to_string())?
            .error_for_status()
            .map_err(|e| e.to_string())?;
        let v: serde_json::Value = resp.json().map_err(|e| e.to_string())?;
        let list = v.get("squad").and_then(|s| s.as_array()).ok_or("no squad list in the answer")?;
        Ok(list.iter().filter_map(|s| s.get("folder")?.as_str().map(PathBuf::from)).collect())
    }).await.unwrap_or_else(|e| Err(e.to_string()))
}
