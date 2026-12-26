//! A cloud-model render end to end against a fake Iris relay: submit, poll,
//! download, spool.

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use horae::config::Config;
use horae::item::{new_id, now, Origin, Process, QueueItem, Status, Step};
use horae::service_token::ServiceToken;
use horae::soul::{Soul, Souls};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// The body the fake received, and its X-DashScope-Async header.
type Submitted = Option<(Value, Option<String>)>;

#[derive(Clone, Default)]
struct Fake {
    base: Arc<Mutex<String>>,
    submitted: Arc<Mutex<Submitted>>,
    polls: Arc<AtomicUsize>,
}

fn png() -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
    b.extend_from_slice(b"not a real picture, but it starts like one");
    b
}

async fn submit(State(f): State<Fake>, headers: axum::http::HeaderMap, Json(body): Json<Value>) -> Json<Value> {
    let async_header = headers.get("x-dashscope-async").and_then(|v| v.to_str().ok()).map(String::from);
    *f.submitted.lock().unwrap() = Some((body, async_header));
    Json(json!({ "output": { "task_id": "task-1", "task_status": "PENDING" } }))
}

async fn task(State(f): State<Fake>) -> Json<Value> {
    if f.polls.fetch_add(1, Ordering::SeqCst) == 0 {
        return Json(json!({ "output": { "task_id": "task-1", "task_status": "RUNNING" } }));
    }
    let url = format!("{}/signed/result.png", f.base.lock().unwrap());
    Json(json!({ "output": { "task_id": "task-1", "task_status": "SUCCEEDED", "choices": [{ "message": { "role": "assistant", "content": [{ "type": "image", "image": url }] } }] } }))
}

async fn result() -> Vec<u8> { png() }

#[tokio::test]
async fn a_cloud_model_renders_on_its_own_lane() {
    let fake = Fake::default();
    let app = Router::new()
        .route("/gen/qwencloud/pick/services/aigc/image-generation/generation", post(submit))
        .route("/gen/qwencloud/on/qwencloud/tasks/task-1", get(task))
        .route("/signed/result.png", get(result))
        .with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    *fake.base.lock().unwrap() = base.clone();
    tokio::spawn(async move { let _ = axum::serve(listener, app).await; });

    let dir = std::env::temp_dir().join(format!("horae-cloud-{}", new_id()));
    std::fs::create_dir_all(dir.join(".lex")).unwrap();
    std::fs::write(dir.join(".lex/repo.yml"), "name: t\ngenesis_sha: 0123456789abcdef0123456789abcdef01234567\nsquad: example-squad\nusername: tester\n").unwrap();
    let souls = Souls::default();
    souls.add(Soul::open(&dir).unwrap()).unwrap();
    let soul = souls.list()[0].clone();
    let at = now();
    soul.add(QueueItem {
        id: "cloudrender1".into(), title: None, description: None, created_date: at, updated_date: at,
        related_to_id: Vec::new(), process: Process::Image, origin: Origin::Direct, status: Status::Queued,
        step: Some(Step::Render), priority: 2, claimed_date: None, claimed_by: None, attempts: 0, last_error: None,
        payload: json!({ "prompt": "a lighthouse at dusk", "model": "qwen-image-3.0-pro", "settings": { "width": 1024, "height": 1024 } }),
    }).unwrap();

    let mut cfg = Config { render_url: base, deliver: false, ..Config::default() };
    cfg.cloud_models.insert("qwen-image-3.0-pro".into(), "qwencloud".into());
    let list = souls.list();
    let (c, l) = (cfg.clone(), list.clone());
    tokio::task::spawn_blocking(move || {
        let http = reqwest::blocking::Client::new();
        let svc = ServiceToken::none();
        // A krea2 worker finds nothing to do; the cloud worker renders it.
        assert_eq!(horae::worker::pass(&c, &http, &l, "image/1", false, false, &svc), (false, false));
        assert_eq!(horae::worker::pass(&c, &http, &l, "cloud/1", false, true, &svc), (true, false));
    }).await.unwrap();

    let (body, async_header) = fake.submitted.lock().unwrap().clone().expect("submitted");
    assert_eq!(async_header.as_deref(), Some("enable"));
    assert_eq!(body["model"], "qwen-image-3.0-pro");
    assert_eq!(body["parameters"]["size"], "1024*1024");
    let item = soul.get("cloudrender1").unwrap();
    assert_eq!(item.status, Status::Queued);
    assert_eq!(item.step, Some(Step::Deliver));
    assert_eq!(item.payload["renderModel"], "qwen-image-3.0-pro");
    let path = item.payload["spool"][0]["path"].as_str().unwrap().to_string();
    assert_eq!(std::fs::read(&path).unwrap(), png());
    std::fs::remove_dir_all(&dir).ok();
}
