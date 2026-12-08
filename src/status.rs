//! What horaed knows about its own recent work, for /horae/health. Everything
//! here is in memory and answered without asking anyone, so the health answer
//! never waits on a render server.
//!
//! Iris reports the clip servers (GET /gen/ltx) but not the picture servers:
//! Forge's state reaches horaed only as the answer to each POST /render. So
//! the picture side of the health answer is the last thing a render said,
//! with its time, never a guess. The clip side is the last list of clip
//! servers the clip workers fetched from Iris (at most 30 s old while they
//! run).
//!
//! The last two hours are kept as 24 five-minute buckets per process, counted
//! since this horaed started.

use crate::item::Process;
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

/// Iris's last answer to GET /gen/ltx: when, and what it said.
type ClipServers = Option<(DateTime<FixedOffset>, Option<serde_json::Value>)>;
static CLIP_SERVERS: Mutex<ClipServers> = Mutex::new(None);

/// Record what Iris said about the clip servers (None: it did not answer).
pub fn clip_servers(answer: Option<serde_json::Value>) {
    *CLIP_SERVERS.lock().unwrap_or_else(|e| e.into_inner()) = Some((crate::item::now(), answer));
}

pub fn last_clip_servers() -> ClipServers {
    CLIP_SERVERS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

const BUCKET_SECS: i64 = 300;
const BUCKETS: usize = 24;

#[derive(Clone, Copy, Default)]
struct Bucket {
    /// Which five minutes this is (unix seconds / 300); a stale slot is reset.
    slot: i64,
    rendered: u32,
    render_ms: u64,
    completed: u32,
    failed: u32,
}

const EMPTY: Bucket = Bucket { slot: 0, rendered: 0, render_ms: 0, completed: 0, failed: 0 };
static IMAGES: Mutex<[Bucket; BUCKETS]> = Mutex::new([EMPTY; BUCKETS]);
static CLIPS: Mutex<[Bucket; BUCKETS]> = Mutex::new([EMPTY; BUCKETS]);
static DREAMS: Mutex<[Bucket; BUCKETS]> = Mutex::new([EMPTY; BUCKETS]);

fn ring(process: Process) -> &'static Mutex<[Bucket; BUCKETS]> {
    match process { Process::Image => &IMAGES, Process::Clip => &CLIPS, Process::Dream => &DREAMS }
}

fn count(process: Process, f: impl FnOnce(&mut Bucket)) {
    let slot = chrono::Utc::now().timestamp().div_euclid(BUCKET_SECS);
    let mut ring = ring(process).lock().unwrap_or_else(|e| e.into_inner());
    let b = &mut ring[slot.rem_euclid(BUCKETS as i64) as usize];
    if b.slot != slot {
        *b = Bucket { slot, ..EMPTY };
    }
    f(b);
}

/// A render came back with its result, `ms` milliseconds after it was sent.
pub fn rendered(process: Process, ms: u64) {
    count(process, |b| { b.rendered += 1; b.render_ms += ms; });
}

/// An item landed in Pan.
pub fn completed(process: Process) {
    count(process, |b| b.completed += 1);
}

/// An item used its last attempt and stopped at failed.
pub fn failed(process: Process) {
    count(process, |b| b.failed += 1);
}

/// The 24 five-minute buckets ending now, oldest first, and the epoch second
/// the oldest one starts at.
fn window(process: Process) -> (i64, Vec<Bucket>) {
    let ring = *ring(process).lock().unwrap_or_else(|e| e.into_inner());
    let now = chrono::Utc::now().timestamp().div_euclid(BUCKET_SECS);
    let first = now - (BUCKETS as i64 - 1);
    let buckets = (first..=now).map(|slot| {
        let b = ring[slot.rem_euclid(BUCKETS as i64) as usize];
        if b.slot == slot { b } else { Bucket { slot, ..EMPTY } }
    }).collect();
    (first * BUCKET_SECS, buckets)
}

fn mean(n: u64, ms: u64) -> Option<u64> {
    if n == 0 { None } else { Some(ms / n) }
}

/// The last two hours for one process: totals, and the 24 five-minute
/// buckets, oldest first.
pub fn last2h(process: Process) -> serde_json::Value {
    let (_, window) = window(process);
    let sum = |f: fn(&Bucket) -> u64| window.iter().map(f).sum::<u64>();
    let buckets: Vec<_> = window.iter().map(|b| serde_json::json!({
        "start": DateTime::from_timestamp(b.slot * BUCKET_SECS, 0).map(|d| d.to_rfc3339()),
        "rendered": b.rendered, "completed": b.completed, "failed": b.failed,
        "meanRenderMs": mean(b.rendered as u64, b.render_ms),
    })).collect();
    serde_json::json!({
        "rendered": sum(|b| b.rendered as u64), "completed": sum(|b| b.completed as u64), "failed": sum(|b| b.failed as u64),
        "meanRenderMs": mean(sum(|b| b.rendered as u64), sum(|b| b.render_ms)),
        "buckets": buckets,
    })
}

/// The shape every Subtexture daemon gives its health panel: processed
/// (here, items landed in Pan) and failed, per five-minute bucket oldest
/// first, and the mean render time.
fn panel(start: i64, window: &[Vec<Bucket>]) -> serde_json::Value {
    let at = |i: usize, f: fn(&Bucket) -> u64| window.iter().map(|w| f(&w[i])).sum::<u64>();
    let processed: Vec<u64> = (0..BUCKETS).map(|i| at(i, |b| b.completed as u64)).collect();
    let failed: Vec<u64> = (0..BUCKETS).map(|i| at(i, |b| b.failed as u64)).collect();
    let rendered: u64 = (0..BUCKETS).map(|i| at(i, |b| b.rendered as u64)).sum();
    let render_ms: u64 = (0..BUCKETS).map(|i| at(i, |b| b.render_ms)).sum();
    serde_json::json!({
        "bucketSeconds": BUCKET_SECS, "bucketStartEpoch": start,
        "processed": processed.iter().sum::<u64>(), "failed": failed.iter().sum::<u64>(),
        "processedBuckets": processed, "failedBuckets": failed,
        "meanMs": mean(rendered, render_ms),
    })
}

/// The top-level last2h of /horae/health: pictures and clips together, and
/// each on its own under byKind.
pub fn last2h_panel() -> serde_json::Value {
    let (start, images) = window(Process::Image);
    let (_, clips) = window(Process::Clip);
    let mut all = panel(start, &[images.clone(), clips.clone()]);
    all["byKind"] = serde_json::json!({
        "images": panel(start, &[images]),
        "clips": panel(start, &[clips]),
    });
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_land_in_the_current_bucket() {
        rendered(Process::Clip, 1000);
        rendered(Process::Clip, 3000);
        completed(Process::Clip);
        failed(Process::Clip);
        let v = last2h(Process::Clip);
        assert_eq!(v["buckets"].as_array().unwrap().len(), BUCKETS);
        assert!(v["rendered"].as_u64().unwrap() >= 2);
        assert!(v["completed"].as_u64().unwrap() >= 1);
        assert!(v["failed"].as_u64().unwrap() >= 1);
        let p = last2h_panel();
        assert_eq!(p["processedBuckets"].as_array().unwrap().len(), BUCKETS);
        assert!(p["byKind"]["clips"]["processed"].as_u64().unwrap() >= 1);
        assert_eq!(p["bucketSeconds"], 300);
    }
}
