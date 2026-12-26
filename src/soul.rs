//! One soul's queue: files in `<soul>/.horae/files/`, and the graph built
//! from them, held in memory. `.horae/` belongs in the soul repo's `.gitignore`.
//!
//! The file is the record and is never deleted. Every change writes the file
//! first (atomically: temp file, then rename), then replaces the item's
//! statements in the graph in one transaction. At start the graph is rebuilt
//! from the files, so the graph can always be thrown away.

use crate::item::{first_step, now, valid_id, Process, QueueItem, Status, Step, HORAE};
use anyhow::{anyhow, Context, Result};
use oxigraph::model::{GraphName, Literal, NamedNode, NamedOrBlankNodeRef, Quad};
use oxigraph::store::Store;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

type When = chrono::DateTime<chrono::FixedOffset>;
/// Claim order: priority number, created, id.
type ClaimKey = (i64, When, String);

/// Every item by id, plus what the hot paths ask of them kept up to date as
/// items change, so claiming, health and the store list never walk every
/// item. Changed only through `put`, which keeps the two in step; read
/// through `Deref` like the map it wraps.
#[derive(Default)]
struct Items {
    all: BTreeMap<String, QueueItem>,
    /// Queued items per (process, step, model), in claim order: lowest
    /// priority number, then oldest, then id.
    queued: BTreeMap<(&'static str, &'static str, String), BTreeSet<ClaimKey>>,
    /// Items per status.
    statuses: BTreeMap<&'static str, usize>,
    /// Queued or running items per (process, step); "none" when unstepped.
    waiting: BTreeMap<(&'static str, &'static str), usize>,
    /// Queued or running items at render or deliver, oldest first.
    active: BTreeSet<(When, String)>,
    /// Per process, the latest `updatedDate` of a completed item.
    last_completed: BTreeMap<&'static str, When>,
}

/// Which queued items a worker may take, by the model they render with.
#[derive(Clone, Copy)]
pub enum Lane<'a> {
    /// Every item.
    Any,
    /// Items whose model is not one of these cloud models (krea2).
    Gpu(&'a BTreeMap<String, String>),
    /// Items whose model is one of these cloud models.
    Cloud(&'a BTreeMap<String, String>),
    /// Cloud-model items, leaving out the models in the set (their service
    /// is resting after a refusal, so other cloud models go first).
    CloudExcept(&'a BTreeMap<String, String>, &'a std::collections::BTreeSet<String>),
}

impl Lane<'_> {
    fn takes(&self, model: &str) -> bool {
        match self {
            Lane::Any => true,
            Lane::Gpu(cloud) => !cloud.contains_key(model),
            Lane::Cloud(cloud) => cloud.contains_key(model),
            Lane::CloudExcept(cloud, resting) => cloud.contains_key(model) && !resting.contains(model),
        }
    }
}

fn step_str(step: Option<Step>) -> &'static str {
    step.map(|s| s.as_str()).unwrap_or("none")
}

impl Items {
    fn from_map(all: BTreeMap<String, QueueItem>) -> Items {
        let mut items = Items::default();
        for item in all.into_values() { items.put(item); }
        items
    }

    /// Insert or replace an item, moving it in every index.
    fn put(&mut self, item: QueueItem) {
        if let Some(old) = self.all.remove(&item.id) { self.unindex(&old); }
        self.index(&item);
        self.all.insert(item.id.clone(), item);
    }

    fn index(&mut self, i: &QueueItem) {
        *self.statuses.entry(i.status.as_str()).or_insert(0) += 1;
        match i.status {
            Status::Queued | Status::Running => {
                *self.waiting.entry((i.process.as_str(), step_str(i.step))).or_insert(0) += 1;
                if matches!(i.step, Some(Step::Render | Step::Deliver)) {
                    self.active.insert((i.created_date, i.id.clone()));
                }
                if let (Status::Queued, Some(step)) = (i.status, i.step) {
                    self.queued.entry((i.process.as_str(), step.as_str(), i.model().to_string())).or_default()
                        .insert((i.priority, i.created_date, i.id.clone()));
                }
            }
            Status::Completed => {
                let last = self.last_completed.entry(i.process.as_str()).or_insert(i.updated_date);
                if i.updated_date > *last { *last = i.updated_date; }
            }
            _ => {}
        }
    }

