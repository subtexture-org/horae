//! The enqueue door: `POST /horae/{org}/{store}/enqueue`, the request body
//! copia's coquette sends for pictures and imports (kebab-case keys). The
//! answer is `{"id": ...}`, the queue item's id. The store is named by org
//! and store only (the Subtexture Standard).
//!
//! Taken: two request kinds:
//!   render_see          prompt -> image at step render
//!   see_only            image-b64 (a shared picture) -> image at step deliver
//! Refused with the reason named: compose_render_see and a render_see with a
//! chevron and no prompt (horaed does not compose a prompt yet), and img2img,
//! raw, recaption_embed, update_meta. Nothing here does them.
//!
//! Priority is the door's, derived from (origin, mode, shotlist-id); one a
//! caller sends is ignored and logged. The caller's copia origin is kept in
//! `payload.copiaOrigin`, because that word is what the picture carries;
//! horae:origin gets its nearest of the four fixed words.

use crate::copia;
use crate::http::{find_soul, App, Seen};
use crate::item::{new_id, now, Origin, Process, QueueItem, Status, Step};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine;
use serde::Deserialize;
use std::sync::Arc;

fn refuse(code: StatusCode, error: &str, detail: impl ToString) -> Response {
    let detail = detail.to_string();
    eprintln!("horaed: enqueue REJECTED ({error}): {detail}");
    (code, Json(serde_json::json!({ "error": error, "detail": detail }))).into_response()
}

/// Fields a caller may send. Each name is taken with dashes or underscores;
/// the render settings are `render_payload` on the wire. image-path,
/// raw-request and fields are accepted and not read.
#[derive(Deserialize, Default, utoipa::ToSchema)]
#[allow(dead_code)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
/// The enqueue body, kebab-case (underscores also taken).
/// `mode` picks what is required: render_see needs prompt; see_only needs
/// image-b64 (a PNG, JPEG or WebP, base64). Unknown fields are refused.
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
    #[serde(default, alias = "denoising_strength")] denoising_strength: Option<f64>,
    /// image-to-image: the start picture already in Pan, a bare id or `<pan/Image/{id}>`.
    #[serde(default, alias = "start_image")] start_image: Option<String>,
    #[serde(default, alias = "raw_request")] #[schema(value_type = Option<Object>)] raw_request: Option<serde_json::Value>,
    #[serde(default, alias = "image_b64")] image_b64: Option<String>,
    #[serde(default, alias = "moment_id")] moment_id: Option<String>,
    #[serde(default, alias = "set_id")] set_id: Option<String>,
    /// More Pan ImageSets the pictures join, as bare names; `set-id` still works and both may be sent.
    #[serde(default, alias = "set_ids")] set_ids: Option<Vec<String>>,
    #[serde(default, alias = "shotlist_id")] shotlist_id: Option<String>,
    /// The image model: krea2 when left out, else one of the cloud models
    /// this horaed is configured for. An unknown name is refused.
    #[serde(default)] model: Option<String>,
    /// The picture's aspect ratio, one of 1:1, 2:3, 3:2, 3:4, 4:3, 4:5, 5:4,
    /// 9:16, 16:9 that the model has a size for; horaed renders the model's
    /// configured pixels for it.
    #[serde(default)] aspect: Option<String>,
    #[serde(default)] #[schema(value_type = Option<Object>)] fields: Option<serde_json::Value>,
    #[serde(default, alias = "session_id")] session_id: Option<String>,
    #[serde(default, alias = "transcript_line")] transcript_line: Option<String>,
    #[serde(default, alias = "shared_by")] shared_by: Option<String>,
    #[serde(default, alias = "shared_at")] shared_at: Option<String>,
    #[serde(default, alias = "caption_model")] caption_model: Option<String>,
    #[serde(default, rename = "render_payload", alias = "render-payload")] #[schema(value_type = Option<Object>)] render_payload: Option<serde_json::Value>,
}

fn filled(v: &Option<String>) -> Option<&str> {
    v.as_deref().filter(|s| !s.trim().is_empty())
}

