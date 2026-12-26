//! The clip worker: a `process: clip` item, rendered on LTX-2.5 through Iris's
//! `/gen/ltx` route, then delivered to pand as an MP4.
//!
//! Iris and Arke pass ComfyUI's own API through unchanged. A clip lives on one
//! server, because the uploaded still and the finished file are on its disk:
//! the first request goes to `/gen/ltx/pick/...` and Arke names the server it
//! chose in `X-Arke-Server`; every later request for that clip goes to
//! `/gen/ltx/on/{server}/...`.
//!
//! The graph is an LTX-2.5 image-to-video workflow (`workflows/`): one
//! start still and a sentence, nothing more: no end stills or keyframes. The sentence goes to the renderer exactly as written.
//!
//! No clip server answering (503 from Arke) puts the item back in line with
//! no attempt used, so a renderer that goes away never fails the queue; work
//! resumes by itself when one returns. A clip past `clip_timeout_secs` is
//! interrupted on its server and counts one attempt. A finished clip is kept
//! in the spool until pand's receipt, so it is never rendered twice.

use crate::config::Config;
use crate::item::{now, Process, QueueItem, Status, Step};
use crate::service_token::ServiceToken;
use crate::soul::Soul;
use crate::worker::{as_caller, check, classify, deliver_bytes, fail, find_linked, Failure, BACKOFF, IDLE};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The image-to-video workflow, in ComfyUI's API format. Workflow files live
/// in workflows/. Per
/// clip horaed sets four inputs and nothing else: 405:376 the prompt, i1 the
/// uploaded still, 405:339 the seed, 409 the aspect ratio. The workflow sizes
/// and centre-crops the still itself in both stages, so it is uploaded as it is.
const WORKFLOW: &str = include_str!("../workflows/image-to-video.json");
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_secs(5);
/// Polls in a row with no usable answer before a clip is given up on.
const MISSED_POLLS: u32 = 12;
const XMP_UUID: [u8; 16] = [0xBE, 0x7A, 0xCF, 0xCB, 0x97, 0xA9, 0x42, 0xE8, 0x9C, 0x71, 0x99, 0x94, 0x91, 0xE3, 0xAF, 0xAC];

/// What a clip request must carry; a `seed` and `setId` may come with it.
pub const REQUIRED: [&str; 2] = ["prompt", "startImage"];

/// The seed when a request sends none.
const SEED: i64 = 42;

/// The aspect ratios LTX's workflow sizes correctly: exactly the options of
/// its ResolutionSelector node (ComfyUI comfy_extras.nodes_resolution), each
/// with its short form ("3:4"). horaed picks the nearest to the still's own
/// shape.
pub const RATIOS: [(&str, &str); 8] = [
    ("1:1", "1:1 (Square)"), ("2:3", "2:3 (Portrait Photo)"), ("3:2", "3:2 (Photo)"),
    ("3:4", "3:4 (Portrait Standard)"), ("4:3", "4:3 (Standard)"),
    ("9:16", "9:16 (Portrait Widescreen)"), ("16:9", "16:9 (Widescreen)"), ("21:9", "21:9 (Ultrawide)"),
];

/// The LTX ratio nearest the still's shape (closest on a log scale, so 2:3
/// and 3:2 are equally far from 1:1), as its short form and the selector's
/// option.
fn nearest(w: u32, h: u32) -> (&'static str, &'static str) {
    let shape = (w as f64 / h as f64).ln();
    let of = |k: &str| { let (a, b) = k.split_once(':').unwrap(); (a.parse::<f64>().unwrap() / b.parse::<f64>().unwrap()).ln() };
    *RATIOS.iter().min_by(|x, y| (of(x.0) - shape).abs().total_cmp(&(of(y.0) - shape).abs())).unwrap()
}

