//! Who may do what to a store, decided by tessera's shared gates so every
//! Subtexture daemon answers the same way.
//!
//! The machine runs in one of two modes (`auth_mode` in Subtexture's
//! `config.toml`, or `SUBTEXTURE_AUTH_MODE`):
//!
//!   permissive  a request with no token is allowed. A token that is sent
//!               must still be good, and may change only its own store.
//!   enforced    every read and every change needs a token: reads for the
//!               store's owner, the machine's owner, or a reader the graph
//!               names; changes for the two owners only.
//!
//! A service acting under a grant needs `horae:read` to read and
//! `horae:write` to change.

use crate::soul::Soul;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tessera::{AuthMode, Caller, Denial, GraphDescriptor, StoreIdentity};

/// What a route does to the store it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// See what the queue holds: list, one item, SPARQL.
    Read,
    /// Change the queue: add, enqueue, cancel.
    Write,
}

const READ_SCOPE: &str = "horae:read";
const WRITE_SCOPE: &str = "horae:write";

/// How long a mode read from disk is trusted before it is read again: a
/// change of mode takes hold within moments, and no request waits on it.
const MODE_FRESH_FOR: Duration = Duration::from_secs(2);

/// The mode in force, and how many reads the stricter mode would have
/// refused while this one let them through.
pub struct Gate {
    paths: Option<tessera::SubtexturePaths>,
    ttl: Duration,
    mode: Mutex<Option<(Instant, AuthMode)>>,
    would_refuse: AtomicU64,
}

impl Default for Gate {
    fn default() -> Self {
        Self {
            paths: None,
            ttl: MODE_FRESH_FOR,
            mode: Mutex::new(None),
            would_refuse: AtomicU64::new(0),
        }
    }
}

impl Gate {
    /// A gate reading `config.toml` from `paths` rather than process
    /// environment variables, with a chosen cache lifetime (for tests).
    pub fn for_paths(paths: tessera::SubtexturePaths, ttl: Duration) -> Self {
        Self {
            paths: Some(paths),
            ttl,
            mode: Mutex::new(None),
            would_refuse: AtomicU64::new(0),
        }
    }

    /// The mode in force. A setting that cannot be read is treated as
    /// enforced: a mistyped mode must never open a machine up.
    pub fn mode(&self) -> AuthMode {
        let mut held = self.mode.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, mode)) = *held {
            if at.elapsed() < self.ttl {
                return mode;
            }
        }
        let read = match &self.paths {
            Some(p) => p.auth_mode_from_file(),
            None => crate::paths().auth_mode(),
        };
        let mode = read.unwrap_or_else(|e| {
            eprintln!("horaed: the auth mode could not be read ({}); running enforced until it can", e.0);
            AuthMode::Enforced
        });
        *held = Some((Instant::now(), mode));
        mode
    }

    /// Requests let through in permissive mode that enforced mode would
    /// have refused, since start.
    pub fn would_refuse(&self) -> u64 {
        self.would_refuse.load(Ordering::Relaxed)
    }

    /// Whether `caller` may do `need` to `soul`'s store, under the mode in force.
    pub fn permits(&self, caller: Option<&Caller>, soul: &Soul, need: Need, machine_owner: Option<&tessera::Owner>) -> Result<(), Denial> {
        let mode = self.mode();
        let verdict = permits_under(mode, caller, soul, need, machine_owner);
        if verdict.is_ok() && mode == AuthMode::Permissive
            && permits_under(AuthMode::Enforced, caller, soul, need, machine_owner).is_err() {
            self.would_refuse.fetch_add(1, Ordering::Relaxed);
        }
        verdict
    }
}

/// [`Gate::permits`] under a given mode.
pub fn permits_under(mode: AuthMode, caller: Option<&Caller>, soul: &Soul, need: Need, machine_owner: Option<&tessera::Owner>) -> Result<(), Denial> {
    match need {
        Need::Read => tessera::check_store_read(mode, caller, &soul.identity(), &soul.graphs(), READ_SCOPE, machine_owner),
        Need::Write => tessera::check_store_write(mode, caller, &soul.identity(), WRITE_SCOPE, machine_owner),
    }
}

impl Soul {
    /// The store as tessera names it.
    pub fn identity(&self) -> StoreIdentity<'_> {
        StoreIdentity::new(&self.org, &self.name).with_genesis(Some(&self.id))
    }

    /// The description of the store's one graph: its name, whose it is and
    /// who may read it, from `<root>/.lex/repo.yml` (`private` when omitted).
    pub fn graphs(&self) -> Vec<GraphDescriptor> {
        let oxigraph::model::GraphName::NamedNode(graph) = &self.graph else { return Vec::new() };
        let (visibility, readable_by) = crate::soul::repo_access(&self.root, &self.base);
        vec![GraphDescriptor {
            graph: graph.as_str().to_string(),
            kind: Some("queue".to_string()),
            owner: Some(self.identity().owner_soul_iri()),
            visibility,
            readable_by,
        }]
    }
}
