//! One queue item: the file is the record, the graph mirrors it.
//!
//! Field names are the ontology's (ontology/horae.ttl), so the JSON
//! file and the graph say the same thing in the same words.

use chrono::{DateTime, FixedOffset, Local};
use oxigraph::model::vocab::{rdf, xsd};
use oxigraph::model::{GraphName, Literal, NamedNode, Quad};
use rand::Rng;
use serde::{Deserialize, Serialize};

pub const HORAE: &str = "https://subtexture.org/ontology/horae/";

macro_rules! value_enum {
    ($name:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        #[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, utoipa::ToSchema)]
        pub enum $name { $(#[serde(rename = $text)] $variant),+ }
        impl $name {
            pub fn as_str(self) -> &'static str { match self { $(Self::$variant => $text),+ } }
        }
    };
}

value_enum!(Process { Image => "image", Clip => "clip", Dream => "dream" });
value_enum!(Status { Queued => "queued", Running => "running", Completed => "completed", Failed => "failed", Cancelled => "cancelled" });
value_enum!(Step { Compose => "compose", Render => "render", Deliver => "deliver" });
value_enum!(Origin { Direct => "direct", Conversational => "conversational", Chevron => "chevron", Import => "import" });

/// One queue item, as every route answers it and as its file holds it.
#[derive(Serialize, Deserialize, Clone, Debug, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct QueueItem {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub created_date: DateTime<FixedOffset>,
    pub updated_date: DateTime<FixedOffset>,
    /// Short addresses, `copia/Moment/x`, read against the store's base.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related_to_id: Vec<String>,
    pub process: Process,
    pub origin: Origin,
    pub status: Status,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<Step>,
    #[serde(default = "default_priority")]
    pub priority: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_date: Option<DateTime<FixedOffset>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_by: Option<String>,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// What the work is made from (see ImagePayload and ClipPayload), plus
    /// what horaed records as it goes: spool, delivered, comfyJob, comfyFiles,
    /// renderedOn, renderModel, tokenRefused, requestedBy, requestedThrough.
    #[serde(default)]
    #[schema(value_type = Object)]
    pub payload: serde_json::Value,
}

/// The lane of an item that names none: asked for now, not urgent, not bulk.
pub const DEFAULT_PRIORITY: i64 = 1;

fn default_priority() -> i64 { DEFAULT_PRIORITY }

pub fn now() -> DateTime<FixedOffset> {
    Local::now().fixed_offset()
}

/// Twelve lowercase letters and digits, the shape of a copia momentId.
pub fn new_id() -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut rng = rand::thread_rng();
    (0..12).map(|_| ALPHABET[rng.gen_range(0..ALPHABET.len())] as char).collect()
}

/// `<copia/Moment/x>`, `copia/Moment/x` or a full address, as a full address.
pub fn resolve(base: &str, reference: &str) -> String {
    let bare = reference.trim().trim_start_matches('<').trim_end_matches('>');
    if bare.starts_with("http://") || bare.starts_with("https://") {
        bare.to_string()
    } else {
        format!("{base}{}", bare.trim_start_matches('/'))
    }
}

fn term(local: &str) -> NamedNode {
    NamedNode::new_unchecked(format!("{HORAE}{local}"))
}

fn date(value: &DateTime<FixedOffset>) -> Literal {
    Literal::new_typed_literal(value.to_rfc3339(), xsd::DATE_TIME)
}

fn text(value: &str) -> Literal {
    Literal::new_simple_literal(value)
}

fn integer(value: i64) -> Literal {
    Literal::new_typed_literal(value.to_string(), xsd::INTEGER)
}

/// The model an image renders with when its payload names none.
pub const DEFAULT_MODEL: &str = "krea2";

impl QueueItem {
    /// The model this item renders with: `payload.model`, else krea2.
    pub fn model(&self) -> &str {
        self.payload.get("model").and_then(|v| v.as_str()).filter(|m| !m.is_empty()).unwrap_or(DEFAULT_MODEL)
    }

    pub fn subject(&self, base: &str) -> NamedNode {
        NamedNode::new_unchecked(format!("{base}horae/QueueItem/{}", self.id))
    }

