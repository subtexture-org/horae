//! The gates: whether any picture server or clip server is up, from Iris's
//! `GET /gen/forge` and `GET /gen/ltx`.
//!
//! Servers come and go as a normal thing: one GPU switches between pictures
//! and clips, and Salad nodes start and stop. While a kind has no server up,
//! no worker claims an item of that kind, so the items wait untouched: no
//! attempt used, no error rewritten, nothing logged per item. Iris is asked at
//! most every 30 seconds. horaed says once when a gate closes, once when it
//! opens, and once when the set of servers up changes.

use chrono::{DateTime, FixedOffset};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const RECHECK: Duration = Duration::from_secs(30);
const ASK_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Gate {
    /// Iris's kind: `forge` or `ltx`.
    kind: &'static str,
    /// The word in the log: `picture` or `clip`.
    what: &'static str,
    state: Mutex<State>,
}

struct State {
    checked: Option<Instant>,
    /// The servers up at the last check, by Iris's name for them.
    up: Vec<String>,
    /// None until the first check.
    open: Option<bool>,
    since: Option<DateTime<FixedOffset>>,
    /// Why the gate is closed, when it is.
    why: Option<String>,
}

pub static PICTURES: Gate = Gate::new("forge", "picture");
pub static CLIPS: Gate = Gate::new("ltx", "clip");

impl Gate {
    const fn new(kind: &'static str, what: &'static str) -> Gate {
        Gate { kind, what, state: Mutex::new(State { checked: None, up: Vec::new(), open: None, since: None, why: None }) }
    }

    /// How many servers of this kind are up, asking Iris when the last answer
    /// is older than 30 seconds. `waiting` counts the items held back, for
    /// the log line; it is called only when the gate changes.
    pub fn up(&self, render_url: &str, http: &reqwest::blocking::Client, waiting: impl Fn() -> usize) -> usize {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.checked.is_some_and(|at| at.elapsed() < RECHECK) {
            return st.up.len();
        }
        let url = format!("{}/gen/{}", render_url.trim_end_matches('/'), self.kind);
        let answer = http.get(&url).timeout(ASK_TIMEOUT).send()
            .map_err(|e| format!("Iris {url} did not answer: {e}"))
            .and_then(|r| r.json::<serde_json::Value>().map_err(|e| format!("Iris {url} answer unreadable: {e}")));
        let (up, why) = match answer {
            Ok(v) => {
                let up = servers_up(&v);
                let why = up.is_empty().then(|| format!("none up ({})", servers_known(&v).join(", ")));
                (up, why)
            }
            Err(e) => (Vec::new(), Some(e)),
        };
        self.record(&mut st, up, why, waiting);
        st.up.len()
    }

    /// A render of this kind bounced because no server answered: close the
    /// gate now rather than at the next check, and check again in 30 seconds.
    pub fn close(&self, why: &str, waiting: impl Fn() -> usize) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let why: String = why.chars().take(200).collect();
        self.record(&mut st, Vec::new(), Some(format!("a render bounced: {why}")), waiting);
    }

    fn record(&self, st: &mut State, up: Vec<String>, why: Option<String>, waiting: impl Fn() -> usize) {
        let open = !up.is_empty();
        let now = crate::item::now();
        let what = self.what;
        match (st.open, open) {
            (Some(true), true) | (None, true) if st.up != up || st.open.is_none() => {
                eprintln!("horaed: {what} servers up: {}", up.join(", "));
            }
            (Some(false), true) => {
                let after = st.since.map(|s| format!(" after {}", length(now - s))).unwrap_or_default();
                eprintln!("horaed: {what} servers up{after}: {}{}", up.join(", "), count(waiting(), what, "resume"));
            }
            (Some(true) | None, false) => {
                eprintln!("horaed: {what} servers: {}{}. Checking every 30 s.",
                    why.as_deref().unwrap_or("none up"), count(waiting(), what, "wait"));
            }
            _ => {}
        }
        if st.open != Some(open) {
            st.since = Some(now);
        }
        st.open = Some(open);
        st.up = up;
        st.why = if open { None } else { why };
        st.checked = Some(Instant::now());
    }

    /// For /horae/health.
    pub fn report(&self) -> serde_json::Value {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        serde_json::json!({
            "open": st.open,
            "since": st.since.map(|d| d.to_rfc3339()),
            "up": st.up,
            "why": st.why,
            "source": format!("Iris GET /gen/{}, asked at most every 30 s", self.kind),
        })
    }
}

/// True when a bounce says no server of the kind answered, or Iris itself did
/// not: the cases where trying again in two seconds cannot help.
pub fn no_server(msg: &str) -> bool {
    msg.contains("backend_down") || msg.contains("no ltx server") || msg.starts_with("unreachable")
}

fn servers_up(v: &serde_json::Value) -> Vec<String> {
    let mut up: Vec<String> = v.get("servers").and_then(|s| s.as_object())
        .map(|m| m.iter().filter(|(_, s)| s.get("up") == Some(&serde_json::Value::Bool(true))).map(|(k, _)| k.clone()).collect())
        .unwrap_or_default();
    up.sort();
    up
}

fn servers_known(v: &serde_json::Value) -> Vec<String> {
    let mut all: Vec<String> = v.get("servers").and_then(|s| s.as_object()).map(|m| m.keys().cloned().collect()).unwrap_or_default();
    all.sort();
    if all.is_empty() { all.push("Iris lists none".into()); }
    all
}

/// "; 30 clip(s) wait", or nothing when none are known to wait: at start the
/// gate is asked before Syrinx has named the souls, and "0 wait" would be wrong.
fn count(n: usize, what: &str, verb: &str) -> String {
    if n == 0 { String::new() } else { format!("; {n} {what}(s) {verb}") }
}

fn length(d: chrono::Duration) -> String {
    let m = d.num_minutes();
    if m < 1 { format!("{} s", d.num_seconds().max(0)) } else if m < 60 { format!("{m} min") } else { format!("{} h {} min", m / 60, m % 60) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_servers_marked_up_count() {
        let v = serde_json::json!({"available": true, "servers": {
            "clxbox": {"up": false, "error": "refused"},
            "ltx-b": {"up": true}, "ltx-a": {"up": true}, "odd": {}}});
        assert_eq!(servers_up(&v), vec!["ltx-a", "ltx-b"]);
        assert!(servers_up(&serde_json::json!({"error": "unknown kind"})).is_empty());
    }

    #[test]
    fn a_closed_gate_is_closed_until_the_recheck() {
        let g = Gate::new("ltx", "clip");
        g.close("clip upload 503: backend_down", || 3);
        // Within 30 s the gate answers from what it knows, without asking Iris.
        let http = reqwest::blocking::Client::new();
        assert_eq!(g.up("http://127.0.0.1:9", &http, || 3), 0);
        assert_eq!(g.report()["open"], false);
    }

    #[test]
    fn no_server_bounces_are_recognised() {
        assert!(no_server(r#"clip upload 503 Service Unavailable: {"error": "no ltx server is answering", "reason": "backend_down"}"#));
        assert!(no_server("unreachable: error sending request"));
        assert!(!no_server("pand lookup 502: bad gateway"));
    }
}
