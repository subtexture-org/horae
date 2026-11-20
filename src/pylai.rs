//! The Python Horae's door, kept so its callers move by a port and nothing
//! else: `POST /pylai/enqueue?soul=<genesis sha>` and `GET /pylai/health`.
//! Same body (kebab-case keys), same refusals, same answer `{"id": ...}`.
//! The id is now the queue item's id (a string) where it was a row number.
//!
//! Taken: the three request kinds callers actually sent in the month before
//! the port (counted across all five souls' queues on 2026-11-19):
//!   render_see          prompt (or chevron) -> image at step render
//!   compose_render_see  conversation / chevron / compose text -> image at step compose
//!   see_only            image-b64 (a shared picture) -> image at step deliver
//! Refused with the reason named: img2img, raw, recaption_embed, update_meta.
//! None was sent in that month and nothing here would do them.
//!
//! Priority is the door's, derived from (origin, mode, shotlist-id); one a
//! caller sends is ignored and logged. The caller's copia origin is kept in
//! `payload.copiaOrigin`, because that word is what the picture carries;
//! horae:origin gets its nearest of the four ruled words.

use crate::copia;
use crate::http::{find_soul, App, Seen};
use crate::item::{new_id, now, Origin, Process, QueueItem, Status, Step};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine;
use serde::Deserialize;
use std::sync::Arc;

fn refuse(code: StatusCode, error: &str, detail: impl ToString) -> Response {
    let detail = detail.to_string();
    eprintln!("horaed: pylai REJECTED ({error}): {detail}");
    (code, Json(serde_json::json!({ "error": error, "detail": detail }))).into_response()
}

/// Fields a caller may send. Some are accepted only so an old caller is not
/// refused, and are not read (image-path, raw-request, fields). Like the
/// Python door, each name is taken with dashes or underscores; the render
/// settings are `render_payload` on the wire.
#[derive(Deserialize, Default)]
#[allow(dead_code)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Body {
    #[serde(default)] origin: String,
    #[serde(default)] mode: String,
    #[serde(default)] payload: Option<String>,
    #[serde(default, alias = "image_path")] image_path: Option<String>,
    #[serde(default)] priority: Option<i64>,
    #[serde(default, alias = "render_server")] render_server: Option<String>,
    #[serde(default)] dims: Option<String>,
    #[serde(default, alias = "conversation_chunk")] conversation_chunk: Option<String>,
    #[serde(default)] chevron: Option<String>,
    #[serde(default, alias = "compose_text")] compose_text: Option<String>,
    #[serde(default)] prompt: Option<String>,
    #[serde(default, alias = "i2i_source_img")] i2i_source_img: Option<String>,
    #[serde(default)] strength: Option<f64>,
    #[serde(default, alias = "raw_request")] raw_request: Option<serde_json::Value>,
    #[serde(default, alias = "image_b64")] image_b64: Option<String>,
    #[serde(default, alias = "moment_id")] moment_id: Option<String>,
    #[serde(default, alias = "set_id")] set_id: Option<String>,
    #[serde(default, alias = "shotlist_id")] shotlist_id: Option<String>,
    #[serde(default)] fields: Option<serde_json::Value>,
    #[serde(default, alias = "session_id")] session_id: Option<String>,
    #[serde(default, alias = "transcript_line")] transcript_line: Option<String>,
    #[serde(default, alias = "shared_by")] shared_by: Option<String>,
    #[serde(default, alias = "shared_at")] shared_at: Option<String>,
    #[serde(default, alias = "caption_model")] caption_model: Option<String>,
    #[serde(default, rename = "render_payload", alias = "render-payload")] render_payload: Option<serde_json::Value>,
}

fn filled(v: &Option<String>) -> Option<&str> {
    v.as_deref().filter(|s| !s.trim().is_empty())
}

