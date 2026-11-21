//! The clip worker: a `process: clip` item, rendered on LTX-2.5 through Iris's
//! `/gen/ltx` route, then delivered to pand as an MP4.
//!
//! Iris and Arke pass ComfyUI's own API through unchanged. A clip lives on one
//! server, because the uploaded still and the finished file are on its disk:
//! the first request goes to `/gen/ltx/pick/...` and Arke names the server it
//! chose in `X-Arke-Server`; every later request for that clip goes to
//! `/gen/ltx/on/{server}/...` (iris docs/2026_11_20_GEN_ROUTES.md).
//!
//! The graph is m3rc's LTX-2.5 text-to-video template (`workflows/`) with
//! selkie's image-to-video wiring, ported from her Sketchbook scripts: one
//! start still and a sentence, nothing more (goodlux, 2026-11-21: no end
//! stills or keyframes). The sentence goes to the renderer exactly as written.
//!
//! No clip server answering (503 from Arke) puts the item back in line with
//! no attempt used, so a renderer that goes away never fails the queue; work
//! resumes by itself when one returns. A clip past `clip_timeout_secs` is
//! interrupted on its server and counts one attempt. A finished clip is kept
//! in the spool until pand's receipt, so it is never rendered twice.

use crate::config::Config;
use crate::item::{now, Process, QueueItem, Status, Step};
use crate::soul::Soul;
use crate::worker::{check, classify, deliver_bytes, fail, find_linked, Failure, BACKOFF, IDLE};
use std::sync::Arc;
use std::time::{Duration, Instant};

const TEMPLATE: &str = include_str!("../workflows/ltx25_t2v_api.json");
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_secs(5);
const XMP_UUID: [u8; 16] = [0xBE, 0x7A, 0xCF, 0xCB, 0x97, 0xA9, 0x42, 0xE8, 0x9C, 0x71, 0x99, 0x94, 0x91, 0xE3, 0xAF, 0xAC];

/// The settings every clip got from selkie's scripts (her clip spec, section 2).
const SECONDS: f64 = 12.0;
const STRENGTH: f64 = 0.8;
const MEGAPIXELS: f64 = 2.1;
const SEED: i64 = 216;
const IMG_COMPRESSION: i64 = 35;

fn gen(cfg: &Config, rest: &str) -> String {
    format!("{}/gen/ltx/{rest}", cfg.render_url.trim_end_matches('/'))
}

fn text<'a>(p: &'a serde_json::Value, k: &str) -> Option<&'a str> {
    p.get(k).and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty())
}

/// A still from the soul's pand store, by its short address.
/// A still's Pan id, from either its bare id (`ayljxh5u`) or an address
/// (`<pan/Image/ayljxh5u>`, or the full https form): the last segment.
fn still_id(address: &str) -> &str {
    let a = address.trim().trim_start_matches('<').trim_end_matches('>');
    a.rsplit('/').next().unwrap_or(a)
}

fn fetch_still(cfg: &Config, http: &reqwest::blocking::Client, address: &str) -> Result<Vec<u8>, Failure> {
    let id = still_id(address);
    let url = format!("{}/pan/media/{}", cfg.pan_url.trim_end_matches('/'), urlencode(id));
    let resp = http.get(url).timeout(FETCH_TIMEOUT).send().map_err(classify)?;
    let bytes = check(resp, "still")?.bytes().map_err(|e| Failure::Bounce(format!("still unreadable: {e}")))?;
    Ok(bytes.to_vec())
}

fn urlencode(s: &str) -> String {
    s.bytes().map(|b| match b {
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
        _ => format!("%{b:02X}"),
    }).collect()
}

/// Width and height from a PNG's header, when the still is a PNG.
fn png_size(b: &[u8]) -> Option<(u32, u32)> {
    (b.len() > 24 && b.starts_with(b"\x89PNG")).then(|| (
        u32::from_be_bytes(b[16..20].try_into().unwrap()),
        u32::from_be_bytes(b[20..24].try_into().unwrap()),
    ))
}

/// ResolutionSelector's preset nearest the start still's shape: only used
/// when the still's size cannot be read (it is not a PNG).
fn aspect(still: &[u8]) -> &'static str {
    match png_size(still) {
        Some((w, h)) if w > h => "16:9 (Widescreen)",
        Some((w, h)) if w == h => "1:1 (Square)",
        _ => "3:4 (Portrait Standard)",
    }
}

