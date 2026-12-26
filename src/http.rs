//! horaed's routes, in the Subtexture Standard's shape `/{app}/{org}/{store}/...`
//! (org = the soul's squad, store = its username). No hash id is shown or taken.
//! health, whoami, stores, models and the interface spec are open; every route under
//! a store passes the gate in `access.rs` first.
//!
//!   GET  /horae/health
//!   GET  /horae/whoami                              who horaed takes the caller to be
//!   GET  /horae/stores                              org, store, base, folder, as_of, graphs
//!   GET  /horae/models                              accepted models, aspects, and sizes
//!   POST /horae/{org}/{store}/queue                 add an item
//!   GET  /horae/{org}/{store}/queue[?since=RFC3339] list items (changed since, oldest first)
//!   GET  /horae/{org}/{store}/queue/{item}
//!   POST /horae/{org}/{store}/queue/{item}/cancel   only while queued
//!   GET|POST /horae/{org}/{store}/sparql            read-only SPARQL, rewritten by calamus
//!   POST /horae/{org}/{store}/enqueue               the body coquette sends (src/enqueue.rs)
//!   GET  /horae/swagger-ui, /horae/api-docs/openapi.json   this interface spec (ApiDoc)

use crate::item::{new_id, now, Origin, Process, QueueItem, Status};
use crate::soul::Soul;
use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, FixedOffset};
use oxigraph::model::GraphName;
use oxigraph::sparql::results::{QueryResultsFormat, QueryResultsSerializer};
use oxigraph::sparql::{QueryResults, SparqlEvaluator};
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::Arc;

pub struct App {
    pub souls: crate::soul::Souls,
    pub index: calamus::Index,
    pub keyring: tessera::Keyring,
    pub gate: crate::access::Gate,
    pub started: DateTime<FixedOffset>,
    pub port: u16,
    /// The cloud image models accepted beside krea2 (config `cloud_models`).
    pub cloud_models: std::collections::BTreeMap<String, String>,
    /// Per-model sizes by aspect (config `sizes`).
    pub sizes: crate::sizes::Sizes,
}

type Shared = Arc<App>;

fn error(code: StatusCode, msg: impl ToString) -> Response {
    (code, Json(serde_json::json!({ "error": msg.to_string() }))).into_response()
}

/// A store by its two names, and only by them (Standard, section 1).
pub fn find_soul(app: &App, org: &str, store: &str) -> Option<Arc<Soul>> {
    app.souls.list().iter().find(|s| s.org == org && s.name == store).cloned()
}

// A handler's error is the answer itself; boxing it would only move the
// allocation, so the large Err is kept.
#[allow(clippy::result_large_err)]
fn soul(app: &App, (org, store): &(String, String)) -> Result<Arc<Soul>, Response> {
    find_soul(app, org, store).ok_or_else(|| {
        if app.gate.mode().is_enforced() {
            return error(StatusCode::NOT_FOUND, format!("no store {org}/{store}"));
        }
        let known: Vec<String> = app.souls.list().iter().map(|s| s.pan_store()).collect();
        error(StatusCode::NOT_FOUND, format!("no store {org}/{store}; stores here: {}", known.join(", ")))
    })
}

/// The store, once the gate has let this caller do `need` to it.
#[allow(clippy::result_large_err)]
fn open(app: &App, id: &(String, String), seen: &Seen, need: crate::access::Need) -> Result<Arc<Soul>, Response> {
    let soul = soul(app, id)?;
    permit(app, seen, &soul, need)?;
    Ok(soul)
}

