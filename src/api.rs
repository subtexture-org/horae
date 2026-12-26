//! The shapes of what horaed takes and answers, for the interface spec
//! (served at /horae/api-docs/openapi.json, browsable at /horae/swagger-ui).
//!
//! These types document the wire; the handlers in http.rs and enqueue.rs are
//! the behaviour. A field here that a handler does not read, or a field a
//! handler reads that is not here, is a bug in one of the two.

use serde::Serialize;
use std::collections::BTreeMap;
use utoipa::ToSchema;

/// Every refusal from the queue routes.
#[derive(Serialize, ToSchema)]
pub struct ErrorBody {
    /// What was wrong, in words, naming the field when a field is the cause.
    #[schema(example = "a clip item needs payload.startImage")]
    pub error: String,
}

/// Every refusal from the enqueue door.
#[derive(Serialize, ToSchema)]
pub struct EnqueueRefusal {
    /// One of enqueue_soul, enqueue_invalid, enqueue_bad_image, enqueue_stage, enqueue_queue.
    #[schema(example = "enqueue_invalid")]
    pub error: String,
    #[schema(example = "origin \"import\" mode \"see_only\": see_only requires staged image bytes (image-b64)")]
    pub detail: String,
}

/// The enqueue door's answer.
#[derive(Serialize, ToSchema)]
pub struct EnqueueAnswer {
    /// The new queue item's id (12 lowercase letters and digits).
    #[schema(example = "abc123def456")]
    pub id: String,
}

/// One store's item counts, by status.
#[derive(Serialize, ToSchema)]
pub struct StoreCounts {
    #[schema(example = "example-squad")]
    pub org: String,
    #[schema(example = "alice")]
    pub store: String,
    /// Items per status (queued, running, completed, failed, cancelled); a status with none is left out.
    pub counts: BTreeMap<String, usize>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct HealthResponse {
    pub ok: bool,
    #[schema(example = "horaed")]
    pub service: String,
    pub version: String,
    pub port: u16,
    /// When this horaed started (RFC 3339).
    pub started: String,
    /// When this horaed started (RFC 3339), standard daemon field name.
    pub started_at: String,
    /// Active authorization mode (`permissive` or `enforced`).
    pub auth_mode: String,
    /// Requests let through in permissive mode that enforced mode would have refused.
    pub would_refuse: u64,
    /// Age in seconds of the oldest queued or running item at step `render` or
    /// `deliver` (excluding parked `compose` items); null when nothing active waits.
    pub oldest_waiting_secs: Option<i64>,
    /// Most recent upstream answers from Iris (`irisRender` and `irisClips`).
    #[schema(value_type = Object)]
    pub upstream_last_answer: serde_json::Value,
    pub images: Work,
    pub clips: Work,
    /// Both processes together in the shared health-panel shape: bucketSeconds,
    /// bucketStartEpoch, processed (landed in Pan), failed, processedBuckets and
    /// failedBuckets (24, oldest first), meanMs (render), and byKind {images, clips}.
    #[schema(value_type = Object)]
    pub last2h: serde_json::Value,
    pub image_servers: ImageServers,
    pub clip_servers: ClipServers,
    pub stores: Vec<StoreCounts>,
}

/// One process across every store.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Work {
    /// Items waiting or running, all steps.
    pub queued: usize,
    /// The same, by step (compose, render, deliver).
    pub queued_by_step: BTreeMap<String, usize>,
    /// When the last item completed, i.e. landed in Pan (RFC 3339), or null.
    pub last_completed: Option<String>,
    /// The last two hours since this horaed started: rendered, completed,
    /// failed and meanRenderMs in total, and the same in 24 five-minute
    /// buckets (oldest first, each with its start).
    #[schema(value_type = Object)]
    pub last2h: serde_json::Value,
}

/// Iris lists no picture servers, so this is the last answer a render got.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImageServers {
    pub note: String,
    /// {at, ok, detail}: when, whether pictures came back, the refusal if any. Null until the first render since start.
    #[schema(value_type = Option<Object>)]
    pub last_answer: Option<serde_json::Value>,
}

/// From Iris GET /gen/ltx.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ClipServers {
    pub available: usize,
    pub up: Vec<String>,
    pub known: Vec<String>,
    /// When the clip workers last asked Iris (RFC 3339), or null before the first ask.
    pub as_of: Option<String>,
    pub source: String,
}

#[derive(Serialize, ToSchema)]
pub struct ImageModels {
    /// The model an image renders with when none is named.
    #[schema(example = "krea2")]
    pub default: String,
    /// Every accepted model, the default first.
    pub models: Vec<ImageModel>,
}

#[derive(Serialize, ToSchema)]
pub struct ImageModel {
    #[schema(example = "krea2")]
    pub id: String,
    /// Each aspect ratio the model takes and the exact pixels it renders.
    #[schema(value_type = Object, example = json!({"1:1": {"width": 1856, "height": 1856}, "4:5": {"width": 1664, "height": 2048}}))]
    pub sizes: serde_json::Value,
}