/// The lane policy: 0 someone is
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
            eprintln!("horaed: enqueue UNKNOWN origin {other:?} (mode {mode:?}), lane 1");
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
    if filled(&b.i2i_source_img).is_some() {
        return Err("i2i-source-img is not supported; send start-image, the start picture's Pan id".into());
    }
    if let Some(s) = b.denoising_strength {
        if filled(&b.start_image).is_none() {
            return Err("denoising-strength is only valid with start-image (the picture image-to-image starts from)".into());
        }
        if !(0.0..=1.0).contains(&s) {
            return Err(format!("denoising-strength {s} is outside 0 to 1"));
        }
    }
    match b.mode.as_str() {
        "compose_render_see" => Err(crate::item::NO_COMPOSE.into()),
        "render_see" if filled(&b.prompt).is_some() => Ok(Step::Render),
        // A chevron alone has to be turned into a prompt first.
        "render_see" if filled(&b.chevron).is_some() => Err(crate::item::NO_COMPOSE.into()),
        "render_see" => Err("render_see requires: prompt".into()),
        "see_only" if filled(&b.image_b64).is_some() => Ok(Step::Deliver),
        "see_only" => Err("see_only requires staged image bytes (image-b64)".into()),
        m @ ("img2img" | "raw" | "recaption_embed" | "update_meta") =>
            Err(format!("mode {m:?} is not supported by horaed")),
        other => Err(format!("unknown mode (kind) {other:?}; expected one of: render_see, see_only")),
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
        ("renderServer", &b.render_server), ("startImage", &b.start_image), ("model", &b.model), ("aspect", &b.aspect),
    ];
    for (k, v) in texts {
        if let Some(v) = filled(v) { obj.insert(k.into(), v.into()); }
    }
    if let Some(s) = b.denoising_strength { obj.insert("denoisingStrength".into(), s.into()); }
    let mut sets: Vec<String> = Vec::new();
    for name in b.set_ids.iter().flatten().map(|n| n.trim()).filter(|n| !n.is_empty()) {
        if filled(&b.set_id).map(str::trim) != Some(name) && !sets.iter().any(|s| s == name) {
            sets.push(name.to_string());
        }
    }
    if !sets.is_empty() { obj.insert("setIds".into(), sets.into()); }
    if let Some(s) = b.render_payload.as_ref().filter(|s| s.is_object()) {
        obj.insert("settings".into(), s.clone());
    }
    obj.insert("copiaOrigin".into(), b.origin.clone().into());
    obj.insert("mode".into(), b.mode.clone().into());
    obj
}

#[utoipa::path(post, path = "/horae/{org}/{store}/enqueue", tag = "queue",
    params(("org" = String, Path, description = "the store's org: the soul's squad"), ("store" = String, Path, description = "the store: the soul's username")),
    request_body = Body,
    description = "Queue a picture or an import in the body coquette sends. Priority is the door's (a sent one is ignored).",
    responses((status = 200, body = crate::api::EnqueueAnswer), (status = 400, body = crate::api::EnqueueRefusal), (status = 404, body = crate::api::EnqueueRefusal), (status = 422, body = crate::api::EnqueueRefusal)))]
