//! Cloud image models: renders that go to a hosted API through Iris and Arke
//! instead of a krea2 GPU. horaed's config maps each accepted model to the
//! Arke kind that serves it; Arke holds the API key and forwards the request
//! as it is, so horaed speaks that API's own JSON.
//!
//! Supported kinds: `qwencloud` (Qwen Cloud's asynchronous image generation:
//! submit a task, poll it, download the result links) and `gemini` (one
//! synchronous generateContent call per picture, the picture inline as
//! base64).

use crate::config::Config;
use crate::service_token::ServiceToken;
use crate::worker::{check, classify, image_count, picture_kind, settings, Failure};
use base64::Engine;
use std::time::{Duration, Instant};

/// How long one cloud render may take, submit to last download.
const CLOUD_TIMEOUT: Duration = Duration::from_secs(600);
/// How long a cloud service rests after it bounces a render (busy, down,
/// over quota). Its items wait without blocking other cloud models, and the
/// first claim after the rest is the retry.
pub const REST: Duration = Duration::from_secs(300);

fn rests() -> &'static std::sync::Mutex<std::collections::HashMap<String, Instant>> {
    static RESTS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, Instant>>> = std::sync::OnceLock::new();
    RESTS.get_or_init(Default::default)
}

/// Rest the service `kind` for [`REST`] from now.
pub fn rest(kind: &str) {
    if let Ok(mut r) = rests().lock() { r.insert(kind.to_string(), Instant::now() + REST); }
}

/// The cloud models whose service is resting now.
pub fn resting_models(cloud_models: &std::collections::BTreeMap<String, String>) -> std::collections::BTreeSet<String> {
    let now = Instant::now();
    let Ok(mut r) = rests().lock() else { return Default::default() };
    r.retain(|_, until| *until > now);
    cloud_models.iter().filter(|(_, kind)| r.contains_key(kind.as_str())).map(|(m, _)| m.clone()).collect()
}
/// Wait between polls of a running task.
const POLL: Duration = Duration::from_secs(3);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);

/// What a cloud render gives back: the pictures' bytes (PNG, JPEG or WebP)
/// and, when the service rewrote the prompt before drawing, the prompt it
/// actually drew from.
pub(crate) struct Rendered {
    pub pictures: Vec<Vec<u8>>,
    pub drawn_from: Option<String>,
}

/// Render one item with a cloud model.
pub(crate) fn render(cfg: &Config, http: &reqwest::blocking::Client, payload: &serde_json::Value, model: &str, kind: &str, service: &ServiceToken) -> Result<Rendered, Failure> {
    match kind {
        "qwencloud" => qwencloud(cfg, http, payload, model, service, POLL, CLOUD_TIMEOUT),
        "gemini" => gemini(cfg, http, payload, model, service).map(|pictures| Rendered { pictures, drawn_from: None }),
        other => Err(Failure::Refused(format!("model {model:?} is mapped to kind {other:?}, which horaed cannot speak"))),
    }
}

/// The seed for a cloud API, from the settings: none for a negative seed
/// (sdapi's "pick one"), else folded into 0..=i32::MAX, the most Qwen Cloud
/// and Gemini take. coquette rolls seeds across the whole u32 range; a fold
/// keeps a seed repeatable where a refusal would fail the render.
fn cloud_seed(settings: &serde_json::Value) -> Option<i64> {
    settings.get("seed").and_then(|v| v.as_i64()).filter(|n| *n >= 0).map(|n| n & 0x7fff_ffff)
}

