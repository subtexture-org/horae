//! horaed's routes, in the Subtexture Standard's shape `/{app}/{org}/{store}/...`
//! (org = the soul's squad, store = its username). No hash id is shown or taken.
//!
//!   GET  /horae/health
//!   GET  /horae/whoami                              who horaed takes the caller to be
//!   GET  /horae/stores                              org, store, base, folder, as_of
//!   POST /horae/{org}/{store}/queue                 add an item
//!   GET  /horae/{org}/{store}/queue[?since=RFC3339] list items (changed since, oldest first)
//!   GET  /horae/{org}/{store}/queue/{item}
//!   POST /horae/{org}/{store}/queue/{item}/cancel   only while queued
//!   GET|POST /horae/{org}/{store}/sparql            read-only SPARQL, rewritten by calamus
//!   POST /horae/{org}/{store}/enqueue               the Python Horae's request body (src/pylai.rs)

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
    pub souls: Vec<Arc<Soul>>,
    pub index: calamus::Index,
    pub keyring: tessera::Keyring,
    pub started: DateTime<FixedOffset>,
}

type Shared = Arc<App>;

fn error(code: StatusCode, msg: impl ToString) -> Response {
    (code, Json(serde_json::json!({ "error": msg.to_string() }))).into_response()
}

/// A store by its two names, and only by them (Standard, section 1).
pub fn find_soul(app: &App, org: &str, store: &str) -> Option<Arc<Soul>> {
    app.souls.iter().find(|s| s.org == org && s.name == store).cloned()
}

fn soul(app: &App, (org, store): &(String, String)) -> Result<Arc<Soul>, Response> {
    find_soul(app, org, store).ok_or_else(|| {
        let known: Vec<String> = app.souls.iter().map(|s| s.pan_store()).collect();
        error(StatusCode::NOT_FOUND, format!("no store {org}/{store}; stores here: {}", known.join(", ")))
    })
}