/// The still's width and height, read from its header (nothing decoded).
fn dimensions(still: &[u8]) -> Result<(u32, u32), Failure> {
    image::ImageReader::new(std::io::Cursor::new(still)).with_guessed_format()
        .map_err(|e| Failure::Refused(format!("start still unreadable: {e}")))?
        .into_dimensions().map_err(|e| Failure::Refused(format!("start still unreadable: {e}")))
}

fn gen(cfg: &Config, rest: &str) -> String {
    format!("{}/gen/ltx/{rest}", cfg.render_url.trim_end_matches('/'))
}

fn text<'a>(p: &'a serde_json::Value, k: &str) -> Option<&'a str> {
    p.get(k).and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty())
}

/// A still's Pan id, from either its bare id (`abcd1234`) or an address
/// (`<pan/Image/abcd1234>`, or the full https form): the last segment.
pub(crate) fn still_id(address: &str) -> &str {
    let a = address.trim().trim_start_matches('<').trim_end_matches('>');
    a.rsplit('/').next().unwrap_or(a)
}

/// A still from pand, by its id or address.
pub(crate) fn fetch_still(cfg: &Config, http: &reqwest::blocking::Client, address: &str, token: Option<&str>, service: &ServiceToken) -> Result<Vec<u8>, Failure> {
    let id = still_id(address);
    let url = format!("{}/pan/media/{}", cfg.pan_url.trim_end_matches('/'), urlencode(id));
    let resp = as_caller(token, service, "still", || http.get(&url).timeout(FETCH_TIMEOUT))?;
    let bytes = check(resp, "still")?.bytes().map_err(|e| Failure::Bounce(format!("still unreadable: {e}")))?;
    Ok(bytes.to_vec())
}

fn urlencode(s: &str) -> String {
    s.bytes().map(|b| match b {
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
        _ => format!("%{b:02X}"),
    }).collect()
}

/// Upload one still to the clip's server; the name ComfyUI stored it under,
/// and the server (named by Arke on the first upload).
fn upload(cfg: &Config, http: &reqwest::blocking::Client, server: Option<&str>, name: &str, png: Vec<u8>, service: &ServiceToken) -> Result<(String, String), Failure> {
    let url = match server { None => gen(cfg, "pick/upload/image"), Some(s) => gen(cfg, &format!("on/{s}/upload/image")) };
    let _ = reqwest::blocking::multipart::Part::bytes(Vec::new()).mime_str("image/png")
        .map_err(|e| Failure::Refused(e.to_string()))?;
    let resp = service.send_blocking(|| {
        let part = reqwest::blocking::multipart::Part::bytes(png.clone())
            .file_name(name.to_string())
            .mime_str("image/png")
            .expect("image/png");
        let form = reqwest::blocking::multipart::Form::new().part("image", part).text("overwrite", "true");
        http.post(&url).multipart(form).timeout(FETCH_TIMEOUT)
    }).map_err(classify)?;
    let resp = check(resp, "clip upload")?;
    let picked = resp.headers().get("x-arke-server").and_then(|v| v.to_str().ok()).map(String::from);
    let server = picked.or(server.map(String::from)).ok_or_else(|| Failure::Bounce("Arke named no server".into()))?;
    let json: serde_json::Value = resp.json().map_err(|e| Failure::Bounce(format!("upload reply unreadable: {e}")))?;
    let stored = json.get("name").and_then(|v| v.as_str()).ok_or_else(|| Failure::Bounce(format!("upload reply has no name: {json}")))?;
    Ok((stored.to_string(), server))
}

/// The REQUIRED values a clip payload lacks, named; None when it has them all.
pub fn missing(p: &serde_json::Value) -> Option<String> {
    let gone: Vec<String> = REQUIRED.iter().filter(|k| !p.get(**k).and_then(|v| v.as_str()).is_some_and(|s| !s.trim().is_empty()))
        .map(|k| format!("payload.{k}")).collect();
    (!gone.is_empty()).then(|| gone.join(", "))
}

