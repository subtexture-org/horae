//! The image worker: claim at step render, POST Iris /render, keep the PNGs
//! in `.horae/spool/`, move to step deliver. Delivery (POST pand
//! /stores/{id}/media) runs only when `deliver = true` in the config.
//!
//! A refusal that is not the item's fault (Iris or pand down, busy, 5xx)
//! puts it back in line with no attempt used. A 4xx counts an attempt, and
//! the item fails at `max_attempts`.

use crate::config::Config;
use crate::item::{Process, Status, Step};
use crate::soul::Soul;
use base64::Engine;
use std::sync::Arc;
use std::time::Duration;

const RENDER_TIMEOUT: Duration = Duration::from_secs(300);
const DELIVER_TIMEOUT: Duration = Duration::from_secs(60);
const IDLE: Duration = Duration::from_secs(2);
const BACKOFF: Duration = Duration::from_secs(2);

enum Failure {
    /// Not the item's fault: back in line, no attempt used.
    Bounce(String),
    /// The item's fault: an attempt used.
    Refused(String),
}

fn classify(e: reqwest::Error) -> Failure {
    Failure::Bounce(format!("unreachable: {e}"))
}

fn check(resp: reqwest::blocking::Response, what: &str) -> Result<reqwest::blocking::Response, Failure> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let body: String = resp.text().unwrap_or_default().chars().take(600).collect();
    let msg = format!("{what} {status}: {body}");
    if status.is_server_error() || status.as_u16() == 429 { Err(Failure::Bounce(msg)) } else { Err(Failure::Refused(msg)) }
}

fn render(cfg: &Config, http: &reqwest::blocking::Client, payload: &serde_json::Value) -> Result<Vec<Vec<u8>>, Failure> {
    let prompt = payload.get("prompt").and_then(|p| p.as_str()).filter(|p| !p.trim().is_empty())
        .ok_or_else(|| Failure::Refused("payload has no prompt".into()))?;
    let count = payload.get("imageCount").and_then(|n| n.as_u64()).unwrap_or(1).clamp(1, 4) as usize;
    let mut body = payload.get("settings").cloned().filter(|s| s.is_object()).unwrap_or_else(|| serde_json::json!({}));
    body["prompt"] = prompt.into();
    if count > 1 {
        body["batch_size"] = count.into();
    }
    let resp = http.post(format!("{}/render", cfg.render_url.trim_end_matches('/')))
        .timeout(RENDER_TIMEOUT).json(&body).send().map_err(classify)?;
    let json: serde_json::Value = check(resp, "render")?.json().map_err(|e| Failure::Bounce(format!("render reply unreadable: {e}")))?;
    let b64s: Vec<String> = match json.get("images").and_then(|i| i.as_array()) {
        Some(list) => list.iter().filter_map(|v| v.as_str().map(String::from)).collect(),
        None => json.get("png_b64").and_then(|v| v.as_str()).map(|s| vec![s.to_string()]).unwrap_or_default(),
    };
    if b64s.len() != count {
        return Err(Failure::Refused(format!("asked for {count} image(s), render returned {}", b64s.len())));
    }
    b64s.iter().enumerate().map(|(n, b)| {
        let bytes = base64::engine::general_purpose::STANDARD.decode(b)
            .map_err(|e| Failure::Refused(format!("image {} is not base64: {e}", n + 1)))?;
        if !bytes.starts_with(b"\x89PNG") {
            return Err(Failure::Refused(format!("image {} is not a PNG", n + 1)));
        }
        Ok(bytes)
    }).collect()
}

fn deliver(cfg: &Config, http: &reqwest::blocking::Client, soul: &Soul, png: Vec<u8>) -> Result<String, Failure> {
    let url = format!("{}/stores/{}/media", cfg.pan_url.trim_end_matches('/'), soul.id);
    let resp = http.post(url).timeout(DELIVER_TIMEOUT).header("Content-Type", "image/png").body(png).send().map_err(classify)?;
    let json: serde_json::Value = check(resp, "deliver")?.json().map_err(|e| Failure::Bounce(format!("pand reply unreadable: {e}")))?;
    let id = json.get("id").and_then(|v| v.as_str()).ok_or_else(|| Failure::Refused(format!("pand receipt has no id: {json}")))?;
    let short = id.trim_start_matches('<').trim_end_matches('>');
    Ok(if short.contains('/') { short.to_string() } else { format!("pan/Image/{short}") })
}