pub fn router(app: Shared) -> Router {
    Router::new()
        .route("/horae/health", get(health))
        .route("/horae/whoami", get(whoami))
        .route("/horae/stores", get(stores))
        .route("/horae/{org}/{store}/queue", post(add).get(list))
        .route("/horae/{org}/{store}/queue/{item}", get(one))
        .route("/horae/{org}/{store}/queue/{item}/cancel", post(cancel))
        .route("/horae/{org}/{store}/sparql", get(sparql_get).post(sparql_post))
        // The Python Horae's request body, so its callers change only the URL.
        .route("/horae/{org}/{store}/enqueue", post(crate::pylai::enqueue))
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

/// Every request passes here once, before its handler: pand's three rules.
/// No token: the request goes ahead, caller unknown. A token that checks
/// out: the caller is known. A token that fails: 401, because a broken token
/// is a fault someone needs to see. Nobody is refused for who they are yet;
/// when that is decided, the check goes here.
async fn identify(State(app): State<Shared>, mut req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let authorization = req.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok());
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    match app.keyring.identify(authorization, now) {
        Ok(caller) => {
            // The token itself, kept only when it checked out: horaed passes
            // it on to pand with the delivery (goodlux, 2026-11-20).
            let token = caller.as_ref().and(authorization).and_then(|a| a.strip_prefix("Bearer ")).map(|t| t.trim().to_string());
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

async fn whoami(State(app): State<Shared>, axum::Extension(seen): axum::Extension<Seen>) -> Response {
    Json(serde_json::json!({
        "identity": app.keyring.provider_name(),
        "caller": seen.0.as_ref().map(|c| c.subject.clone()),
        "actor": seen.0.as_ref().and_then(|c| c.actor.clone()),
    })).into_response()
}

async fn health(State(app): State<Shared>) -> Response {
    let stores: Vec<_> = app.souls.iter().map(|s| serde_json::json!({
        "org": s.org, "store": s.name, "counts": s.counts(),
    })).collect();
    Json(serde_json::json!({
        "service": "horaed", "version": env!("CARGO_PKG_VERSION"),
        "started": app.started.to_rfc3339(), "stores": stores,
    })).into_response()
}

async fn stores(State(app): State<Shared>) -> Response {
    Json(app.souls.iter().map(|s| serde_json::json!({
        "org": s.org, "store": s.name, "base": s.base, "folder": s.root,
        "as_of": { "loaded": app.started.to_rfc3339(), "items": s.counts().values().sum::<usize>() },
    })).collect::<Vec<_>>()).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewItem {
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

async fn add(State(app): State<Shared>, Path(id): Path<(String, String)>, axum::Extension(seen): axum::Extension<Seen>, Json(new): Json<NewItem>) -> Response {
    let soul = match soul(&app, &id) { Ok(s) => s, Err(r) => return r };
    if !new.payload.is_null() && !new.payload.is_object() {
        return error(StatusCode::BAD_REQUEST, "payload must be a JSON object");
    }
    let step = match crate::item::first_step(new.process, &new.payload) {
        Ok(s) => s,
        Err(e) => return error(StatusCode::BAD_REQUEST, e),
    };
    let at = now();
    let item = QueueItem {
        id: new_id(), title: new.title, description: new.description,
        created_date: at, updated_date: at, related_to_id: new.related_to_id,
        process: new.process, origin: new.origin.unwrap_or(Origin::Direct),
        status: Status::Queued, step, priority: new.priority.unwrap_or(1),
        claimed_date: None, claimed_by: None, attempts: 0, last_error: None,
        payload: if new.payload.is_null() { serde_json::json!({}) } else { new.payload },
    };
    let mut item = item;
    seen.stamp(&mut item.payload);
    let token = seen.1.clone();
    match tokio::task::spawn_blocking(move || soul.add_with_token(item, token.as_deref())).await {
        Ok(Ok(item)) => (StatusCode::CREATED, Json(item)).into_response(),
        Ok(Err(e)) => error(StatusCode::INTERNAL_SERVER_ERROR, e),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Deserialize)]
struct Since { since: Option<String> }

async fn list(State(app): State<Shared>, Path(id): Path<(String, String)>, Query(q): Query<Since>) -> Response {
    let soul = match soul(&app, &id) { Ok(s) => s, Err(r) => return r };
    let since = match q.since.as_deref().map(DateTime::parse_from_rfc3339) {
        None => None,
        Some(Ok(t)) => Some(t),
        Some(Err(e)) => return error(StatusCode::BAD_REQUEST, format!("since: {e}")),
    };
    let snapshot = now();
    let mut items = soul.list();
    if let Some(t) = since {
        items.retain(|i| i.updated_date >= t);
        items.sort_by_key(|i| i.updated_date);
    }
    Json(serde_json::json!({ "snapshot": snapshot.to_rfc3339(), "store": soul.pan_store(), "items": items })).into_response()
}

async fn one(State(app): State<Shared>, Path((org, store, item)): Path<(String, String, String)>) -> Response {
    let id = (org, store);
    let soul = match soul(&app, &id) { Ok(s) => s, Err(r) => return r };
    match soul.get(&item) {
        Some(i) => Json(i).into_response(),
        None => error(StatusCode::NOT_FOUND, format!("no queue item {item}")),
    }
}

async fn cancel(State(app): State<Shared>, Path((org, store, item)): Path<(String, String, String)>) -> Response {
    let id = (org, store);
    let soul = match soul(&app, &id) { Ok(s) => s, Err(r) => return r };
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

async fn sparql_get(State(app): State<Shared>, Path(id): Path<(String, String)>, Query(q): Query<HashMap<String, String>>) -> Response {
    match q.get("query") {
        Some(text) => sparql(app, id, text.clone()).await,
        None => error(StatusCode::BAD_REQUEST, "missing ?query="),
    }
}

async fn sparql_post(State(app): State<Shared>, Path(id): Path<(String, String)>, headers: axum::http::HeaderMap, body: String) -> Response {
    let form = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/x-www-form-urlencoded"));
    let text = if form {
        match serde_urlencoded_query(&body) { Some(q) => q, None => return error(StatusCode::BAD_REQUEST, "missing query=") }
    } else { body };
    sparql(app, id, text).await
}

fn serde_urlencoded_query(body: &str) -> Option<String> {
    serde_urlencoded::from_str::<HashMap<String, String>>(body).ok()?.remove("query")
}

const PROLOGUE: &str = "PREFIX horae: <https://repolex.ai/ontology/horae/>\n\
PREFIX subtexture: <https://repolex.ai/ontology/subtexture/>\n\
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>\n\
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>\n";

/// Parse with the store's base, rewrite with calamus, evaluate with the
/// default view = the unnamed graph plus Horae's graph. Any error refuses.
async fn sparql(app: Shared, id: (String, String), text: String) -> Response {
    let soul = match soul(&app, &id) { Ok(s) => s, Err(r) => return r };
    let result = tokio::task::spawn_blocking(move || -> Result<(Vec<u8>, &'static str), String> {
        let parser = spargebra::SparqlParser::new().with_base_iri(&soul.base).map_err(|e| e.to_string())?;
        let mut query = parser.parse_query(&format!("{PROLOGUE}{text}")).map_err(|e| format!("SPARQL error: {e}"))?;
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