/// The clip's own size: the start still's
/// shape at about MEGAPIXELS, each side a multiple of 64 (so the half-size
/// first stage stays a multiple of 32). The still is then barely cropped,
/// where a preset shape (3:4 for a 13:16 still) trims its top and bottom.
fn size(still: &[u8]) -> Option<(i64, i64)> {
    let (w, h) = png_size(still)?;
    let (w, h) = (w as f64, h as f64);
    let k = (MEGAPIXELS * 1_000_000.0 / (w * h)).sqrt();
    let side = |x: f64| (((x * k) / 64.0).round() as i64).max(1) * 64;
    Some((side(w), side(h)))
}

/// Upload one still to the clip's server; the name ComfyUI stored it under,
/// and the server (named by Arke on the first upload).
fn upload(cfg: &Config, http: &reqwest::blocking::Client, server: Option<&str>, name: &str, png: Vec<u8>) -> Result<(String, String), Failure> {
    let url = match server { None => gen(cfg, "pick/upload/image"), Some(s) => gen(cfg, &format!("on/{s}/upload/image")) };
    let part = reqwest::blocking::multipart::Part::bytes(png).file_name(name.to_string()).mime_str("image/png")
        .map_err(|e| Failure::Refused(e.to_string()))?;
    let form = reqwest::blocking::multipart::Form::new().part("image", part).text("overwrite", "true");
    let resp = http.post(url).multipart(form).timeout(FETCH_TIMEOUT).send().map_err(classify)?;
    let resp = check(resp, "clip upload")?;
    let picked = resp.headers().get("x-arke-server").and_then(|v| v.to_str().ok()).map(String::from);
    let server = picked.or(server.map(String::from)).ok_or_else(|| Failure::Bounce("Arke named no server".into()))?;
    let json: serde_json::Value = resp.json().map_err(|e| Failure::Bounce(format!("upload reply unreadable: {e}")))?;
    let stored = json.get("name").and_then(|v| v.as_str()).ok_or_else(|| Failure::Bounce(format!("upload reply has no name: {json}")))?;
    Ok((stored.to_string(), server))
}

/// The ComfyUI graph for one clip: the template, then the still(s) wired in.
fn graph(item: &QueueItem, start: &str, shape: &str, size: Option<(i64, i64)>) -> Result<serde_json::Value, Failure> {
    let p = &item.payload;
    let mut g: serde_json::Value = serde_json::from_str(TEMPLATE).map_err(|e| Failure::Refused(format!("template: {e}")))?;
    let num = |k: &str| p.get(k).and_then(|v| v.as_f64());
    let strength = num("strength").unwrap_or(STRENGTH);
    let o = g.as_object_mut().unwrap();
    // The template's prompt-helper branch is off; its nodes do not survive
    // the conversion, so they go (as run_ltx.py does).
    for k in ["405:380", "405:393", "405:381", "405:383", "405:382"] { o.remove(k); }
    let set = |g: &mut serde_json::Value, node: &str, key: &str, v: serde_json::Value| { g[node]["inputs"][key] = v; };
    set(&mut g, "405:364", "text", serde_json::json!(["405:376", 0]));
    set(&mut g, "405:376", "value", p["prompt"].clone()); // verbatim
    set(&mut g, "405:362", "value", serde_json::json!(num("seconds").unwrap_or(SECONDS) as i64));
    set(&mut g, "409", "megapixels", serde_json::json!(MEGAPIXELS));
    set(&mut g, "409", "aspect_ratio", serde_json::json!(shape));
    if let Some((w, h)) = size {
        // The width and height the whole graph reads, set outright.
        set(&mut g, "405:372", "value", serde_json::json!(w));
        set(&mut g, "405:360", "value", serde_json::json!(h));
    }
    set(&mut g, "405:339", "noise_seed", serde_json::json!(p.get("seed").and_then(|v| v.as_i64()).unwrap_or(SEED)));
    g["75"]["inputs"]["format"] = "auto".into();
    g["75"]["inputs"]["format.codec"] = "auto".into();
    set(&mut g, "75", "filename_prefix", serde_json::json!(format!("video/horae_{}", item.id)));
    let o = g.as_object_mut().unwrap();
    let mut node = |k: &str, v: serde_json::Value| { o.insert(k.to_string(), v); };
    let scale = |img: &str, w: serde_json::Value, h: serde_json::Value| serde_json::json!({"class_type": "ImageScale",
        "inputs": {"image": [img, 0], "upscale_method": "lanczos", "width": w, "height": h, "crop": "center"}});
    let prep = |img: &str| serde_json::json!({"class_type": "LTXVPreprocess", "inputs": {"image": [img, 0], "img_compression": IMG_COMPRESSION}});
    let half = (serde_json::json!(["405:353", 1]), serde_json::json!(["405:355", 1]));
    let full = (serde_json::json!(["409", 0]), serde_json::json!(["409", 1]));
    // One still: image-to-video in place, at each of the two stages (i2v.py).
        node("i1", serde_json::json!({"class_type": "LoadImage", "inputs": {"image": start}}));
        node("i2", scale("i1", half.0, half.1));
        node("i3", prep("i2"));
        node("i4", serde_json::json!({"class_type": "LTXVImgToVideoInplace", "inputs": {"vae": ["405:385", 0], "image": ["i3", 0],
            "latent": ["405:356", 0], "strength": strength, "bypass": false}}));
        node("i5", scale("i1", full.0, full.1));
        node("i6", prep("i5"));
        node("i7", serde_json::json!({"class_type": "LTXVImgToVideoInplace", "inputs": {"vae": ["405:385", 0], "image": ["i6", 0],
            "latent": ["405:348", 0], "strength": strength, "bypass": false}}));
        g["405:377"]["inputs"]["video_latent"] = serde_json::json!(["i4", 0]);
        g["405:340"]["inputs"]["video_latent"] = serde_json::json!(["i7", 0]);
    Ok(g)
}

