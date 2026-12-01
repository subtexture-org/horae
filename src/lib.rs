//! horae2 — shared pieces of the Rust Horae: where its state lives, and
//! the ontology it is built from.

use std::path::PathBuf;

pub mod api;
pub mod clip;
pub mod config;
pub mod copia;
pub mod gate;
pub mod http;
pub mod item;
pub mod pylai;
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

/// Where the daemon keeps its pid file and log. `horae2` on purpose: the
/// Python Horae uses ~/.local/state/horae, and a stop here must never reach it.
pub fn state_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| ".".into());
    home.join(".local/state/horae2")
}

pub fn pid_file() -> PathBuf {
    state_dir().join("horaed.pid")
}

pub fn log_file() -> PathBuf {
    state_dir().join("horaed.log")
}
