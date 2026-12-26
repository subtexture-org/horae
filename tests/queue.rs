use horae::item::{new_id, now, Origin, Process, QueueItem, Status, Step};
use horae::soul::{Lane, Soul};
use oxigraph::model::{GraphName, Term};
use oxigraph::sparql::{QueryResults, SparqlEvaluator};
use std::path::PathBuf;

fn temp_soul(name: &str, with_user: bool) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("horae-test-{name}-{}", new_id()));
    std::fs::create_dir_all(dir.join(".lex")).unwrap();
    let mut yml = String::from("name: t\ngenesis_sha: 0123456789abcdef0123456789abcdef01234567\n");
    if with_user {
        yml.push_str("squad: example-squad\nusername: tester\n");
    }
    std::fs::write(dir.join(".lex/repo.yml"), yml).unwrap();
    dir
}

fn image(prompt: &str, priority: i64) -> QueueItem {
    let at = now();
    QueueItem {
        id: new_id(), title: None, description: Some("a test".into()),
        created_date: at, updated_date: at, related_to_id: vec!["copia/Moment/abc".into()],
        process: Process::Image, origin: Origin::Direct, status: Status::Queued, step: Some(Step::Render),
        priority, claimed_date: None, claimed_by: None, attempts: 0, last_error: None,
        payload: serde_json::json!({ "prompt": prompt }),
    }
}

#[test]
fn the_file_is_the_record_and_the_graph_comes_back_from_it() {
    let dir = temp_soul("record", true);
    let id;
    {
        let soul = Soul::open(&dir).unwrap();
        id = soul.add(image("a lighthouse", 1)).unwrap().id;
        // Claimed, then horaed "dies" with the claim held.
        soul.claim(Process::Image, Step::Render, Lane::Any, "image/1").unwrap().unwrap();
        assert!(dir.join(format!(".horae/files/{id}.json")).exists());
    }
    // A fresh open holds nothing but the files: the graph must come back from them.
    let soul = Soul::open(&dir).unwrap();
    let item = soul.get(&id).expect("item back from its file");
    assert_eq!(item.status, Status::Queued, "a claim held at a stop is released at start");
    assert_eq!(soul.base, "https://subtexture.org/example-squad/tester/");
    let n = soul.store.quads_for_pattern(None, None, None, Some(soul.graph.as_ref())).count();
    assert!(n >= 10, "graph rebuilt from the file, {n} statements");
}

#[test]
fn a_claim_is_taken_once_in_priority_then_age_order() {
    let soul = Soul::open(&temp_soul("claim", true)).unwrap();
    let late = soul.add(image("later, lower lane", 2)).unwrap();
    let first = soul.add(image("urgent", 0)).unwrap();
    let got = soul.claim(Process::Image, Step::Render, Lane::Any, "image/1").unwrap().unwrap();
    assert_eq!(got.id, first.id);
    assert_eq!(got.status, Status::Running);
    let next = soul.claim(Process::Image, Step::Render, Lane::Any, "image/2").unwrap().unwrap();
    assert_eq!(next.id, late.id);
    assert!(soul.claim(Process::Image, Step::Render, Lane::Any, "image/3").unwrap().is_none());
}

/// calamus drops subtexture: names from its index, so a stored one would be
/// hidden. No Horae store may hold a statement using one.
#[test]
fn no_store_holds_a_subtexture_name() {
    let soul = Soul::open(&temp_soul("nosubtexture", true)).unwrap();
    soul.add(image("x", 1)).unwrap();
    let ns = "https://subtexture.org/ontology/subtexture/";
    for q in soul.store.iter() {
        let q = q.unwrap();
        assert!(!q.predicate.as_str().starts_with(ns), "stored predicate {}", q.predicate);
        if let Term::NamedNode(o) = &q.object {
            assert!(!o.as_str().starts_with(ns), "stored object {o}");
        }
    }
}

