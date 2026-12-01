//! What horaed last heard from the render servers, for /horae/health.
//!
//! Which picture servers are up comes from Iris (`gate.rs`); this keeps the
//! last thing a render itself said, with its time, beside it.

use chrono::{DateTime, FixedOffset};
use std::sync::Mutex;

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Answer {
    /// When the picture server gave this answer (RFC 3339).
    pub at: DateTime<FixedOffset>,
    /// True when the render came back with pictures.
    pub ok: bool,
    /// The refusal, when there was one, as the server worded it.
    pub detail: Option<String>,
}

static IMAGE: Mutex<Option<Answer>> = Mutex::new(None);

pub fn image_answer(ok: bool, detail: Option<String>) {
    *IMAGE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Answer { at: crate::item::now(), ok, detail });
}

pub fn last_image_answer() -> Option<Answer> {
    IMAGE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}