    /// Undo `index` for an item's old state. `last_completed` stays: it is
    /// the latest completion ever seen, and an item never leaves completed.
    fn unindex(&mut self, i: &QueueItem) {
        fn dec<K: Ord>(m: &mut BTreeMap<K, usize>, k: K) {
            if let Some(n) = m.get_mut(&k) { *n -= 1; if *n == 0 { m.remove(&k); } }
        }
        dec(&mut self.statuses, i.status.as_str());
        if matches!(i.status, Status::Queued | Status::Running) {
            dec(&mut self.waiting, (i.process.as_str(), step_str(i.step)));
            self.active.remove(&(i.created_date, i.id.clone()));
            if let (Status::Queued, Some(step)) = (i.status, i.step) {
                let key = (i.process.as_str(), step.as_str(), i.model().to_string());
                if let Some(set) = self.queued.get_mut(&key) {
                    set.remove(&(i.priority, i.created_date, i.id.clone()));
                    if set.is_empty() { self.queued.remove(&key); }
                }
            }
        }
    }

    /// The claim-order key of the next queued item at (process, step) that
    /// this lane takes.
    fn next(&self, process: Process, step: Step, lane: Lane) -> Option<&ClaimKey> {
        let (p, st) = (process.as_str(), step.as_str());
        self.queued.range((p, st, String::new())..)
            .take_while(|((kp, ks, _), _)| *kp == p && *ks == st)
            .filter(|((_, _, model), _)| lane.takes(model))
            .filter_map(|(_, set)| set.first())
            .min()
    }
}

impl std::ops::Deref for Items {
    type Target = BTreeMap<String, QueueItem>;
    fn deref(&self) -> &Self::Target { &self.all }
}

pub struct Soul {
    /// The repo's first-commit id. Internal only (the Subtexture Standard,
    /// section 1): never in a URL, a response or a message.
    pub id: String,
    /// The two names a store is known by (Standard, section 1): its org (the
    /// squad) and its store name (the username), from `.lex/repo.yml`.
    pub org: String,
    pub name: String,
    pub root: PathBuf,
    /// `https://subtexture.org/{squad}/{user}/`.
    pub base: String,
    /// When this store was opened and its files read.
    pub loaded: chrono::DateTime<chrono::FixedOffset>,
    pub files: PathBuf,
    pub spool: PathBuf,
    /// The caller's token per item, `tokens/{id}`, kept apart from the item
    /// so it is never in a file the API serves or in the graph. Deleted when
    /// the item is finished (completed, failed or cancelled).
    tokens: PathBuf,
    pub store: Store,
    pub graph: GraphName,
    /// What the files say, held in memory. The one lock around every change,
    /// so a claim can never be taken twice.
    items: Mutex<Items>,
    /// Dropped files already named in the log as unreadable: named once.
    warned: Mutex<HashSet<String>>,
}

fn strip_yaml_comment(line: &str) -> &str {
    let (mut single, mut double, mut escaped) = (false, false, false);
    for (i, ch) in line.char_indices() {
        if escaped { escaped = false; continue; }
        match ch {
            '\\' if double => escaped = true,
            '"' if !single => double = !double,
            '\'' if !double => single = !single,
            '#' if !single && !double => return &line[..i],
            _ => {}
        }
    }
    line
}

fn clean_yaml_scalar(raw: &str) -> Option<String> {
    let v = strip_yaml_comment(raw).trim().trim_matches('"').trim_matches('\'').trim();
    (!v.is_empty()).then(|| v.to_string())
}

fn push_reader(base: &str, raw: &str, out: &mut Vec<String>) {
    let Some(s) = clean_yaml_scalar(raw) else { return };
    if s == "[]" { return; }
    let iri = crate::item::resolve(base, &s);
    if !iri.is_empty() && !out.contains(&iri) {
        out.push(iri);
    }
}

fn collect_inline_or_scalar(base: &str, rhs: &str, out: &mut Vec<String>) {
    let trimmed = strip_yaml_comment(rhs).trim();
    if let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        for part in inner.split(',') {
            push_reader(base, part, out);
        }
    } else {
        push_reader(base, trimmed, out);
    }
}