#[allow(clippy::result_large_err)]
pub fn permit(app: &App, seen: &Seen, soul: &Soul, need: crate::access::Need) -> Result<(), Response> {
    // An owner record that cannot be read names no owner: nobody passes as one.
    let owner = app.keyring.owner().ok().flatten();
    app.gate.permits(seen.0.as_ref(), soul, need, owner.as_ref()).map_err(|d| {
        let mut resp = error(StatusCode::from_u16(d.http_status()).unwrap_or(StatusCode::FORBIDDEN), d.reason());
        if let Some(h) = d.www_authenticate().and_then(|h| h.parse().ok()) {
            resp.headers_mut().insert(header::WWW_AUTHENTICATE, h);
        }
        resp
    })
}

#[derive(utoipa::OpenApi)]
#[openapi(
    info(title = "horaed", description = "Horae, the processing queue: every soul's queue on this machine, one door. Items are received, processed (image renders through Iris, clips through Iris's LTX), labelled and delivered to Pan. This document IS the interface spec."),
    paths(health, whoami, stores, models, add, list, one, cancel, sparql_get, sparql_post, crate::enqueue::enqueue),
    components(schemas(crate::item::QueueItem, crate::item::Process, crate::item::Status, crate::item::Step, crate::item::Origin, NewItem,
                       crate::api::ImagePayload, crate::api::ClipPayload, crate::enqueue::Body,
                       crate::api::ErrorBody, crate::api::EnqueueRefusal, crate::api::EnqueueAnswer, crate::api::HealthResponse,
                       crate::api::StoreCounts, crate::api::WhoAmI, crate::api::StoreInfo, crate::api::AsOf, crate::api::QueueList)),
    tags(
        (name = "meta", description = "Daemon and store status"),
        (name = "queue", description = "Add, list, read and cancel queue items"),
        (name = "query", description = "SPARQL over a store's queue graph")
    )
)]
pub struct ApiDoc;

pub fn router(app: Shared) -> Router {
    use utoipa::OpenApi;
    Router::new()
        .route("/horae/health", get(health))
        .route("/horae/whoami", get(whoami))
        .route("/horae/stores", get(stores))
        .route("/horae/models", get(models))
        .route("/horae/{org}/{store}/queue", post(add).get(list))
        .route("/horae/{org}/{store}/queue/{item}", get(one))
        .route("/horae/{org}/{store}/queue/{item}/cancel", post(cancel))
        .route("/horae/{org}/{store}/sparql", get(sparql_get).post(sparql_post))
        .route("/horae/{org}/{store}/enqueue", post(crate::enqueue::enqueue))
        .merge(utoipa_swagger_ui::SwaggerUi::new("/horae/swagger-ui").url("/horae/api-docs/openapi.json", ApiDoc::openapi()))
        // A picture comes inline as base64 (coquette import): a 3 MB render is
        // 4 MB on the wire, and coquette takes files up to 64 MB (86 MB as
        // base64). axum's own default is 2 MB.
        .layer(axum::extract::DefaultBodyLimit::max(96 * 1024 * 1024))
        .layer(axum::middleware::from_fn_with_state(app.clone(), identify))
        .with_state(app)
}

/// Who the caller is, as tessera checked it; `None` when no token was sent.
#[derive(Clone)]
pub struct Seen(pub Option<tessera::Caller>, pub Option<String>);

impl Seen {
    /// What an item records about who asked for it.
    pub fn stamp(&self, payload: &mut serde_json::Value) {
        if let (Some(c), Some(obj)) = (&self.0, payload.as_object_mut()) {
            obj.insert("requestedBy".into(), c.subject.clone().into());
            if let Some(a) = &c.actor { obj.insert("requestedThrough".into(), a.clone().into()); }
        }
    }
}

