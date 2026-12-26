//! What Horae writes inside each picture before pand gets it: an XMP packet
//! (an `iTXt` PNG chunk, keyword `XML:com.adobe.xmp`) holding two RDF
//! descriptions.
//!
//! The Moment (`rdf:about` its full IRI): `copia:origin`, `copia:chevronString`.
//! The image (`rdf:about=""`, which pand resolves to the media object):
//! `pan:relatedToId` (one per join, the Moment first), `pan:mediaCreatedDate`,
//! `pan:renderRequestDate`, `pan:renderModel` (the exact model that rendered
//! it, as the render server named it; left out when unknown), `pan:renderPrompt`
//! (the prompt exactly as sent, for every model), and
//! `pan:punctumSteered` (an `xsd:boolean`, true only when the render's
//! settings switch the Punctum Steer script on). pand
//! drops any pan field it does not accept from a producer.
//!
//! Left out on purpose: every render setting. The renderer already wrote them
//! into the same file's `parameters` chunk, and a second copy could disagree.
//! An absent field emits no element, never an empty one.
//!
//! The stamp is additive: one chunk inserted before the first IDAT, every
//! other chunk byte for byte where it was. An existing XMP chunk is replaced.

use crate::item::{Origin, QueueItem};
use chrono::{DateTime, FixedOffset};

pub const COPIA_NS: &str = "https://subtexture.org/ontology/copia/";
pub const PAN_NS: &str = "https://subtexture.org/ontology/pan/";
const RDF_NS: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
/// Moments' global address space: pand stores a Moment under this full form.
pub const COPIA_BASE: &str = "https://subtexture.org/copia/";

const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";
const XMP_KEYWORD: &[u8] = b"XML:com.adobe.xmp";
const PACKET_HEAD: &str = "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n  <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n";
const PACKET_TAIL: &str = "\n  </rdf:RDF>\n</x:xmpmeta>\n<?xpacket end=\"w\"?>";

pub fn moment_iri(token: &str) -> String {
    format!("{COPIA_BASE}Moment/{token}")
}

/// The Moment ids for one item's pictures. One picture keeps the bare id;
/// several get `-{n}-{total}`, so a part reads as "one of four" on sight.
pub fn moment_ids(base: &str, count: usize) -> Vec<String> {
    if count <= 1 { vec![base.to_string()] } else { (1..=count).map(|n| format!("{base}-{n}-{count}")).collect() }
}

/// copia:origin's declared values. One the payload names (`copiaOrigin`)
/// wins when it is declared; otherwise the item's own origin, in copia's word.
const COPIA_ORIGINS: &[&str] = &[
    "conversational", "conversational-private", "nocturne", "dream", "ui-request", "direct-prompt",
    "direct-chevron", "direct-raw", "composed-chevron", "composed-prompt", "claude-code-share", "import",
];

fn copia_origin(item: &QueueItem) -> String {
    if let Some(o) = item.payload.get("copiaOrigin").and_then(|v| v.as_str()).filter(|o| COPIA_ORIGINS.contains(o)) {
        return o.to_string();
    }
    (match item.origin {
        Origin::Direct => "direct-prompt",
        Origin::Conversational => "conversational",
        Origin::Chevron => "direct-chevron",
        Origin::Import => "import",
    }).to_string()
}

/// XML text: escaped, and with the control characters XML 1.0 forbids
/// removed (one ESC byte from a pasted ANSI colour code would make pand
/// refuse the whole file).
fn xml_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            // A bare CR would be read back as LF; the reference keeps it.
            '\r' => out.push_str("&#13;"),
            // Characters XML 1.0 cannot carry are left out, so the packet stays valid.
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n') => {}
            '\u{FFFE}' | '\u{FFFF}' => {}
            c => out.push(c),
        }
    }
    out
}

fn literal(prop: &str, value: &str) -> String {
    format!("    <{prop}>{}</{prop}>", xml_text(value))
}

/// RFC3339, local time with its zone, to the second: the form pand takes.
pub fn pan_date(d: &DateTime<FixedOffset>) -> String {
    d.format("%Y-%m-%dT%H:%M:%S%:z").to_string()
}

const XSD_BOOLEAN: &str = "http://www.w3.org/2001/XMLSchema#boolean";