    /// Every statement the graph holds about this item, in `graph`.
    pub fn quads(&self, base: &str, graph: &GraphName) -> Vec<Quad> {
        let s = self.subject(base);
        let mut out = Vec::new();
        let mut add = |p: NamedNode, o: oxigraph::model::Term| {
            out.push(Quad::new(s.clone(), p, o, graph.clone()));
        };
        add(rdf::TYPE.into_owned(), term("QueueItem").into());
        add(term("id"), s.clone().into());
        if let Some(t) = &self.title { add(term("title"), text(t).into()); }
        if let Some(d) = &self.description { add(term("description"), text(d).into()); }
        add(term("createdDate"), date(&self.created_date).into());
        add(term("updatedDate"), date(&self.updated_date).into());
        for r in &self.related_to_id {
            if let Ok(node) = NamedNode::new(resolve(base, r)) {
                add(term("relatedToId"), node.into());
            }
        }
        add(term("process"), text(self.process.as_str()).into());
        add(term("origin"), text(self.origin.as_str()).into());
        add(term("status"), text(self.status.as_str()).into());
        if let Some(step) = self.step { add(term("step"), text(step.as_str()).into()); }
        add(term("priority"), integer(self.priority).into());
        if let Some(c) = &self.claimed_date { add(term("claimedDate"), date(c).into()); }
        if let Some(c) = &self.claimed_by { add(term("claimedBy"), text(c).into()); }
        add(term("attempts"), integer(self.attempts as i64).into());
        if let Some(e) = &self.last_error { add(term("lastError"), text(e).into()); }
        if !self.payload.is_null() {
            add(term("payload"), text(&self.payload.to_string()).into());
        }
        out
    }

    /// Change status and step together, stamping updatedDate.
    pub fn moved(&mut self, status: Status, step: Option<Step>) {
        self.status = status;
        self.step = step;
        if status != Status::Running {
            self.claimed_date = None;
            self.claimed_by = None;
        }
        self.updated_date = now();
    }
}

/// Why a request that would wait at step compose is refused: nothing in
/// horaed composes a prompt yet, so the item would wait for ever.
pub const NO_COMPOSE: &str = "horaed cannot compose a prompt yet (from a conversation or a chevron); send payload.prompt";

/// Where a new item starts: an image or a clip with what it needs, at
/// render. What nothing can work on yet is refused here, so it never waits
/// for ever: an image with no prompt (it would need composing) and a dream.
/// The one rule for every way in (the queue route and a dropped file; the
/// enqueue route keeps to it in its own check).
pub fn first_step(process: Process, payload: &serde_json::Value) -> Result<Option<Step>, String> {
    let has = |k: &str| payload.get(k).and_then(|v| v.as_str()).is_some_and(|v| !v.trim().is_empty());
    match process {
        Process::Image if has("prompt") => Ok(Some(Step::Render)),
        Process::Image if has("conversation") || has("chevron") => Err(NO_COMPOSE.into()),
        Process::Image => Err("an image item needs payload.prompt".into()),
        Process::Clip => match crate::clip::missing(payload) {
            None => Ok(Some(Step::Render)),
            Some(m) => Err(format!("a clip item needs {m}")),
        },
        Process::Dream => Err("horaed cannot run a dream yet".into()),
    }
}

/// The payload keys horaed writes itself as it works. A caller never sets
/// them: one naming files on a render server, a job to wait on or who asked
/// would be believed.
pub const OWN_KEYS: [&str; 10] = ["spool", "delivered", "comfyJob", "comfyFiles", "renderedOn", "renderModel", "drawnFromPrompt", "tokenRefused", "requestedBy", "requestedThrough"];

/// Make a caller's payload safe to keep: horaed's own keys are dropped, and
/// a `momentId` must be an id (it becomes a file name and part of an
/// address).
pub fn clean_payload(payload: &mut serde_json::Value) -> Result<(), String> {
    let Some(obj) = payload.as_object_mut() else { return Ok(()) };
    for k in OWN_KEYS { obj.remove(k); }
    match obj.get("momentId") {
        None | Some(serde_json::Value::Null) => Ok(()),
        Some(serde_json::Value::String(m)) if valid_id(m) => Ok(()),
        Some(_) => Err("payload.momentId must be 1 to 64 of a-z and 0-9".into()),
    }
}

/// An id is 1 to 64 of a-z, 0-9: it is a file name, so nothing else.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}
