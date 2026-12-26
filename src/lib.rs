//! horae — shared pieces of Horae: where its state lives, and
//! the ontology it is built from.

pub mod access;
pub mod api;
pub mod clip;
pub mod cloud;
pub mod config;
pub mod copia;
pub mod enqueue;
pub mod http;
pub mod item;
pub mod service_token;
pub mod sizes;
pub mod soul;
pub mod status;
pub mod worker;

/// Horae's own vocabulary, compiled in, so the query index is built from the
/// ontology and never from the data.
pub const HORAE_TTL: &str = include_str!("../ontology/horae.ttl");

/// The shared base every Subtexture vocabulary subclasses (a copy of
/// subtexture-org/subtexture/ontology/subtexture.ttl).
pub const SUBTEXTURE_TTL: &str = include_str!("../ontology/subtexture.ttl");

/// The abstract namespace: its names are asked for under their concrete
/// spellings and never stored themselves.
pub const SUBTEXTURE_NS: &str = "https://subtexture.org/ontology/subtexture/";

/// The rewrite index, built once at start from the ontology alone (never
/// from data). Used only on the public query route and the CLI; Horae's own
/// claim and queue queries never go through rewrite.
pub fn query_index() -> Result<calamus::Index, String> {
    calamus::Index::from_turtle(&[SUBTEXTURE_TTL, HORAE_TTL], &[SUBTEXTURE_NS])
        .map_err(|e| format!("ontology would not index: {e}"))
}

/// Where Subtexture keeps config, identity and state, as every daemon in the
/// stack resolves it (tessera).
pub fn paths() -> tessera::SubtexturePaths {
    tessera::SubtexturePaths::from_env().unwrap_or_else(|_| tessera::SubtexturePaths::for_home("."))
}

/// `~/.local/state/subtexture/run/horaed.pid`.
pub fn pid_file() -> std::path::PathBuf {
    paths().pid_file("horaed")
}

/// `~/.local/state/subtexture/logs/horaed.log`.
pub fn log_file() -> std::path::PathBuf {
    paths().log_file("horaed")
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_ontology_indexes() {
        super::query_index().expect("subtexture.ttl + horae.ttl build a calamus index");
    }
}
