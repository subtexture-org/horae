//! Per-model picture sizes. A caller names an aspect (`square`, `portrait`,
//! `landscape`, or any other name the config gives); horaed turns it into the
//! size that model renders at, from the config table `[sizes."<model>"]`.
//! A size is `"<width>x<height>"` in pixels, or, for Gemini models, an aspect
//! ratio such as `"4:5"`.
//!
//! The aspect is resolved when the item renders, not when it is queued, so a
//! size changed in the config applies to work already waiting. An item that
//! carries its own width and height and no aspect renders at those.

use std::collections::BTreeMap;

/// Model id to (aspect name to size).
pub type Sizes = BTreeMap<String, BTreeMap<String, String>>;

/// One configured size.
#[derive(Debug, PartialEq)]
pub enum Shape {
    Pixels(u64, u64),
    Ratio(String),
}

/// `"1664x2048"` or `"4:5"`; anything else is not a size.
pub fn parse(v: &str) -> Option<Shape> {
    let num = |s: &str| s.trim().parse::<u64>().ok().filter(|n| *n > 0);
    if let Some((w, h)) = v.split_once('x') {
        return Some(Shape::Pixels(num(w)?, num(h)?));
    }
    let (a, b) = v.split_once(':')?;
    num(a)?;
    num(b)?;
    Some(Shape::Ratio(v.trim().to_string()))
}

/// Checks every configured size at start: each must parse, and only a model
/// served by the `gemini` kind may use a ratio.
pub fn validate(sizes: &Sizes, cloud_models: &BTreeMap<String, String>) -> Result<(), String> {
    for (model, table) in sizes {
        for (aspect, v) in table {
            match parse(v) {
                None => return Err(format!("sizes.{model:?}.{aspect}: {v:?} is not \"<width>x<height>\" or \"<a>:<b>\"")),
                Some(Shape::Ratio(_)) if cloud_models.get(model).map(String::as_str) != Some("gemini") =>
                    return Err(format!("sizes.{model:?}.{aspect}: {v:?} is a ratio; only gemini models take one, others need \"<width>x<height>\"")),
                Some(_) => {}
            }
        }
    }
    Ok(())
}

/// Refuses an aspect this model has no size for, naming the ones it has.
pub fn check(sizes: &Sizes, model: &str, aspect: &str) -> Result<(), String> {
    let Some(table) = sizes.get(model) else {
        return Err(format!("model {model:?} has no sizes configured, so it takes no aspect"));
    };
    if table.contains_key(aspect) {
        return Ok(());
    }
    let known: Vec<&str> = table.keys().map(String::as_str).collect();
    Err(format!("unknown aspect {aspect:?} for model {model:?}; it has: {}", known.join(", ")))
}

/// Sets the size an item renders at from its `aspect`: width and height in
/// its settings, or `aspectRatio` for a ratio. An item without an aspect is
/// left as it is.
pub fn apply(sizes: &Sizes, model: &str, payload: &mut serde_json::Value) -> Result<(), String> {
    let Some(aspect) = payload.get("aspect").and_then(|v| v.as_str()).filter(|a| !a.is_empty()).map(String::from) else {
        return Ok(());
    };
    check(sizes, model, &aspect)?;
    match parse(&sizes[model][&aspect]) {
        Some(Shape::Pixels(w, h)) => {
            if !payload.get("settings").is_some_and(|s| s.is_object()) {
                payload["settings"] = serde_json::json!({});
            }
            payload["settings"]["width"] = w.into();
            payload["settings"]["height"] = h.into();
        }
        Some(Shape::Ratio(r)) => payload["aspectRatio"] = r.into(),
        None => return Err(format!("sizes.{model:?}.{aspect} is not a size")),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sizes() -> Sizes {
        let mut s = Sizes::new();
        s.entry("krea2".into()).or_default().insert("portrait".into(), "1664x2048".into());
        s.entry("gem".into()).or_default().insert("portrait".into(), "4:5".into());
        s
    }

    #[test]
    fn parses_pixels_and_ratios_only() {
        assert_eq!(parse("1664x2048"), Some(Shape::Pixels(1664, 2048)));
        assert_eq!(parse("4:5"), Some(Shape::Ratio("4:5".into())));
        assert_eq!(parse("big"), None);
        assert_eq!(parse("0x10"), None);
    }

    #[test]
    fn a_ratio_is_only_for_gemini() {
        let mut cloud = BTreeMap::new();
        assert!(validate(&sizes(), &cloud).is_err());
        cloud.insert("gem".to_string(), "gemini".to_string());
        assert!(validate(&sizes(), &cloud).is_ok());
    }

    #[test]
    fn apply_sets_pixels_or_ratio_and_refuses_unknown() {
        let mut p = serde_json::json!({ "prompt": "x", "aspect": "portrait", "settings": { "width": 1, "height": 1, "steps": 8 } });
        apply(&sizes(), "krea2", &mut p).unwrap();
        assert_eq!((p["settings"]["width"].as_u64(), p["settings"]["height"].as_u64()), (Some(1664), Some(2048)));
        assert_eq!(p["settings"]["steps"], 8);
        let mut g = serde_json::json!({ "prompt": "x", "aspect": "portrait" });
        apply(&sizes(), "gem", &mut g).unwrap();
        assert_eq!(g["aspectRatio"], "4:5");
        let mut bad = serde_json::json!({ "prompt": "x", "aspect": "wide" });
        assert!(apply(&sizes(), "krea2", &mut bad).unwrap_err().contains("it has: portrait"));
        let mut raw = serde_json::json!({ "prompt": "x", "settings": { "width": 5, "height": 6 } });
        apply(&sizes(), "krea2", &mut raw).unwrap();
        assert_eq!(raw["settings"]["width"], 5);
    }
}