/// Every request passes here once, before its handler. No token: the
/// request goes ahead, caller unknown. A token that checks out: the caller is
/// known. A token that fails: 401, because a broken token is a fault someone
/// needs to see. Whether this caller may use the store a route names is the
/// gate's question (`access.rs`), asked by each store route.
async fn identify(State(app): State<Shared>, mut req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let authorization = req.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok());
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    match app.keyring.identify(authorization, now) {
        Ok(caller) => {
            // The token itself, kept only when it checked out: horaed passes
            // it on to pand with the delivery.
            let token = caller.as_ref().and(authorization).and_then(|a| a.split_once(' ')).map(|(_, t)| t.trim().to_string());
            req.extensions_mut().insert(Seen(caller, token));
            next.run(req).await
        }
        Err(why) => (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, tessera::www_authenticate_invalid_token(&why.0))],
            Json(serde_json::json!({ "error": format!(
                "the token in the Authorization header was not accepted: {}. Send a current token, or no Authorization header at all.", why.0) })),
        ).into_response(),
    }
}

#[utoipa::path(get, path = "/horae/models", tag = "meta", description = "The image models this horaed accepts, the aspects a caller may name, and each model's size for each aspect, all from horaed's config.", responses((status = 200, body = crate::api::Models)))]
async fn models(State(app): State<Shared>) -> Response {
    let mut ids = vec![crate::item::DEFAULT_MODEL.to_string()];
    ids.extend(app.cloud_models.keys().cloned());
    let mut aspects: Vec<String> = app.sizes.values().flat_map(|t| t.keys().cloned()).collect();
    aspects.sort();
    aspects.dedup();
    let sizes: serde_json::Map<String, serde_json::Value> = ids.iter()
        .map(|m| (m.clone(), serde_json::json!(app.sizes.get(m).cloned().unwrap_or_default())))
        .collect();
    Json(serde_json::json!({
        "default": crate::item::DEFAULT_MODEL,
        "models": ids,
        "aspects": aspects,
        "sizes": sizes,
    })).into_response()
}

#[utoipa::path(get, path = "/horae/whoami", tag = "meta", description = "Who horaed takes the caller to be, from the bearer token (none sent: caller null).", responses((status = 200, body = crate::api::WhoAmI), (status = 401, body = crate::api::ErrorBody)))]
async fn whoami(State(app): State<Shared>, axum::Extension(seen): axum::Extension<Seen>) -> Response {
    Json(serde_json::json!({
        "identity": app.keyring.provider_name(),
        "caller": seen.0.as_ref().map(|c| c.subject.clone()),
        "actor": seen.0.as_ref().and_then(|c| c.actor.clone()),
    })).into_response()
}

#[utoipa::path(get, path = "/horae/health", tag = "meta", responses((status = 200, body = crate::api::HealthResponse)))]
async fn health(State(app): State<Shared>) -> Response {
    let stores: Vec<_> = app.souls.list().iter().map(|s| serde_json::json!({
        "org": s.org, "store": s.name, "counts": s.counts(),
    })).collect();
    let work = |p: Process| {
        let mut waiting: std::collections::BTreeMap<&str, usize> = Default::default();
        let mut last = None;
        for s in &app.souls.list() {
            let (w, l) = s.work(p);
            for (k, n) in w { *waiting.entry(k).or_insert(0) += n; }
            last = last.max(l);
        }
        serde_json::json!({
            "queued": waiting.values().sum::<usize>(),
            "queuedByStep": waiting,
            "lastCompleted": last.map(|d| d.to_rfc3339()),
            "last2h": crate::status::last2h(p),
        })
    };
    let seen = crate::status::last_clip_servers();
    let seen_at = seen.as_ref().map(|(at, _)| at.to_rfc3339());
    let clip_servers = seen.as_ref().and_then(|(_, v)| v.as_ref());
    let (up, all): (Vec<String>, Vec<String>) = clip_servers
        .and_then(|v| v.get("servers")).and_then(|s| s.as_object())
        .map(|m| (m.iter().filter(|(_, s)| s.get("up") == Some(&serde_json::Value::Bool(true))).map(|(k, _)| k.clone()).collect(),
                  m.keys().cloned().collect()))
        .unwrap_or_default();
    let (up_len, all_len) = (up.len(), all.len());
    let at_now = now();
    let oldest_waiting_secs: Option<i64> = app.souls.list().iter()
        .filter_map(|s| s.oldest_active_waiting())
        .min()
        .map(|oldest| (at_now - oldest).num_seconds().max(0));
    let started = app.started.to_rfc3339();
    let last_image = crate::status::last_image_answer();
    Json(serde_json::json!({
        "ok": true,
        "service": "horaed", "version": env!("CARGO_PKG_VERSION"),
        "port": app.port,
        "started": started,
        "startedAt": started,
        "authMode": app.gate.mode().as_str(),
        "wouldRefuse": app.gate.would_refuse(),
        "oldestWaitingSecs": oldest_waiting_secs,
        "upstreamLastAnswer": {
            "irisRender": last_image,
            "irisClips": {
                "at": seen_at,
                "ok": up_len > 0,
                "available": up_len,
                "known": all_len,
            },
        },
        "images": work(Process::Image),
        "clips": work(Process::Clip),
        "last2h": crate::status::last2h_panel(),
        "imageServers": {
            "note": "Iris does not list picture servers; this is the last answer a render got",
            "lastAnswer": last_image,
        },
        "clipServers": {
            "available": up_len, "up": up, "known": all,
            "asOf": seen_at,
            "source": match &seen {
                None => "Iris GET /gen/ltx not asked yet",
                Some((_, None)) => "Iris GET /gen/ltx did not answer",
                Some(_) => "Iris GET /gen/ltx",
            },
        },
        "stores": stores,
    })).into_response()
}

