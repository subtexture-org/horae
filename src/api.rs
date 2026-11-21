//! The shapes of what horaed takes and answers, for the interface spec
//! (served at /horae/api-docs/openapi.json, browsable at /horae/swagger-ui).
//!
//! These types document the wire; the handlers in http.rs and pylai.rs are
//! the behaviour. A field here that a handler does not read, or a field a
//! handler reads that is not here, is a bug in one of the two.

use serde::Serialize;
use std::collections::BTreeMap;
use utoipa::ToSchema;

/// Every refusal from the queue routes.
#[derive(Serialize, ToSchema)]
pub struct ErrorBody {
    /// What was wrong, in words, naming the field when a field is the cause.
    #[schema(example = "a clip item needs payload.seed (horaed fills in no value of its own)")]
    pub error: String,
}

/// Every refusal from the Python-shaped enqueue door.
#[derive(Serialize, ToSchema)]
pub struct EnqueueRefusal {
    /// One of enqueue_soul, enqueue_invalid, enqueue_bad_image, enqueue_stage, enqueue_queue.
    #[schema(example = "enqueue_invalid")]
    pub error: String,
    #[schema(example = "origin \"claude-code-share\" mode \"see_only\": see_only requires staged image bytes (image-b64)")]
    pub detail: String,
}

/// The enqueue door's answer.
#[derive(Serialize, ToSchema)]
pub struct EnqueueAnswer {
    /// The new queue item's id (12 lowercase letters and digits).
    #[schema(example = "gydg9qd719pw")]
    pub id: String,
}

/// One store's item counts, by status.
#[derive(Serialize, ToSchema)]
pub struct StoreCounts {
    #[schema(example = "7r1pl3f0rc3")]
    pub org: String,
    #[schema(example = "s3lk13")]
    pub store: String,
    /// Items per status (queued, running, completed, failed, cancelled); a status with none is left out.
    pub counts: BTreeMap<String, usize>,
}

#[derive(Serialize, ToSchema)]
pub struct HealthResponse {
    #[schema(example = "horaed")]
    pub service: String,
    pub version: String,
    /// When this horaed started (RFC 3339).
    pub started: String,
    pub stores: Vec<StoreCounts>,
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
    /// When horaed loaded the store (RFC 3339).
    pub loaded: String,
    /// Items held.
    pub items: usize,
}

#[derive(Serialize, ToSchema)]
pub struct StoreInfo {
    #[schema(example = "7r1pl3f0rc3")]
    pub org: String,
    #[schema(example = "s3lk13")]
    pub store: String,
    /// The store's address space.
    #[schema(example = "https://repolex.ai/7r1pl3f0rc3/s3lk13/")]
    pub base: String,
    /// The soul folder the queue lives in.
    pub folder: String,
    pub as_of: AsOf,
}

#[derive(Serialize, ToSchema)]
pub struct QueueList {
    /// The moment this list was taken; pass it back as `since` for the next poll.
    pub snapshot: String,
    #[schema(example = "7r1pl3f0rc3/s3lk13")]
    pub store: String,
    pub items: Vec<crate::item::QueueItem>,
}

/// `payload` of a new item with `"process": "image"`. Send `prompt` (the
/// picture renders from it) or `conversation` (the item waits at step
/// compose; horaed does not compose yet).
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImagePayload {
    /// The prompt, sent to the picture server verbatim.
    pub prompt: Option<String>,
    /// Conversation text to compose a prompt from (instead of `prompt`).
    pub conversation: Option<String>,
    /// Render settings passed to Iris's /render as they are (sdapi txt2img fields:
    /// width, height, steps, cfg_scale, seed, subseed, sampler_name, batch_size, ...).
    /// horaed sets only `prompt` in them.
    #[schema(value_type = Object)]
    pub settings: Option<serde_json::Value>,
    /// How many pictures, 1 to 4. Without it, batch_size × n_iter from `settings`.
    pub image_count: Option<u32>,
    /// The Pan ImageSet the pictures join.
    #[schema(example = "my-set")]
    pub set_id: Option<String>,
}

/// `payload` of a new item with `"process": "clip"`. Every field except
/// `setId` is required; horaed fills in none and does not resize or measure
/// the still. A missing field, or a ratio not listed, is refused naming it.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ClipPayload {
    /// The motion prompt, sent to LTX verbatim.
    #[schema(example = "She turns toward the window. The camera is fixed.")]
    pub prompt: String,
    /// The start still in Pan: a bare id or `<pan/Image/{id}>`. Uploaded unchanged;
    /// LTX's workflow centre-crops a still of another ratio to the clip's.
    #[schema(example = "<pan/Image/gtoquhei>")]
    pub start_image: String,
    /// One of the ratios LTX's ResolutionSelector sizes correctly.
    #[schema(example = "3:4")]
    pub aspect_ratio: AspectRatio,
    /// The clip's size; ResolutionSelector turns ratio and megapixels into width and height.
    #[schema(example = 2.1)]
    pub megapixels: f64,
    /// Clip length in seconds.
    #[schema(example = 12)]
    pub seconds: i64,
    /// The noise seed.
    #[schema(example = 216)]
    pub seed: i64,
    /// How strongly the still holds the clip, 0 to 1 (LTX image-to-video strength).
    #[schema(example = 0.8)]
    pub strength: f64,
    /// LTXVPreprocess img_compression for the still.
    #[schema(example = 35)]
    pub img_compression: i64,
    /// The Pan VideoSet the clip joins.
    #[schema(example = "my-film")]
    pub set_id: Option<String>,
}

/// The aspect ratios a clip may ask for (clip::RATIOS).
#[derive(Serialize, ToSchema)]
pub enum AspectRatio {
    #[serde(rename = "1:1")] Square,
    #[serde(rename = "2:3")] PortraitPhoto,
    #[serde(rename = "3:2")] Photo,
    #[serde(rename = "3:4")] PortraitStandard,
    #[serde(rename = "4:3")] Standard,
    #[serde(rename = "9:16")] PortraitWidescreen,
    #[serde(rename = "16:9")] Widescreen,
    #[serde(rename = "21:9")] Ultrawide,
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_spec_lists_every_clip_ratio_horaed_takes() {
        let schema = serde_json::to_value(<super::AspectRatio as utoipa::PartialSchema>::schema()).unwrap();
        let listed: Vec<String> = schema["enum"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
        let taken: Vec<String> = crate::clip::RATIOS.iter().map(|(k, _)| k.to_string()).collect();
        assert_eq!(listed, taken);
    }

    #[test]
    fn the_spec_lists_every_clip_field_horaed_requires() {
        let schema = serde_json::to_value(<super::ClipPayload as utoipa::PartialSchema>::schema()).unwrap();
        for k in crate::clip::REQUIRED {
            assert!(schema["properties"].get(k).is_some(), "{k} missing from ClipPayload");
            assert!(schema["required"].as_array().unwrap().iter().any(|v| v == k), "{k} not required in ClipPayload");
        }
    }
}
