//! Per-model picture sizes. A caller names an aspect ratio (`"4:5"`, one of
//! `RATIOS`); horaed renders it at that model's configured size, from the
//! config table `[sizes."<model>"]`, where each ratio maps to
//! `"<width>x<height>"` in pixels. Every model is configured the same way;
//! how a cloud API wants the size said is the cloud client's business.
//!
//! The aspect is resolved when the item renders, not when it is queued, so a
//! size changed in the config applies to work already waiting. An item that
//! carries its own width and height and no aspect renders at those.

use std::collections::BTreeMap;

/// Model id to (aspect ratio to "<width>x<height>").
pub type Sizes = BTreeMap<String, BTreeMap<String, String>>;

/// The aspect ratios a caller may name.
pub const RATIOS: [&str; 9] = ["1:1", "2:3", "3:2", "3:4", "4:3", "4:5", "5:4", "9:16", "16:9"];

/// `"1664x2048"` as (width, height); anything else is not a size.
pub fn parse(v: &str) -> Option<(u64, u64)> {
    let num = |s: &str| s.trim().parse::<u64>().ok().filter(|n| *n > 0);
    let (w, h) = v.split_once('x')?;
    Some((num(w)?, num(h)?))
}

/// Checks every configured size at start: each key one of `RATIOS`, each
/// value `"<width>x<height>"`.
pub fn validate(sizes: &Sizes) -> Result<(), String> {
    for (model, table) in sizes {
        for (aspect, v) in table {
            if !RATIOS.contains(&aspect.as_str()) {
                return Err(format!("sizes.{model:?}: {aspect:?} is not an aspect ratio; use one of {}", RATIOS.join(", ")));
            }
            if parse(v).is_none() {
                return Err(format!("sizes.{model:?}.{aspect:?}: {v:?} is not \"<width>x<height>\""));
            }
        }
    }
    Ok(())
}

/// Refuses an aspect this model has no size for, naming the ones it has.
pub fn check(sizes: &Sizes, model: &str, aspect: &str) -> Result<(), String> {
    let table = sizes.get(model);
    if table.is_some_and(|t| t.contains_key(aspect)) {
        return Ok(());
    }
    let known: Vec<&str> = RATIOS.iter().copied().filter(|r| table.is_some_and(|t| t.contains_key(*r))).collect();
    if known.is_empty() {
        return Err(format!("model {model:?} has no sizes configured, so it takes no aspect"));
    }
    Err(format!("unknown aspect {aspect:?} for model {model:?}; it takes: {}", known.join(", ")))
}

/// Sets an item's width and height from its `aspect`. An item without an
/// aspect is left as it is.
pub fn apply(sizes: &Sizes, model: &str, payload: &mut serde_json::Value) -> Result<(), String> {
    let Some(aspect) = payload.get("aspect").and_then(|v| v.as_str()).filter(|a| !a.is_empty()).map(String::from) else {
        return Ok(());
    };
    check(sizes, model, &aspect)?;
    let (w, h) = parse(&sizes[model][&aspect]).ok_or_else(|| format!("sizes.{model:?}.{aspect:?} is not a size"))?;
    if !payload.get("settings").is_some_and(|s| s.is_object()) {
        payload["settings"] = serde_json::json!({});
    }
    payload["settings"]["width"] = w.into();
    payload["settings"]["height"] = h.into();
    Ok(())
}

/// One model's sizes as `{ratio: {width, height}}`, in `RATIOS` order.
pub fn listing(sizes: &Sizes, model: &str) -> serde_json::Map<String, serde_json::Value> {
    let mut out = serde_json::Map::new();
    for r in RATIOS {
        if let Some((w, h)) = sizes.get(model).and_then(|t| t.get(r)).and_then(|v| parse(v)) {
            out.insert(r.to_string(), serde_json::json!({ "width": w, "height": h }));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sizes() -> Sizes {
        let mut s = Sizes::new();
        let t = s.entry("krea2".into()).or_default();
        t.insert("4:5".into(), "1664x2048".into());
        t.insert("1:1".into(), "1856x1856".into());
        s
    }

    #[test]
    fn only_ratio_keys_and_pixel_values_pass() {
        assert!(validate(&sizes()).is_ok());
        let mut bad = sizes();
        bad.get_mut("krea2").unwrap().insert("square".into(), "10x10".into());
        assert!(validate(&bad).is_err());
        let mut bad = sizes();
        bad.get_mut("krea2").unwrap().insert("3:2".into(), "3:2".into());
        assert!(validate(&bad).is_err());
    }

    #[test]
    fn apply_sets_pixels_and_refuses_unknown() {
        let mut p = serde_json::json!({ "prompt": "x", "aspect": "4:5", "settings": { "width": 1, "height": 1, "steps": 8 } });
        apply(&sizes(), "krea2", &mut p).unwrap();
        assert_eq!((p["settings"]["width"].as_u64(), p["settings"]["height"].as_u64()), (Some(1664), Some(2048)));
        assert_eq!(p["settings"]["steps"], 8);
        let mut bad = serde_json::json!({ "prompt": "x", "aspect": "16:9" });
        assert!(apply(&sizes(), "krea2", &mut bad).unwrap_err().contains("it takes: 1:1, 4:5"));
        let mut raw = serde_json::json!({ "prompt": "x", "settings": { "width": 5, "height": 6 } });
        apply(&sizes(), "krea2", &mut raw).unwrap();
        assert_eq!(raw["settings"]["width"], 5);
    }

    #[test]
    fn listing_reports_pixels_in_ratio_order() {
        let l = listing(&sizes(), "krea2");
        assert_eq!(l.keys().collect::<Vec<_>>(), ["1:1", "4:5"]);
        assert_eq!(l["4:5"], serde_json::json!({ "width": 1664, "height": 2048 }));
    }
}
