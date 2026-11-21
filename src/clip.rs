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
//! selkie's image-to-video wiring (one still) or first-and-last-frame wiring
//! (a start and an end still), ported from her Sketchbook scripts. The
//! sentence goes to the renderer exactly as written.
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
const STRENGTH_WITH_END: f64 = 0.75;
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

/// ResolutionSelector's word for the clip's shape. `aspect` when given,
/// otherwise the nearest to the start still's own shape.
fn aspect(payload: &serde_json::Value, still: &[u8]) -> &'static str {
    let word = text(payload, "aspect").map(str::to_string).unwrap_or_else(|| match png_size(still) {
        Some((w, h)) if w > h => "landscape".into(),
        Some((w, h)) if w == h => "square".into(),
        _ => "portrait".into(),
    });
    match word.as_str() {
        "square" => "1:1 (Square)",
        "landscape" => "16:9 (Widescreen)",
        _ => "3:4 (Portrait Standard)",
    }
}

/// The clip's own size when no `aspect` is asked for: the start still's
/// shape at about MEGAPIXELS, each side a multiple of 64 (so the half-size
/// first stage stays a multiple of 32). The still is then barely cropped,
/// where a preset shape (3:4 for a 13:16 still) trims its top and bottom.
fn size(payload: &serde_json::Value, still: &[u8]) -> Option<(i64, i64)> {
    if text(payload, "aspect").is_some() { return None; }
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
fn graph(item: &QueueItem, start: &str, end: Option<&str>, shape: &str, size: Option<(i64, i64)>) -> Result<serde_json::Value, Failure> {
    let p = &item.payload;
    let mut g: serde_json::Value = serde_json::from_str(TEMPLATE).map_err(|e| Failure::Refused(format!("template: {e}")))?;
    let num = |k: &str| p.get(k).and_then(|v| v.as_f64());
    let strength = num("strength").unwrap_or(if end.is_some() { STRENGTH_WITH_END } else { STRENGTH });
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
    match end {
        // One still: image-to-video in place, at each of the two stages (i2v.py).
        None => {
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
        }
        // A first and a last still: one guide per keyframe per stage, the
        // guides cropped before the next stage and before decoding (flf.py).
        Some(end) => {
            let keys = [(start, 0i64), (end, -1i64)];
            let chain = |g: &mut serde_json::Value, prefix: &str, latent: serde_json::Value, w: &serde_json::Value, h: &serde_json::Value| {
                let (mut pos, mut neg, mut lat) = (serde_json::json!(["405:365", 0]), serde_json::json!(["405:365", 1]), latent);
                for (n, (img, idx)) in keys.iter().enumerate() {
                    let (l, s, pp, ag) = (format!("{prefix}L{n}"), format!("{prefix}S{n}"), format!("{prefix}P{n}"), format!("{prefix}G{n}"));
                    g[&l] = serde_json::json!({"class_type": "LoadImage", "inputs": {"image": img}});
                    g[&s] = scale(&l, w.clone(), h.clone());
                    g[&pp] = prep(&s);
                    g[&ag] = serde_json::json!({"class_type": "LTXVAddGuide", "inputs": {"positive": pos, "negative": neg,
                        "vae": ["405:385", 0], "latent": lat, "image": [pp, 0], "frame_idx": idx, "strength": strength}});
                    pos = serde_json::json!([ag, 0]); neg = serde_json::json!([ag, 1]); lat = serde_json::json!([ag, 2]);
                }
                (pos, neg, lat)
            };
            let (p1, n1, l1) = chain(&mut g, "a", serde_json::json!(["405:356", 0]), &half.0, &half.1);
            g["405:388"]["inputs"]["positive"] = p1.clone(); g["405:388"]["inputs"]["negative"] = n1.clone();
            g["405:377"]["inputs"]["video_latent"] = l1;
            g["c1"] = serde_json::json!({"class_type": "LTXVCropGuides", "inputs": {"positive": p1, "negative": n1, "latent": ["405:367", 0]}});
            g["405:348"]["inputs"]["samples"] = serde_json::json!(["c1", 2]);
            let (p2, n2, l2) = chain(&mut g, "b", serde_json::json!(["405:348", 0]), &full.0, &full.1);
            g["405:391"]["inputs"]["positive"] = p2.clone(); g["405:391"]["inputs"]["negative"] = n2.clone();
            g["405:340"]["inputs"]["video_latent"] = l2;
            g["c2"] = serde_json::json!({"class_type": "LTXVCropGuides", "inputs": {"positive": p2, "negative": n2, "latent": ["405:369", 0]}});
            g["405:374"]["inputs"]["samples"] = serde_json::json!(["c2", 2]);
        }
    }
    Ok(g)
}

/// Render one clip; the MP4 bytes and the server that made it.
fn render(cfg: &Config, http: &reqwest::blocking::Client, item: &QueueItem) -> Result<(Vec<u8>, String), Failure> {
    let p = &item.payload;
    let start_png = fetch_still(cfg, http, text(p, "startImage").unwrap_or_default())?;
    let shape = aspect(p, &start_png);
    let size = size(p, &start_png);
    let (start, server) = upload(cfg, http, None, &format!("horae_{}_start.png", item.id), start_png)?;
    let end = match text(p, "endImage") {
        None => None,
        Some(addr) => {
            let png = fetch_still(cfg, http, addr)?;
            Some(upload(cfg, http, Some(&server), &format!("horae_{}_end.png", item.id), png)?.0)
        }
    };
    let g = graph(item, &start, end.as_deref(), shape, size)?;
    let resp = http.post(gen(cfg, &format!("on/{server}/prompt"))).json(&serde_json::json!({"prompt": g}))
        .timeout(FETCH_TIMEOUT).send().map_err(classify)?;
    let queued: serde_json::Value = check(resp, "clip queue")?.json().map_err(|e| Failure::Bounce(format!("queue reply unreadable: {e}")))?;
    let pid = queued.get("prompt_id").and_then(|v| v.as_str())
        .ok_or_else(|| Failure::Refused(format!("ComfyUI did not queue the clip: {}", queued.to_string().chars().take(600).collect::<String>())))?
        .to_string();
    eprintln!("horaed: {} clip queued on {server} as {pid}", item.id);
    let limit = Duration::from_secs(cfg.clip_timeout_secs);
    let began = Instant::now();
    loop {
        std::thread::sleep(POLL);
        if began.elapsed() > limit {
            let _ = http.post(gen(cfg, &format!("on/{server}/interrupt"))).timeout(FETCH_TIMEOUT).send();
            return Err(Failure::Refused(format!("timed out after {} seconds on {server}", limit.as_secs())));
        }
        let resp = match http.get(gen(cfg, &format!("on/{server}/history/{pid}"))).timeout(FETCH_TIMEOUT).send() {
            Ok(r) => r,
            Err(_) => continue, // a missed poll is not a failure; the time limit still holds
        };
        if resp.status().as_u16() == 503 {
            // The server went away with the clip on it. Nothing to fetch.
            return Err(Failure::Bounce(format!("{server} stopped answering while rendering")));
        }
        let Ok(h) = resp.json::<serde_json::Value>() else { continue };
        let Some(job) = h.get(&pid) else { continue }; // {} until it finishes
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
        return Ok((bytes.to_vec(), server));
    }
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The links a clip carries into pand, in an XMP `uuid` box at the end of
/// the MP4 (where pand reads it): the queue item, the start and end stills,
/// the film's VideoSet, every other link the item carries, and the dates.
fn stamp(item: &QueueItem, mp4: &[u8], finished: &chrono::DateTime<chrono::FixedOffset>) -> Vec<u8> {
    let p = &item.payload;
    let mut joins = vec![format!("<horae/QueueItem/{}>", item.id)];
    let mut add = |v: String| if !joins.contains(&v) { joins.push(v) };
    for k in ["startImage", "endImage"] {
        // A still is always a Pan Image; link it by its address, never a bare id.
        if let Some(a) = text(p, k) { add(format!("<pan/Image/{}>", still_id(a))); }
    }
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

fn pass(cfg: &Config, http: &reqwest::blocking::Client, souls: &[Arc<Soul>], name: &str) -> (bool, bool) {
    // Deliver first, as in the image worker.
    for delivering in [true, false] {
    for soul in souls {
        if !delivering {
        match soul.claim(Process::Clip, Step::Render, name) {
            Ok(Some(item)) => {
                let bounced = match render(cfg, http, &item) {
                    Ok((mp4, server)) => {
                        let path = soul.spool.join(format!("{}.mp4", item.id));
                        if let Err(e) = std::fs::write(&path, &mp4) {
                            return (true, fail(cfg, soul, &item.id, Step::Render, Failure::Bounce(format!("spool write: {e}"))));
                        }
                        let r = soul.update(&item.id, |i| {
                            i.payload["spool"] = serde_json::json!([{ "path": path.display().to_string(), "spooledDate": crate::copia::pan_date(&now()) }]);
                            i.payload["renderedOn"] = server.clone().into();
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
        if !delivering || !cfg.deliver { continue; }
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
    }
    (false, false)
}

pub fn spawn(cfg: Config, souls: Vec<Arc<Soul>>) {
    for n in 0..cfg.clip_workers.max(1) {
        let (cfg, souls) = (cfg.clone(), souls.clone());
        std::thread::spawn(move || {
            let http = reqwest::blocking::Client::new();
            let name = format!("clip/{}", n + 1);
            loop {
                let (worked, bounced) = pass(&cfg, &http, &souls, &name);
                if bounced { std::thread::sleep(BACKOFF.max(Duration::from_secs(15))); } else if !worked { std::thread::sleep(IDLE); }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(end: bool) -> QueueItem {
        let at = now();
        QueueItem {
            id: "abc123".into(), title: None, description: None, created_date: at, updated_date: at,
            related_to_id: vec![], process: Process::Clip, origin: crate::item::Origin::Direct,
            status: Status::Queued, step: Some(Step::Render), priority: 1, claimed_date: None, claimed_by: None,
            attempts: 0, last_error: None,
            payload: serde_json::json!({"prompt": "A fixed camera holds  a set frame.\n", "startImage": "<pan/Image/aaaa1111>",
                "endImage": if end { serde_json::json!("<pan/Image/bbbb2222>") } else { serde_json::Value::Null }, "setId": "my-film"}),
        }
    }

    #[test]
    fn the_sentence_reaches_the_graph_byte_for_byte() {
        let g = graph(&clip(false), "s.png", None, "3:4 (Portrait Standard)", None).unwrap();
        assert_eq!(g["405:376"]["inputs"]["value"], "A fixed camera holds  a set frame.\n");
        assert_eq!(g["405:362"]["inputs"]["value"], 12);
        assert_eq!(g["405:339"]["inputs"]["noise_seed"], 216);
        assert_eq!(g["i4"]["inputs"]["strength"], 0.8);
        assert!(g.get("405:382").is_none());
    }

    #[test]
    fn an_end_still_wires_two_guides_per_stage() {
        let g = graph(&clip(true), "s.png", Some("e.png"), "1:1 (Square)", Some((1280, 1600))).unwrap();
        assert_eq!(g["405:372"]["inputs"]["value"], 1280);
        assert_eq!(g["405:360"]["inputs"]["value"], 1600);
        let g = graph(&clip(true), "s.png", Some("e.png"), "1:1 (Square)", None).unwrap();
        assert_eq!(g["aG1"]["inputs"]["frame_idx"], -1);
        assert_eq!(g["bG0"]["inputs"]["strength"], 0.75);
        assert_eq!(g["405:374"]["inputs"]["samples"], serde_json::json!(["c2", 2]));
        assert!(g.get("i4").is_none());
    }

    #[test]
    fn the_clip_keeps_the_still_shape() {
        let png = |w: u32, h: u32| { let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec(); b.extend_from_slice(&w.to_be_bytes()); b.extend_from_slice(&h.to_be_bytes()); b.push(8); b };
        assert_eq!(size(&serde_json::json!({}), &png(1664, 2048)), Some((1280, 1600)));
        assert_eq!(size(&serde_json::json!({}), &png(1536, 1536)), Some((1472, 1472)));
        assert_eq!(size(&serde_json::json!({"aspect": "landscape"}), &png(1664, 2048)), None);
    }

    #[test]
    fn stills_link_by_address() {
        assert_eq!(still_id("ayljxh5u"), "ayljxh5u");
        assert_eq!(still_id("<pan/Image/ayljxh5u>"), "ayljxh5u");
        assert_eq!(still_id("https://repolex.ai/7r1pl3f0rc3/3un0m14/pan/Image/ayljxh5u"), "ayljxh5u");
    }

    #[test]
    fn the_clip_carries_its_links_in_a_trailing_xmp_box() {
        let item = clip(true);
        let out = stamp(&item, b"\x00\x00\x00\x10ftypisom\x00\x00\x00\x00", &item.created_date);
        let text = String::from_utf8_lossy(&out);
        for link in ["&lt;horae/QueueItem/abc123&gt;", "&lt;pan/Image/aaaa1111&gt;", "&lt;pan/Image/bbbb2222&gt;", "&lt;pan/VideoSet/my-film&gt;"] {
            assert!(text.contains(link), "{link}");
        }
        assert_eq!(&out[16 + 4..16 + 8], b"uuid");
    }
}
