//! Horae's config file. Every tunable lives here; nothing else. With no file,
//! every value takes its default.

use serde::Deserialize;
use std::path::PathBuf;

#[derive(Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    /// horaed's HTTP port.
    pub port: u16,
    /// Iris. Always Iris, never Arke.
    pub render_url: String,
    /// pand.
    pub pan_url: String,
    /// Hand finished pictures and clips to pand, each picture carrying the
    /// copia block (src/copia.rs). Off: they wait at step deliver in
    /// `.horae/spool/`, so a test install can render without a pand.
    pub deliver: bool,
    pub max_attempts: u32,
    /// How many renders run at once.
    pub image_workers: usize,
    /// The most clips on the clip servers at once (their own threads: clips
    /// and pictures never wait on each other). Within it, two per server that
    /// answers: one rendering and one waiting behind it.
    pub clip_workers: usize,
    /// Seconds a clip may take on the renderer before it is interrupted and
    /// counts one failed attempt.
    pub clip_timeout_secs: u64,
    /// Who is calling: `subtexture` checks tokens with tessera against
    /// `~/.lex/identity/jwks.json`; `off` checks nothing.
    pub identity: String,
    /// Syrinx. The squad list (`GET /squad`: name, squad, folder) is where
    /// horaed learns which souls it serves; horaed keeps no list of its own.
    /// horaed starts without it and adds souls when it answers.
    pub syrinx_url: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            port: 1220,
            render_url: "http://127.0.0.1:1215".into(),
            pan_url: "http://127.0.0.1:7401".into(),
            deliver: true,
            max_attempts: 3,
            image_workers: 1,
            clip_workers: 8,
            clip_timeout_secs: 600,
            identity: "subtexture".into(),
            syrinx_url: "http://127.0.0.1:7405".into(),
        }
    }
}

/// `$SUBTEXTURE_CONFIG_DIR/horae/config.toml`, else
/// `~/.config/subtexture/horae/config.toml` when `~/.config/subtexture`
/// exists, else `~/.config/horae/config.toml` for a standalone install.
pub fn path() -> PathBuf {
    match crate::subtexture_config_dir() {
        Some(dir) => dir.join("horae/config.toml"),
        None => std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| ".".into())
            .join(".config/horae/config.toml"),
    }
}

/// The config file, or every default when there is none. A file that is there
/// but will not parse is an error: a typo must never fall back silently.
pub fn load() -> anyhow::Result<Config> {
    let p = path();
    match std::fs::read_to_string(&p) {
        Ok(text) => toml::from_str(&text).map_err(|e| anyhow::anyhow!("{}: {e}", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(anyhow::anyhow!("cannot read {}: {e}", p.display())),
    }
}