/// The visibility and reader list `<root>/.lex/repo.yml` declares for this
/// soul's queue (`visibility:` and `readable_by:` / `readableBy:`, at the top
/// of the file or under `access:`). Defaults strictly to `Private`; an
/// unrecognised visibility word never opens the queue up.
pub(crate) fn repo_access(root: &Path, base: &str) -> (tessera::Visibility, Vec<String>) {
    let path = root.join(".lex/repo.yml");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return (tessera::Visibility::Private, Vec::new());
    };
    let lines: Vec<&str> = text.lines().collect();
    let mut top_vis: Option<String> = None;
    let mut acc_vis: Option<String> = None;
    let mut readable_by: Vec<String> = Vec::new();
    let mut in_access: Option<usize> = None;
    let mut list_indent: Option<usize> = None;

    for raw in lines {
        let cleaned = strip_yaml_comment(raw);
        if cleaned.trim().is_empty() {
            continue;
        }
        let indent = cleaned.len() - cleaned.trim_start().len();
        let line = cleaned.trim();

        if let Some(li) = list_indent {
            if indent > li {
                if let Some(item) = line.strip_prefix('-') {
                    push_reader(base, item, &mut readable_by);
                    continue;
                }
            }
            if indent == li && line.starts_with('-') {
                if let Some(item) = line.strip_prefix('-') {
                    push_reader(base, item, &mut readable_by);
                    continue;
                }
            }
            list_indent = None;
        }
        if let Some(ai) = in_access {
            if indent <= ai {
                in_access = None;
            }
        }

        let Some((k, rhs)) = line.split_once(':') else { continue };
        let key = k.trim();
        let rhs = rhs.trim();

        if indent == 0 && key == "access" {
            if rhs.is_empty() {
                in_access = Some(0);
            } else if acc_vis.is_none() {
                acc_vis = clean_yaml_scalar(rhs);
            }
            continue;
        }

        let at_top = indent == 0;
        let in_acc = in_access.is_some_and(|ai| indent > ai);
        if !at_top && !in_acc {
            continue;
        }

        match key {
            "visibility" => {
                if at_top {
                    top_vis = clean_yaml_scalar(rhs);
                } else if acc_vis.is_none() {
                    acc_vis = clean_yaml_scalar(rhs);
                }
            }
            "readable_by" | "readableBy" => {
                if rhs.is_empty() {
                    list_indent = Some(indent);
                } else {
                    collect_inline_or_scalar(base, rhs, &mut readable_by);
                }
            }
            _ => {}
        }
    }

    let visibility = match top_vis.or(acc_vis) {
        None => tessera::Visibility::Private,
        Some(v) => tessera::Visibility::parse(Some(&v)).unwrap_or_else(|e| {
            eprintln!("horaed: {}: {e}; treating queue as private", path.display());
            tessera::Visibility::Private
        }),
    };
    (visibility, readable_by)
}

fn repo_value(root: &Path, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(root.join(".lex/repo.yml")).ok()?;
    text.lines().find_map(|line| {
        let rest = strip_yaml_comment(line).strip_prefix(key)?.strip_prefix(':')?;
        let v = rest.trim().trim_matches('"').trim_matches('\'');
        (!v.is_empty()).then(|| v.to_string())
    })
}

impl Soul {
    pub fn open(root: &Path) -> Result<Soul> {
        let root = root.canonicalize().with_context(|| format!("soul folder {}", root.display()))?;
        let id = repo_value(&root, "genesis_sha")
            .ok_or_else(|| anyhow!("{}: no genesis_sha in .lex/repo.yml", root.display()))?;
        let (squad, username) = (repo_value(&root, "squad"), repo_value(&root, "username"));
        // A store with no org and store name cannot be named (Standard,
        // section 8): it is not served.
        let (Some(org), Some(name)) = (squad, username) else {
            anyhow::bail!("{}: not served, .lex/repo.yml names no squad and username", root.display());
        };
        let base = format!("https://subtexture.org/{org}/{name}/");
        let dir = root.join(".horae");
        let files = dir.join("files");
        let spool = dir.join("spool");
        let tokens = dir.join("tokens");
        std::fs::create_dir_all(&tokens)?;
        std::fs::create_dir_all(&files)?;
        std::fs::create_dir_all(&spool)?;
        let store = Store::new().context("creating the in-memory graph")?;
        let graph = GraphName::NamedNode(NamedNode::new_unchecked(format!("{base}horae/NamedGraph/horae")));
        let soul = Soul { id, org, name, root, base, loaded: now(), files, spool, tokens, store, graph, items: Mutex::new(Items::default()), warned: Mutex::new(HashSet::new()) };
        soul.ingest()?;
        Ok(soul)
    }

    /// This soul's store as `{org}/{store}`, the same two names in every
    /// daemon's URL (`/pan/{org}/{store}/...`).
    pub fn pan_store(&self) -> String {
        format!("{}/{}", self.org, self.name)
    }

