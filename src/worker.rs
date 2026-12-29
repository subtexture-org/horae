//! The image worker: claim at step render, POST Iris /render, keep the PNGs
//! in `.horae/spool/`, move to step deliver. Delivery (stamp the copia block,
//! POST pand /pan/{org}/{store}/media) runs only when `deliver = true` in the config.
//!
//! A refusal that is not the item's fault (Iris or pand down, busy, 5xx)
//! puts it back in line with no attempt used. A 4xx counts an attempt, and
//! the item fails at `max_attempts`.
//!
//! Each picture has its own Moment id and spool file (`{moment}.png`). Before
//! a picture is sent, pand is asked whether it already holds one linked to
//! that Moment: pand gives every upload a fresh id, so a resend after a lost
//! reply would store the picture twice. Found means adopted, nothing sent.

use crate::config::Config;
use crate::copia;
use crate::item::{now, Process, QueueItem, Status, Step};
use crate::service_token::ServiceToken;
use crate::soul::{Lane, Soul, Souls};
use base64::Engine;
use std::sync::Arc;
use std::time::Duration;

const RENDER_TIMEOUT: Duration = Duration::from_secs(300);
pub(crate) const DELIVER_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const IDLE: Duration = Duration::from_secs(2);
pub(crate) const BACKOFF: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub(crate) enum Failure {
    /// Not the item's fault: back in line, no attempt used.
    Bounce(String),
    /// The item's fault: an attempt used.
    Refused(String),
}

pub(crate) fn classify(e: reqwest::Error) -> Failure {
    Failure::Bounce(format!("unreachable: {e}"))
}

pub(crate) fn check(resp: reqwest::blocking::Response, what: &str) -> Result<reqwest::blocking::Response, Failure> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let body: String = resp.text().unwrap_or_default().chars().take(600).collect();
    let msg = format!("{what} {status}: {body}");
    if status.is_server_error() || status.as_u16() == 429 { Err(Failure::Bounce(msg)) } else { Err(Failure::Refused(msg)) }
}

/// The render settings a payload carries, or an empty object.
pub(crate) fn settings(payload: &serde_json::Value) -> serde_json::Value {
    payload.get("settings").cloned().filter(|s| s.is_object()).unwrap_or_else(|| serde_json::json!({}))
}

/// How many pictures one item asks for: `imageCount` (1 to 4), else the
/// settings' batch_size times n_iter (sdapi's two multipliers). Over 4 is
/// refused.
pub(crate) fn image_count(payload: &serde_json::Value, settings: &serde_json::Value) -> Result<usize, Failure> {
    let positive = |k: &str| settings.get(k).and_then(|v| v.as_u64()).filter(|n| *n > 0).unwrap_or(1);
    let count = match payload.get("imageCount").and_then(|n| n.as_u64()) {
        Some(n) => n.clamp(1, 4),
        None => positive("batch_size") * positive("n_iter"),
    } as usize;
    if count > 4 {
        return Err(Failure::Refused(format!("asks for {count} images; at most 4")));
    }
    Ok(count)
}

/// The pictures, and the exact model the render server says it used.
type Rendered = (Vec<Vec<u8>>, Option<String>);