/// Render one clip; the MP4 bytes and the server that made it.
///
/// Once ComfyUI takes the job, its server and prompt id are written to the
/// item (`payload.comfyJob`), so a horaed restart picks the job up where it
/// is instead of sending it again: a clip is never rendered twice.
fn render(cfg: &Config, http: &reqwest::blocking::Client, soul: &Soul, item: &QueueItem) -> Result<(Vec<u8>, String), Failure> {
    let p = &item.payload;
    let job = |k: &str| p.pointer(&format!("/comfyJob/{k}")).and_then(|v| v.as_str());
    let (server, pid): (String, String) = match (job("server"), job("promptId")) {
        (Some(s), Some(id)) => {
            eprintln!("horaed: {} clip already on {s} as {id}, waiting for it", item.id);
            (s.to_string(), id.to_string())
        }
        _ => submit(cfg, http, soul, item)?,
    };
    let got = wait(cfg, http, &server, &pid);
    if got.is_err() {
        // Whatever happened, that job is finished with; a retry starts afresh.
        let _ = soul.update(&item.id, |i| { if let Some(o) = i.payload.as_object_mut() { o.remove("comfyJob"); } Ok(()) });
    }
    got.map(|bytes| (bytes, server))
}

/// Upload the start still and queue the graph; the server and prompt id.
fn submit(cfg: &Config, http: &reqwest::blocking::Client, soul: &Soul, item: &QueueItem) -> Result<(String, String), Failure> {
    let p = &item.payload;
    let start_png = fetch_still(cfg, http, text(p, "startImage").unwrap_or_default())?;
    let shape = aspect(&start_png);
    let size = size(&start_png);
    let (start, server) = upload(cfg, http, None, &format!("horae_{}_start.png", item.id), start_png)?;
    let g = graph(item, &start, shape, size)?;
    let resp = http.post(gen(cfg, &format!("on/{server}/prompt"))).json(&serde_json::json!({"prompt": g}))
        .timeout(FETCH_TIMEOUT).send().map_err(classify)?;
    let queued: serde_json::Value = check(resp, "clip queue")?.json().map_err(|e| Failure::Bounce(format!("queue reply unreadable: {e}")))?;
    let pid = queued.get("prompt_id").and_then(|v| v.as_str())
        .ok_or_else(|| Failure::Refused(format!("ComfyUI did not queue the clip: {}", queued.to_string().chars().take(600).collect::<String>())))?
        .to_string();
    eprintln!("horaed: {} clip queued on {server} as {pid}", item.id);
    let job = serde_json::json!({"server": server, "promptId": pid});
    if let Err(e) = soul.update(&item.id, |i| { i.payload["comfyJob"] = job.clone(); Ok(()) }) {
        eprintln!("horaed: {}: clip job not recorded: {e}", item.id);
    }
    Ok((server, pid))
}