#[derive(Serialize, ToSchema)]
pub struct WhoAmI {
    /// The identity provider horaed checks tokens against.
    pub identity: String,
    /// The caller the token names, or null when no token was sent.
    pub caller: Option<String>,
    /// The agent acting for the caller, when the token names one.
    pub actor: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct AsOf {
    /// When horaed opened the store and read its files (RFC 3339).
    pub loaded: String,
    /// Items held.
    pub items: usize,
}

#[derive(Serialize, ToSchema)]
pub struct StoreInfo {
    #[schema(example = "example-squad")]
    pub org: String,
    #[schema(example = "alice")]
    pub store: String,
    /// The store's address space.
    #[schema(example = "https://subtexture.org/example-squad/alice/")]
    pub base: String,
    /// The soul folder the queue lives in; omitted when the caller may not read the store.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    pub as_of: AsOf,
    /// Named-graph access descriptors for this store.
    #[schema(value_type = Vec<Object>)]
    pub graphs: Vec<serde_json::Value>,
}

#[derive(Serialize, ToSchema)]
pub struct QueueList {
    /// The moment this list was taken; pass it back as `since` for the next poll.
    pub snapshot: String,
    #[schema(example = "example-squad/alice")]
    pub store: String,
    pub items: Vec<crate::item::QueueItem>,
}

/// `payload` of a new item with `"process": "image"`. Send `prompt`: the
/// picture renders from it. horaed does not compose a prompt yet, so a
/// payload with only `conversation` or `chevron` is refused.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImagePayload {
    /// The prompt, sent to the picture server verbatim.
    pub prompt: Option<String>,
    /// The Moment the picture belongs to, 1 to 64 of a-z and 0-9; the item's own id when not sent.
    pub moment_id: Option<String>,
    /// The chevron the prompt was written from, kept with the picture verbatim.
    pub chevron: Option<String>,
    /// Which of copia's origins the picture carries (for example `direct-prompt`, `import`); from the item's origin when not sent.
    pub copia_origin: Option<String>,
    /// The image model: `krea2` when not sent, else one of horaed's configured
    /// cloud models (rendered through Iris and Arke, on their own workers).
    /// An unknown name is refused.
    pub model: Option<String>,
    /// Render settings passed to Iris's /render as they are (sdapi txt2img fields:
    /// width, height, steps, cfg_scale, seed, subseed, sampler_name, batch_size, ...).
    /// horaed sets `prompt` in them, `batch_size` when `imageCount` is sent,
    /// and `reference_b64` and `denoising_strength` for image-to-image.
    #[schema(value_type = Object)]
    pub settings: Option<serde_json::Value>,
    /// How many pictures, 1 to 4 (a larger number is taken as 4). Without it, batch_size × n_iter from `settings`.
    pub image_count: Option<u32>,
    /// The Pan ImageSet the pictures join.
    #[schema(example = "my-set")]
    pub set_id: Option<String>,
    /// More Pan ImageSets the pictures join, as bare names.
    pub set_ids: Option<Vec<String>>,
    /// image-to-image: the start picture's Pan id (bare or `<pan/Image/{id}>`). horaed reads it
    /// from Pan, sends it to Iris's /render as reference_b64, and links the new pictures to it.
    #[schema(example = "<pan/Image/abcd1234>")]
    pub start_image: Option<String>,
    /// How far image-to-image moves from the start picture, 0 to 1, sent to Iris as
    /// denoising_strength; forge's default when not sent.
    pub denoising_strength: Option<f64>,
}

/// `payload` of a new item with `"process": "clip"`. Send the start still's
/// Pan id, not a picture. horaed reads the still from Pan, uploads it as it is,
/// and posts the workflow in workflows/image-to-video.json with four inputs
/// set: the prompt, the still, the seed, and the LTX ratio nearest the still
/// (1:1, 2:3, 3:2, 3:4, 4:3, 9:16, 16:9, 21:9). The workflow sizes and
/// centre-crops the still in both stages and holds everything else (12 s,
/// 2.1 MP, strength 0.8, img_compression 35, 24 fps). A missing required field
/// is refused naming it.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ClipPayload {
    /// The motion prompt, sent to LTX verbatim.
    #[schema(example = "She turns toward the window. The camera is fixed.")]
    pub prompt: String,
    /// The start still in Pan: a bare id or `<pan/Image/{id}>`.
    #[schema(example = "<pan/Image/abcd1234>")]
    pub start_image: String,
    /// The noise seed; 42 when not sent.
    #[schema(example = 42)]
    pub seed: Option<i64>,
    /// The Pan VideoSet the clip joins.
    #[schema(example = "my-film")]
    pub set_id: Option<String>,
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_spec_lists_every_clip_field_horaed_requires() {
        let schema = serde_json::to_value(<super::ClipPayload as utoipa::PartialSchema>::schema()).unwrap();
        for k in crate::clip::REQUIRED {
            assert!(schema["properties"].get(k).is_some(), "{k} missing from ClipPayload");
            assert!(schema["required"].as_array().unwrap().iter().any(|v| v == k), "{k} not required in ClipPayload");
        }
    }
}