    fn lock(&self) -> MutexGuard<'_, Items> {
        self.items.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Rebuild the graph from the files. A claim held when horaed stopped is
    /// released: one daemon, so nobody else can still be working on it.
    fn ingest(&self) -> Result<()> {
        self.store.clear()?;
        self.describe_graph()?;
        let mut loaded = BTreeMap::new();
        for entry in std::fs::read_dir(&self.files)? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            // One file that cannot be read or is not an item never keeps
            // the rest of the store from opening.
            let item = std::fs::read_to_string(&path).map_err(|e| e.to_string())
                .and_then(|text| serde_json::from_str::<QueueItem>(&text).map_err(|e| e.to_string()));
            match item {
                Ok(item) => { loaded.insert(item.id.clone(), item); }
                Err(e) => eprintln!("horaed: {} skipped, not a queue item: {e}", path.display()),
            }
        }
        let mut released = 0;
        for item in loaded.values_mut() {
            if item.status == Status::Running {
                let step = item.step;
                item.moved(Status::Queued, step);
                self.write_file(item)?;
                released += 1;
            }
            self.write_graph(item)?;
        }
        let count = loaded.len();
        *self.lock() = Items::from_map(loaded);
        eprintln!("horaed: {} — {count} item(s) from files, {released} claim(s) released, base {}",
            self.root.display(), self.base);
        Ok(())
    }

    /// Take request files a caller dropped into `files/` itself (the file
    /// drop).
    /// Only ids not held yet; a file that is not a readable request is left
    /// untouched and named once. Returns how many were taken.
    pub fn pickup(&self) -> Result<usize> {
        let mut taken = 0;
        for entry in std::fs::read_dir(&self.files)? {
            let path = entry?.path();
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()).map(String::from) else { continue };
            if stem.starts_with('.') || path.extension().and_then(|e| e.to_str()) != Some("json")
                || self.lock().contains_key(&stem)
                || self.warned.lock().unwrap_or_else(|p| p.into_inner()).contains(&stem) {
                continue;
            }
            match self.read_dropped(&path, &stem) {
                Ok(item) => {
                    let mut items = self.lock();
                    if items.contains_key(&item.id) { continue; }
                    let id = item.id.clone();
                    self.save(&mut items, item)?;
                    taken += 1;
                    eprintln!("horaed: {id} taken from a dropped file");
                }
                Err(why) => {
                    if self.warned.lock().unwrap_or_else(|p| p.into_inner()).insert(stem.clone()) {
                        eprintln!("horaed: {} left alone, not a readable request: {why}", path.display());
                    }
                }
            }
        }
        Ok(taken)
    }

    /// A dropped file as a full item: the caller's fields, Horae's filled in.
    fn read_dropped(&self, path: &Path, stem: &str) -> std::result::Result<QueueItem, String> {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let mut v: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("not JSON: {e}"))?;
        let obj = v.as_object_mut().ok_or("not a JSON object")?;
        if obj.get("id").and_then(|i| i.as_str()) != Some(stem) || !valid_id(stem) {
            return Err(format!("id must be the file name ({stem}), a-z and 0-9 only"));
        }
        let created = obj.get("createdDate").cloned().ok_or("no createdDate")?;
        obj.entry("updatedDate").or_insert(created);
        obj.entry("priority").or_insert(crate::item::DEFAULT_PRIORITY.into());
        obj.entry("status").or_insert("queued".into());
        let mut item: QueueItem = serde_json::from_value(v).map_err(|e| e.to_string())?;
        if item.status == Status::Running {
            let step = item.step;
            item.moved(Status::Queued, step);
        }
        if item.payload.is_null() { item.payload = serde_json::json!({}); }
        crate::item::clean_payload(&mut item.payload)?;
        if item.status == Status::Queued {
            // A named step is kept, but never one nothing runs: the same
            // work the HTTP door refuses is refused here too.
            if item.process == Process::Dream || item.step == Some(Step::Compose) {
                return Err(first_step(item.process, &item.payload).err()
                    .unwrap_or_else(|| "step compose: Horae cannot compose a prompt".into()));
            }
            if item.step.is_none() { item.step = first_step(item.process, &item.payload)?; }
        }
        Ok(item)
    }

    /// The one statement-set the unnamed graph holds: what this store's graph is.
    fn describe_graph(&self) -> Result<()> {
        let GraphName::NamedNode(g) = &self.graph else { unreachable!() };
        let (visibility, readable_by) = repo_access(&self.root, &self.base);
        let t = |l: &str| NamedNode::new_unchecked(format!("{HORAE}{l}"));
        let mut tx = self.store.start_transaction()?;
        tx.insert(&Quad::new(g.clone(), oxigraph::model::vocab::rdf::TYPE.into_owned(), t("NamedGraph"), GraphName::DefaultGraph));
        tx.insert(&Quad::new(g.clone(), t("visibility"), Literal::new_simple_literal(visibility.as_str()), GraphName::DefaultGraph));
        let owner = NamedNode::new_unchecked(format!("{}soul/Soul/{}", self.base, self.name));
        tx.insert(&Quad::new(g.clone(), t("owner"), owner, GraphName::DefaultGraph));
        for reader in &readable_by {
            match NamedNode::new(reader.as_str()) {
                Ok(node) => { tx.insert(&Quad::new(g.clone(), t("readableBy"), node, GraphName::DefaultGraph)); }
                Err(e) => eprintln!("horaed: {}: readable_by {reader:?} is not an IRI ({e}); left out", self.root.display()),
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn write_file(&self, item: &QueueItem) -> Result<()> {
        let path = self.files.join(format!("{}.json", item.id));
        let tmp = self.files.join(format!(".{}.json.tmp", item.id));
        std::fs::write(&tmp, serde_json::to_vec_pretty(item)?)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    fn write_graph(&self, item: &QueueItem) -> Result<()> {
        let subject = item.subject(&self.base);
        let old: Vec<Quad> = self.store
            .quads_for_pattern(Some(NamedOrBlankNodeRef::from(subject.as_ref())), None, None, Some(self.graph.as_ref()))
            .collect::<Result<_, _>>()?;
        let mut tx = self.store.start_transaction()?;
        for q in &old { tx.remove(q); }
        for q in item.quads(&self.base, &self.graph) { tx.insert(&q); }
        tx.commit()?;
        Ok(())
    }

    /// File first, then graph, then memory. A finished item's token goes.
    fn save(&self, items: &mut Items, item: QueueItem) -> Result<QueueItem> {
        self.write_file(&item)?;
        self.write_graph(&item)?;
        if matches!(item.status, Status::Completed | Status::Failed | Status::Cancelled) {
            let _ = std::fs::remove_file(self.tokens.join(&item.id));
        }
        // A cancelled item will never be delivered: its spooled files go.
        // A failed one keeps them, so its render is not lost if it is retried.
        if item.status == Status::Cancelled {
            for path in spool_paths(&item.payload) {
                if Path::new(&path).starts_with(&self.spool) { let _ = std::fs::remove_file(&path); }
            }
        }
        items.put(item.clone());
        Ok(item)
    }

    /// Add an item and keep the caller's token beside it (owner-only file).
    pub fn add_with_token(&self, item: QueueItem, token: Option<&str>) -> Result<QueueItem> {
        if let Some(t) = token {
            use std::os::unix::fs::OpenOptionsExt;
            let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600)
                .open(self.tokens.join(&item.id))?;
            std::io::Write::write_all(&mut f, t.as_bytes())?;
        }
        self.add(item)
    }

    /// The token the item's caller sent, while the item is not finished.
    pub fn token(&self, id: &str) -> Option<String> {
        std::fs::read_to_string(self.tokens.join(id)).ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
    }

    pub fn add(&self, item: QueueItem) -> Result<QueueItem> {
        let mut items = self.lock();
        self.save(&mut items, item)
    }

    pub fn get(&self, id: &str) -> Option<QueueItem> {
        self.lock().get(id).cloned()
    }

    /// Every item, oldest first; with `since`, only those changed at or
    /// after it, oldest change first. Filtered under the lock, so only what
    /// is answered is copied.
    pub fn list(&self, since: Option<When>) -> Vec<QueueItem> {
        let items = self.lock();
        let mut out: Vec<QueueItem> = match since {
            None => items.values().cloned().collect(),
            Some(t) => items.values().filter(|i| i.updated_date >= t).cloned().collect(),
        };
        drop(items);
        if since.is_some() { out.sort_by_key(|i| i.updated_date) } else { out.sort_by_key(|i| i.created_date) }
        out
    }

    pub fn counts(&self) -> BTreeMap<&'static str, usize> {
        self.lock().statuses.clone()
    }

    /// For /horae/health: this process's waiting items by step, and when its
    /// last item completed (the moment its picture or clip landed in Pan).
    pub fn work(&self, process: Process) -> (BTreeMap<&'static str, usize>, Option<chrono::DateTime<chrono::FixedOffset>>) {
        let items = self.lock();
        let waiting = items.waiting.iter()
            .filter(|((p, _), _)| *p == process.as_str())
            .map(|((_, step), n)| (*step, *n))
            .collect();
        (waiting, items.last_completed.get(process.as_str()).copied())
    }

    /// For /horae/health: when the oldest item actively waiting on Horae
    /// (`render` or `deliver`, queued or running — never a parked `compose`
    /// item) entered the queue.
    pub fn oldest_active_waiting(&self) -> Option<chrono::DateTime<chrono::FixedOffset>> {
        self.lock().active.first().map(|(t, _)| *t)
    }

    /// Change an item under the lock. `f` returns Err to refuse the change.
    pub fn update(&self, id: &str, f: impl FnOnce(&mut QueueItem) -> Result<()>) -> Result<QueueItem> {
        let mut items = self.lock();
        let mut item = items.get(id).cloned().ok_or_else(|| anyhow!("no queue item {id}"))?;
        f(&mut item)?;
        item.updated_date = now();
        self.save(&mut items, item)
    }

    /// The (priority, createdDate) of the item `claim` would take next here.
    pub fn next_key(&self, process: Process, step: Step, lane: Lane) -> Option<(i64, chrono::DateTime<chrono::FixedOffset>)> {
        self.lock().next(process, step, lane).map(|(p, t, _)| (*p, *t))
    }

    /// The next queued item of this process at this step: lowest priority
    /// number first, then oldest. Marked running in the same lock.
    pub fn claim(&self, process: Process, step: Step, lane: Lane, by: &str) -> Result<Option<QueueItem>> {
        let mut items = self.lock();
        let Some(id) = items.next(process, step, lane).map(|(_, _, id)| id.clone()) else { return Ok(None) };
        let mut item = items[&id].clone();
        item.moved(Status::Running, Some(step));
        item.claimed_date = Some(now());
        item.claimed_by = Some(by.to_string());
        self.save(&mut items, item).map(Some)
    }
}

/// The files an item's `payload.spool` lists: each entry an object with a
/// `path`, or a bare path.
fn spool_paths(payload: &serde_json::Value) -> Vec<String> {
    payload.get("spool").and_then(|s| s.as_array()).into_iter().flatten()
        .filter_map(|v| v.as_str().or_else(|| v.get("path").and_then(|p| p.as_str())).map(String::from))
        .collect()
}

/// The stores with work at this step, in the order their next items would be
/// taken across all stores: lowest priority first, then oldest. Priority is
/// one order across every store, not a per-store one, so one store's long
/// backlog cannot hold back another store's urgent item.
pub fn by_next(souls: &[std::sync::Arc<Soul>], process: Process, step: Step, lane: Lane) -> Vec<std::sync::Arc<Soul>> {
    let mut keyed: Vec<_> = souls.iter()
        .filter_map(|s| s.next_key(process, step, lane).map(|k| (k, s.clone())))
        .collect();
    keyed.sort_by_key(|(k, _)| *k);
    keyed.into_iter().map(|(_, s)| s).collect()
}

/// Every soul this horaed serves. It starts empty and grows as Syrinx names
/// souls, so horaed starts, answers and works whether or not Syrinx is up.
/// Readers take a snapshot with `list`; a soul once opened stays open.
#[derive(Clone, Default)]
pub struct Souls(std::sync::Arc<std::sync::RwLock<Vec<std::sync::Arc<Soul>>>>);

impl Souls {
    pub fn list(&self) -> Vec<std::sync::Arc<Soul>> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Whether a soul from this repository is already open.
    pub fn has_folder(&self, root: &Path) -> bool {
        self.list().iter().any(|s| s.root == root)
    }

    /// Adds an opened soul. Refuses a second copy of a repository already
    /// open, or a second folder naming an org/store already served: either
    /// would split one queue in two.
    pub fn add(&self, soul: Soul) -> Result<()> {
        let mut all = self.0.write().unwrap_or_else(|e| e.into_inner());
        if let Some(o) = all.iter().find(|s| s.id == soul.id) {
            anyhow::bail!("{} is a copy of the repository already open at {}", soul.root.display(), o.root.display());
        }
        if let Some(o) = all.iter().find(|s| s.pan_store() == soul.pan_store()) {
            anyhow::bail!("{} names the store {}, already served from {}", soul.root.display(), soul.pan_store(), o.root.display());
        }
        all.push(std::sync::Arc::new(soul));
        Ok(())
    }
}