/// Where a job stands in ComfyUI's queue.
enum Place { Running, Waiting, Gone }

fn place(cfg: &Config, http: &reqwest::blocking::Client, server: &str, pid: &str) -> Option<Place> {
    let q: serde_json::Value = http.get(gen(cfg, &format!("on/{server}/queue"))).timeout(FETCH_TIMEOUT).send().ok()?.json().ok()?;
    let has = |k: &str| q.get(k).and_then(|v| v.as_array()).is_some_and(|a| a.iter().any(|e| e.get(1).and_then(|v| v.as_str()) == Some(pid)));
    Some(if has("queue_running") { Place::Running } else if has("queue_pending") { Place::Waiting } else { Place::Gone })
}

/// Wait for one job and fetch its MP4. The time limit counts only while the
/// job is rendering, not while it waits its turn behind another clip.
fn wait(cfg: &Config, http: &reqwest::blocking::Client, server: &str, pid: &str) -> Result<Vec<u8>, Failure> {
    let limit = Duration::from_secs(cfg.clip_timeout_secs);
    let mut began = Instant::now();
    let mut gone = 0;
    loop {
        std::thread::sleep(POLL);
        let resp = match http.get(gen(cfg, &format!("on/{server}/history/{pid}"))).timeout(FETCH_TIMEOUT).send() {
            Ok(r) => r,
            Err(_) => continue, // a missed poll is not a failure; the time limit still holds
        };
        if resp.status().as_u16() == 503 {
            // The server went away with the clip on it. Nothing to fetch.
            return Err(Failure::Bounce(format!("{server} stopped answering while rendering")));
        }
        let Ok(h) = resp.json::<serde_json::Value>() else { continue };
        let Some(job) = h.get(pid) else {
            // {} until it finishes, and for ever for a job the server lost.
            match place(cfg, http, server, pid) {
                Some(Place::Waiting) => { began = Instant::now(); gone = 0; }
                Some(Place::Running) => gone = 0,
                Some(Place::Gone) => {
                    gone += 1; // twice, in case it finished between the two asks
                    if gone >= 2 { return Err(Failure::Bounce(format!("{server} no longer has job {pid}"))); }
                }
                None => {}
            }
            if began.elapsed() > limit {
                let _ = http.post(gen(cfg, &format!("on/{server}/interrupt"))).json(&serde_json::json!({"prompt_id": pid}))
                    .timeout(FETCH_TIMEOUT).send();
                let _ = http.post(gen(cfg, &format!("on/{server}/queue"))).json(&serde_json::json!({"delete": [pid]}))
                    .timeout(FETCH_TIMEOUT).send();
                return Err(Failure::Refused(format!("timed out after {} seconds rendering on {server}", limit.as_secs())));
            }
            continue;
        };
        for m in job.pointer("/status/messages").and_then(|m| m.as_array()).into_iter().flatten() {
            if let Some(kind @ ("execution_error" | "execution_interrupted")) = m.get(0).and_then(|k| k.as_str()) {
                let detail = m.get(1).and_then(|d| d.get("exception_message")).and_then(|v| v.as_str()).unwrap_or("");
                return Err(Failure::Refused(format!("{kind} on {server}: {}", detail.chars().take(400).collect::<String>())));
            }
        }
        let outputs = job.get("outputs").and_then(|o| o.as_object()).cloned().unwrap_or_default();
        let file = outputs.values().flat_map(|o| ["videos", "gifs", "images"].into_iter()
            .filter_map(move |k| o.get(k).and_then(|v| v.as_array()).cloned())).flatten()
            .find(|f| f.get("filename").and_then(|n| n.as_str()).is_some_and(|n| n.ends_with(".mp4")))
            .ok_or_else(|| Failure::Refused(format!("the renderer returned no video ({server})")))?;
        let q = [("filename", file["filename"].as_str().unwrap_or_default()), ("subfolder", file["subfolder"].as_str().unwrap_or_default()), ("type", "output")];
        let resp = http.get(gen(cfg, &format!("on/{server}/view"))).query(&q).timeout(Duration::from_secs(300)).send().map_err(classify)?;
        let bytes = check(resp, "clip fetch")?.bytes().map_err(|e| Failure::Bounce(format!("clip fetch: {e}")))?;
        if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
            return Err(Failure::Refused(format!("{server} returned a file that is not an MP4")));
        }
        return Ok(bytes.to_vec());
    }
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The links a clip carries into pand, in an XMP `uuid` box at the end of
/// the MP4 (where pand reads it): the queue item, the start still,
/// the film's VideoSet, every other link the item carries, and the dates.
fn stamp(item: &QueueItem, mp4: &[u8], finished: &chrono::DateTime<chrono::FixedOffset>) -> Vec<u8> {
    let p = &item.payload;
    let mut joins = vec![format!("<horae/QueueItem/{}>", item.id)];
    let mut add = |v: String| if !joins.contains(&v) { joins.push(v) };
    // A still is always a Pan Image; link it by its address, never a bare id.
    if let Some(a) = text(p, "startImage") { add(format!("<pan/Image/{}>", still_id(a))); }
    if let Some(set) = text(p, "setId") { add(format!("<pan/VideoSet/{set}>")); }
    for r in &item.related_to_id { add(format!("<{}>", r.trim_start_matches('<').trim_end_matches('>'))); }
    let mut body = String::from("  <rdf:Description rdf:about=\"\" xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" xmlns:pan=\"https://repolex.ai/ontology/pan/\">\n");
    for j in &joins { body.push_str(&format!("    <pan:relatedToId>{}</pan:relatedToId>\n", xml(j))); }
    body.push_str(&format!("    <pan:mediaCreatedDate>{}</pan:mediaCreatedDate>\n", crate::copia::pan_date(finished)));
    body.push_str(&format!("    <pan:renderRequestDate>{}</pan:renderRequestDate>\n", crate::copia::pan_date(&item.created_date)));
    body.push_str("  </rdf:Description>");
    let packet = format!("<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n  <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n{body}\n  </rdf:RDF>\n</x:xmpmeta>\n<?xpacket end=\"w\"?>");
    let mut out = mp4.to_vec();
    out.extend_from_slice(&((8 + 16 + packet.len()) as u32).to_be_bytes());
    out.extend_from_slice(b"uuid");
    out.extend_from_slice(&XMP_UUID);
    out.extend_from_slice(packet.as_bytes());
    out
}