/// The lane policy, the Python door's derive_priority: 0 someone is
/// mid-sentence, 1 someone asked for this picture now, 2 bulk, 3 sweep.
pub fn derive_priority(origin: &str, mode: &str, shotlist: Option<&str>) -> i64 {
    match mode {
        "update_meta" => return 1,
        "recaption_embed" => return 3,
        _ => {}
    }
    match origin {
        "conversational" | "conversational-private" | "claude-code-share" => 0,
        _ if shotlist.is_some() => 2,
        "ui-request" | "direct-prompt" | "direct-chevron" | "direct-raw" | "composed-chevron" | "composed-prompt" | "dream" => 1,
        "import" | "nocturne" => 2,
        other => {
            eprintln!("horaed: pylai UNKNOWN origin {other:?} (mode {mode:?}), lane 1");
            1
        }
    }
}

fn horae_origin(copia: &str) -> Origin {
    match copia {
        "conversational" | "conversational-private" => Origin::Conversational,
        "direct-chevron" | "composed-chevron" => Origin::Chevron,
        "import" | "nocturne" => Origin::Import,
        _ => Origin::Direct,
    }
}

/// Which step the request starts at, or why it is refused.
fn validate(b: &Body) -> Result<Step, String> {
    if b.strength.is_some() && filled(&b.i2i_source_img).is_none() {
        return Err("strength is only valid with i2i-source-img (a pixel-seed source)".into());
    }
    match b.mode.as_str() {
        "compose_render_see" if filled(&b.conversation_chunk).or(filled(&b.chevron)).or(filled(&b.compose_text)).is_some() => Ok(Step::Compose),
        "compose_render_see" => Err("compose_render_see requires one of: conversation-chunk, chevron, compose-text".into()),
        "render_see" if filled(&b.prompt).is_some() => Ok(Step::Render),
        // A chevron alone has to be turned into a prompt first.
        "render_see" if filled(&b.chevron).is_some() => Ok(Step::Compose),
        "render_see" => Err("render_see requires: prompt or chevron".into()),
        "see_only" if filled(&b.image_b64).is_some() => Ok(Step::Deliver),
        "see_only" => Err("see_only requires staged image bytes (image-b64)".into()),
        m @ ("img2img" | "raw" | "recaption_embed" | "update_meta") =>
            Err(format!("mode {m:?} is not taken by horaed (none was sent in the month before the port)")),
        other => Err(format!("unknown mode (kind) {other:?}; expected one of: compose_render_see, render_see, see_only")),
    }
}

/// Every field the door validated, carried into the item's payload.
fn fold(b: &Body) -> serde_json::Map<String, serde_json::Value> {
    let mut obj = serde_json::Map::new();
    if let Some(p) = filled(&b.payload) {
        match serde_json::from_str::<serde_json::Value>(p) {
            Ok(serde_json::Value::Object(m)) => obj = m,
            _ => { obj.insert("conversation".into(), p.into()); }
        }
    }
    let texts = [
        ("conversation", &b.conversation_chunk), ("chevron", &b.chevron), ("composeText", &b.compose_text),
        ("prompt", &b.prompt), ("momentId", &b.moment_id), ("setId", &b.set_id), ("shotlistId", &b.shotlist_id),
        ("sessionId", &b.session_id), ("transcriptLine", &b.transcript_line), ("sharedBy", &b.shared_by),
        ("sharedAt", &b.shared_at), ("captionModel", &b.caption_model), ("dims", &b.dims),
        ("renderServer", &b.render_server),
    ];
    for (k, v) in texts {
        if let Some(v) = filled(v) { obj.insert(k.into(), v.into()); }
    }
    if let Some(s) = b.render_payload.as_ref().filter(|s| s.is_object()) {
        obj.insert("settings".into(), s.clone());
    }
    obj.insert("copiaOrigin".into(), b.origin.clone().into());
    obj.insert("mode".into(), b.mode.clone().into());
    obj
}

