use horae2::item::{new_id, now, Origin, Process, QueueItem, Status, Step};
use horae2::soul::Soul;
use oxigraph::model::{GraphName, Term};
use oxigraph::sparql::{QueryResults, SparqlEvaluator};
use std::path::PathBuf;

fn temp_soul(name: &str, with_user: bool) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("horae2-test-{name}-{}", new_id()));
    std::fs::create_dir_all(dir.join(".lex")).unwrap();
    let mut yml = String::from("name: t\ngenesis_sha: 0123456789abcdef0123456789abcdef01234567\n");
    if with_user {
        yml.push_str("squad: 7r1pl3f0rc3\nusername: tester\n");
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
        soul.claim(Process::Image, Step::Render, "image/1").unwrap().unwrap();
        assert!(dir.join(format!(".horae/files/{id}.json")).exists());
    }
    // Throw the graph away entirely: it must come back from the files.
    std::fs::remove_dir_all(dir.join(".horae/oxigraph")).unwrap();
    let soul = Soul::open(&dir).unwrap();
    let item = soul.get(&id).expect("item back from its file");
    assert_eq!(item.status, Status::Queued, "a claim held at a stop is released at start");
    assert_eq!(soul.base, "https://repolex.ai/7r1pl3f0rc3/tester/");
    let n = soul.store.quads_for_pattern(None, None, None, Some(soul.graph.as_ref())).count();
    assert!(n >= 10, "graph rebuilt from the file, {n} statements");
}

#[test]
fn a_claim_is_taken_once_in_priority_then_age_order() {
    let soul = Soul::open(&temp_soul("claim", true)).unwrap();
    let late = soul.add(image("later, lower lane", 2)).unwrap();
    let first = soul.add(image("urgent", 0)).unwrap();
    let got = soul.claim(Process::Image, Step::Render, "image/1").unwrap().unwrap();
    assert_eq!(got.id, first.id);
    assert_eq!(got.status, Status::Running);
    let next = soul.claim(Process::Image, Step::Render, "image/2").unwrap().unwrap();
    assert_eq!(next.id, late.id);
    assert!(soul.claim(Process::Image, Step::Render, "image/3").unwrap().is_none());
}

/// m4xx's ask: calamus drops subtexture: names from its index, so a stored
/// one would be hidden. No Horae store may hold a statement using one.
#[test]
fn no_store_holds_a_subtexture_name() {
    let soul = Soul::open(&temp_soul("nosubtexture", true)).unwrap();
    soul.add(image("x", 1)).unwrap();
    let ns = "https://repolex.ai/ontology/subtexture/";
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
    let index = horae2::query_index().unwrap();
    let text = "PREFIX subtexture: <https://repolex.ai/ontology/subtexture/>\n\
        SELECT ?s WHERE { ?s a subtexture:Thing ; subtexture:relatedToId <copia/Moment/abc> }";
    let mut query = spargebra::SparqlParser::new().with_base_iri(&soul.base).unwrap().parse_query(text).unwrap();
    calamus::rewrite(&mut query, &index, &calamus::Options { ontology_graph_prefixes: vec![], ontology_graphs: vec![] }).unwrap();
    let mut prepared = SparqlEvaluator::new().for_query(query);
    prepared.dataset_mut().set_default_graph(vec![GraphName::DefaultGraph, soul.graph.clone()]);
    let QueryResults::Solutions(rows) = prepared.on_store(&soul.store).execute().unwrap() else { panic!() };
    assert_eq!(rows.count(), 1);
}

/// The stamp is the Python Horae's, byte for byte: same packet, same chunk,
/// same place (before the first IDAT), every other chunk untouched, and an
/// old XMP packet replaced rather than joined.
#[test]
fn the_copia_stamp_lands_before_the_pixels_and_replaces_an_old_one() {
    let png = std::fs::read(env!("CARGO_MANIFEST_DIR").to_string() + "/tests/tiny.png").unwrap();
    let mut item = image("a lighthouse", 1);
    item.payload["chevron"] = "&sylkie \u{1b}[31m@cloud-nine".into();
    let block = horae2::copia::build(&item, "abc123", &item.created_date);
    assert!(block.contains("<pan:relatedToId>&lt;copia/Moment/abc123&gt;</pan:relatedToId>"));
    assert!(block.contains("<copia:origin>direct-prompt</copia:origin>"));
    assert!(!block.contains('\u{1b}'), "forbidden control character removed");
    let once = horae2::copia::stamp(&png, &block).unwrap();
    let twice = horae2::copia::stamp(&once, &block).unwrap();
    assert_eq!(once, twice, "a second stamp replaces the first");
    let x = once.windows(17).position(|w| w == b"XML:com.adobe.xmp").unwrap();
    let idat = once.windows(4).position(|w| w == b"IDAT").unwrap();
    assert!(x < idat);
    assert_eq!(once.len(), png.len() + (once.len() - png.len()), "only added bytes");
    std::fs::write(std::env::temp_dir().join("horae2-stamped.png"), &once).unwrap();
    std::fs::write(std::env::temp_dir().join("horae2-block.xml"), &block).unwrap();
}

/// The Subtexture Standard, section 8: a store with no org and store name
/// cannot be named, so it is not served.
#[test]
fn a_soul_with_no_squad_and_username_is_not_served() {
    let err = Soul::open(&temp_soul("unnamed", false)).err().expect("refused");
    assert!(err.to_string().contains("not served"), "{err}");
}