fn render(cfg: &Config, http: &reqwest::blocking::Client, payload: &serde_json::Value, token: Option<&str>, service: &ServiceToken) -> Result<Rendered, Failure> {
    let prompt = payload.get("prompt").and_then(|p| p.as_str()).filter(|p| !p.trim().is_empty())
        .ok_or_else(|| Failure::Refused("payload has no prompt".into()))?;
    let mut body = settings(payload);
    let count = image_count(payload, &body)?;
    body["prompt"] = prompt.into();
    // image-to-image: the start picture comes from Pan; Iris's /render takes it
    // as reference_b64 and sends forge an img2img. Without a sent denoising strength,
    // forge's own default denoising holds.
    if let Some(start) = payload.get("startImage").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
        let png = crate::clip::fetch_still(cfg, http, start, token, service)?;
        body["reference_b64"] = base64::engine::general_purpose::STANDARD.encode(png).into();
        if let Some(s) = payload.get("denoisingStrength").and_then(|v| v.as_f64()) {
            body["denoising_strength"] = s.into();
        }
    }
    // imageCount is the whole count: one pass of that many, whatever the
    // settings said.
    if payload.get("imageCount").is_some() {
        body["batch_size"] = count.into();
        body["n_iter"] = 1.into();
    }
    let url = format!("{}/render", cfg.render_url.trim_end_matches('/'));
    let resp = service.send_blocking(|| http.post(&url).timeout(RENDER_TIMEOUT).json(&body)).map_err(classify)?;
    let json: serde_json::Value = check(resp, "render")?.json().map_err(|e| Failure::Bounce(format!("render reply unreadable: {e}")))?;
    let b64s: Vec<String> = match json.get("images").and_then(|i| i.as_array()) {
        Some(list) => list.iter().filter_map(|v| v.as_str().map(String::from)).collect(),
        None => json.get("png_b64").and_then(|v| v.as_str()).map(|s| vec![s.to_string()]).unwrap_or_default(),
    };
    if b64s.len() != count {
        return Err(Failure::Refused(format!("asked for {count} image(s), render returned {}", b64s.len())));
    }
    // The checkpoint as forge reported it, relayed by Iris unchanged.
    let model = json.pointer("/provenance/genModel").and_then(|v| v.as_str()).filter(|m| !m.is_empty()).map(String::from);
    let pngs = b64s.iter().enumerate().map(|(n, b)| {
        let bytes = base64::engine::general_purpose::STANDARD.decode(b)
            .map_err(|e| Failure::Refused(format!("image {} is not base64: {e}", n + 1)))?;
        if !bytes.starts_with(b"\x89PNG") {
            return Err(Failure::Refused(format!("image {} is not a PNG", n + 1)));
        }
        Ok(bytes)
    }).collect::<Result<Vec<_>, Failure>>()?;
    Ok((pngs, model))
}

/// One spooled picture: where it is, its Moment, when it first hit disk.
struct Spooled { path: String, moment: String, spooled: chrono::DateTime<chrono::FixedOffset> }

fn spooled(item: &QueueItem) -> Vec<Spooled> {
    let list = item.payload.get("spool").and_then(|s| s.as_array()).cloned().unwrap_or_default();
    let base = moment_base(item);
    let ids = copia::moment_ids(&base, list.len());
    list.iter().zip(ids).filter_map(|(v, fallback)| {
        if let Some(path) = v.as_str() {
            // Written before Moments were per picture: a bare path.
            let spooled = std::fs::metadata(path).and_then(|m| m.modified()).ok()
                .map(|t| chrono::DateTime::<chrono::Local>::from(t).fixed_offset()).unwrap_or(item.updated_date);
            return Some(Spooled { path: path.to_string(), moment: fallback, spooled });
        }
        Some(Spooled {
            path: v.get("path")?.as_str()?.to_string(),
            moment: v.get("moment")?.as_str()?.to_string(),
            spooled: chrono::DateTime::parse_from_rfc3339(v.get("spooledDate")?.as_str()?).ok()?,
        })
    }).collect()
}

fn moment_base(item: &QueueItem) -> String {
    item.payload.get("momentId").and_then(|v| v.as_str()).filter(|s| !s.is_empty())
        .map(String::from).unwrap_or_else(|| item.id.clone())
}

/// The address without its platform root. An address under the earlier root,
/// from a job queued before the move, is read the same way.
fn bracket(iri: &str) -> String {
    match iri.strip_prefix("https://subtexture.org/").or_else(|| iri.strip_prefix("https://repolex.ai/")) {
        Some(rest) => rest.to_string(),
        None => iri.to_string(),
    }
}

/// The pand id of a picture already stored for this Moment, if any. A lookup
/// that fails is a bounce: not knowing is a reason to wait, never to send.
///
/// The Moment is asked for under both addresses pand may hold it at: the
/// global one (`https://subtexture.org/copia/Moment/{id}`) and the store-scoped
/// one (`{base}copia/Moment/{id}`). Asking for only one could miss a picture
/// already stored, and it would be sent twice.
fn find_in_pan(cfg: &Config, http: &reqwest::blocking::Client, soul: &Soul, moment: &str, token: Option<&str>, service: &ServiceToken) -> Result<Option<String>, Failure> {
    find_linked(cfg, http, soul, &[copia::moment_iri(moment), format!("{}copia/Moment/{moment}", soul.base)], token, service)
}

/// Send one request to pand: first with the caller's token when one is held,
/// then (when none is held, or pand refuses an expired caller token with 401)
/// with horaed's own service token, refreshing once on 401 before falling back
/// to no token. When an explicit caller token was refused, the refusal reason
/// is returned beside the answer so the item can record it.
/// Whether a token's `exp` claim has passed. Read without verifying: it only
/// decides whether the token is worth sending; pand still checks it.
fn token_expired(token: &str) -> bool {
    let Some(claims) = token.split('.').nth(1) else { return false };
    let Ok(raw) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(claims) else { return false };
    let Some(exp) = serde_json::from_slice::<serde_json::Value>(&raw).ok().and_then(|c| c.get("exp").and_then(|v| v.as_u64())) else { return false };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    exp <= now
}

