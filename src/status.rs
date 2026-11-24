//! What horaed last heard from the render servers, for /horae/health.
//!
//! Iris reports the clip servers (GET /gen/ltx) but not the picture servers:
//! Forge's state reaches horaed only as the answer to each POST /render. So
//! the picture side of the health answer is the last thing a render said,
//! with its time, never a guess (goodlux, 2026-11-23: show what is queued,
//! when the last one rendered, and what servers are up).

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
