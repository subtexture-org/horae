//! `~/.config/horae2/config.toml`. Every tunable lives here; nothing else.

use serde::Deserialize;
use std::path::PathBuf;

#[derive(Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    /// horaed's HTTP port. 1220 while the Python Horae holds 1217.
    pub port: u16,
    /// Iris. Always Iris, never Arke.
    pub render_url: String,
    /// pand.
    pub pan_url: String,
    /// Hand finished pictures to pand, each carrying the copia block
    /// (src/copia.rs). Off: they wait at step deliver in `.horae/spool/`.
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
            deliver: false,
            max_attempts: 3,
            image_workers: 1,
            clip_workers: 8,
            clip_timeout_secs: 1200,
            identity: "subtexture".into(),
            syrinx_url: "http://127.0.0.1:7405".into(),
        }
    }
}

pub fn path() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| ".".into());
    home.join(".config/horae2/config.toml")
}

pub fn load() -> anyhow::Result<Config> {
    let p = path();
    let text = std::fs::read_to_string(&p)
        .map_err(|e| anyhow::anyhow!("cannot read {}: {e}", p.display()))?;
    toml::from_str(&text).map_err(|e| anyhow::anyhow!("{}: {e}", p.display()))
}