/// The workflow for one clip: WORKFLOW with its four per-clip inputs set.
fn graph(item: &QueueItem, start: &str, ratio: &str) -> Result<serde_json::Value, Failure> {
    let p = &item.payload;
    if let Some(m) = missing(p) { return Err(Failure::Refused(format!("clip request lacks {m}"))); }
    let mut g: serde_json::Value = serde_json::from_str(WORKFLOW).map_err(|e| Failure::Refused(format!("workflow: {e}")))?;
    g["405:376"]["inputs"]["value"] = p["prompt"].clone(); // verbatim
    g["i1"]["inputs"]["image"] = start.into();
    g["405:339"]["inputs"]["noise_seed"] = p.get("seed").and_then(|v| v.as_i64()).unwrap_or(SEED).into();
    g["409"]["inputs"]["aspect_ratio"] = ratio.into();
    Ok(g)
}

/// Render one clip; the MP4 bytes and the server that made it.
///
/// Once ComfyUI takes the job, its server and prompt id are written to the
/// item (`payload.comfyJob`), so a horaed restart picks the job up where it
/// is instead of sending it again: a clip is never rendered twice.
fn render(cfg: &Config, http: &reqwest::blocking::Client, soul: &Soul, item: &QueueItem, service: &ServiceToken) -> Result<(Vec<u8>, String), Failure> {
    let p = &item.payload;
    let job = |k: &str| p.pointer(&format!("/comfyJob/{k}")).and_then(|v| v.as_str());
    let (server, pid): (String, String) = match (job("server"), job("promptId")) {
        (Some(s), Some(id)) => {
            eprintln!("horaed: {} clip already on {s} as {id}, waiting for it", item.id);
            (s.to_string(), id.to_string())
        }
        _ => submit(cfg, http, soul, item, service)?,
    };
    let got = wait(cfg, http, soul, &item.id, &server, &pid, service);
    if got.is_err() {
        // Whatever happened, that job is finished with; a retry starts afresh.
        let _ = soul.update(&item.id, |i| { if let Some(o) = i.payload.as_object_mut() { o.remove("comfyJob"); } Ok(()) });
    }
    got.map(|bytes| (bytes, server))
}

/// Record a file horaed put on (or made on) a clip server, so it can be
/// deleted there once Pan has the clip. Kept in payload.comfyFiles.
fn note_file(soul: &Soul, id: &str, server: &str, filename: &str, subfolder: &str, kind: &str) {
    let entry = serde_json::json!({"server": server, "filename": filename, "subfolder": subfolder, "type": kind});
    let r = soul.update(id, |i| {
        let list = i.payload.as_object_mut().map(|o| o.entry("comfyFiles").or_insert_with(|| serde_json::json!([])));
        if let Some(serde_json::Value::Array(a)) = list { if !a.contains(&entry) { a.push(entry.clone()); } }
        Ok(())
    });
    if let Err(e) = r { eprintln!("horaed: {id}: clip server file not recorded: {e}"); }
}