#[utoipa::path(get, path = "/horae/stores", tag = "meta", description = "Every store this horaed serves.", responses((status = 200, body = Vec<crate::api::StoreInfo>)))]
async fn stores(State(app): State<Shared>, axum::Extension(seen): axum::Extension<Seen>) -> Response {
    let owner = app.keyring.owner().ok().flatten();
    Json(app.souls.list().iter().map(|s| {
        let mut store = serde_json::json!({
            "org": s.org, "store": s.name, "base": s.base,
            "as_of": { "loaded": s.loaded.to_rfc3339(), "items": s.counts().values().sum::<usize>() },
            "graphs": s.graphs(),
        });
        // Where the store is on disk is for those who may read it.
        if crate::access::permits_under(app.gate.mode(), seen.0.as_ref(), s, crate::access::Need::Read, owner.as_ref()).is_ok() {
            store["folder"] = serde_json::json!(s.root);
        }
        store
    }).collect::<Vec<_>>()).into_response()
}

/// A new queue item.
#[derive(Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewItem {
    process: Process,
    #[serde(default)]
    origin: Option<Origin>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    priority: Option<i64>,
    #[serde(default)]
    related_to_id: Vec<String>,
    #[serde(default)]
    payload: serde_json::Value,
}

#[utoipa::path(post, path = "/horae/{org}/{store}/queue", tag = "queue", params(("org" = String, Path, description = "the store's org: the soul's squad"), ("store" = String, Path, description = "the store: the soul's username")),
    request_body = NewItem,
    description = "Add an item. The payload is the work: ImagePayload for process image, ClipPayload for process clip. A payload missing what its process needs is refused, naming the fields. Refused too: process dream, and an image with no prompt (horaed does not compose yet). Keys horaed writes itself (spool, delivered, comfyJob, comfyFiles, renderedOn, renderModel, tokenRefused, requestedBy, requestedThrough) are dropped from a sent payload.",
    responses((status = 201, body = crate::item::QueueItem), (status = 400, body = crate::api::ErrorBody), (status = 404, body = crate::api::ErrorBody)))]