/// What happens to an item after a failure at `step`.
fn fail(cfg: &Config, soul: &Soul, id: &str, step: Step, failure: Failure) -> bool {
    let (bounce, msg) = match failure { Failure::Bounce(m) => (true, m), Failure::Refused(m) => (false, m) };
    let max = cfg.max_attempts;
    let result = soul.update(id, |item| {
        item.last_error = Some(msg.clone());
        if !bounce {
            item.attempts += 1;
        }
        let status = if !bounce && item.attempts >= max { Status::Failed } else { Status::Queued };
        item.moved(status, Some(step));
        Ok(())
    });
    match result {
        Ok(item) => eprintln!("horaed: {id} {} at {}: {msg}", if bounce { "bounced" } else { item.status.as_str() }, step.as_str()),
        Err(e) => eprintln!("horaed: {id}: could not record failure: {e}"),
    }
    bounce
}

/// One pass over every soul: do at most one piece of work. True if it did.
fn pass(cfg: &Config, http: &reqwest::blocking::Client, souls: &[Arc<Soul>], name: &str) -> (bool, bool) {
    for soul in souls {
        // Render.
        match soul.claim(Process::Image, Step::Render, name) {
            Ok(Some(item)) => {
                let bounced = match render(cfg, http, &item.payload) {
                    Ok(pngs) => {
                        let mut paths = Vec::new();
                        for (n, png) in pngs.iter().enumerate() {
                            let path = soul.spool.join(format!("{}-{}.png", item.id, n + 1));
                            if let Err(e) = std::fs::write(&path, png) {
                                return (true, fail(cfg, soul, &item.id, Step::Render, Failure::Bounce(format!("spool write: {e}"))));
                            }
                            paths.push(path.display().to_string());
                        }
                        let r = soul.update(&item.id, |i| {
                            i.payload["spool"] = serde_json::json!(paths);
                            i.last_error = None;
                            i.moved(Status::Queued, Some(Step::Deliver));
                            Ok(())
                        });
                        match r {
                            Ok(_) => eprintln!("horaed: {} rendered {} image(s), waiting at deliver", item.id, pngs.len()),
                            Err(e) => eprintln!("horaed: {}: rendered but not recorded: {e}", item.id),
                        }
                        false
                    }
                    Err(f) => fail(cfg, soul, &item.id, Step::Render, f),
                };
                return (true, bounced);
            }
            Ok(None) => {}
            Err(e) => eprintln!("horaed: claim failed in {}: {e}", soul.root.display()),
        }
        // Deliver, only when switched on.
        if !cfg.deliver {
            continue;
        }
        match soul.claim(Process::Image, Step::Deliver, name) {
            Ok(Some(item)) => {
                let spool: Vec<String> = item.payload.get("spool").and_then(|s| s.as_array())
                    .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
                let mut delivered = Vec::new();
                for path in &spool {
                    let png = match std::fs::read(path) {
                        Ok(b) => b,
                        Err(e) => return (true, fail(cfg, soul, &item.id, Step::Deliver, Failure::Refused(format!("spool file {path}: {e}")))),
                    };
                    match deliver(cfg, http, soul, png) {
                        Ok(id) => delivered.push(id),
                        Err(f) => return (true, fail(cfg, soul, &item.id, Step::Deliver, f)),
                    }
                }
                let r = soul.update(&item.id, |i| {
                    for d in &delivered {
                        if !i.related_to_id.contains(d) { i.related_to_id.push(d.clone()); }
                    }
                    i.last_error = None;
                    i.moved(Status::Completed, None);
                    Ok(())
                });
                if r.is_ok() {
                    for path in &spool { let _ = std::fs::remove_file(path); }
                    eprintln!("horaed: {} completed: {}", item.id, delivered.join(", "));
                }
                return (true, false);
            }
            Ok(None) => {}
            Err(e) => eprintln!("horaed: claim failed in {}: {e}", soul.root.display()),
        }
    }
    (false, false)
}

pub fn spawn(cfg: Config, souls: Vec<Arc<Soul>>) {
    for n in 0..cfg.image_workers.max(1) {
        let cfg = cfg.clone();
        let souls = souls.clone();
        std::thread::spawn(move || {
            let http = reqwest::blocking::Client::new();
            let name = format!("image/{}", n + 1);
            loop {
                let (worked, bounced) = pass(&cfg, &http, &souls, &name);
                if bounced {
                    std::thread::sleep(BACKOFF);
                } else if !worked {
                    std::thread::sleep(IDLE);
                }
            }
        });
    }
}