pub(crate) fn send_to_pan(
    token: Option<&str>,
    service: &ServiceToken,
    what: &str,
    build: impl Fn() -> reqwest::blocking::RequestBuilder,
) -> Result<(reqwest::blocking::Response, Option<String>), Failure> {
    let send = |t: Option<&str>| {
        let req = build();
        match t { Some(t) => req.bearer_auth(t), None => req }.send().map_err(classify)
    };
    let mut refused = None;
    // A caller token that has already run out (it was saved when the item was
    // queued) is not sent: pand would only refuse it.
    let token = match token {
        Some(ct) if token_expired(ct) => {
            refused = Some("the caller's token had expired before delivery".to_string());
            None
        }
        t => t,
    };
    if let Some(ct) = token {
        let resp = send(Some(ct))?;
        if resp.status().as_u16() != 401 {
            return Ok((resp, None));
        }
        let why: String = resp.text().unwrap_or_default().chars().take(300).collect();
        eprintln!("horaed: pand refused the caller's token for {what} ({why}); falling back to service token");
        refused = Some(why);
    }
    match service.get() {
        Some(st) => {
            let resp = send(Some(st.as_str()))?;
            if resp.status().as_u16() != 401 {
                return Ok((resp, refused));
            }
            if let Some(fresh) = service.refresh_on_401(Some(st.as_str())) {
                let resp = send(Some(fresh.as_str()))?;
                if resp.status().as_u16() != 401 {
                    return Ok((resp, refused));
                }
            }
            Ok((send(None)?, refused))
        }
        None => {
            let resp = send(None)?;
            if resp.status().as_u16() == 401 {
                if let Some(fresh) = service.refresh_on_401(None) {
                    return Ok((send(Some(fresh.as_str()))?, refused));
                }
            }
            Ok((resp, refused))
        }
    }
}

/// One request to pand as the caller, falling back to horaed's service token
/// (and then to no token) when no caller token is held or it has expired.
pub(crate) fn as_caller(token: Option<&str>, service: &ServiceToken, what: &str, build: impl Fn() -> reqwest::blocking::RequestBuilder) -> Result<reqwest::blocking::Response, Failure> {
    send_to_pan(token, service, what, build).map(|(resp, _)| resp)
}

/// The pand id of media already linked (by any spelling of relatedToId) to
/// one of `targets`, if any. A lookup pand could not answer is a bounce.
pub(crate) fn find_linked(cfg: &Config, http: &reqwest::blocking::Client, soul: &Soul, targets: &[String], token: Option<&str>, service: &ServiceToken) -> Result<Option<String>, Failure> {
    let values: Vec<String> = targets.iter().map(|t| format!("<{t}>")).collect();
    let query = format!(
        "SELECT DISTINCT ?media WHERE {{ VALUES ?link {{ <{p}relatedToId> <https://subtexture.org/ontology/git-lex/relatedToId> \
         <https://subtexture.org/ontology/subtexture/relatedToId> }} VALUES ?target {{ {v} }} \
         GRAPH ?g {{ ?media ?link ?target }} }} LIMIT 2",
        p = copia::PAN_NS, v = values.join(" "));
    let url = format!("{}/pan/{}/sparql", cfg.pan_url.trim_end_matches('/'), soul.pan_store());
    let resp = as_caller(token, service, "lookup", || http.get(&url)
        .query(&[("query", &query)]).header("Accept", "application/sparql-results+json").timeout(DELIVER_TIMEOUT))?;
    // pand busy or down is a bounce; pand refusing the question (4xx) is the
    // item's fault and uses an attempt, so it cannot be asked for ever.
    let json: serde_json::Value = check(resp, "pand lookup")?.json().map_err(|e| Failure::Bounce(format!("pand lookup unreadable: {e}")))?;
    let rows = json.pointer("/results/bindings").and_then(|b| b.as_array())
        .ok_or_else(|| Failure::Bounce(format!("pand lookup had no results: {json}")))?;
    let found: Vec<String> = rows.iter().filter_map(|r| r.pointer("/media/value")?.as_str().map(bracket)).collect();
    if found.len() > 1 {
        eprintln!("horaed: pand already holds {} items linked to {}; adopting {}", found.len(), targets[0], found[0]);
    }
    Ok(found.into_iter().next())
}