/// Set the clip's prompt, verbatim, as pan:renderPrompt on its Pan record.
fn set_prompt(cfg: &Config, http: &reqwest::blocking::Client, id: &str, p: &serde_json::Value, token: Option<&str>) -> Result<(), Failure> {
    let Some(prompt) = text(p, "prompt") else { return Ok(()) };
    let url = format!("{}/pan/media/{}/set", cfg.pan_url.trim_end_matches('/'), urlencode(still_id(id)));
    let send = |token: Option<&str>| {
        let mut req = http.post(&url).timeout(FETCH_TIMEOUT).json(&serde_json::json!({"renderPrompt": prompt}));
        if let Some(t) = token { req = req.bearer_auth(t); }
        req.send().map_err(classify)
    };
    let mut resp = send(token)?;
    if token.is_some() && resp.status().as_u16() == 401 { resp = send(None)?; }
    check(resp, "renderPrompt")?;
    Ok(())
}

/// Render one clip, if one is waiting. Never delivers: a slow or stuck pand
/// must not stop the clip servers (goodlux, 2026-11-21).
fn render_pass(cfg: &Config, http: &reqwest::blocking::Client, souls: &[Arc<Soul>], name: &str) -> (bool, bool) {
    for soul in souls {
        match soul.claim(Process::Clip, Step::Render, name) {
            Ok(Some(item)) => {
                let bounced = match render(cfg, http, soul, &item) {
                    Ok((mp4, server)) => {
                        let path = soul.spool.join(format!("{}.mp4", item.id));
                        if let Err(e) = std::fs::write(&path, &mp4) {
                            return (true, fail(cfg, soul, &item.id, Step::Render, Failure::Bounce(format!("spool write: {e}"))));
                        }
                        let r = soul.update(&item.id, |i| {
                            i.payload["spool"] = serde_json::json!([{ "path": path.display().to_string(), "spooledDate": crate::copia::pan_date(&now()) }]);
                            i.payload["renderedOn"] = server.clone().into();
                            if let Some(o) = i.payload.as_object_mut() { o.remove("comfyJob"); }
                            i.last_error = None;
                            i.moved(Status::Queued, Some(Step::Deliver));
                            Ok(())
                        });
                        match r {
                            Ok(_) => eprintln!("horaed: {} clip rendered on {server}, waiting at deliver", item.id),
                            Err(e) => eprintln!("horaed: {}: clip rendered but not recorded: {e}", item.id),
                        }
                        false
                    }
                    Err(f) => fail(cfg, soul, &item.id, Step::Render, f),
                };
                return (true, bounced);
            }
            Ok(None) => {}
            Err(e) => eprintln!("horaed: clip claim failed in {}: {e}", soul.root.display()),
        }
    }
    (false, false)
}