/// The Qwen Cloud task body for one item: the prompt as one user message.
pub(crate) fn qwencloud_body(payload: &serde_json::Value, model: &str) -> Result<serde_json::Value, Failure> {
    let prompt = payload.get("prompt").and_then(|p| p.as_str()).filter(|p| !p.trim().is_empty())
        .ok_or_else(|| Failure::Refused("payload has no prompt".into()))?;
    let s = settings(payload);
    let input = serde_json::json!({ "messages": [{ "role": "user", "content": [{ "text": prompt }] }] });
    // Qwen Cloud rewrites prompts with its own language model unless told
    // not to. A prompt is drawn as written unless the settings ask for the
    // rewrite with prompt_extend: true.
    let extend = s.get("prompt_extend").and_then(|v| v.as_bool()).unwrap_or(false);
    let mut parameters = serde_json::json!({ "n": image_count(payload, &s)?, "prompt_extend": extend });
    // Wan 2.7 reasons over a text-only prompt before drawing ("thinking
    // mode", on by default at Qwen Cloud) and reports nothing of what it
    // made of the prompt. Off unless the settings ask for it (per goodlux):
    // the model draws the prompt it was given, sooner and for less.
    let think = s.get("thinking_mode").and_then(|v| v.as_bool());
    if model.starts_with("wan2.7") {
        parameters["thinking_mode"] = think.unwrap_or(false).into();
    } else if let Some(think) = think {
        parameters["thinking_mode"] = think.into();
    }
    if let Some(neg) = s.get("negative_prompt").and_then(|v| v.as_str()).filter(|v| !v.trim().is_empty()) {
        parameters["negative_prompt"] = neg.into();
    }
    let dim = |k: &str| s.get(k).and_then(|v| v.as_u64()).filter(|n| *n > 0);
    // Sent as asked; a size the model refuses comes back as a failed task
    // naming why.
    if let (Some(w), Some(h)) = (dim("width"), dim("height")) {
        parameters["size"] = format!("{w}*{h}").into();
    }
    // sdapi's -1 means "pick one"; Qwen Cloud picks one when seed is absent.
    if let Some(seed) = cloud_seed(&s) {
        parameters["seed"] = seed.into();
    }
    Ok(serde_json::json!({ "model": model, "input": input, "parameters": parameters }))
}

fn qwencloud(cfg: &Config, http: &reqwest::blocking::Client, payload: &serde_json::Value, model: &str, service: &ServiceToken, poll: Duration, limit: Duration) -> Result<Rendered, Failure> {
    let body = qwencloud_body(payload, model)?;
    let want = body["parameters"]["n"].as_u64().unwrap_or(1) as usize;
    let base = cfg.render_url.trim_end_matches('/');
    let began = Instant::now();

    let submit = format!("{base}/gen/qwencloud/pick/services/aigc/image-generation/generation");
    let resp = service.send_blocking(|| http.post(&submit).timeout(DOWNLOAD_TIMEOUT)
        .header("X-DashScope-Async", "enable").json(&body)).map_err(classify)?;
    let reply: serde_json::Value = check(resp, "cloud submit")?.json()
        .map_err(|e| Failure::Bounce(format!("cloud submit reply unreadable: {e}")))?;
    let task = reply.pointer("/output/task_id").and_then(|v| v.as_str())
        .ok_or_else(|| Failure::Refused(format!("cloud submit gave no task id: {reply}")))?.to_string();

    // From here a task exists and is paid for: a hiccup while polling is
    // waited out, never answered by submitting again.
    let status_url = format!("{base}/gen/qwencloud/on/qwencloud/tasks/{task}");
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
                let code = output.get("code").and_then(|v| v.as_str()).unwrap_or("");
                let why = output.get("message").and_then(|v| v.as_str()).unwrap_or("");
                return Err(Failure::Refused(format!("cloud task {task} {other}: {code} {why}")));
            }
        }
    };

    // Each choice's message holds content parts; the pictures are the parts
    // of type "image", their signed link under "image".
    let urls: Vec<String> = output.get("choices").and_then(|v| v.as_array()).into_iter().flatten()
        .filter_map(|c| c.pointer("/message/content").and_then(|v| v.as_array())).flatten()
        .filter(|part| part.get("type").and_then(|t| t.as_str()) == Some("image"))
        .filter_map(|part| part.get("image").and_then(|u| u.as_str()).map(String::from)).collect();
    if urls.len() != want {
        return Err(Failure::Refused(format!("asked for {want} image(s), cloud task {task} returned {}", urls.len())));
    }
    let pictures = urls.iter().enumerate().map(|(n, url)| download(http, url, n + 1)).collect::<Result<Vec<_>, _>>()?;
    Ok(Rendered { pictures, drawn_from: drawn_from(&output) })
}