async fn add(State(app): State<Shared>, Path(id): Path<(String, String)>, axum::Extension(seen): axum::Extension<Seen>, Json(new): Json<NewItem>) -> Response {
    let soul = match open(&app, &id, &seen, crate::access::Need::Write) { Ok(s) => s, Err(r) => return r };
    if !new.payload.is_null() && !new.payload.is_object() {
        return error(StatusCode::BAD_REQUEST, "payload must be a JSON object");
    }
    let mut payload = if new.payload.is_null() { serde_json::json!({}) } else { new.payload };
    let step = match crate::item::clean_payload(&mut payload).and_then(|_| crate::item::first_step(new.process, &payload)) {
        Ok(s) => s,
        Err(e) => return error(StatusCode::BAD_REQUEST, e),
    };
    if let Some(model) = payload.get("model") {
        let checked = match model.as_str() {
            Some(m) if new.process == Process::Image => crate::config::check_model(&app.cloud_models, m),
            Some(_) => Err("model applies to process image only".to_string()),
            None => Err("model must be a string".to_string()),
        };
        if let Err(e) = checked { return error(StatusCode::UNPROCESSABLE_ENTITY, e); }
    }
    if let Some(aspect) = payload.get("aspect") {
        let model = payload.get("model").and_then(|m| m.as_str()).unwrap_or(crate::item::DEFAULT_MODEL);
        let checked = match aspect.as_str() {
            Some(a) => crate::sizes::check(&app.sizes, model, a),
            None => Err("aspect must be a string".to_string()),
        };
        if let Err(e) = checked { return error(StatusCode::UNPROCESSABLE_ENTITY, e); }
    }
    let at = now();
    let mut item = QueueItem {
        id: new_id(), title: new.title, description: new.description,
        created_date: at, updated_date: at, related_to_id: new.related_to_id,
        process: new.process, origin: new.origin.unwrap_or(Origin::Direct),
        status: Status::Queued, step, priority: new.priority.unwrap_or(crate::item::DEFAULT_PRIORITY),
        claimed_date: None, claimed_by: None, attempts: 0, last_error: None,
        payload,
    };
    seen.stamp(&mut item.payload);
    let token = seen.1.clone();
    match tokio::task::spawn_blocking(move || soul.add_with_token(item, token.as_deref())).await {
        Ok(Ok(item)) => (StatusCode::CREATED, Json(item)).into_response(),
        Ok(Err(e)) => error(StatusCode::INTERNAL_SERVER_ERROR, e),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct Since {
    /// RFC 3339; only items changed at or after it.
    since: Option<String>,
}

#[utoipa::path(get, path = "/horae/{org}/{store}/queue", tag = "queue", params(("org" = String, Path, description = "the store's org: the soul's squad"), ("store" = String, Path, description = "the store: the soul's username"), Since),
    description = "Every item in the store; with since, only those changed since then, oldest change first.",
    responses((status = 200, body = crate::api::QueueList), (status = 400, body = crate::api::ErrorBody), (status = 404, body = crate::api::ErrorBody)))]
async fn list(State(app): State<Shared>, Path(id): Path<(String, String)>, axum::Extension(seen): axum::Extension<Seen>, Query(q): Query<Since>) -> Response {
    let soul = match open(&app, &id, &seen, crate::access::Need::Read) { Ok(s) => s, Err(r) => return r };
    let since = match q.since.as_deref().map(DateTime::parse_from_rfc3339) {
        None => None,
        Some(Ok(t)) => Some(t),
        Some(Err(e)) => return error(StatusCode::BAD_REQUEST, format!("since: {e}")),
    };
    let snapshot = now();
    let items = soul.list(since);
    Json(serde_json::json!({ "snapshot": snapshot.to_rfc3339(), "store": soul.pan_store(), "items": items })).into_response()
}

#[utoipa::path(get, path = "/horae/{org}/{store}/queue/{item}", tag = "queue", params(("org" = String, Path, description = "the store's org: the soul's squad"), ("store" = String, Path, description = "the store: the soul's username"), ("item" = String, Path, description = "the queue item's id")),
    responses((status = 200, body = crate::item::QueueItem), (status = 404, body = crate::api::ErrorBody)))]
