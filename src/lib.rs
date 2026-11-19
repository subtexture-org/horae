//! horae2 — shared pieces of the Rust Horae: where its state lives, and
//! the ontology it is built from.

use std::path::PathBuf;

/// Horae's own vocabulary, compiled in, so the query index is built from the
/// ontology and never from the data.
pub const HORAE_TTL: &str = include_str!("../ontology/horae.ttl");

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
