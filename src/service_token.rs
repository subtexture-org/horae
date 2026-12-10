//! Horae's outbound service token (`git lex identity token --service horaed`).
//!
//! Mints and holds a short-lived Subtexture service token in memory for ten
//! minutes, refreshes once when an upstream daemon answers 401, and returns
//! `None` quietly when no grant exists so permissive installs work unchanged.

use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The service name passed to `git lex identity token --service`.
pub const DEFAULT_SERVICE_NAME: &str = "horaed";

/// How long an in-memory service token is reused before a fresh one is minted.
pub const SERVICE_TOKEN_TTL: Duration = Duration::from_secs(600);

type TokenFetcher = Box<dyn Fn() -> Option<String> + Send + Sync>;

struct Inner {
    ttl: Duration,
    fetcher: TokenFetcher,
    cache: Mutex<Option<(Instant, Option<String>)>>,
}

/// Thread-safe, bounded-TTL cache for `horaed`'s outbound `Bearer` token.
#[derive(Clone)]
pub struct ServiceToken(Arc<Inner>);

impl ServiceToken {
    /// A token cache invoking `git lex identity token --service horaed`.
    pub fn horaed() -> Self {
        Self::for_service(DEFAULT_SERVICE_NAME)
    }

    /// A token cache invoking `git lex identity token --service <service>`.
    pub fn for_service(service: impl Into<String>) -> Self {
        let service = service.into();
        Self::with_fetcher(SERVICE_TOKEN_TTL, move || fetch_git_lex_service_token(&service))
    }

    /// An inert token source that always returns `None` without running `git`.
    pub fn none() -> Self {
        Self::with_fetcher(SERVICE_TOKEN_TTL, || None)
    }

    /// A token cache with a chosen TTL and mint closure.
    pub fn with_fetcher(
        ttl: Duration,
        fetcher: impl Fn() -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(Inner {
            ttl,
            fetcher: Box::new(fetcher),
            cache: Mutex::new(None),
        }))
    }

    /// The cached service token, minting one if the cache is empty or stale.
    pub fn get(&self) -> Option<String> {
        let mut guard = self.0.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, ref cached)) = *guard {
            if at.elapsed() < self.0.ttl {
                return cached.clone();
            }
        }
        let fresh = (self.0.fetcher)();
        *guard = Some((Instant::now(), fresh.clone()));
        fresh
    }

    /// Refresh the cached token once after an upstream `401` refusal.
    ///
    /// If another thread already refreshed the token away from `rejected`,
    /// that newer token is returned without minting a second time. Returns
    /// `None` when no grant exists or the newly minted token equals `rejected`.
    pub fn refresh_on_401(&self, rejected: Option<&str>) -> Option<String> {
        let mut guard = self.0.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, Some(ref current))) = *guard {
            if at.elapsed() < self.0.ttl && Some(current.as_str()) != rejected {
                return Some(current.clone());
            }
        }
        let fresh = (self.0.fetcher)();
        *guard = Some((Instant::now(), fresh.clone()));
        fresh.filter(|tok| Some(tok.as_str()) != rejected)
    }

    /// Send a blocking outbound request carrying `horaed`'s service token when
    /// one is available, refreshing at most once on `401`.
    pub fn send_blocking(
        &self,
        build: impl Fn() -> reqwest::blocking::RequestBuilder,
    ) -> Result<reqwest::blocking::Response, reqwest::Error> {
        let send = |tok: Option<&str>| match tok {
            Some(t) => build().bearer_auth(t).send(),
            None => build().send(),
        };
        let first = self.get();
        let resp = send(first.as_deref())?;
        if resp.status().as_u16() != 401 {
            return Ok(resp);
        }
        match first {
            Some(ref old) => match self.refresh_on_401(Some(old.as_str())) {
                Some(fresh) => send(Some(fresh.as_str())),
                None => send(None),
            },
            None => match self.refresh_on_401(None) {
                Some(fresh) => send(Some(fresh.as_str())),
                None => Ok(resp),
            },
        }
    }
}

fn fetch_git_lex_service_token(service: &str) -> Option<String> {
    let output = Command::new("git")
        .args(["lex", "identity", "token", "--service", service])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let token = String::from_utf8(output.stdout).ok()?.trim().to_string();
    if token.is_empty() || token.chars().any(char::is_whitespace) {
        return None;
    }
    Some(token)
}