/// A question asked in subtexture's words finds Horae's data, through
/// calamus, with the same default view the route uses.
#[test]
fn a_subtexture_query_finds_horae_items() {
    let soul = Soul::open(&temp_soul("rewrite", true)).unwrap();
    soul.add(image("y", 1)).unwrap();
    let index = horae::query_index().unwrap();
    let text = "PREFIX subtexture: <https://subtexture.org/ontology/subtexture/>\n\
        SELECT ?s WHERE { ?s a subtexture:Thing ; subtexture:relatedToId <copia/Moment/abc> }";
    let mut query = spargebra::SparqlParser::new().with_base_iri(&soul.base).unwrap().parse_query(text).unwrap();
    calamus::rewrite(&mut query, &index, &calamus::Options { ontology_graph_prefixes: vec![], ontology_graphs: vec![] }).unwrap();
    let mut prepared = SparqlEvaluator::new().for_query(query);
    prepared.dataset_mut().set_default_graph(vec![GraphName::DefaultGraph, soul.graph.clone()]);
    let QueryResults::Solutions(rows) = prepared.on_store(&soul.store).execute().unwrap() else { panic!() };
    assert_eq!(rows.count(), 1);
}

/// The stamp is fixed byte for byte: same packet, same chunk,
/// same place (before the first IDAT), every other chunk untouched, and an
/// old XMP packet replaced rather than joined.
#[test]
fn the_copia_stamp_lands_before_the_pixels_and_replaces_an_old_one() {
    let png = std::fs::read(env!("CARGO_MANIFEST_DIR").to_string() + "/tests/tiny.png").unwrap();
    let mut item = image("a lighthouse", 1);
    item.payload["chevron"] = "&someone \u{1b}[31m@somewhere".into();
    let block = horae::copia::build(&item, "abc123", &item.created_date);
    assert!(block.contains("<pan:relatedToId>&lt;copia/Moment/abc123&gt;</pan:relatedToId>"));
    assert!(block.contains("<copia:origin>direct-prompt</copia:origin>"));
    assert!(!block.contains('\u{1b}'), "forbidden control character removed");
    let once = horae::copia::stamp(&png, &block).unwrap();
    let twice = horae::copia::stamp(&once, &block).unwrap();
    assert_eq!(once, twice, "a second stamp replaces the first");
    let x = once.windows(17).position(|w| w == b"XML:com.adobe.xmp").unwrap();
    let idat = once.windows(4).position(|w| w == b"IDAT").unwrap();
    assert!(x < idat);
    assert!(once.len() > png.len(), "the stamp only adds bytes");
}

/// The Subtexture Standard, section 8: a store with no org and store name
/// cannot be named, so it is not served.
#[test]
fn a_soul_with_no_squad_and_username_is_not_served() {
    let err = Soul::open(&temp_soul("unnamed", false)).err().expect("refused");
    assert!(err.to_string().contains("not served"), "{err}");
}

/// Nothing works on a dream or composes a prompt yet, so neither is taken:
/// an item nothing can run would wait for ever.
#[test]
fn what_nothing_can_run_is_refused_at_the_door() {
    use horae::item::first_step;
    assert_eq!(first_step(Process::Image, &serde_json::json!({"prompt": "p"})).unwrap(), Some(Step::Render));
    assert!(first_step(Process::Image, &serde_json::json!({"conversation": "c"})).unwrap_err().contains("compose"));
    assert!(first_step(Process::Image, &serde_json::json!({"chevron": ">> x <<"})).unwrap_err().contains("compose"));
    assert!(first_step(Process::Dream, &serde_json::json!({})).is_err());
}

/// A caller cannot set the keys horaed writes itself, and a momentId is an
/// id or it is refused: it becomes a file name.
#[test]
fn a_callers_payload_is_made_safe() {
    let mut p = serde_json::json!({
        "prompt": "p", "momentId": "abc123",
        "comfyFiles": [{"server": "s", "filename": "f"}], "comfyJob": {"server": "s", "promptId": "x"},
        "spool": ["/somewhere"], "requestedBy": "someone", "renderedOn": "s",
    });
    horae::item::clean_payload(&mut p).unwrap();
    assert_eq!(p, serde_json::json!({"prompt": "p", "momentId": "abc123"}));
    for bad in ["../../x", "a/b", "", "Abc", "a b"] {
        let mut p = serde_json::json!({"prompt": "p", "momentId": bad});
        assert!(horae::item::clean_payload(&mut p).is_err(), "{bad:?} taken as a momentId");
    }
}