fn deliver(cfg: &Config, http: &reqwest::blocking::Client, soul: &Soul, png: Vec<u8>, token: Option<&str>, service: &ServiceToken) -> Result<(String, Option<String>), Failure> {
    deliver_bytes(cfg, http, soul, png, "image/png", true, token, service)
}

/// Hand pand one finished file; its receipt id, in short form, and whether
/// the caller's token was refused (expired).
/// With the caller's token, pand records the caller as the writer; a caller
/// token that has expired or is refused (401) is recorded, and the file goes
/// with horaed's service token, then with no token. `stamped`: the file
/// carries its own copia block, so pand should read statements from it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn deliver_bytes(cfg: &Config, http: &reqwest::blocking::Client, soul: &Soul, bytes: Vec<u8>, kind: &str, stamped: bool, token: Option<&str>, service: &ServiceToken) -> Result<(String, Option<String>), Failure> {
    let url = format!("{}/pan/{}/media", cfg.pan_url.trim_end_matches('/'), soul.pan_store());
    let (resp, refused) = send_to_pan(token, service, "deliver", || {
        http.post(&url).timeout(DELIVER_TIMEOUT).header("Content-Type", kind).body(bytes.clone())
    })?;
    let json: serde_json::Value = check(resp, "deliver")?.json().map_err(|e| Failure::Bounce(format!("pand reply unreadable: {e}")))?;
    // Only a stamped render carries a copia block inside the file; anything
    // else (a clip, an import) gets its block afterwards or not at all.
    if stamped && json.get("statements").and_then(|v| v.as_u64()) == Some(0) {
        eprintln!("horaed: pand stored {} but read nothing from its XMP: the copia block did not land", json["id"]);
    }
    let id = json.get("id").and_then(|v| v.as_str()).ok_or_else(|| Failure::Bounce(format!("pand receipt has no id: {json}")))?;
    let short = id.trim_start_matches('<').trim_end_matches('>');
    let class = if kind.starts_with("video/") { "Video" } else { "Image" };
    Ok((if short.contains('/') { short.to_string() } else { format!("pan/{class}/{short}") }, refused))
}

/// Deliver one picture: adopt what pand already holds, else stamp and send.
fn deliver_one(cfg: &Config, http: &reqwest::blocking::Client, soul: &Soul, item: &QueueItem, s: &Spooled, token: Option<&str>, service: &ServiceToken) -> Result<(String, Option<String>), Failure> {
    if let Some(found) = find_in_pan(cfg, http, soul, &s.moment, token, service)? {
        eprintln!("horaed: {} Moment {} already in pand as {found}, sending nothing", item.id, s.moment);
        return Ok((found, None));
    }
    let bytes = std::fs::read(&s.path).map_err(|e| Failure::Refused(format!("spool file {}: {e}", s.path)))?;
    let block = copia::build(item, &s.moment, &s.spooled);
    let kind = match picture_kind(&bytes) {
        Some("image/png") => {
            let stamped = copia::stamp(&bytes, &block).map_err(Failure::Refused)?;
            return deliver(cfg, http, soul, stamped, token, service);
        }
        Some(kind) => kind,
        None => return Err(Failure::Refused(format!("{} is not a PNG, JPEG or WebP picture", s.path))),
    };
    // A JPEG or WebP (an import) goes as it is, and its copia block follows
    // through pand's /media/{id}/xmp, which reads it with an arriving file's
    // rules. The id is kept first, so a failed block is resent without
    // sending the picture twice.
    let key = format!("/delivered/{}", s.moment);
    let (id, refused) = match item.payload.pointer(&key).and_then(|v| v.as_str()) {
        Some(id) => (id.to_string(), None),
        None => {
            let got = deliver_bytes(cfg, http, soul, bytes, kind, false, token, service)?;
            let (m, id) = (s.moment.clone(), got.0.clone());
            soul.update(&item.id, |i| { i.payload["delivered"][m] = id.into(); Ok(()) })
                .map_err(|e| Failure::Bounce(format!("delivered as {} but not recorded: {e}", got.0)))?;
            got
        }
    };
    let url = format!("{}/pan/media/{}/xmp", cfg.pan_url.trim_end_matches('/'), id.rsplit('/').next().unwrap_or(&id));
    let (resp, xmp_refused) = send_to_pan(token, service, "copia block", || http.post(&url).timeout(DELIVER_TIMEOUT)
        .header("Content-Type", "application/rdf+xml").body(block.clone()))?;
    check(resp, "copia block")?;
    Ok((id, refused.or(xmp_refused)))
}