async fn one(State(app): State<Shared>, Path((org, store, item)): Path<(String, String, String)>, axum::Extension(seen): axum::Extension<Seen>) -> Response {
    let soul = match open(&app, &(org, store), &seen, crate::access::Need::Read) { Ok(s) => s, Err(r) => return r };
    match soul.get(&item) {
        Some(i) => Json(i).into_response(),
        None => error(StatusCode::NOT_FOUND, format!("no queue item {item}")),
    }
}

#[utoipa::path(post, path = "/horae/{org}/{store}/queue/{item}/cancel", tag = "queue", params(("org" = String, Path, description = "the store's org: the soul's squad"), ("store" = String, Path, description = "the store: the soul's username"), ("item" = String, Path, description = "the queue item's id")),
    description = "Cancel an item. Only a queued item can be cancelled.",
    responses((status = 200, body = crate::item::QueueItem), (status = 404, body = crate::api::ErrorBody), (status = 409, body = crate::api::ErrorBody)))]
async fn cancel(State(app): State<Shared>, Path((org, store, item)): Path<(String, String, String)>, axum::Extension(seen): axum::Extension<Seen>) -> Response {
    let soul = match open(&app, &(org, store), &seen, crate::access::Need::Write) { Ok(s) => s, Err(r) => return r };
    if soul.get(&item).is_none() {
        return error(StatusCode::NOT_FOUND, format!("no queue item {item}"));
    }
    let result = tokio::task::spawn_blocking(move || soul.update(&item, |i| {
        if i.status != Status::Queued {
            anyhow::bail!("only a queued item can be cancelled; this one is {}", i.status.as_str());
        }
        let step = i.step;
        i.moved(Status::Cancelled, step);
        Ok(())
    })).await;
    match result {
        Ok(Ok(i)) => Json(i).into_response(),
        Ok(Err(e)) => error(StatusCode::CONFLICT, e),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[utoipa::path(get, path = "/horae/{org}/{store}/sparql", tag = "query", params(("org" = String, Path, description = "the store's org: the soul's squad"), ("store" = String, Path, description = "the store: the soul's username"), ("query" = String, Query, description = "a read-only SPARQL query over the store's queue graph; prefixes horae:, subtexture:, rdf:, xsd: are given")),
    description = "Read-only SPARQL. SELECT and ASK answer application/sparql-results+json; CONSTRUCT answers application/n-triples.",
    responses((status = 200, description = "query results", content_type = "application/sparql-results+json"), (status = 400, body = crate::api::ErrorBody)))]
async fn sparql_get(State(app): State<Shared>, Path(id): Path<(String, String)>, axum::Extension(seen): axum::Extension<Seen>, Query(q): Query<HashMap<String, String>>) -> Response {
    match q.get("query") {
        Some(text) => sparql(app, id, seen, text.clone()).await,
        None => error(StatusCode::BAD_REQUEST, "missing ?query="),
    }
}

#[utoipa::path(post, path = "/horae/{org}/{store}/sparql", tag = "query", params(("org" = String, Path, description = "the store's org: the soul's squad"), ("store" = String, Path, description = "the store: the soul's username")),
    request_body(content = String, description = "the query as the body, or form-encoded query=", content_type = "application/sparql-query"),
    responses((status = 200, description = "query results", content_type = "application/sparql-results+json"), (status = 400, body = crate::api::ErrorBody)))]
async fn sparql_post(State(app): State<Shared>, Path(id): Path<(String, String)>, axum::Extension(seen): axum::Extension<Seen>, headers: axum::http::HeaderMap, body: String) -> Response {
    let form = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/x-www-form-urlencoded"));
    let text = if form {
        match serde_urlencoded_query(&body) { Some(q) => q, None => return error(StatusCode::BAD_REQUEST, "missing query=") }
    } else { body };
    sparql(app, id, seen, text).await
}