/// A dropped file goes through the same door: own keys dropped, and a file
/// asking for what nothing can run is left alone.
#[test]
fn a_dropped_file_is_taken_through_the_same_door() {
    let dir = temp_soul("drop", true);
    let soul = Soul::open(&dir).unwrap();
    let files = dir.join(".horae/files");
    let at = now().to_rfc3339();
    std::fs::write(files.join("good1.json"), serde_json::json!({
        "id": "good1", "createdDate": at, "process": "image", "origin": "direct",
        "payload": {"prompt": "p", "comfyFiles": [{"server": "s"}]},
    }).to_string()).unwrap();
    std::fs::write(files.join("dream1.json"), serde_json::json!({
        "id": "dream1", "createdDate": at, "process": "dream", "origin": "direct",
    }).to_string()).unwrap();
    assert_eq!(soul.pickup().unwrap(), 1);
    let got = soul.get("good1").unwrap();
    assert_eq!(got.step, Some(Step::Render));
    assert_eq!(got.priority, 1);
    assert!(got.payload.get("comfyFiles").is_none());
    assert!(soul.get("dream1").is_none());
    // Naming a step does not get past the door: dream and compose are still refused.
    std::fs::write(files.join("dream2.json"), serde_json::json!({
        "id": "dream2", "createdDate": at, "process": "dream", "origin": "direct", "step": "render",
    }).to_string()).unwrap();
    std::fs::write(files.join("comp1.json"), serde_json::json!({
        "id": "comp1", "createdDate": at, "process": "image", "origin": "conversational", "step": "compose",
        "payload": {"conversation": "c"},
    }).to_string()).unwrap();
    std::fs::write(files.join("named1.json"), serde_json::json!({
        "id": "named1", "createdDate": at, "process": "image", "origin": "direct", "step": "render",
        "payload": {"prompt": "p"},
    }).to_string()).unwrap();
    assert_eq!(soul.pickup().unwrap(), 1);
    assert_eq!(soul.get("named1").unwrap().step, Some(Step::Render));
    assert!(soul.get("dream2").is_none());
    assert!(soul.get("comp1").is_none());
}

/// An origin copia does not declare falls back to the item's own.
#[test]
fn an_undeclared_copia_origin_falls_back_to_the_items_origin() {
    let mut item = image("x", 1);
    item.payload["copiaOrigin"] = "made-up".into();
    let block = horae::copia::build(&item, "abc123", &item.created_date);
    assert!(block.contains("<copia:origin>direct-prompt</copia:origin>"), "{block}");
}

/// A config key horaed does not have is an error, never ignored.
#[test]
fn a_config_typo_is_an_error() {
    assert!(toml::from_str::<horae::config::Config>("port = 1220\n").is_ok());
    assert!(toml::from_str::<horae::config::Config>("prot = 1220\n").is_err());
}

#[test]
fn the_index_agrees_with_the_items_through_every_change() {
    let dir = temp_soul("index", true);
    let soul = Soul::open(&dir).unwrap();
    let a = soul.add(image("a", 2)).unwrap();
    let b = soul.add(image("b", 1)).unwrap();
    let c = soul.add(image("c", 1)).unwrap();
    // b and c share a priority: the older (b) is next.
    assert_eq!(soul.next_key(Process::Image, Step::Render, Lane::Any), Some((1, b.created_date)));
    let claimed = soul.claim(Process::Image, Step::Render, Lane::Any, "image/1").unwrap().unwrap();
    assert_eq!(claimed.id, b.id);
    soul.update(&c.id, |i| { i.moved(Status::Cancelled, None); Ok(()) }).unwrap();
    soul.update(&b.id, |i| { i.moved(Status::Queued, Some(Step::Deliver)); Ok(()) }).unwrap();
    let counts = soul.counts();
    assert_eq!(counts.get("queued"), Some(&2));
    assert_eq!(counts.get("cancelled"), Some(&1));
    assert_eq!(counts.get("running"), None, "a status with no items is not listed");
    let (waiting, last) = soul.work(Process::Image);
    assert_eq!(waiting.get("render"), Some(&1));
    assert_eq!(waiting.get("deliver"), Some(&1));
    assert!(last.is_none());
    assert_eq!(soul.oldest_active_waiting(), Some(a.created_date));
    soul.update(&b.id, |i| { i.moved(Status::Completed, None); Ok(()) }).unwrap();
    assert!(soul.work(Process::Image).1.is_some(), "a completion is seen");
    assert_eq!(soul.claim(Process::Image, Step::Render, Lane::Any, "image/2").unwrap().unwrap().id, a.id);
    assert!(soul.claim(Process::Image, Step::Render, Lane::Any, "image/3").unwrap().is_none());
    // A fresh open builds the same answers from the files.
    drop(soul);
    let again = Soul::open(&dir).unwrap();
    assert_eq!(again.counts().get("queued"), Some(&1), "the running claim is released to queued at start");
    assert_eq!(again.next_key(Process::Image, Step::Render, Lane::Any).map(|k| k.0), Some(2));
    assert_eq!(again.list(None).len(), 3);
    assert_eq!(again.list(Some(b.created_date)).len(), 3);
}

