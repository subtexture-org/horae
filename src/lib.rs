//! horae — shared pieces of Horae: where its state lives, and
//! the ontology it is built from.

use std::path::PathBuf;

pub mod api;
pub mod clip;
pub mod config;
pub mod copia;
pub mod enqueue;
pub mod http;
pub mod item;
pub mod soul;
pub mod status;
pub mod worker;

/// Horae's own vocabulary, compiled in, so the query index is built from the
/// ontology and never from the data.
pub const HORAE_TTL: &str = include_str!("../ontology/horae.ttl");

/// The shared base every Subtexture vocabulary subclasses (a copy of
/// repolex-ai/subtexture/ontology/subtexture.ttl).
pub const SUBTEXTURE_TTL: &str = include_str!("../ontology/subtexture.ttl");

/// The abstract namespace: its names are asked for under their concrete
/// spellings and never stored themselves.
pub const SUBTEXTURE_NS: &str = "https://repolex.ai/ontology/subtexture/";

/// The rewrite index, built once at start from the ontology alone (never
/// from data). Used only on the public query route and the CLI; Horae's own
/// claim and queue queries never go through rewrite.
pub fn query_index() -> Result<calamus::Index, String> {
    calamus::Index::from_turtle(&[SUBTEXTURE_TTL, HORAE_TTL], &[SUBTEXTURE_NS])
        .map_err(|e| format!("ontology would not index: {e}"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_ontology_indexes() {
        super::query_index().expect("subtexture.ttl + horae.ttl build a calamus index");
    }
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| ".".into())
}

/// The shared Subtexture config folder: `$SUBTEXTURE_CONFIG_DIR`, else
/// `~/.config/subtexture` when it exists. None means a standalone install.
pub fn subtexture_config_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("SUBTEXTURE_CONFIG_DIR") {
        return Some(PathBuf::from(dir));
    }
    let dir = home().join(".config/subtexture");
    dir.is_dir().then_some(dir)
}

/// Inside a Subtexture install the pid file goes in
/// `~/.local/state/subtexture/run/` and the log in `.../logs/`; standalone,
/// both go in `~/.local/state/horae/`.
fn state_path(kind: &str, file: &str) -> PathBuf {
    match subtexture_config_dir() {
        Some(_) => home().join(".local/state/subtexture").join(kind).join(file),
        None => home().join(".local/state/horae").join(file),
    }
}

pub fn pid_file() -> PathBuf {
    state_path("run", "horaed.pid")
}

pub fn log_file() -> PathBuf {
    state_path("logs", "horaed.log")
}