/// Deliver one finished clip, if one is waiting. Runs on its own thread.
fn deliver_pass(cfg: &Config, http: &reqwest::blocking::Client, souls: &[Arc<Soul>], name: &str) -> (bool, bool) {
    for soul in souls {
        match soul.claim(Process::Clip, Step::Deliver, name) {
            Ok(Some(item)) => {
                let path = item.payload.pointer("/spool/0/path").and_then(|v| v.as_str()).unwrap_or_default().to_string();
                let finished = item.payload.pointer("/spool/0/spooledDate").and_then(|v| v.as_str())
                    .and_then(|d| chrono::DateTime::parse_from_rfc3339(d).ok()).unwrap_or(item.updated_date);
                let target = format!("{}horae/QueueItem/{}", soul.base, item.id);
                let token = soul.token(&item.id);
                let result = match find_linked(cfg, http, soul, &[target]) {
                    Err(f) => Err(f),
                    Ok(Some(found)) => { eprintln!("horaed: {} clip already in pand as {found}, sending nothing", item.id); Ok((found, None)) }
                    Ok(None) => match std::fs::read(&path) {
                        Err(e) => Err(Failure::Refused(format!("spool file {path}: {e}"))),
                        Ok(mp4) => deliver_bytes(cfg, http, soul, stamp(&item, &mp4, &finished), "video/mp4", token.as_deref()),
                    },
                };
                // pand reads no request record from an MP4 and refuses
                // pan:renderPrompt in a producer's XMP, so the prompt is set on
                // the delivered record. A failure bounces; the next pass finds
                // the clip already in pand and sets it again.
                let result = result.and_then(|(id, refused)| {
                    set_prompt(cfg, http, &id, &item.payload, token.as_deref())?;
                    Ok((id, refused))
                });
                match result {
                    Err(f) => return (true, fail(cfg, soul, &item.id, Step::Deliver, f)),
                    Ok((id, refused)) => {
                        let r = soul.update(&item.id, |i| {
                            if !i.related_to_id.contains(&id) { i.related_to_id.push(id.clone()); }
                            if let Some(why) = &refused { i.payload["tokenRefused"] = why.clone().into(); }
                            i.last_error = None;
                            i.moved(Status::Completed, None);
                            Ok(())
                        });
                        if r.is_ok() {
                            let _ = std::fs::remove_file(&path);
                            eprintln!("horaed: {} clip completed: {id}", item.id);
                        }
                    }
                }
                return (true, false);
            }
            Ok(None) => {}
            Err(e) => eprintln!("horaed: clip claim failed in {}: {e}", soul.root.display()),
        }
    }
    (false, false)
}

/// How many clips to have on the clip servers at once: two per server that
/// answers, one rendering and one waiting behind it, so a server goes
/// straight from one clip to the next. Asked of Iris at most every 30 s.
fn slots(cfg: &Config, http: &reqwest::blocking::Client) -> usize {
    use std::sync::Mutex;
    static SEEN: Mutex<Option<(Instant, usize)>> = Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, n)) = *seen { if at.elapsed() < Duration::from_secs(30) { return n; } }
    let up = http.get(format!("{}/gen/ltx", cfg.render_url.trim_end_matches('/'))).timeout(FETCH_TIMEOUT).send().ok()
        .and_then(|r| r.json::<serde_json::Value>().ok())
        .and_then(|v| v.get("servers").and_then(|s| s.as_object()).map(|s| s.values().filter(|x| x["up"] == true).count()))
        .unwrap_or(1);
    let n = (2 * up).max(1);
    *seen = Some((Instant::now(), n));
    n
}

