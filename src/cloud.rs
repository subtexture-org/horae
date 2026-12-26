//! Cloud image models: renders that go to a hosted API through Iris and Arke
//! instead of a krea2 GPU. horaed's config maps each accepted model to the
//! Arke kind that serves it; Arke holds the API key and forwards the request
//! as it is, so horaed speaks that API's own JSON.
//!
//! Supported kinds: `dashscope` (asynchronous text-to-image: submit a task,
//! poll it, download the result links).

use crate::config::Config;
use crate::service_token::ServiceToken;
use crate::worker::{check, classify, image_count, picture_kind, settings, Failure};
use std::time::{Duration, Instant};

/// How long one cloud render may take, submit to last download.
const CLOUD_TIMEOUT: Duration = Duration::from_secs(300);
/// Wait between polls of a running task.
const POLL: Duration = Duration::from_secs(3);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);

/// Render one item with a cloud model; the pictures' bytes, PNG, JPEG or WebP.
pub(crate) fn render(cfg: &Config, http: &reqwest::blocking::Client, payload: &serde_json::Value, model: &str, kind: &str, service: &ServiceToken) -> Result<Vec<Vec<u8>>, Failure> {
    match kind {
        "dashscope" => dashscope(cfg, http, payload, model, service, POLL, CLOUD_TIMEOUT),
        other => Err(Failure::Refused(format!("model {model:?} is mapped to kind {other:?}, which horaed cannot speak"))),
    }
}

/// The DashScope task body for one item.
pub(crate) fn dashscope_body(payload: &serde_json::Value, model: &str) -> Result<serde_json::Value, Failure> {
    let prompt = payload.get("prompt").and_then(|p| p.as_str()).filter(|p| !p.trim().is_empty())
        .ok_or_else(|| Failure::Refused("payload has no prompt".into()))?;
    let s = settings(payload);
    let mut input = serde_json::json!({ "prompt": prompt });
    if let Some(neg) = s.get("negative_prompt").and_then(|v| v.as_str()).filter(|v| !v.trim().is_empty()) {
        input["negative_prompt"] = neg.into();
    }
    let mut parameters = serde_json::json!({ "n": image_count(payload, &s)? });
    let dim = |k: &str| s.get(k).and_then(|v| v.as_u64()).filter(|n| *n > 0);
    if let (Some(w), Some(h)) = (dim("width"), dim("height")) {
        parameters["size"] = format!("{w}*{h}").into();
    }
    // sdapi's -1 means "pick one"; DashScope picks one when seed is absent.
    if let Some(seed) = s.get("seed").and_then(|v| v.as_i64()).filter(|n| *n >= 0) {
        parameters["seed"] = seed.into();
    }
    Ok(serde_json::json!({ "model": model, "input": input, "parameters": parameters }))
}

fn dashscope(cfg: &Config, http: &reqwest::blocking::Client, payload: &serde_json::Value, model: &str, service: &ServiceToken, poll: Duration, limit: Duration) -> Result<Vec<Vec<u8>>, Failure> {
    let body = dashscope_body(payload, model)?;
    let want = body["parameters"]["n"].as_u64().unwrap_or(1) as usize;
    let base = cfg.render_url.trim_end_matches('/');
    let began = Instant::now();

    let submit = format!("{base}/gen/dashscope/pick/services/aigc/text2image/image-synthesis");
    let resp = service.send_blocking(|| http.post(&submit).timeout(DOWNLOAD_TIMEOUT)
        .header("X-DashScope-Async", "enable").json(&body)).map_err(classify)?;
    let reply: serde_json::Value = check(resp, "cloud submit")?.json()
        .map_err(|e| Failure::Bounce(format!("cloud submit reply unreadable: {e}")))?;
    let task = reply.pointer("/output/task_id").and_then(|v| v.as_str())
        .ok_or_else(|| Failure::Refused(format!("cloud submit gave no task id: {reply}")))?.to_string();

    // From here a task exists and is paid for: a hiccup while polling is
    // waited out, never answered by submitting again.
    let status_url = format!("{base}/gen/dashscope/on/dashscope/tasks/{task}");
    let output = loop {
        if began.elapsed() > limit {
            return Err(Failure::Refused(format!("cloud task {task} not finished after {}s", limit.as_secs())));
        }
        std::thread::sleep(poll);
        let Ok(resp) = service.send_blocking(|| http.get(&status_url).timeout(DOWNLOAD_TIMEOUT)) else { continue };
        if resp.status().is_server_error() || resp.status().as_u16() == 429 { continue; }
        let reply: serde_json::Value = match check(resp, "cloud task")?.json() { Ok(v) => v, Err(_) => continue };
        let output = reply.get("output").cloned().unwrap_or_default();
        match output.get("task_status").and_then(|v| v.as_str()).unwrap_or("") {
            "SUCCEEDED" => break output,
            "PENDING" | "RUNNING" | "SUSPENDED" | "" => continue,
            other => {
                let why = output.get("message").and_then(|v| v.as_str()).unwrap_or("");
                return Err(Failure::Refused(format!("cloud task {task} {other}: {why}")));
            }
        }
    };

    let urls: Vec<String> = output.get("results").and_then(|v| v.as_array()).into_iter().flatten()
        .filter_map(|r| r.get("url").and_then(|u| u.as_str()).map(String::from)).collect();
    if urls.len() != want {
        return Err(Failure::Refused(format!("asked for {want} image(s), cloud task {task} returned {}", urls.len())));
    }
    urls.iter().enumerate().map(|(n, url)| download(http, url, n + 1)).collect()
}

/// One result link: signed by the API, so it is fetched directly, with no
/// token. Tried three times before the render counts as failed.
fn download(http: &reqwest::blocking::Client, url: &str, n: usize) -> Result<Vec<u8>, Failure> {
    let mut last = String::new();
    for _ in 0..3 {
        match http.get(url).timeout(DOWNLOAD_TIMEOUT).send().and_then(|r| r.error_for_status()).and_then(|r| r.bytes()) {
            Ok(bytes) if picture_kind(&bytes).is_some() => return Ok(bytes.to_vec()),
            Ok(_) => return Err(Failure::Refused(format!("cloud image {n} is not a PNG, JPEG or WebP picture"))),
            Err(e) => last = e.to_string(),
        }
    }
    Err(Failure::Refused(format!("cloud image {n} download failed: {last}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_carries_size_count_seed_and_negative() {
        let payload = serde_json::json!({
            "prompt": "a lighthouse at dusk", "imageCount": 2,
            "settings": { "width": 1328, "height": 1328, "seed": 7, "negative_prompt": "blur" },
        });
        let b = dashscope_body(&payload, "qwen-image").ok().unwrap();
        assert_eq!(b["model"], "qwen-image");
        assert_eq!(b["input"]["prompt"], "a lighthouse at dusk");
        assert_eq!(b["input"]["negative_prompt"], "blur");
        assert_eq!(b["parameters"]["n"], 2);
        assert_eq!(b["parameters"]["size"], "1328*1328");
        assert_eq!(b["parameters"]["seed"], 7);
    }

    #[test]
    fn body_leaves_out_what_was_not_set() {
        let payload = serde_json::json!({ "prompt": "a lighthouse", "settings": { "seed": -1 } });
        let b = dashscope_body(&payload, "qwen-image").ok().unwrap();
        assert_eq!(b["parameters"], serde_json::json!({ "n": 1 }));
        assert!(b["input"].get("negative_prompt").is_none());
    }

    #[test]
    fn body_without_prompt_is_refused() {
        assert!(dashscope_body(&serde_json::json!({}), "qwen-image").is_err());
    }
}