pub async fn enqueue(State(app): State<Arc<App>>, Path((org, store)): Path<(String, String)>, axum::Extension(seen): axum::Extension<Seen>, body: axum::body::Bytes) -> Response {
    let Some(soul) = find_soul(&app, &org, &store) else {
        let msg = if app.gate.mode().is_enforced() {
            format!("no store {org}/{store}")
        } else {
            format!("no store {org}/{store} here (accepting it would file work nobody drains)")
        };
        return refuse(StatusCode::NOT_FOUND, "enqueue_soul", msg);
    };
    if let Err(refused) = crate::http::permit(&app, &seen, &soul, crate::access::Need::Write) {
        return refused;
    }
    let b: Body = match serde_json::from_slice(&body) {
        Ok(b) => b,
        Err(e) => return refuse(StatusCode::UNPROCESSABLE_ENTITY, "enqueue_invalid", e),
    };
    let step = match validate(&b) {
        Ok(s) => s,
        Err(why) => return refuse(StatusCode::BAD_REQUEST, "enqueue_invalid", format!("origin {:?} mode {:?}: {why}", b.origin, b.mode)),
    };
    if let Some(m) = filled(&b.model) {
        if let Err(why) = crate::config::check_model(&app.cloud_models, m) {
            return refuse(StatusCode::UNPROCESSABLE_ENTITY, "enqueue_model", why);
        }
    }
    if let Some(a) = filled(&b.aspect) {
        let model = filled(&b.model).unwrap_or(crate::item::DEFAULT_MODEL);
        if let Err(why) = crate::sizes::check(&app.sizes, model, a) {
            return refuse(StatusCode::UNPROCESSABLE_ENTITY, "enqueue_aspect", why);
        }
    }
    if let Some(p) = b.priority {
        eprintln!("horaed: enqueue IGNORING caller priority {p} (origin {:?} mode {:?}); priority is the door's", b.origin, b.mode);
    }
    // Decode a shared picture before any item exists: bad bytes never leave
    // an item pointing at nothing.
    let staged = match filled(&b.image_b64) {
        None => None,
        Some(s) => match base64::engine::general_purpose::STANDARD.decode(s.trim()) {
            Ok(bytes) => match crate::worker::picture_kind(&bytes) {
                Some(kind) => Some((bytes, kind.trim_start_matches("image/").replace("jpeg", "jpg"))),
                None => return refuse(StatusCode::BAD_REQUEST, "enqueue_bad_image", "image-b64 is not a PNG, JPEG or WebP picture"),
            },
            Err(e) => return refuse(StatusCode::BAD_REQUEST, "enqueue_bad_image", format!("image-b64 is not valid base64: {e}")),
        },
    };

    let at = now();
    let id = new_id();
    let mut payload = serde_json::Value::Object(fold(&b));
    if let Err(why) = crate::item::clean_payload(&mut payload) {
        return refuse(StatusCode::BAD_REQUEST, "enqueue_invalid", why);
    }
    let serde_json::Value::Object(mut payload) = payload else { unreachable!() };
    if let Some((bytes, ext)) = staged {
        let moment = payload.get("momentId").and_then(|v| v.as_str()).unwrap_or(&id).to_string();
        let path = soul.spool.join(format!("{moment}.{ext}"));
        if let Err(e) = std::fs::write(&path, &bytes) {
            return refuse(StatusCode::INTERNAL_SERVER_ERROR, "enqueue_stage", format!("spool write failed: {e}"));
        }
        payload.insert("spool".into(), serde_json::json!([{
            "path": path.display().to_string(), "moment": moment, "spooledDate": copia::pan_date(&at),
        }]));
    }
    let mut item = QueueItem {
        id, title: None, description: None, created_date: at, updated_date: at,
        related_to_id: Vec::new(), process: Process::Image, origin: horae_origin(&b.origin),
        status: Status::Queued, step: Some(step),
        priority: derive_priority(&b.origin, &b.mode, filled(&b.shotlist_id)),
        claimed_date: None, claimed_by: None, attempts: 0, last_error: None,
        payload: serde_json::Value::Object(payload),
    };
    seen.stamp(&mut item.payload);
    let (origin, mode) = (b.origin.clone(), b.mode.clone());
    let token = seen.1.clone();
    match tokio::task::spawn_blocking(move || soul.add_with_token(item, token.as_deref())).await {
        Ok(Ok(item)) => {
            eprintln!("horaed: enqueue enqueued {} (origin {origin} mode {mode} lane {} step {})",
                item.id, item.priority, step.as_str());
            Json(serde_json::json!({ "id": item.id })).into_response()
        }
        Ok(Err(e)) => refuse(StatusCode::INTERNAL_SERVER_ERROR, "enqueue_queue", e),
        Err(e) => refuse(StatusCode::INTERNAL_SERVER_ERROR, "enqueue_queue", e),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_named_set_joins_once() {
        let b: super::Body = serde_json::from_str(r#"{"origin":"import","mode":"render_see","prompt":"p",
            "set-id":"imported","set-ids":["imported"," beach-trip ","beach-trip",""]}"#).unwrap();
        let obj = super::fold(&b);
        assert_eq!(obj["setId"], "imported");
        assert_eq!(obj["setIds"], serde_json::json!(["beach-trip"]));
        let item = crate::item::QueueItem {
            id: "x".into(), title: None, description: None,
            created_date: chrono::Utc::now().fixed_offset(), updated_date: chrono::Utc::now().fixed_offset(),
            related_to_id: vec![], process: crate::item::Process::Image, origin: crate::item::Origin::Import,
            status: crate::item::Status::Queued, step: None, priority: 2,
            claimed_date: None, claimed_by: None, attempts: 0, last_error: None,
            payload: serde_json::Value::Object(obj),
        };
        let xmp = crate::copia::build(&item, "m", &chrono::Utc::now().fixed_offset());
        assert_eq!(xmp.matches("&lt;pan/ImageSet/imported&gt;").count() + xmp.matches("<pan/ImageSet/imported>").count(), 1);
        assert_eq!(xmp.matches("&lt;pan/ImageSet/beach-trip&gt;").count() + xmp.matches("<pan/ImageSet/beach-trip>").count(), 1);
    }

    fn body(json: &str) -> super::Body { serde_json::from_str(json).unwrap() }

    #[test]
    fn start_image_rides_into_the_payload_and_denoising_strength_needs_it() {
        let b = body(r#"{"origin":"direct-prompt","mode":"render_see","prompt":"p","start-image":"<pan/Image/abcd1234>","denoising-strength":0.6}"#);
        assert!(super::validate(&b).is_ok());
        let obj = super::fold(&b);
        assert_eq!(obj["startImage"], "<pan/Image/abcd1234>");
        assert_eq!(obj["denoisingStrength"], 0.6);
        assert!(super::validate(&body(r#"{"origin":"direct-prompt","mode":"render_see","prompt":"p","denoising-strength":0.6}"#)).is_err());
        assert!(super::validate(&body(r#"{"origin":"direct-prompt","mode":"render_see","prompt":"p","start-image":"x","denoising-strength":1.5}"#)).is_err());
        assert!(super::validate(&body(r#"{"origin":"direct-prompt","mode":"render_see","prompt":"p","i2i-source-img":"x"}"#)).is_err());
    }
}