#[test]
fn a_cancelled_item_leaves_nothing_in_the_spool() {
    let soul = Soul::open(&temp_soul("spoolcancel", true)).unwrap();
    let png = soul.spool.join("abc12345.png");
    std::fs::write(&png, b"not really a png").unwrap();
    let mut item = image("p", 1);
    item.step = Some(Step::Deliver);
    item.payload["spool"] = serde_json::json!([{ "path": png.display().to_string() }]);
    let id = soul.add(item).unwrap().id;
    assert!(png.exists());
    soul.update(&id, |i| { let step = i.step; i.moved(Status::Cancelled, step); Ok(()) }).unwrap();
    assert!(!png.exists(), "a cancelled item's spool file is deleted");
}

#[test]
fn cloud_and_krea2_items_are_claimed_by_their_own_lanes() {
    let soul = Soul::open(&temp_soul("lanes", true)).unwrap();
    let mut cloud = std::collections::BTreeMap::new();
    cloud.insert("qwen-image".to_string(), "qwencloud".to_string());
    // The cloud item is older and more urgent, yet a krea2 worker never takes it.
    let mut fast = image("a cloud render", 0);
    fast.payload["model"] = "qwen-image".into();
    let fast = soul.add(fast).unwrap();
    let slow = soul.add(image("a krea2 render", 2)).unwrap();
    assert_eq!(soul.next_key(Process::Image, Step::Render, Lane::Gpu(&cloud)).map(|k| k.0), Some(2));
    let got = soul.claim(Process::Image, Step::Render, Lane::Gpu(&cloud), "image/1").unwrap().unwrap();
    assert_eq!(got.id, slow.id);
    assert!(soul.claim(Process::Image, Step::Render, Lane::Gpu(&cloud), "image/2").unwrap().is_none());
    let got = soul.claim(Process::Image, Step::Render, Lane::Cloud(&cloud), "cloud/1").unwrap().unwrap();
    assert_eq!(got.id, fast.id);
    assert_eq!(got.model(), "qwen-image");
    assert!(soul.claim(Process::Image, Step::Render, Lane::Cloud(&cloud), "cloud/2").unwrap().is_none());
}

#[test]
fn a_resting_cloud_model_lets_the_others_go_first() {
    let soul = Soul::open(&temp_soul("resting", true)).unwrap();
    let mut cloud = std::collections::BTreeMap::new();
    cloud.insert("model-a".to_string(), "service-a".to_string());
    cloud.insert("model-b".to_string(), "service-b".to_string());
    // The older item is on a resting service; the newer one is not.
    let mut old = image("an old render", 1);
    old.payload["model"] = "model-a".into();
    let old = soul.add(old).unwrap();
    let mut new = image("a new render", 1);
    new.payload["model"] = "model-b".into();
    let new = soul.add(new).unwrap();
    let resting: std::collections::BTreeSet<String> = ["model-a".to_string()].into();
    let got = soul.claim(Process::Image, Step::Render, Lane::CloudExcept(&cloud, &resting), "cloud/1").unwrap().unwrap();
    assert_eq!(got.id, new.id);
    assert!(soul.claim(Process::Image, Step::Render, Lane::CloudExcept(&cloud, &resting), "cloud/2").unwrap().is_none());
    let got = soul.claim(Process::Image, Step::Render, Lane::Cloud(&cloud), "cloud/3").unwrap().unwrap();
    assert_eq!(got.id, old.id);
}