fn serde_urlencoded_query(body: &str) -> Option<String> {
    serde_urlencoded::from_str::<HashMap<String, String>>(body).ok()?.remove("query")
}

const PROLOGUE: &str = "PREFIX horae: <https://subtexture.org/ontology/horae/>\n\
PREFIX subtexture: <https://subtexture.org/ontology/subtexture/>\n\
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>\n\
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>\n";

/// A parse error's "error at L:C" counted from the caller's own first line,
/// not from the prefixes put in front of it.
fn caller_lines(msg: &str) -> String {
    let skip = PROLOGUE.lines().count();
    let Some(rest) = msg.strip_prefix("error at ") else { return msg.to_string() };
    let Some((line, tail)) = rest.split_once(':') else { return msg.to_string() };
    match line.parse::<usize>() {
        Ok(n) if n > skip => format!("error at {}:{tail}", n - skip),
        _ => msg.to_string(),
    }
}

/// Parse with the store's base, rewrite with calamus, evaluate with the
/// default view = the unnamed graph plus Horae's graph. Any error refuses.
async fn sparql(app: Shared, id: (String, String), seen: Seen, text: String) -> Response {
    let soul = match open(&app, &id, &seen, crate::access::Need::Read) { Ok(s) => s, Err(r) => return r };
    let result = tokio::task::spawn_blocking(move || -> Result<(Vec<u8>, &'static str), String> {
        let parser = spargebra::SparqlParser::new().with_base_iri(&soul.base).map_err(|e| e.to_string())?;
        let mut query = parser.parse_query(&format!("{PROLOGUE}{text}")).map_err(|e| format!("SPARQL error: {}", caller_lines(&e.to_string())))?;
        calamus::rewrite(&mut query, &app.index, &calamus::Options { ontology_graph_prefixes: vec![], ontology_graphs: vec![] })
            .map_err(|e| format!("SPARQL error: refused, cannot prepare this query: {e}"))?;
        let mut prepared = SparqlEvaluator::new().for_query(query);
        prepared.dataset_mut().set_default_graph(vec![GraphName::DefaultGraph, soul.graph.clone()]);
        let results = prepared.on_store(&soul.store).execute().map_err(|e| format!("SPARQL error: {e}"))?;
        let mut out = Vec::new();
        match results {
            QueryResults::Solutions(solutions) => {
                let mut w = QueryResultsSerializer::from_format(QueryResultsFormat::Json)
                    .serialize_solutions_to_writer(&mut out, solutions.variables().to_vec()).map_err(|e| e.to_string())?;
                for s in solutions { w.serialize(&s.map_err(|e| e.to_string())?).map_err(|e| e.to_string())?; }
                w.finish().map_err(|e| e.to_string())?;
                Ok((out, "application/sparql-results+json"))
            }
            QueryResults::Boolean(b) => {
                QueryResultsSerializer::from_format(QueryResultsFormat::Json)
                    .serialize_boolean_to_writer(&mut out, b).map_err(|e| e.to_string())?;
                Ok((out, "application/sparql-results+json"))
            }
            QueryResults::Graph(triples) => {
                let mut s = String::new();
                for t in triples { s.push_str(&format!("{} .\n", t.map_err(|e| e.to_string())?)); }
                Ok((s.into_bytes(), "application/n-triples"))
            }
        }
    }).await;
    match result {
        Ok(Ok((bytes, kind))) => ([(header::CONTENT_TYPE, kind)], bytes).into_response(),
        Ok(Err(e)) => error(StatusCode::BAD_REQUEST, e),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_parse_error_counts_lines_from_the_callers_query() {
        assert_eq!(super::caller_lines("error at 5:25: expected x"), "error at 1:25: expected x");
        assert_eq!(super::caller_lines("error at 2:1: in the prefixes"), "error at 2:1: in the prefixes");
        assert_eq!(super::caller_lines("something else"), "something else");
    }
}