#[derive(Deserialize)]
pub struct SoulQuery { #[serde(default)] soul: String }

pub async fn health(State(app): State<Arc<App>>) -> Response {
    let mut souls: Vec<&str> = app.souls.iter().map(|s| s.id.as_str()).collect();
    souls.sort();
    Json(serde_json::json!({ "service": "horae", "door": "pylai", "version": env!("CARGO_PKG_VERSION"), "souls": souls, "queue_kind": "files" })).into_response()
}

pub async fn enqueue(State(app): State<Arc<App>>, Query(q): Query<SoulQuery>, axum::Extension(seen): axum::Extension<Seen>, body: axum::body::Bytes) -> Response {
    let sha = q.soul.trim().to_string();
    let soul = if sha.is_empty() {
        if app.souls.len() == 1 { app.souls[0].clone() } else {
            return refuse(StatusCode::BAD_REQUEST, "enqueue_soul",
                format!("no ?soul= given and {} souls are registered; say which queue this lands in", app.souls.len()));
        }
    } else {
        match find_soul(&app, &sha) {
            Some(s) => s,
            None => return refuse(StatusCode::NOT_FOUND, "enqueue_soul",
                format!("unknown soul {sha:?}, not registered with this engine (accepting it would file work nobody drains)")),
        }
    };
    let b: Body = match serde_json::from_slice(&body) {
        Ok(b) => b,
        Err(e) => return refuse(StatusCode::UNPROCESSABLE_ENTITY, "enqueue_invalid", e),
    };
    let step = match validate(&b) {
        Ok(s) => s,
        Err(why) => return refuse(StatusCode::BAD_REQUEST, "enqueue_invalid", format!("origin {:?} mode {:?}: {why}", b.origin, b.mode)),
    };
    if let Some(p) = b.priority {
        eprintln!("horaed: pylai IGNORING caller priority {p} (origin {:?} mode {:?}); priority is the door's", b.origin, b.mode);
    }
    // Decode a shared picture before any item exists: bad bytes never leave
    // an item pointing at nothing.
    let staged = match filled(&b.image_b64) {
        None => None,
        Some(s) => match base64::engine::general_purpose::STANDARD.decode(s.trim()) {
            Ok(bytes) if bytes.starts_with(b"\x89PNG") => Some(bytes),
            Ok(_) => return refuse(StatusCode::BAD_REQUEST, "enqueue_bad_image", "image-b64 is not a PNG"),
            Err(e) => return refuse(StatusCode::BAD_REQUEST, "enqueue_bad_image", format!("image-b64 is not valid base64: {e}")),
        },
    };

    let at = now();
    let id = new_id();
    let mut payload = fold(&b);
    if let Some(bytes) = staged {
        let moment = payload.get("momentId").and_then(|v| v.as_str()).unwrap_or(&id).to_string();
        let path = soul.spool.join(format!("{moment}.png"));
        if let Err(e) = std::fs::write(&path, &bytes) {
            return refuse(StatusCode::INTERNAL_SERVER_ERROR, "enqueue_stage", format!("spool write failed: {e}"));
        }
        payload.insert("spool".into(), serde_json::json!([{
            "path": path.display().to_string(), "moment": moment, "spooledDate": copia::pan_date(&at),
        }]));
    }
    let item = QueueItem {
        id, title: None, description: None, created_date: at, updated_date: at,
        related_to_id: Vec::new(), process: Process::Image, origin: horae_origin(&b.origin),
        status: Status::Queued, step: Some(step),
        priority: derive_priority(&b.origin, &b.mode, filled(&b.shotlist_id)),
        claimed_date: None, claimed_by: None, attempts: 0, last_error: None,
        payload: serde_json::Value::Object(payload),
    };
    let mut item = item;
    seen.stamp(&mut item.payload);
    let (origin, mode) = (b.origin.clone(), b.mode.clone());
    match tokio::task::spawn_blocking(move || soul.add(item)).await {
        Ok(Ok(item)) => {
            eprintln!("horaed: pylai enqueued {} (origin {origin} mode {mode} lane {} step {})",
                item.id, item.priority, step.as_str());
            Json(serde_json::json!({ "id": item.id })).into_response()
        }
        Ok(Err(e)) => refuse(StatusCode::INTERNAL_SERVER_ERROR, "enqueue_queue", e),
        Err(e) => refuse(StatusCode::INTERNAL_SERVER_ERROR, "enqueue_queue", e),
    }
}