/// Delete, on their clip servers, the files this clip left there: the
/// uploaded still and the finished video. Called only once Pan has the clip
/// (horaed knows it landed, so horaed cleans up). Best
/// effort: a 404 means already gone; a server without the delete route yet,
/// or any other trouble, is logged and the file stays listed, never failing
/// the delivery. What is deleted is marked `"deleted": true`.
fn clean(cfg: &Config, http: &reqwest::blocking::Client, soul: &Soul, item_id: &str, service: &ServiceToken) {
    let Some(item) = soul.get(item_id) else { return };
    let files = item.payload.get("comfyFiles").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let mut done = Vec::new();
    for f in &files {
        if f.get("deleted").and_then(|v| v.as_bool()) == Some(true) { continue; }
        let server = f["server"].as_str().unwrap_or_default();
        let body = serde_json::json!({"filename": f["filename"], "subfolder": f["subfolder"], "type": f["type"]});
        let url = gen(cfg, &format!("on/{server}/delete_file"));
        match service.send_blocking(|| http.post(&url).json(&body).timeout(FETCH_TIMEOUT)) {
            Ok(r) if r.status().is_success() => done.push(f.clone()),
            Ok(r) => {
                // The route's own 404 (no such file: already gone) answers
                // JSON; a server without the route yet answers ComfyUI's
                // plain-text 404, and its file is still there.
                let code = r.status();
                let ours = code.as_u16() == 404 && r.json::<serde_json::Value>().is_ok();
                if ours { done.push(f.clone()) } else { eprintln!("horaed: {item_id}: delete {} on {server}: {code} (left there)", f["filename"]) }
            }
            Err(e) => eprintln!("horaed: {item_id}: delete {} on {server}: {e} (left there)", f["filename"]),
        }
    }
    if done.is_empty() { return; }
    let _ = soul.update(item_id, |i| {
        if let Some(serde_json::Value::Array(a)) = i.payload.get_mut("comfyFiles") {
            for e in a.iter_mut() { if done.contains(e) { e["deleted"] = true.into(); } }
        }
        Ok(())
    });
    eprintln!("horaed: {item_id}: deleted {} file(s) from the clip server", done.len());
}

