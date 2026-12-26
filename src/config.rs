//! Horae's config file (`~/.config/subtexture/horae/config.toml`), plus shared
//! `[ports]` defaults from `~/.config/subtexture/config.toml` and store
//! folders from `~/.config/subtexture/stores.toml`.

use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Deserialize, Clone, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// horaed's HTTP port.
    pub port: u16,
    /// Iris, the render gateway. horaed asks Iris for every render and never
    /// a render server directly.
    pub render_url: String,
    /// pand.
    pub pan_url: String,
    /// Hand finished pictures and clips to pand, each picture carrying the
    /// copia block (src/copia.rs). Off: they wait at step deliver in
    /// `.horae/spool/`, so a test install can render without a pand.
    pub deliver: bool,
    pub max_attempts: u32,
    /// How many krea2 renders run at once.
    pub image_workers: usize,
    /// Cloud image models horaed accepts beside krea2, each mapped to the
    /// Arke kind that serves it (`"qwen-image" = "qwencloud"`). Empty: only
    /// krea2 is accepted.
    pub cloud_models: std::collections::BTreeMap<String, String>,
    /// The size each model renders at for each aspect a caller may name:
    /// `[sizes."<model>"]` with `square = "1856x1856"` and so on (a ratio like
    /// `"4:5"` for gemini models). See src/sizes.rs.
    pub sizes: crate::sizes::Sizes,
    /// How many cloud renders run at once. They have their own workers, so a
    /// cloud render never waits behind the krea2 queue.
    pub cloud_image_workers: usize,
    /// The most clips on the clip servers at once (their own threads: clips
    /// and pictures never wait on each other). Within it, two per server that
    /// answers: one rendering and one waiting behind it.
    pub clip_workers: usize,
    /// Seconds a clip may take on the renderer before it is interrupted and
    /// counts one failed attempt.
    pub clip_timeout_secs: u64,
    /// Who is calling: `subtexture` checks tokens with tessera against the
    /// host's `jwks.json` (`~/.config/subtexture/identity/`); `off` checks nothing.
    pub identity: String,
    /// Syrinx. The squad list (`GET /squad`: name, squad, folder) is where
    /// horaed learns which souls it serves, alongside `stores.toml`.
    /// horaed starts without it and adds souls when it answers.
    pub syrinx_url: String,
}

/// Refuses a model name horaed cannot render: krea2 and the configured cloud
/// models are accepted, and the refusal names them.
pub fn check_model(cloud_models: &std::collections::BTreeMap<String, String>, model: &str) -> Result<(), String> {
    if model == crate::item::DEFAULT_MODEL || cloud_models.contains_key(model) {
        return Ok(());
    }
    let known: Vec<&str> = std::iter::once(crate::item::DEFAULT_MODEL)
        .chain(cloud_models.keys().map(String::as_str)).collect();
    Err(format!("unknown model {model:?}; this horaed renders: {}", known.join(", ")))
}