/// Whether the render ran with the Punctum Steer script switched on: its
/// first argument in the settings' `alwayson_scripts` is `true`. Every other
/// render, with or without the script, is stamped `false`.
fn punctum_steered(item: &QueueItem) -> bool {
    item.payload.pointer("/settings/alwayson_scripts/Punctum Steer/args/0")
        .and_then(|v| v.as_bool()).unwrap_or(false)
}

/// The two descriptions for one picture of `item`, as root-level RDF/XML.
pub fn build(item: &QueueItem, moment: &str, media_created: &DateTime<FixedOffset>) -> String {
    let mut lines = vec![format!(
        "  <rdf:Description rdf:about=\"{}\" xmlns:rdf=\"{RDF_NS}\" xmlns:copia=\"{COPIA_NS}\">",
        xml_text(&moment_iri(moment)))];
    lines.push(literal("copia:origin", &copia_origin(item)));
    if let Some(c) = item.payload.get("chevron").and_then(|v| v.as_str()).filter(|c| !c.is_empty()) {
        lines.push(literal("copia:chevronString", c)); // verbatim, no trimming
    }
    lines.push("  </rdf:Description>".into());

    // Joins, bracket form: the Moment, the set (pand's own ImageSet), then
    // every reference the item carries.
    let mut joins = vec![format!("<copia/Moment/{moment}>")];
    if let Some(set) = item.payload.get("setId").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
        joins.push(format!("<pan/ImageSet/{set}>"));
    }
    if let Some(src) = item.payload.get("startImage").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
        joins.push(format!("<pan/Image/{}>", crate::clip::still_id(src)));
    }
    for set in item.payload.get("setIds").and_then(|v| v.as_array()).into_iter().flatten()
        .filter_map(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
        let b = format!("<pan/ImageSet/{set}>");
        if !joins.contains(&b) { joins.push(b); }
    }
    for r in &item.related_to_id {
        let b = format!("<{}>", r.trim_start_matches('<').trim_end_matches('>'));
        if !joins.contains(&b) { joins.push(b); }
    }
    lines.push(format!("  <rdf:Description rdf:about=\"\" xmlns:rdf=\"{RDF_NS}\" xmlns:pan=\"{PAN_NS}\">"));
    for j in &joins { lines.push(literal("pan:relatedToId", j)); }
    lines.push(literal("pan:mediaCreatedDate", &pan_date(media_created)));
    lines.push(literal("pan:renderRequestDate", &pan_date(&item.created_date)));
    if let Some(m) = item.payload.get("renderModel").and_then(|v| v.as_str()).filter(|m| !m.is_empty()) {
        lines.push(literal("pan:renderModel", m));
    }
    // The prompt exactly as sent to the renderer, for every model: cloud
    // renders carry no request record of their own.
    if let Some(p) = item.payload.get("prompt").and_then(|v| v.as_str()).filter(|p| !p.is_empty()) {
        lines.push(literal("pan:renderPrompt", p)); // verbatim, no trimming
    }
    lines.push(format!(
        "    <pan:punctumSteered rdf:datatype=\"{XSD_BOOLEAN}\">{}</pan:punctumSteered>",
        punctum_steered(item)));
    lines.push("  </rdf:Description>".into());
    lines.join("\n")
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 { crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 }; }
    }
    !crc
}

fn chunk(kind: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 12);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    let mut body = kind.to_vec();
    body.extend_from_slice(payload);
    out.extend_from_slice(&crc32(&body).to_be_bytes());
    out
}