/// Upload the start still and queue the graph; the server and prompt id.
fn submit(cfg: &Config, http: &reqwest::blocking::Client, soul: &Soul, item: &QueueItem, service: &ServiceToken) -> Result<(String, String), Failure> {
    let p = &item.payload;
    let start_png = fetch_still(cfg, http, text(p, "startImage").unwrap_or_default(), soul.token(&item.id).as_deref(), service)?;
    let (w, h) = dimensions(&start_png)?;
    let ratio = nearest(w, h).1;
    let (start, server) = upload(cfg, http, None, &format!("horae_{}_start.png", item.id), start_png, service)?;
    note_file(soul, &item.id, &server, &start, "", "input");
    let g = graph(item, &start, ratio)?;
    let url = gen(cfg, &format!("on/{server}/prompt"));
    let body = serde_json::json!({"prompt": g});
    let resp = service.send_blocking(|| http.post(&url).json(&body).timeout(FETCH_TIMEOUT)).map_err(classify)?;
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

fn place(cfg: &Config, http: &reqwest::blocking::Client, server: &str, pid: &str, service: &ServiceToken) -> Option<Place> {
    let url = gen(cfg, &format!("on/{server}/queue"));
    let q: serde_json::Value = service.send_blocking(|| http.get(&url).timeout(FETCH_TIMEOUT)).ok()?.json().ok()?;
    let has = |k: &str| q.get(k).and_then(|v| v.as_array()).is_some_and(|a| a.iter().any(|e| e.get(1).and_then(|v| v.as_str()) == Some(pid)));
    Some(if has("queue_running") { Place::Running } else if has("queue_pending") { Place::Waiting } else { Place::Gone })
}

/// Wait for one job and fetch its MP4. The time limit counts only while the
/// job is rendering, not while it waits its turn behind another clip.
fn wait(cfg: &Config, http: &reqwest::blocking::Client, soul: &Soul, item_id: &str, server: &str, pid: &str, service: &ServiceToken) -> Result<Vec<u8>, Failure> {
    let limit = Duration::from_secs(cfg.clip_timeout_secs);
    let mut began = Instant::now();
    let mut gone = 0;
    let mut missed = 0;
    let history_url = gen(cfg, &format!("on/{server}/history/{pid}"));
    loop {
        std::thread::sleep(POLL);
        // One missed poll is not a failure. A minute of them is: nothing can
        // be learned about the job, so the clip goes back in line.
        if missed >= MISSED_POLLS {
            return Err(Failure::Bounce(format!("no answer about job {pid} on {server} for {} polls", missed)));
        }
        let resp = match service.send_blocking(|| http.get(&history_url).timeout(FETCH_TIMEOUT)) {
            Ok(r) => r,
            Err(_) => { missed += 1; continue }
        };
        if resp.status().as_u16() == 503 {
            // The server went away with the clip on it. Nothing to fetch.
            return Err(Failure::Bounce(format!("{server} stopped answering while rendering")));
        }
        let Ok(h) = resp.json::<serde_json::Value>() else { missed += 1; continue };
        missed = 0;
        let Some(job) = h.get(pid) else {
            // {} until it finishes, and for ever for a job the server lost.
            match place(cfg, http, server, pid, service) {
                Some(Place::Waiting) => { began = Instant::now(); gone = 0; }
                Some(Place::Running) => gone = 0,
                Some(Place::Gone) => {
                    gone += 1; // twice, in case it finished between the two asks
                    if gone >= 2 { return Err(Failure::Bounce(format!("{server} no longer has job {pid}"))); }
                }
                None => {}
            }
            if began.elapsed() > limit {
                let int_url = gen(cfg, &format!("on/{server}/interrupt"));
                let int_body = serde_json::json!({"prompt_id": pid});
                let _ = service.send_blocking(|| http.post(&int_url).json(&int_body).timeout(FETCH_TIMEOUT));
                let q_url = gen(cfg, &format!("on/{server}/queue"));
                let q_body = serde_json::json!({"delete": [pid]});
                let _ = service.send_blocking(|| http.post(&q_url).json(&q_body).timeout(FETCH_TIMEOUT));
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
        let (name, sub) = (file["filename"].as_str().unwrap_or_default(), file["subfolder"].as_str().unwrap_or_default());
        note_file(soul, item_id, server, name, sub, "output");
        let q = [("filename", name), ("subfolder", sub), ("type", "output")];
        let view_url = gen(cfg, &format!("on/{server}/view"));
        let resp = service.send_blocking(|| http.get(&view_url).query(&q).timeout(Duration::from_secs(300))).map_err(classify)?;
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
    let mut body = String::from("  <rdf:Description rdf:about=\"\" xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\" xmlns:pan=\"https://subtexture.org/ontology/pan/\">\n");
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
fn set_prompt(cfg: &Config, http: &reqwest::blocking::Client, id: &str, p: &serde_json::Value, token: Option<&str>, service: &ServiceToken) -> Result<(), Failure> {
    let Some(prompt) = text(p, "prompt") else { return Ok(()) };
    let url = format!("{}/pan/media/{}/set", cfg.pan_url.trim_end_matches('/'), urlencode(still_id(id)));
    let resp = as_caller(token, service, "renderPrompt", || http.post(&url).timeout(FETCH_TIMEOUT).json(&serde_json::json!({"renderPrompt": prompt})))?;
    check(resp, "renderPrompt")?;
    Ok(())
}

/// Link the start still to the clip made from it: relatedToId
/// <pan/Video/{id}> on the still's Pan record, added beside its other links
/// (the clip names its still, and the still names its clip). Setting it again is harmless, so a retried delivery is safe.
fn link_still(cfg: &Config, http: &reqwest::blocking::Client, video: &str, p: &serde_json::Value, token: Option<&str>, service: &ServiceToken) -> Result<(), Failure> {
    let Some(still) = text(p, "startImage") else { return Ok(()) };
    let url = format!("{}/pan/media/{}/set", cfg.pan_url.trim_end_matches('/'), urlencode(still_id(still)));
    let link = format!("<pan/Video/{}>", still_id(video));
    let resp = as_caller(token, service, "still link", || http.post(&url).timeout(FETCH_TIMEOUT).json(&serde_json::json!({"relatedToId": link})))?;
    check(resp, "still link")?;
    Ok(())
}

/// Render one clip, if one is waiting. Never delivers: a slow or stuck pand
/// must not stop the clip servers.
fn render_pass(cfg: &Config, http: &reqwest::blocking::Client, souls: &[Arc<Soul>], name: &str, service: &ServiceToken) -> (bool, bool) {
    for soul in &crate::soul::by_next(souls, Process::Clip, Step::Render, crate::soul::Lane::Any) {
        match soul.claim(Process::Clip, Step::Render, crate::soul::Lane::Any, name) {
            Ok(Some(item)) => {
                let began = Instant::now();
                let bounced = match render(cfg, http, soul, &item, service) {
                    Ok((mp4, server)) => {
                        crate::status::rendered(Process::Clip, began.elapsed().as_millis() as u64);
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
fn deliver_pass(cfg: &Config, http: &reqwest::blocking::Client, souls: &[Arc<Soul>], name: &str, service: &ServiceToken) -> (bool, bool) {
    for soul in &crate::soul::by_next(souls, Process::Clip, Step::Deliver, crate::soul::Lane::Any) {
        match soul.claim(Process::Clip, Step::Deliver, crate::soul::Lane::Any, name) {
            Ok(Some(item)) => {
                let path = item.payload.pointer("/spool/0/path").and_then(|v| v.as_str()).unwrap_or_default().to_string();
                let finished = item.payload.pointer("/spool/0/spooledDate").and_then(|v| v.as_str())
                    .and_then(|d| chrono::DateTime::parse_from_rfc3339(d).ok()).unwrap_or(item.updated_date);
                let target = format!("{}horae/QueueItem/{}", soul.base, item.id);
                let token = soul.token(&item.id);
                let result = match find_linked(cfg, http, soul, &[target], token.as_deref(), service) {
                    Err(f) => Err(f),
                    Ok(Some(found)) => { eprintln!("horaed: {} clip already in pand as {found}, sending nothing", item.id); Ok((found, None)) }
                    Ok(None) => match std::fs::read(&path) {
                        Err(e) => Err(Failure::Refused(format!("spool file {path}: {e}"))),
                        Ok(mp4) => deliver_bytes(cfg, http, soul, stamp(&item, &mp4, &finished), "video/mp4", true, token.as_deref(), service),
                    },
                };
                // pand reads no request record from an MP4 and refuses
                // pan:renderPrompt in a producer's XMP, so the prompt is set on
                // the delivered record, and the still is linked to the clip.
                // A failure bounces; the next pass finds the clip already in
                // pand and sets both again.
                let result = result.and_then(|(id, refused)| {
                    set_prompt(cfg, http, &id, &item.payload, token.as_deref(), service)?;
                    link_still(cfg, http, &id, &item.payload, token.as_deref(), service)?;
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
                            crate::status::completed(Process::Clip);
                            let _ = std::fs::remove_file(&path);
                            eprintln!("horaed: {} clip completed: {id}", item.id);
                            clean(cfg, http, soul, &item.id, service);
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
/// straight from one clip to the next. Asked of Iris at most every 30 s;
/// the answer is kept for /horae/health.
fn slots(cfg: &Config, http: &reqwest::blocking::Client, service: &ServiceToken) -> usize {
    use std::sync::Mutex;
    static SEEN: Mutex<Option<(Instant, usize)>> = Mutex::new(None);
    // The lock is held only to read and write the kept answer, never across
    // the request: the thread that finds it stale marks it fresh, so the
    // others go on with the last count while it asks.
    let lock = || SEEN.lock().unwrap_or_else(|e| e.into_inner());
    {
        let mut seen = lock();
        match *seen {
            Some((at, n)) if at.elapsed() < Duration::from_secs(30) => return n,
            Some((_, n)) => *seen = Some((Instant::now(), n)),
            None => *seen = Some((Instant::now(), 2)),
        }
    }
    let url = format!("{}/gen/ltx", cfg.render_url.trim_end_matches('/'));
    let answer = service.send_blocking(|| http.get(&url).timeout(FETCH_TIMEOUT)).ok()
        .filter(|r| r.status().is_success())
        .and_then(|r| r.json::<serde_json::Value>().ok());
    let up = answer.as_ref()
        .and_then(|v| v.get("servers").and_then(|s| s.as_object()).map(|s| s.values().filter(|x| x["up"] == true).count()))
        .unwrap_or(1);
    crate::status::clip_servers(answer);
    let n = (2 * up).max(1);
    *lock() = Some((Instant::now(), n));
    n
}

/// Clip threads: one that only delivers, and up to `clip_workers` that only
/// render, as many of them working as `slots` allows.
pub fn spawn(cfg: Config, souls: crate::soul::Souls) {
    spawn_with_token(cfg, souls, ServiceToken::horaed());
}

pub fn spawn_with_token(cfg: Config, souls: crate::soul::Souls, service: ServiceToken) {
    if cfg.deliver {
        let (cfg, souls, service) = (cfg.clone(), souls.clone(), service.clone());
        std::thread::spawn(move || {
            let http = reqwest::blocking::Client::new();
            loop {
                let (worked, bounced) = deliver_pass(&cfg, &http, &souls.list(), "clip/deliver", &service);
                if bounced { std::thread::sleep(BACKOFF); } else if !worked { std::thread::sleep(IDLE); }
            }
        });
    }
    for n in 0..cfg.clip_workers.max(1) {
        let (cfg, souls, service) = (cfg.clone(), souls.clone(), service.clone());
        std::thread::spawn(move || {
            let http = reqwest::blocking::Client::new();
            let name = format!("clip/{}", n + 1);
            loop {
                if n >= slots(&cfg, &http, &service) { std::thread::sleep(IDLE); continue; }
                let (worked, bounced) = render_pass(&cfg, &http, &souls.list(), &name, &service);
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
    fn the_workflow_changes_only_its_four_inputs() {
        let g = graph(&clip(), "s.png", "1:1 (Square)").unwrap();
        let mut w: serde_json::Value = serde_json::from_str(WORKFLOW).unwrap();
        assert_eq!(g["405:376"]["inputs"]["value"], "A fixed camera holds  a set frame.\n");
        assert_eq!(g["i1"]["inputs"]["image"], "s.png");
        assert_eq!(g["405:339"]["inputs"]["noise_seed"], 42);
        assert_eq!(g["409"]["inputs"]["aspect_ratio"], "1:1 (Square)");
        w["405:376"]["inputs"]["value"] = g["405:376"]["inputs"]["value"].clone();
        w["i1"]["inputs"]["image"] = "s.png".into();
        w["405:339"]["inputs"]["noise_seed"] = 42.into();
        w["409"]["inputs"]["aspect_ratio"] = "1:1 (Square)".into();
        assert_eq!(g, w, "anything else differs from the workflow file");
        let mut item = clip();
        item.payload["seed"] = 7.into();
        assert_eq!(graph(&item, "s.png", "1:1 (Square)").unwrap()["405:339"]["inputs"]["noise_seed"], 7);
    }

    #[test]
    fn a_missing_value_is_refused_by_name() {
        let mut item = clip();
        item.payload.as_object_mut().unwrap().remove("startImage");
        assert_eq!(missing(&item.payload).as_deref(), Some("payload.startImage"));
        assert!(graph(&item, "s.png", "1:1 (Square)").is_err());
        assert_eq!(missing(&clip().payload), None);
    }

    #[test]
    fn the_ratio_is_the_nearest_ltx_one() {
        assert_eq!(nearest(1536, 1536).0, "1:1");
        assert_eq!(nearest(1664, 2048).0, "3:4");
        assert_eq!(nearest(1920, 1080).0, "16:9");
        assert_eq!(nearest(1000, 1500).0, "2:3");
    }

    #[test]
    fn stills_link_by_address() {
        assert_eq!(still_id("abcd1234"), "abcd1234");
        assert_eq!(still_id("<pan/Image/abcd1234>"), "abcd1234");
        assert_eq!(still_id("https://subtexture.org/example-squad/alice/pan/Image/abcd1234"), "abcd1234");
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