impl Default for Config {
    fn default() -> Self {
        Config {
            port: 7405,
            render_url: "http://127.0.0.1:7406".into(),
            pan_url: "http://127.0.0.1:7403".into(),
            deliver: true,
            max_attempts: 3,
            image_workers: 1,
            cloud_models: Default::default(),
            sizes: Default::default(),
            cloud_image_workers: 2,
            clip_workers: 8,
            clip_timeout_secs: 600,
            identity: "subtexture".into(),
            syrinx_url: "http://127.0.0.1:7400".into(),
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct OwnConfig {
    port: Option<u16>,
    render_url: Option<String>,
    pan_url: Option<String>,
    deliver: Option<bool>,
    max_attempts: Option<u32>,
    image_workers: Option<usize>,
    cloud_models: Option<std::collections::BTreeMap<String, String>>,
    sizes: Option<crate::sizes::Sizes>,
    cloud_image_workers: Option<usize>,
    clip_workers: Option<usize>,
    clip_timeout_secs: Option<u64>,
    identity: Option<String>,
    syrinx_url: Option<String>,
}

#[derive(Default)]
struct GlobalPorts {
    horae: Option<u16>,
    iris: Option<u16>,
    pan: Option<u16>,
    syrinx: Option<u16>,
    gitlex: Option<u16>,
}

fn read_global_ports(global_file: &Path) -> GlobalPorts {
    let Ok(text) = std::fs::read_to_string(global_file) else {
        return GlobalPorts::default();
    };
    let Ok(value) = toml::from_str::<toml::Value>(&text) else {
        return GlobalPorts::default();
    };
    let Some(ports) = value.get("ports").and_then(|v| v.as_table()) else {
        return GlobalPorts::default();
    };
    let port_of = |name: &str| {
        ports.get(name).and_then(|v| v.as_integer()).and_then(|n| u16::try_from(n).ok())
    };
    GlobalPorts {
        horae: port_of("horae"),
        iris: port_of("iris"),
        pan: port_of("pan"),
        syrinx: port_of("syrinx"),
        gitlex: port_of("gitlex").or_else(|| port_of("git-lex")),
    }
}

/// `~/.config/subtexture/horae/config.toml` (or under `$SUBTEXTURE_CONFIG_DIR`).
pub fn path() -> PathBuf {
    crate::paths().subtexture_app_config_file("horae")
}

/// Load Horae's configuration from `paths`: Horae's own `horae/config.toml`
/// wins first, then `[ports]` in Subtexture's shared `config.toml`, then the
/// built-in defaults. A `horae/config.toml` that will not parse, or names an
/// unknown key, is an error so a typo never falls back quietly.
pub fn load_for_paths(paths: &tessera::SubtexturePaths) -> anyhow::Result<Config> {
    let p = paths.subtexture_app_config_file("horae");
    let own: OwnConfig = match std::fs::read_to_string(&p) {
        Ok(text) => toml::from_str(&text).map_err(|e| anyhow::anyhow!("{}: {e}", p.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => OwnConfig::default(),
        Err(e) => return Err(anyhow::anyhow!("cannot read {}: {e}", p.display())),
    };
    let ports = read_global_ports(&paths.global_config_file());
    let defaults = Config::default();
    let local = |p: u16| format!("http://127.0.0.1:{p}");
    let cfg = Config {
        port: own.port.or(ports.horae).unwrap_or(defaults.port),
        render_url: own.render_url.or_else(|| ports.iris.map(local)).unwrap_or(defaults.render_url),
        pan_url: own.pan_url.or_else(|| ports.pan.map(local)).unwrap_or(defaults.pan_url),
        deliver: own.deliver.unwrap_or(defaults.deliver),
        max_attempts: own.max_attempts.unwrap_or(defaults.max_attempts),
        image_workers: own.image_workers.unwrap_or(defaults.image_workers),
        cloud_models: own.cloud_models.unwrap_or(defaults.cloud_models),
        sizes: own.sizes.unwrap_or(defaults.sizes),
        cloud_image_workers: own.cloud_image_workers.unwrap_or(defaults.cloud_image_workers),
        clip_workers: own.clip_workers.unwrap_or(defaults.clip_workers),
        clip_timeout_secs: own.clip_timeout_secs.unwrap_or(defaults.clip_timeout_secs),
        identity: own.identity.unwrap_or(defaults.identity),
        syrinx_url: own.syrinx_url.or_else(|| ports.syrinx.map(local)).unwrap_or(defaults.syrinx_url),
    };
    crate::sizes::validate(&cfg.sizes, &cfg.cloud_models).map_err(|e| anyhow::anyhow!("{}: {e}", p.display()))?;
    Ok(cfg)
}

/// gitlexd's address for `horae query`: `[ports] gitlex` (or `git-lex`) in
/// the shared `config.toml`, else the built-in default.
pub fn gitlexd_url_for_paths(paths: &tessera::SubtexturePaths) -> String {
    let port = read_global_ports(&paths.global_config_file()).gitlex.unwrap_or(GITLEXD_PORT);
    format!("http://127.0.0.1:{port}")
}

/// gitlexd's built-in port.
pub const GITLEXD_PORT: u16 = 7401;

/// The config file, shared `[ports]` defaults, or every built-in default when
/// neither file is present.
pub fn load() -> anyhow::Result<Config> {
    load_for_paths(&crate::paths())
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoreEntry {
    Path(String),
    Table {
        path: Option<String>,
        folder: Option<String>,
    },
}

#[derive(Deserialize, Default)]
struct StoresRegistry {
    #[serde(default)]
    stores: Vec<StoreEntry>,
}

fn expand_home(raw: &str, home: &Path) -> PathBuf {
    if raw == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home.join(rest);
    }
    PathBuf::from(raw)
}

/// Store folders listed in `~/.config/subtexture/stores.toml` (`[[stores]] path = "..."`
/// or `stores = ["..."]`), so `horaed` serves registered souls even before
/// `syrinx` answers.
pub fn registered_stores(paths: &tessera::SubtexturePaths) -> Vec<PathBuf> {
    let file = paths.stores_registry_file();
    let Ok(text) = std::fs::read_to_string(&file) else {
        return Vec::new();
    };
    let parsed: StoresRegistry = match toml::from_str(&text) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("horaed: {} could not be read ({e})", file.display());
            return Vec::new();
        }
    };
    let home = paths.home_dir();
    let mut out = Vec::new();
    for entry in parsed.stores {
        let raw = match entry {
            StoreEntry::Path(s) => Some(s),
            StoreEntry::Table { path, folder } => path.or(folder),
        };
        let Some(raw) = raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) else {
            continue;
        };
        let mut dir = expand_home(&raw, home);
        if dir.file_name().and_then(|n| n.to_str()) == Some(".pan") {
            if let Some(parent) = dir.parent() {
                dir = parent.to_path_buf();
            }
        }
        if dir.exists() && !out.contains(&dir) {
            out.push(dir);
        }
    }
    out
}

#[cfg(test)]
mod model_tests {
    use super::check_model;

    #[test]
    fn krea2_and_configured_models_pass_and_others_are_named() {
        let mut cloud = std::collections::BTreeMap::new();
        assert!(check_model(&cloud, "krea2").is_ok());
        assert!(check_model(&cloud, "qwen-image").is_err());
        cloud.insert("qwen-image".to_string(), "qwencloud".to_string());
        assert!(check_model(&cloud, "qwen-image").is_ok());
        let why = check_model(&cloud, "wan").unwrap_err();
        assert!(why.contains("krea2, qwen-image"), "{why}");
    }
}