/// The PNG with one XMP chunk carrying `descriptions`, before the first IDAT.
pub fn stamp(png: &[u8], descriptions: &str) -> Result<Vec<u8>, String> {
    if !png.starts_with(PNG_MAGIC) {
        return Err("not a PNG, refusing to stamp".into());
    }
    let mut text = XMP_KEYWORD.to_vec();
    text.extend_from_slice(b"\x00\x00\x00\x00\x00"); // keyword end, no compression, method, no language, no translation
    text.extend_from_slice(format!("{PACKET_HEAD}{descriptions}{PACKET_TAIL}").as_bytes());
    let xmp = chunk(b"iTXt", &text);

    let mut out = png[..8].to_vec();
    let mut inserted = false;
    let mut at = 8;
    while at < png.len() {
        if at + 8 > png.len() { return Err("truncated chunk header".into()); }
        let len = u32::from_be_bytes(png[at..at + 4].try_into().unwrap()) as usize;
        let kind = &png[at + 4..at + 8];
        let end = at + 12 + len;
        if end > png.len() { return Err(format!("chunk {} runs past the end of the file", String::from_utf8_lossy(kind))); }
        let payload = &png[at + 8..at + 8 + len];
        let mut old_xmp = XMP_KEYWORD.to_vec();
        old_xmp.push(0);
        if kind == b"iTXt" && payload.starts_with(&old_xmp) {
            at = end; // the new packet replaces the old one
            continue;
        }
        if kind == b"IDAT" && !inserted {
            out.extend_from_slice(&xmp);
            inserted = true;
        }
        out.extend_from_slice(&png[at..end]);
        at = end;
    }
    if !inserted { return Err("no IDAT chunk, this is not an image".into()); }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn crc_matches_the_png_reference() {
        // IEND's CRC is fixed: AE 42 60 82.
        assert_eq!(super::crc32(b"IEND"), 0xAE42_6082);
    }

    fn item(payload: serde_json::Value) -> crate::item::QueueItem {
        let now = chrono::Utc::now().fixed_offset();
        crate::item::QueueItem {
            id: "x".into(), title: None, description: None, created_date: now, updated_date: now,
            related_to_id: vec![], process: crate::item::Process::Image, origin: crate::item::Origin::Import,
            status: crate::item::Status::Queued, step: None, priority: 1,
            claimed_date: None, claimed_by: None, attempts: 0, last_error: None, payload,
        }
    }

    #[test]
    fn the_render_model_is_stamped_only_when_known() {
        let at = chrono::Utc::now().fixed_offset();
        let with = super::build(&item(serde_json::json!({ "renderModel": "a_checkpoint_v2" })), "m", &at);
        assert!(with.contains("<pan:renderModel>a_checkpoint_v2</pan:renderModel>"), "{with}");
        let without = super::build(&item(serde_json::json!({})), "m", &at);
        assert!(!without.contains("renderModel"));
    }

    #[test]
    fn prompt_is_stamped_verbatim() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00+00:00").unwrap();
        let prompt = "  a <red> fox & \"hen\"\r\nin snow, 雪の狐\u{7}  ";
        let with = super::build(&item(serde_json::json!({ "prompt": prompt })), "m", &at);
        assert!(with.contains("<pan:renderPrompt>  a &lt;red&gt; fox &amp; &quot;hen&quot;&#13;\nin snow, 雪の狐  </pan:renderPrompt>"), "{with}");
        let without = super::build(&item(serde_json::json!({})), "m", &at);
        assert!(!without.contains("renderPrompt"));
    }

    fn steered(payload: serde_json::Value) -> String {
        let xmp = super::build(&item(payload), "m", &chrono::Utc::now().fixed_offset());
        let line = xmp.lines().find(|l| l.contains("pan:punctumSteered")).expect("stamped").trim().to_string();
        assert!(line.contains("XMLSchema#boolean"), "typed: {line}");
        line
    }

    #[test]
    fn steered_when_the_script_is_switched_on() {
        let on = serde_json::json!({"prompt": "p", "settings": {"alwayson_scripts":
            {"Punctum Steer": {"args": [true, "judge", 0.5]}}}});
        assert!(steered(on).contains(">true<"));
    }

    #[test]
    fn not_steered_otherwise() {
        for p in [
            serde_json::json!({"prompt": "p"}),
            serde_json::json!({"prompt": "p", "settings": {"steps": 20}}),
            serde_json::json!({"prompt": "p", "settings": {"alwayson_scripts": {"Other": {"args": [true]}}}}),
            serde_json::json!({"prompt": "p", "settings": {"alwayson_scripts": {"Punctum Steer": {"args": [false]}}}}),
            serde_json::json!({"prompt": "p", "settings": {"alwayson_scripts": {"Punctum Steer": {"args": ["true"]}}}}),
            serde_json::json!({"prompt": "p", "settings": {"alwayson_scripts": {"Punctum Steer": {}}}}),
        ] {
            assert!(steered(p).contains(">false<"));
        }
    }
}