/// What kind of picture these bytes are, by their first bytes.
pub(crate) fn picture_kind(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(b"\x89PNG\r\n\x1a\n") { Some("image/png") }
    else if b.starts_with(&[0xFF, 0xD8, 0xFF]) { Some("image/jpeg") }
    else if b.len() > 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" { Some("image/webp") }
    else { None }
}

/// What happens to an item after a failure at `step`.
pub(crate) fn fail(cfg: &Config, soul: &Soul, id: &str, step: Step, failure: Failure) -> bool {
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
        Ok(item) => {
            if item.status == Status::Failed { crate::status::failed(item.process); }
            eprintln!("horaed: {id} {} at {}: {msg}", if bounce { "bounced" } else { item.status.as_str() }, step.as_str());
        }
        Err(e) => eprintln!("horaed: {id}: could not record failure: {e}"),
    }
    bounce
}

/// One pass over every soul: at most one render, or (`delivering`) at most
/// one delivery. Rendering and delivering run on separate threads, so a slow
/// or stuck pand never stops the renders.
/// `cloud`: this render worker takes only cloud-model items; otherwise only
/// the rest (krea2). The deliverer takes every item.
pub fn pass(cfg: &Config, http: &reqwest::blocking::Client, souls: &[Arc<Soul>], name: &str, delivering: bool, cloud: bool, service: &ServiceToken) -> (bool, bool) {
    let step = if delivering { Step::Deliver } else { Step::Render };
    let resting = if cloud && !delivering { crate::cloud::resting_models(&cfg.cloud_models) } else { Default::default() };
    let lane = match (delivering, cloud) {
        (true, _) => Lane::Any,
        (false, true) if resting.is_empty() => Lane::Cloud(&cfg.cloud_models),
        (false, true) => Lane::CloudExcept(&cfg.cloud_models, &resting),
        (false, false) => Lane::Gpu(&cfg.cloud_models),
    };
    for soul in &crate::soul::by_next(souls, Process::Image, step, lane) {
        if !delivering {
        // Render.
        match soul.claim(Process::Image, Step::Render, lane, name) {
            Ok(Some(item)) => {
                let began = std::time::Instant::now();
                let token = soul.token(&item.id);
                // The aspect becomes this model's size now, so a size changed
                // in the config applies to work already waiting.
                let mut payload = item.payload.clone();
                let rendered = match crate::sizes::apply(&cfg.sizes, item.model(), &mut payload) {
                    Err(why) => Err(Failure::Refused(why)),
                    Ok(()) => match (item.model(), cfg.cloud_models.get(item.model())) {
                        (_, Some(kind)) => crate::cloud::render(cfg, http, &payload, item.model(), kind, service)
                            .map(|r| (r.pictures, Some(item.model().to_string()), r.drawn_from)),
                        (crate::item::DEFAULT_MODEL, None) => render(cfg, http, &payload, token.as_deref(), service).map(|(p, m)| (p, m, None)),
                        (other, None) => Err(Failure::Refused(format!("model {other:?} is not configured on this horaed"))),
                    },
                };
                if rendered.is_ok() { crate::status::rendered(Process::Image, began.elapsed().as_millis() as u64); }
                // A cloud service that bounces rests, so its waiting items
                // do not hold the cloud workers while other services answer.
                if let (Err(Failure::Bounce(_)), Some(kind)) = (&rendered, cfg.cloud_models.get(item.model())) {
                    crate::cloud::rest(kind);
                }
                match &rendered {
                    Ok(_) => crate::status::image_answer(true, None),
                    Err(Failure::Bounce(m)) | Err(Failure::Refused(m)) => crate::status::image_answer(false, Some(m.chars().take(400).collect())),
                }
                let bounced = match rendered {
                    Ok((pngs, model, drawn_from)) => {
                        let mut paths = Vec::new();
                        let moments = copia::moment_ids(&moment_base(&item), pngs.len());
                        for (moment, png) in moments.iter().zip(&pngs) {
                            let ext = match picture_kind(png) { Some("image/jpeg") => "jpg", Some("image/webp") => "webp", _ => "png" };
                            let path = soul.spool.join(format!("{moment}.{ext}"));
                            if let Err(e) = std::fs::write(&path, png) {
                                return (true, fail(cfg, soul, &item.id, Step::Render, Failure::Bounce(format!("spool write: {e}"))));
                            }
                            paths.push(serde_json::json!({
                                "path": path.display().to_string(), "moment": moment,
                                "spooledDate": copia::pan_date(&now()),
                            }));
                        }
                        let r = soul.update(&item.id, |i| {
                            i.payload["spool"] = serde_json::json!(paths);
                            if let Some(m) = &model { i.payload["renderModel"] = m.clone().into(); }
                            if let Some(p) = &drawn_from { i.payload["drawnFromPrompt"] = p.clone().into(); }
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
        }
        // Deliver, only when switched on.
        if !delivering || !cfg.deliver {
            continue;
        }
        match soul.claim(Process::Image, Step::Deliver, lane, name) {
            Ok(Some(item)) => {
                let spool = spooled(&item);
                if spool.is_empty() {
                    return (true, fail(cfg, soul, &item.id, Step::Deliver, Failure::Refused("nothing in payload.spool to deliver".into())));
                }
                let token = soul.token(&item.id);
                let mut delivered = Vec::new();
                let mut refused = None;
                for s in &spool {
                    match deliver_one(cfg, http, soul, &item, s, token.as_deref(), service) {
                        Ok((id, why)) => { delivered.push(id); refused = refused.or(why); }
                        Err(f) => return (true, fail(cfg, soul, &item.id, Step::Deliver, f)),
                    }
                }
                let r = soul.update(&item.id, |i| {
                    for d in &delivered {
                        if !i.related_to_id.contains(d) { i.related_to_id.push(d.clone()); }
                    }
                    if let Some(why) = &refused { i.payload["tokenRefused"] = why.clone().into(); }
                    i.last_error = None;
                    i.moved(Status::Completed, None);
                    Ok(())
                });
                if r.is_ok() {
                    crate::status::completed(Process::Image);
                    for s in &spool { let _ = std::fs::remove_file(&s.path); }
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

pub fn spawn(cfg: Config, souls: Souls) {
    spawn_with_token(cfg, souls, ServiceToken::horaed());
}

pub fn spawn_with_token(cfg: Config, souls: Souls, service: ServiceToken) {
    crate::clip::spawn_with_token(cfg.clone(), souls.clone(), service.clone());
    // The file drop: requests written straight into a soul's files/.
    let watched = souls.clone();
    std::thread::spawn(move || loop {
        for soul in &watched.list() {
            if let Err(e) = soul.pickup() {
                eprintln!("horaed: file drop scan failed in {}: {e}", soul.root.display());
            }
        }
        std::thread::sleep(IDLE);
    });
    // One thread delivers; image_workers threads render krea2, and
    // cloud_image_workers threads render cloud models when any are set.
    let workers = (0..cfg.image_workers.max(1)).map(|n| (format!("image/{}", n + 1), false, false));
    let cloud_count = if cfg.cloud_models.is_empty() { 0 } else { cfg.cloud_image_workers };
    let cloud = (0..cloud_count).map(|n| (format!("cloud/{}", n + 1), false, true));
    let deliverer = cfg.deliver.then(|| ("image/deliver".to_string(), true, false));
    for (name, delivering, cloud) in workers.chain(cloud).chain(deliverer) {
        let cfg = cfg.clone();
        let souls = souls.clone();
        let service = service.clone();
        std::thread::spawn(move || {
            let http = reqwest::blocking::Client::new();
            loop {
                let (worked, bounced) = pass(&cfg, &http, &souls.list(), &name, delivering, cloud, &service);
                if bounced {
                    std::thread::sleep(BACKOFF);
                } else if !worked {
                    std::thread::sleep(IDLE);
                }
            }
        });
    }
}

#[cfg(test)]
mod token_tests {
    use super::token_expired;
    use base64::Engine;

    fn token(claims: &str) -> String {
        let e = |s: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(s);
        format!("{}.{}.sig", e(r#"{"alg":"EdDSA"}"#), e(claims))
    }

    #[test]
    fn past_exp_is_expired() {
        assert!(token_expired(&token(r#"{"exp":1}"#)));
    }

    #[test]
    fn future_exp_is_not_expired() {
        assert!(!token_expired(&token(r#"{"exp":99999999999}"#)));
    }

    #[test]
    fn unreadable_token_is_sent_anyway() {
        assert!(!token_expired("not-a-token"));
        assert!(!token_expired(&token(r#"{"sub":"alice"}"#)));
    }
}