/// The rewritten prompt a finished Qwen Cloud task reports, if any: an
/// `actual_prompt` on the output or on a result, or a text part beside the
/// pictures.
fn drawn_from(output: &serde_json::Value) -> Option<String> {
    let text = |v: Option<&serde_json::Value>| v.and_then(|v| v.as_str()).map(str::trim).filter(|t| !t.is_empty()).map(String::from);
    text(output.get("actual_prompt"))
        .or_else(|| output.get("results").and_then(|v| v.as_array()).into_iter().flatten().find_map(|r| text(r.get("actual_prompt"))))
        .or_else(|| output.get("choices").and_then(|v| v.as_array()).into_iter().flatten()
            .filter_map(|c| c.pointer("/message/content").and_then(|v| v.as_array())).flatten()
            .filter(|part| part.get("type").and_then(|t| t.as_str()) == Some("text"))
            .find_map(|part| text(part.get("text"))))
}

/// The aspect ratios Gemini image models accept, as (name, width/height).
const GEMINI_RATIOS: [(&str, f64); 10] = [
    ("1:1", 1.0), ("2:3", 2.0 / 3.0), ("3:2", 1.5), ("3:4", 0.75), ("4:3", 4.0 / 3.0),
    ("4:5", 0.8), ("5:4", 1.25), ("9:16", 9.0 / 16.0), ("16:9", 16.0 / 9.0), ("21:9", 21.0 / 9.0),
];

/// The Gemini ratio nearest a requested width and height. Gemini takes a
/// shape, not a pixel size.
pub(crate) fn gemini_ratio(w: u64, h: u64) -> &'static str {
    let want = (w as f64 / h as f64).ln();
    GEMINI_RATIOS.iter()
        .min_by(|a, b| (a.1.ln() - want).abs().total_cmp(&(b.1.ln() - want).abs()))
        .map(|r| r.0).unwrap_or("1:1")
}

/// The generateContent body for one picture of an item.
pub(crate) fn gemini_body(payload: &serde_json::Value) -> Result<serde_json::Value, Failure> {
    let prompt = payload.get("prompt").and_then(|p| p.as_str()).filter(|p| !p.trim().is_empty())
        .ok_or_else(|| Failure::Refused("payload has no prompt".into()))?;
    let s = settings(payload);
    let dim = |k: &str| s.get(k).and_then(|v| v.as_u64()).filter(|n| *n > 0);
    // Always a shape (without one a model picks its own, often 16:9) and a
    // size tier.
    // Gemini takes a ratio and a size tier, not pixels: the item's aspect
    // when it names one of Gemini's ratios, else the nearest to the width
    // and height.
    let named = payload.get("aspect").and_then(|v| v.as_str())
        .and_then(|a| GEMINI_RATIOS.iter().find(|r| r.0 == a)).map(|r| r.0);
    let ratio = match (named, dim("width"), dim("height")) {
        (Some(r), _, _) => r,
        (None, Some(w), Some(h)) => gemini_ratio(w, h),
        _ => "1:1",
    };
    // The size tier follows the model's configured pixels: 2K for a long
    // side above 1600, else 1K (some models, such as the Flash Lite image
    // model, refuse 2K).
    let tier = match (dim("width"), dim("height")) {
        (Some(w), Some(h)) if w.max(h) <= 1600 => "1K",
        _ => "2K",
    };
    let mut config = serde_json::json!({
        "responseModalities": ["IMAGE"],
        "imageConfig": { "aspectRatio": ratio, "imageSize": tier },
    });
    if let Some(seed) = cloud_seed(&s) {
        config["seed"] = seed.into();
    }
    Ok(serde_json::json!({
        "contents": [{ "role": "user", "parts": [{ "text": prompt }] }],
        "generationConfig": config,
    }))
}

/// The pictures in a generateContent reply: every inline data part whose
/// mime type is an image, under either spelling of the field names.
pub(crate) fn gemini_pictures(reply: &serde_json::Value) -> Result<Vec<Vec<u8>>, Failure> {
    let mut out = Vec::new();
    for cand in reply.get("candidates").and_then(|v| v.as_array()).into_iter().flatten() {
        for part in cand.pointer("/content/parts").and_then(|v| v.as_array()).into_iter().flatten() {
            let Some(inline) = part.get("inlineData").or_else(|| part.get("inline_data")) else { continue };
            let mime = inline.get("mimeType").or_else(|| inline.get("mime_type")).and_then(|v| v.as_str()).unwrap_or("");
            if !mime.starts_with("image/") { continue; }
            let data = inline.get("data").and_then(|v| v.as_str()).unwrap_or("");
            let bytes = base64::engine::general_purpose::STANDARD.decode(data)
                .map_err(|e| Failure::Refused(format!("gemini picture is not base64: {e}")))?;
            if picture_kind(&bytes).is_none() {
                return Err(Failure::Refused(format!("gemini returned {mime} that is not a PNG, JPEG or WebP picture")));
            }
            out.push(bytes);
        }
    }
    Ok(out)
}