/// Clip threads: one that only delivers, and up to `clip_workers` that only
/// render, as many of them working as `slots` allows.
pub fn spawn(cfg: Config, souls: Vec<Arc<Soul>>) {
    if cfg.deliver {
        let (cfg, souls) = (cfg.clone(), souls.clone());
        std::thread::spawn(move || {
            let http = reqwest::blocking::Client::new();
            loop {
                let (worked, bounced) = deliver_pass(&cfg, &http, &souls, "clip/deliver");
                if bounced { std::thread::sleep(BACKOFF); } else if !worked { std::thread::sleep(IDLE); }
            }
        });
    }
    for n in 0..cfg.clip_workers.max(1) {
        let (cfg, souls) = (cfg.clone(), souls.clone());
        std::thread::spawn(move || {
            let http = reqwest::blocking::Client::new();
            let name = format!("clip/{}", n + 1);
            loop {
                if n >= slots(&cfg, &http) { std::thread::sleep(IDLE); continue; }
                let (worked, bounced) = render_pass(&cfg, &http, &souls, &name);
                if bounced { std::thread::sleep(BACKOFF.max(Duration::from_secs(15))); } else if !worked { std::thread::sleep(IDLE); }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip() -> QueueItem {
        let at = now();
        QueueItem {
            id: "abc123".into(), title: None, description: None, created_date: at, updated_date: at,
            related_to_id: vec![], process: Process::Clip, origin: crate::item::Origin::Direct,
            status: Status::Queued, step: Some(Step::Render), priority: 1, claimed_date: None, claimed_by: None,
            attempts: 0, last_error: None,
            payload: serde_json::json!({"prompt": "A fixed camera holds  a set frame.\n", "startImage": "<pan/Image/aaaa1111>", "setId": "my-film"}),
        }
    }

    #[test]
    fn the_sentence_reaches_the_graph_byte_for_byte() {
        let g = graph(&clip(), "s.png", "3:4 (Portrait Standard)", None).unwrap();
        assert_eq!(g["405:376"]["inputs"]["value"], "A fixed camera holds  a set frame.\n");
        assert_eq!(g["405:362"]["inputs"]["value"], 12);
        assert_eq!(g["405:339"]["inputs"]["noise_seed"], 216);
        assert_eq!(g["i4"]["inputs"]["strength"], 0.8);
        assert!(g.get("405:382").is_none());
    }

    #[test]
    fn a_size_is_set_outright() {
        let g = graph(&clip(), "s.png", "1:1 (Square)", Some((1280, 1600))).unwrap();
        assert_eq!(g["405:372"]["inputs"]["value"], 1280);
        assert_eq!(g["405:360"]["inputs"]["value"], 1600);
    }

    #[test]
    fn the_clip_keeps_the_still_shape() {
        let png = |w: u32, h: u32| { let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec(); b.extend_from_slice(&w.to_be_bytes()); b.extend_from_slice(&h.to_be_bytes()); b.push(8); b };
        assert_eq!(size(&png(1664, 2048)), Some((1280, 1600)));
        assert_eq!(size(&png(1536, 1536)), Some((1472, 1472)));
    }

    #[test]
    fn stills_link_by_address() {
        assert_eq!(still_id("ayljxh5u"), "ayljxh5u");
        assert_eq!(still_id("<pan/Image/ayljxh5u>"), "ayljxh5u");
        assert_eq!(still_id("https://repolex.ai/7r1pl3f0rc3/3un0m14/pan/Image/ayljxh5u"), "ayljxh5u");
    }

    #[test]
    fn the_clip_carries_its_links_in_a_trailing_xmp_box() {
        let item = clip();
        let out = stamp(&item, b"\x00\x00\x00\x10ftypisom\x00\x00\x00\x00", &item.created_date);
        let text = String::from_utf8_lossy(&out);
        for link in ["&lt;horae/QueueItem/abc123&gt;", "&lt;pan/Image/aaaa1111&gt;", "&lt;pan/VideoSet/my-film&gt;"] {
            assert!(text.contains(link), "{link}");
        }
        assert_eq!(&out[16 + 4..16 + 8], b"uuid");
    }
}