/// Gemini makes one picture per call, so an item asking for several makes
/// that many calls. A reply with no picture (a refusal, or text only) names
/// the reason it gave.
fn gemini(cfg: &Config, http: &reqwest::blocking::Client, payload: &serde_json::Value, model: &str, service: &ServiceToken) -> Result<Vec<Vec<u8>>, Failure> {
    let body = gemini_body(payload)?;
    let want = image_count(payload, &settings(payload))?;
    let url = format!("{}/gen/gemini/pick/models/{model}:generateContent", cfg.render_url.trim_end_matches('/'));
    let mut pictures = Vec::with_capacity(want);
    while pictures.len() < want {
        let resp = service.send_blocking(|| http.post(&url).timeout(CLOUD_TIMEOUT).json(&body)).map_err(classify)?;
        let reply: serde_json::Value = check(resp, "gemini")?.json()
            .map_err(|e| Failure::Bounce(format!("gemini reply unreadable: {e}")))?;
        let got = gemini_pictures(&reply)?;
        if got.is_empty() {
            let why = reply.pointer("/candidates/0/finishReason").or_else(|| reply.pointer("/promptFeedback/blockReason"))
                .and_then(|v| v.as_str()).unwrap_or("no reason given");
            return Err(Failure::Refused(format!("gemini {model} returned no picture: {why}")));
        }
        pictures.extend(got);
    }
    pictures.truncate(want);
    Ok(pictures)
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
    #[test]
    fn a_rested_service_rests_its_models_only() {
        let mut cloud = std::collections::BTreeMap::new();
        cloud.insert("m-one".to_string(), "kind-rest-test".to_string());
        cloud.insert("m-two".to_string(), "kind-rest-test".to_string());
        cloud.insert("m-three".to_string(), "kind-other-test".to_string());
        assert!(super::resting_models(&cloud).is_empty());
        super::rest("kind-rest-test");
        let r = super::resting_models(&cloud);
        assert!(r.contains("m-one") && r.contains("m-two") && !r.contains("m-three"));
    }

    use super::*;

    #[test]
    fn body_carries_size_count_seed_and_negative() {
        let payload = serde_json::json!({
            "prompt": "a lighthouse at dusk", "imageCount": 2,
            "settings": { "width": 1328, "height": 1328, "seed": 7, "negative_prompt": "blur" },
        });
        let b = qwencloud_body(&payload, "qwen-image").ok().unwrap();
        assert_eq!(b["model"], "qwen-image");
        assert_eq!(b["input"]["messages"][0]["role"], "user");
        assert_eq!(b["input"]["messages"][0]["content"][0]["text"], "a lighthouse at dusk");
        assert_eq!(b["parameters"]["negative_prompt"], "blur");
        assert_eq!(b["parameters"]["n"], 2);
        assert_eq!(b["parameters"]["size"], "1328*1328");
        assert_eq!(b["parameters"]["seed"], 7);
    }

    #[test]
    fn body_leaves_out_what_was_not_set() {
        let payload = serde_json::json!({ "prompt": "a lighthouse", "settings": { "seed": -1 } });
        let b = qwencloud_body(&payload, "qwen-image").ok().unwrap();
        assert_eq!(b["parameters"], serde_json::json!({ "n": 1, "prompt_extend": false }));
        assert!(b["parameters"].get("negative_prompt").is_none());
    }

    #[test]
    fn gemini_takes_the_nearest_shape() {
        assert_eq!(gemini_ratio(1856, 1856), "1:1");
        assert_eq!(gemini_ratio(1664, 2048), "4:5");
        assert_eq!(gemini_ratio(2048, 1664), "5:4");
        assert_eq!(gemini_ratio(1920, 1080), "16:9");
    }

    #[test]
    fn gemini_size_tier_follows_the_configured_pixels() {
        let big = serde_json::json!({"prompt": "p", "aspect": "3:4", "settings": {"width": 1728, "height": 2368}});
        assert_eq!(super::gemini_body(&big).unwrap()["generationConfig"]["imageConfig"]["imageSize"], "2K");
        let small = serde_json::json!({"prompt": "p", "aspect": "3:4", "settings": {"width": 896, "height": 1200}});
        assert_eq!(super::gemini_body(&small).unwrap()["generationConfig"]["imageConfig"]["imageSize"], "1K");
    }

    #[test]
    fn gemini_body_and_reply() {
        let payload = serde_json::json!({ "prompt": "a lighthouse", "settings": { "width": 1664, "height": 2048, "seed": 3 } });
        let b = gemini_body(&payload).ok().unwrap();
        assert_eq!(b["contents"][0]["parts"][0]["text"], "a lighthouse");
        assert_eq!(b["generationConfig"]["imageConfig"]["aspectRatio"], "4:5");
        assert_eq!(b["generationConfig"]["imageConfig"]["imageSize"], "2K");
        assert_eq!(b["generationConfig"]["seed"], 3);
        let bare = gemini_body(&serde_json::json!({ "prompt": "x" })).ok().unwrap();
        assert_eq!(bare["generationConfig"]["imageConfig"]["aspectRatio"], "1:1");
        let png = base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\nrest");
        let reply = serde_json::json!({ "candidates": [{ "content": { "parts": [
            { "text": "here it is" },
            { "inlineData": { "mimeType": "image/png", "data": png } },
        ] } }] });
        assert_eq!(gemini_pictures(&reply).ok().unwrap().len(), 1);
        assert!(gemini_pictures(&serde_json::json!({ "candidates": [] })).ok().unwrap().is_empty());
    }

    #[test]
    fn seeds_fit_the_cloud_apis() {
        assert_eq!(cloud_seed(&serde_json::json!({ "seed": 7 })), Some(7));
        assert_eq!(cloud_seed(&serde_json::json!({ "seed": 3836361337u64 })), Some(3836361337 & 0x7fff_ffff));
        assert!(cloud_seed(&serde_json::json!({ "seed": 4294967295u64 })).unwrap() <= i32::MAX as i64);
        assert_eq!(cloud_seed(&serde_json::json!({ "seed": -1 })), None);
    }

    #[test]
    fn body_without_prompt_is_refused() {
        assert!(qwencloud_body(&serde_json::json!({}), "qwen-image").is_err());
    }

    #[test]
    fn qwencloud_draws_as_written_unless_asked() {
        let plain = qwencloud_body(&serde_json::json!({ "prompt": "a lighthouse" }), "m").ok().unwrap();
        assert_eq!(plain["parameters"]["prompt_extend"], false);
        let asked = qwencloud_body(&serde_json::json!({ "prompt": "a lighthouse", "settings": { "prompt_extend": true } }), "m").ok().unwrap();
        assert_eq!(asked["parameters"]["prompt_extend"], true);
        assert!(plain["parameters"].get("thinking_mode").is_none());
        let wan = qwencloud_body(&serde_json::json!({ "prompt": "p" }), "wan2.7-image").ok().unwrap();
        assert_eq!(wan["parameters"]["thinking_mode"], false);
        let wan_on = qwencloud_body(&serde_json::json!({ "prompt": "p", "settings": { "thinking_mode": true } }), "wan2.7-image-pro").ok().unwrap();
        assert_eq!(wan_on["parameters"]["thinking_mode"], true);
        let off = qwencloud_body(&serde_json::json!({ "prompt": "p", "settings": { "thinking_mode": false } }), "m").ok().unwrap();
        assert_eq!(off["parameters"]["thinking_mode"], false);
    }

    #[test]
    fn a_rewritten_prompt_is_found_where_the_task_reports_it() {
        assert_eq!(drawn_from(&serde_json::json!({ "actual_prompt": "a tall lighthouse" })).as_deref(), Some("a tall lighthouse"));
        assert_eq!(drawn_from(&serde_json::json!({ "results": [{ "url": "u", "actual_prompt": "b" }] })).as_deref(), Some("b"));
        let parts = serde_json::json!({ "choices": [{ "message": { "content": [{ "type": "image", "image": "u" }, { "type": "text", "text": "c" }] } }] });
        assert_eq!(drawn_from(&parts).as_deref(), Some("c"));
        assert_eq!(drawn_from(&serde_json::json!({ "choices": [] })), None);
    }
}