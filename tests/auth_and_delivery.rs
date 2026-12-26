use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use ed25519_dalek::{Signer, SigningKey};
use horae::access::Gate;
use horae::config::Config;
use horae::http::{router, App};
use horae::item::{new_id, now, Origin, Process, QueueItem, Status, Step};
use horae::service_token::ServiceToken;
use horae::soul::{Soul, Souls};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn sign_jwt(signing_key: &SigningKey, header_json: &Value, claims_json: &Value) -> String {
    let h = URL_SAFE_NO_PAD.encode(serde_json::to_vec(header_json).unwrap());
    let p = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims_json).unwrap());
    let input = format!("{h}.{p}");
    let sig = signing_key.sign(input.as_bytes());
    let s = URL_SAFE_NO_PAD.encode(sig.to_bytes());
    format!("{input}.{s}")
}

struct IdentityFixture {
    squad: &'static str,
    user: &'static str,
    kid: String,
    subject: String,
    signing_key: SigningKey,
    x_b64: String,
}

impl IdentityFixture {
    fn new(seed_byte: u8, squad: &'static str, user: &'static str, hex_char: char) -> Self {
        let signing_key = SigningKey::from_bytes(&[seed_byte; 32]);
        let x_b64 = URL_SAFE_NO_PAD.encode(signing_key.verifying_key().to_bytes());
        let kid = std::iter::repeat_n(hex_char, 40).collect::<String>();
        let subject = format!("https://subtexture.org/{squad}/{user}/soul/Soul/{user}");
        Self { squad, user, kid, subject, signing_key, x_b64 }
    }

    fn jwk_entry(&self) -> Value {
        json!({
            "kty": "OKP",
            "crv": "Ed25519",
            "alg": "EdDSA",
            "use": "sig",
            "kid": self.kid,
            "x": self.x_b64,
            "sub": self.subject,
        })
    }

    fn plain_token(&self) -> String {
        let now = now_secs();
        sign_jwt(
            &self.signing_key,
            &json!({ "alg": "EdDSA", "typ": "JWT", "kid": self.kid }),
            &json!({
                "sub": self.subject,
                "aud": "subtexture",
                "iat": now,
                "exp": now + 3600,
            }),
        )
    }

    fn service_token_and_grant(
        &self,
        service_seed: u8,
        service_name: &str,
        jti: &str,
        scope: &str,
    ) -> (String, Value) {
        let now = now_secs();
        let svc_key = SigningKey::from_bytes(&[service_seed; 32]);
        let svc_x = URL_SAFE_NO_PAD.encode(svc_key.verifying_key().to_bytes());
        let grant_exp = now + 30 * 86_400;

        let grant_jwt = sign_jwt(
            &self.signing_key,
            &json!({ "alg": "EdDSA", "typ": "grant+jwt", "kid": self.kid }),
            &json!({
                "jti": jti,
                "iss": self.subject,
                "sub": self.subject,
                "aud": "subtexture",
                "service": service_name,
                "scope": scope,
                "iat": now,
                "exp": grant_exp,
                "cnf": { "jwk": { "kty": "OKP", "crv": "Ed25519", "x": svc_x } }
            }),
        );

        let outer_jwt = sign_jwt(
            &svc_key,
            &json!({ "alg": "EdDSA", "typ": "JWT" }),
            &json!({
                "iss": format!("service:{service_name}"),
                "sub": self.subject,
                "aud": "subtexture",
                "act": { "sub": service_name },
                "grant": grant_jwt,
                "iat": now,
                "exp": now + 3600,
            }),
        );

        let grant_record = json!({
            "jti": jti,
            "grantor": self.kid,
            "service": service_name,
            "scope": scope,
            "x": svc_x,
            "issued": now,
            "expires": grant_exp,
        });

        (outer_jwt, grant_record)
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("horae-auth-{tag}-{}", new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn make_soul_dir(base: &Path, id: &IdentityFixture, extra_yml: &str) -> PathBuf {
    let dir = base.join(format!("{}-{}", id.squad, id.user));
    std::fs::create_dir_all(dir.join(".lex")).unwrap();
    let yml = format!(
        "name: {}\nsquad: {}\nusername: {}\ngenesis_sha: {}\n{}",
        id.user, id.squad, id.user, id.kid, extra_yml
    );
    std::fs::write(dir.join(".lex/repo.yml"), yml).unwrap();
    dir
}

async fn spawn_server(app_router: Router) -> (String, u16) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app_router).await;
    });
    (format!("http://127.0.0.1:{port}"), port)
}

#[tokio::test]
async fn permissive_vs_enforced_gates_stores_redaction_and_declarative_sharing() {
    let root = temp_dir("gates");
    let home = root.join("home");
    let paths = tessera::SubtexturePaths::for_home(&home);
    std::fs::create_dir_all(paths.identity_dir()).unwrap();

    let alice = IdentityFixture::new(11, "alpha", "alice", 'a');
    let bob = IdentityFixture::new(22, "alpha", "bob", 'b');
    let carol = IdentityFixture::new(25, "alpha", "carol", 'e');
    let mallory = IdentityFixture::new(33, "beta", "mallory", 'c');
    let host_owner = IdentityFixture::new(44, "alpha", "hostowner", 'd');

    let (wrong_scope_tok, wrong_scope_grant) =
        alice.service_token_and_grant(55, "viewer", "grant-pan-only", "pan:read");
    let (read_only_tok, read_only_grant) =
        alice.service_token_and_grant(66, "reader", "grant-horae-read", "horae:read");
    let (full_scope_tok, full_scope_grant) =
        alice.service_token_and_grant(77, "coquette", "grant-horae-rw", "horae:read horae:write");

    std::fs::write(
        paths.jwks_file(),
        serde_json::to_vec_pretty(&json!({
            "keys": [
                alice.jwk_entry(),
                bob.jwk_entry(),
                carol.jwk_entry(),
                mallory.jwk_entry(),
                host_owner.jwk_entry(),
            ]
        })).unwrap(),
    ).unwrap();
    std::fs::write(
        paths.identity_dir().join("grants.json"),
        serde_json::to_vec_pretty(&json!({
            "grants": [wrong_scope_grant, read_only_grant, full_scope_grant]
        })).unwrap(),
    ).unwrap();
    std::fs::write(
        paths.identity_dir().join("owner.json"),
        serde_json::to_vec_pretty(&json!({
            "owner": host_owner.subject,
            "genesis": host_owner.kid,
            "since": now_secs(),
        })).unwrap(),
    ).unwrap();

    // alice's queue is private (default); carol's queue declares sharedsquad visibility.
    let alice_dir = make_soul_dir(&root, &alice, "");
    let carol_dir = make_soul_dir(
        &root,
        &carol,
        "visibility: shared\nreadable_by:\n  - https://subtexture.org/alpha\n",
    );

    let souls = Souls::default();
    souls.add(Soul::open(&alice_dir).unwrap()).unwrap();
    souls.add(Soul::open(&carol_dir).unwrap()).unwrap();

    let app = Arc::new(App {
        souls,
        index: horae::query_index().unwrap(),
        keyring: tessera::Keyring::subtexture_at(paths.jwks_file()),
        gate: Gate::for_paths(paths.clone(), Duration::ZERO),
        started: now(),
        port: 1220,
        cloud_models: Default::default(),
        sizes: Default::default(),
    });
    let (base, _) = spawn_server(router(app)).await;
    let client = reqwest::Client::new();

    // 1. Permissive mode (no global config.toml yet): anonymous reads pass and bump wouldRefuse.
    let r = client.get(format!("{base}/horae/alpha/alice/queue")).send().await.unwrap();
    assert_eq!(r.status(), 200);

    // A broken token is always 401, even in permissive mode.
    let r = client.get(format!("{base}/horae/alpha/alice/queue"))
        .bearer_auth("not.a.jwt")
        .send().await.unwrap();
    assert_eq!(r.status(), 401);
    assert!(r.headers().get(header::WWW_AUTHENTICATE).unwrap().to_str().unwrap().contains("Bearer"));

    // A valid token belonging to another user cannot write alice's queue even in permissive mode.
    let r = client.post(format!("{base}/horae/alpha/alice/queue"))
        .bearer_auth(mallory.plain_token())
        .json(&json!({ "process": "image", "payload": { "prompt": "sunset" } }))
        .send().await.unwrap();
    assert_eq!(r.status(), 403);

    // Permissive 404 still names known stores for local convenience.
    let r = client.get(format!("{base}/horae/alpha/nobody/queue")).send().await.unwrap();
    assert_eq!(r.status(), 404);
    let body: Value = r.json().await.unwrap();
    assert!(body["error"].as_str().unwrap().contains("stores here:"));

    let health: Value = client.get(format!("{base}/horae/health")).send().await.unwrap().json().await.unwrap();
    assert_eq!(health["ok"], true);
    assert_eq!(health["port"], 1220);
    assert_eq!(health["authMode"], "permissive");
    assert!(health["wouldRefuse"].as_u64().unwrap() >= 1);
    assert!(health["startedAt"].as_str().is_some());
    assert!(health["upstreamLastAnswer"].is_object());

    // 2. Switch to enforced mode.
    std::fs::write(paths.global_config_file(), "auth_mode = \"enforced\"\n").unwrap();

    // Open routes remain 200 without any token in enforced mode.
    for open_path in ["/horae/health", "/horae/whoami", "/horae/stores", "/horae/api-docs/openapi.json"] {
        let r = client.get(format!("{base}{open_path}")).send().await.unwrap();
        assert_eq!(r.status(), 200, "open route {open_path} must answer 200 without token");
    }

    // OpenAPI spec documents the new health and store fields.
    let spec: Value = client.get(format!("{base}/horae/api-docs/openapi.json")).send().await.unwrap().json().await.unwrap();
    let health_props = &spec["components"]["schemas"]["HealthResponse"]["properties"];
    for field in ["ok", "port", "startedAt", "authMode", "wouldRefuse", "oldestWaitingSecs", "upstreamLastAnswer"] {
        assert!(health_props.get(field).is_some(), "OpenAPI HealthResponse missing {field}");
    }
    assert!(spec["components"]["schemas"]["StoreInfo"]["properties"].get("graphs").is_some());

    // /horae/stores redacts `folder` for anonymous and unauthorized callers while serving `graphs`.
    let anon_stores: Vec<Value> = client.get(format!("{base}/horae/stores")).send().await.unwrap().json().await.unwrap();
    assert_eq!(anon_stores.len(), 2);
    for s in &anon_stores {
        assert!(s.get("folder").is_none(), "anonymous /horae/stores leaked folder: {s}");
        assert!(s["graphs"].as_array().is_some_and(|g| !g.is_empty()));
    }

    // Squadmate bob sees folder on shared carol, not on private alice.
    let bob_stores: Vec<Value> = client.get(format!("{base}/horae/stores"))
        .bearer_auth(bob.plain_token())
        .send().await.unwrap().json().await.unwrap();
    let bob_alice = bob_stores.iter().find(|s| s["store"] == "alice").unwrap();
    let bob_carol = bob_stores.iter().find(|s| s["store"] == "carol").unwrap();
    assert!(bob_alice.get("folder").is_none());
    assert!(bob_carol.get("folder").and_then(|v| v.as_str()).is_some());

    // Machine owner sees folder on every store.
    let owner_stores: Vec<Value> = client.get(format!("{base}/horae/stores"))
        .bearer_auth(host_owner.plain_token())
        .send().await.unwrap().json().await.unwrap();
    for s in &owner_stores {
        assert!(s.get("folder").and_then(|v| v.as_str()).is_some());
    }

    // Anonymous store reads and writes get 401 + WWW-Authenticate: Bearer.
    for (method_get, url) in [
        (true, format!("{base}/horae/alpha/alice/queue")),
        (true, format!("{base}/horae/alpha/alice/sparql?query=SELECT%20*%20WHERE%20%7B%20%3Fs%20%3Fp%20%3Fo%20%7D")),
        (false, format!("{base}/horae/alpha/alice/queue")),
        (false, format!("{base}/horae/alpha/alice/enqueue")),
    ] {
        let r = if method_get {
            client.get(&url).send().await.unwrap()
        } else {
            client.post(&url).json(&json!({ "process": "image", "payload": { "prompt": "p" } })).send().await.unwrap()
        };
        assert_eq!(r.status(), 401, "{url}");
        let www = r.headers().get(header::WWW_AUTHENTICATE).unwrap().to_str().unwrap();
        assert!(www.starts_with("Bearer"), "{www}");
    }

    // Outsider mallory and squadmate bob get 403 on alice's private queue.
    for tok in [mallory.plain_token(), bob.plain_token()] {
        let r = client.get(format!("{base}/horae/alpha/alice/queue")).bearer_auth(&tok).send().await.unwrap();
        assert_eq!(r.status(), 403);
        let r = client.post(format!("{base}/horae/alpha/alice/queue")).bearer_auth(&tok)
            .json(&json!({ "process": "image", "payload": { "prompt": "p" } })).send().await.unwrap();
        assert_eq!(r.status(), 403);
    }

    // Declarative sharing: bob can read carol's shared queue and SPARQL, but cannot write to it; mallory gets 403.
    let r = client.get(format!("{base}/horae/alpha/carol/queue")).bearer_auth(bob.plain_token()).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let r = client.get(format!("{base}/horae/alpha/carol/sparql?query=ASK%20%7B%20%3Fs%20a%20horae%3AQueueItem%20%7D"))
        .bearer_auth(bob.plain_token()).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let r = client.post(format!("{base}/horae/alpha/carol/queue")).bearer_auth(bob.plain_token())
        .json(&json!({ "process": "image", "payload": { "prompt": "p" } })).send().await.unwrap();
    assert_eq!(r.status(), 403);
    let r = client.get(format!("{base}/horae/alpha/carol/queue")).bearer_auth(mallory.plain_token()).send().await.unwrap();
    assert_eq!(r.status(), 403);

    // Service scope enforcement: wrong scope gets 403 insufficient_scope.
    let r = client.get(format!("{base}/horae/alpha/alice/queue")).bearer_auth(&wrong_scope_tok).send().await.unwrap();
    assert_eq!(r.status(), 403);
    let www = r.headers().get(header::WWW_AUTHENTICATE).unwrap().to_str().unwrap();
    assert!(www.contains("insufficient_scope") && www.contains("horae:read"), "{www}");

    // Read-only service token reads (200) and is refused on write (403 insufficient_scope horae:write).
    let r = client.get(format!("{base}/horae/alpha/alice/queue")).bearer_auth(&read_only_tok).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let r = client.post(format!("{base}/horae/alpha/alice/queue")).bearer_auth(&read_only_tok)
        .json(&json!({ "process": "image", "payload": { "prompt": "p" } })).send().await.unwrap();
    assert_eq!(r.status(), 403);
    let www = r.headers().get(header::WWW_AUTHENTICATE).unwrap().to_str().unwrap();
    assert!(www.contains("insufficient_scope") && www.contains("horae:write"), "{www}");

    // Full service token, store owner, and machine owner succeed (201 / 200).
    let r = client.post(format!("{base}/horae/alpha/alice/queue")).bearer_auth(&full_scope_tok)
        .json(&json!({ "process": "image", "payload": { "prompt": "harbour" } })).send().await.unwrap();
    assert_eq!(r.status(), 201);
    let created: Value = r.json().await.unwrap();
    assert_eq!(created["payload"]["requestedBy"], alice.subject);
    assert_eq!(created["payload"]["requestedThrough"], "coquette");

    for tok in [alice.plain_token(), host_owner.plain_token()] {
        let r = client.post(format!("{base}/horae/alpha/alice/queue")).bearer_auth(&tok)
            .json(&json!({ "process": "image", "payload": { "prompt": "harbour" } })).send().await.unwrap();
        assert_eq!(r.status(), 201);
        let r = client.post(format!("{base}/horae/alpha/alice/enqueue")).bearer_auth(&tok)
            .json(&json!({ "origin": "direct-prompt", "mode": "render_see", "prompt": "harbour" })).send().await.unwrap();
        assert_eq!(r.status(), 200);
        let r = client.get(format!("{base}/horae/alpha/alice/queue")).bearer_auth(&tok).send().await.unwrap();
        assert_eq!(r.status(), 200);
    }

    // Enforced 404 never enumerates served stores.
    let r = client.get(format!("{base}/horae/alpha/missing/queue"))
        .bearer_auth(alice.plain_token()).send().await.unwrap();
    assert_eq!(r.status(), 404);
    let err: Value = r.json().await.unwrap();
    assert_eq!(err["error"], "no store alpha/missing");

    let r = client.post(format!("{base}/horae/alpha/missing/enqueue"))
        .bearer_auth(alice.plain_token())
        .json(&json!({ "origin": "direct-prompt", "mode": "render_see", "prompt": "p" }))
        .send().await.unwrap();
    assert_eq!(r.status(), 404);
    let err: Value = r.json().await.unwrap();
    assert_eq!(err["detail"], "no store alpha/missing");

    // 3. Malformed config.toml fails closed to enforced mode.
    std::fs::write(paths.global_config_file(), "auth_mode = \"typo-mode\"\n").unwrap();
    let health: Value = client.get(format!("{base}/horae/health")).send().await.unwrap().json().await.unwrap();
    assert_eq!(health["authMode"], "enforced");
    let r = client.get(format!("{base}/horae/alpha/alice/queue")).send().await.unwrap();
    assert_eq!(r.status(), 401);
}

#[tokio::test]
async fn oldest_waiting_secs_excludes_parked_compose_items() {
    let root = temp_dir("oldest");
    let home = root.join("home");
    let paths = tessera::SubtexturePaths::for_home(&home);
    let alice = IdentityFixture::new(12, "alpha", "alice", 'a');
    let alice_dir = make_soul_dir(&root, &alice, "");

    // Write a parked compose item aged 3 days directly into .horae/files before opening.
    let files_dir = alice_dir.join(".horae/files");
    std::fs::create_dir_all(&files_dir).unwrap();
    let three_days_ago = now() - chrono::Duration::days(3);
    let parked = QueueItem {
        id: "parkedcomp01".into(),
        title: None,
        description: None,
        created_date: three_days_ago,
        updated_date: three_days_ago,
        related_to_id: Vec::new(),
        process: Process::Image,
        origin: Origin::Chevron,
        status: Status::Queued,
        step: Some(Step::Compose),
        priority: 1,
        claimed_date: None,
        claimed_by: None,
        attempts: 0,
        last_error: None,
        payload: json!({ "chevron": ">> old parked request <<" }),
    };
    std::fs::write(
        files_dir.join("parkedcomp01.json"),
        serde_json::to_vec_pretty(&parked).unwrap(),
    ).unwrap();

    let soul = Soul::open(&alice_dir).unwrap();
    let souls = Souls::default();
    souls.add(soul).unwrap();

    let app = Arc::new(App {
        souls: souls.clone(),
        index: horae::query_index().unwrap(),
        keyring: tessera::Keyring::Off,
        gate: Gate::for_paths(paths, Duration::ZERO),
        started: now(),
        port: 1220,
        cloud_models: Default::default(),
        sizes: Default::default(),
    });
    let (base, _) = spawn_server(router(app)).await;
    let client = reqwest::Client::new();

    // Only a parked compose item exists -> oldestWaitingSecs must be null.
    let h: Value = client.get(format!("{base}/horae/health")).send().await.unwrap().json().await.unwrap();
    assert!(h["oldestWaitingSecs"].is_null(), "parked compose item must not count: {h}");

    // Add an active render item aged 12 seconds -> oldestWaitingSecs reflects it, not 3 days.
    let twelve_secs_ago = now() - chrono::Duration::seconds(12);
    let active = QueueItem {
        id: "activerend01".into(),
        title: None,
        description: None,
        created_date: twelve_secs_ago,
        updated_date: twelve_secs_ago,
        related_to_id: Vec::new(),
        process: Process::Image,
        origin: Origin::Direct,
        status: Status::Queued,
        step: Some(Step::Render),
        priority: 1,
        claimed_date: None,
        claimed_by: None,
        attempts: 0,
        last_error: None,
        payload: json!({ "prompt": "sea mist" }),
    };
    souls.list()[0].add(active).unwrap();

    let h: Value = client.get(format!("{base}/horae/health")).send().await.unwrap().json().await.unwrap();
    let secs = h["oldestWaitingSecs"].as_i64().expect("active render item reported");
    assert!((10..120).contains(&secs), "unexpected oldestWaitingSecs {secs}");
}

#[derive(Clone)]
struct MockUpstream {
    expected_service_token: String,
    png_b64: String,
    pan_expired_refusals: Arc<AtomicUsize>,
    pan_deliveries: Arc<AtomicUsize>,
    iris_renders: Arc<AtomicUsize>,
}

#[allow(clippy::result_large_err)]
fn check_bearer(headers: &HeaderMap, state: &MockUpstream, count_expired: bool) -> Result<(), Response> {
    let auth = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or("");
    let Some(tok) = auth.strip_prefix("Bearer ") else {
        return Err((StatusCode::UNAUTHORIZED, "missing bearer token").into_response());
    };
    if tok == "expired-caller-token" {
        if count_expired {
            state.pan_expired_refusals.fetch_add(1, Ordering::SeqCst);
        }
        return Err((StatusCode::UNAUTHORIZED, "caller token expired").into_response());
    }
    if tok != state.expected_service_token {
        return Err((StatusCode::UNAUTHORIZED, "service token stale").into_response());
    }
    Ok(())
}

async fn mock_iris_render(State(st): State<MockUpstream>, headers: HeaderMap) -> Response {
    if let Err(r) = check_bearer(&headers, &st, false) {
        return r;
    }
    st.iris_renders.fetch_add(1, Ordering::SeqCst);
    Json(json!({ "images": [st.png_b64] })).into_response()
}

async fn mock_pan_sparql(State(st): State<MockUpstream>, headers: HeaderMap) -> Response {
    if let Err(r) = check_bearer(&headers, &st, true) {
        return r;
    }
    Json(json!({ "head": { "vars": ["media"] }, "results": { "bindings": [] } })).into_response()
}

async fn mock_pan_media(State(st): State<MockUpstream>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    if let Err(r) = check_bearer(&headers, &st, true) {
        return r;
    }
    assert!(body.starts_with(b"\x89PNG\r\n\x1a\n"));
    let n = st.pan_deliveries.fetch_add(1, Ordering::SeqCst) + 1;
    (StatusCode::CREATED, Json(json!({ "id": format!("<pan/Image/delivered0{n}>"), "statements": 7 }))).into_response()
}

#[tokio::test]
async fn service_token_fallback_and_refresh_deliver_when_caller_token_expired_or_absent() {
    let png = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/tiny.png")).unwrap();
    let mock_state = MockUpstream {
        expected_service_token: "service-tok-fresh".into(),
        png_b64: STANDARD.encode(&png),
        pan_expired_refusals: Arc::new(AtomicUsize::new(0)),
        pan_deliveries: Arc::new(AtomicUsize::new(0)),
        iris_renders: Arc::new(AtomicUsize::new(0)),
    };
    let upstream = Router::new()
        .route("/render", post(mock_iris_render))
        .route("/pan/alpha/alice/sparql", get(mock_pan_sparql))
        .route("/pan/alpha/alice/media", post(mock_pan_media))
        .with_state(mock_state.clone());
    let (upstream_url, _) = spawn_server(upstream).await;

    // First mint returns a stale service token (provoking a 401 from Iris);
    // refresh_on_401 mints the fresh token accepted by both Iris and pand.
    let mints = Arc::new(AtomicUsize::new(0));
    let mints_cl = mints.clone();
    let service = ServiceToken::with_fetcher(Duration::from_secs(600), move || {
        let n = mints_cl.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            Some("service-tok-stale".into())
        } else {
            Some("service-tok-fresh".into())
        }
    });

    let root = temp_dir("delivery");
    let alice = IdentityFixture::new(11, "alpha", "alice", 'a');
    let alice_dir = make_soul_dir(&root, &alice, "");
    let soul = Soul::open(&alice_dir).unwrap();
    let souls = Souls::default();
    souls.add(soul).unwrap();
    let soul_ref = souls.list()[0].clone();

    let at = now();
    let with_expired = QueueItem {
        id: "itemexpired1".into(),
        title: None,
        description: None,
        created_date: at,
        updated_date: at,
        related_to_id: Vec::new(),
        process: Process::Image,
        origin: Origin::Direct,
        status: Status::Queued,
        step: Some(Step::Render),
        priority: 0,
        claimed_date: None,
        claimed_by: None,
        attempts: 0,
        last_error: None,
        payload: json!({ "prompt": "lantern in fog" }),
    };
    soul_ref.add_with_token(with_expired, Some("expired-caller-token")).unwrap();

    let without_caller = QueueItem {
        id: "itemnotoken2".into(),
        title: None,
        description: None,
        created_date: at,
        updated_date: at,
        related_to_id: Vec::new(),
        process: Process::Image,
        origin: Origin::Direct,
        status: Status::Queued,
        step: Some(Step::Render),
        priority: 1,
        claimed_date: None,
        claimed_by: None,
        attempts: 0,
        last_error: None,
        payload: json!({ "prompt": "quiet courtyard" }),
    };
    soul_ref.add_with_token(without_caller, None).unwrap();

    let cfg = Config {
        render_url: upstream_url.clone(),
        pan_url: upstream_url.clone(),
        deliver: true,
        ..Config::default()
    };
    let list = souls.list();

    // Run blocking worker passes off the async runtime thread so mock axum can answer.
    let (cfg1, list1, svc1) = (cfg.clone(), list.clone(), service.clone());
    tokio::task::spawn_blocking(move || {
        let http = reqwest::blocking::Client::new();
        assert_eq!(horae::worker::pass(&cfg1, &http, &list1, "image/1", false, false, &svc1), (true, false));
        assert_eq!(horae::worker::pass(&cfg1, &http, &list1, "image/deliver", true, false, &svc1), (true, false));
        assert_eq!(horae::worker::pass(&cfg1, &http, &list1, "image/1", false, false, &svc1), (true, false));
        assert_eq!(horae::worker::pass(&cfg1, &http, &list1, "image/deliver", true, false, &svc1), (true, false));
    }).await.unwrap();

    let first = soul_ref.get("itemexpired1").unwrap();
    assert_eq!(first.status, Status::Completed);
    assert!(first.related_to_id.contains(&"pan/Image/delivered01".to_string()));
    assert_eq!(
        first.payload["tokenRefused"].as_str(),
        Some("caller token expired"),
        "expired caller token refusal must remain recorded after service-token rescue"
    );

    let second = soul_ref.get("itemnotoken2").unwrap();
    assert_eq!(second.status, Status::Completed);
    assert!(second.related_to_id.contains(&"pan/Image/delivered02".to_string()));
    assert!(second.payload.get("tokenRefused").is_none());

    assert_eq!(mock_state.iris_renders.load(Ordering::SeqCst), 2);
    assert_eq!(mock_state.pan_deliveries.load(Ordering::SeqCst), 2);
    assert!(mock_state.pan_expired_refusals.load(Ordering::SeqCst) >= 2);
    assert_eq!(mints.load(Ordering::SeqCst), 2, "stale token minted once, refreshed once, then cached");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn config_ports_stores_registry_and_daemon_status_cli() {
    let root = temp_dir("cfg");
    let home = root.join("home");
    let paths = tessera::SubtexturePaths::for_home(&home);
    std::fs::create_dir_all(paths.subtexture_config_dir()).unwrap();

    // 1. Defaults with no config files.
    let d = horae::config::load_for_paths(&paths).unwrap();
    assert_eq!(d.port, 7405);
    assert_eq!(d.render_url, "http://127.0.0.1:7406");
    assert_eq!(d.pan_url, "http://127.0.0.1:7403");
    assert_eq!(d.syrinx_url, "http://127.0.0.1:7400");
    assert_eq!(horae::config::gitlexd_url_for_paths(&paths), "http://127.0.0.1:7401");

    // 2. Shared [ports] in global config.toml populate unset Horae endpoints.
    std::fs::write(
        paths.global_config_file(),
        "auth_mode = \"permissive\"\n\n[ports]\nhorae = 2220\niris = 2215\npan = 8401\nsyrinx = 8405\ngit-lex = 8402\n",
    ).unwrap();
    let g = horae::config::load_for_paths(&paths).unwrap();
    assert_eq!(g.port, 2220);
    assert_eq!(g.render_url, "http://127.0.0.1:2215");
    assert_eq!(g.pan_url, "http://127.0.0.1:8401");
    assert_eq!(g.syrinx_url, "http://127.0.0.1:8405");
    assert_eq!(horae::config::gitlexd_url_for_paths(&paths), "http://127.0.0.1:8402");

    // 3. Explicit horae/config.toml overrides global [ports], while unknown keys still error.
    std::fs::create_dir_all(paths.subtexture_app_config_dir("horae")).unwrap();
    std::fs::write(
        paths.subtexture_app_config_file("horae"),
        "pan_url = \"http://127.0.0.1:9401\"\n",
    ).unwrap();
    let o = horae::config::load_for_paths(&paths).unwrap();
    assert_eq!(o.port, 2220);
    assert_eq!(o.pan_url, "http://127.0.0.1:9401");

    std::fs::write(paths.subtexture_app_config_file("horae"), "unknown_key = 1\n").unwrap();
    assert!(horae::config::load_for_paths(&paths).is_err());
    std::fs::remove_file(paths.subtexture_app_config_file("horae")).unwrap();

    // 4. stores.toml discovery supports [[stores]] path = "..." with ~/ expansion.
    let soul_in_home = home.join("souls/alpha/alice");
    std::fs::create_dir_all(&soul_in_home).unwrap();
    std::fs::write(
        paths.stores_registry_file(),
        "[[stores]]\npath = \"~/souls/alpha/alice\"\norg = \"alpha\"\nstore = \"alice\"\n",
    ).unwrap();
    let found = horae::config::registered_stores(&paths);
    assert_eq!(found, vec![soul_in_home]);

    // 5. `horae daemon status` and `horae status --json` CLI exit 0 when healthy and 1 when down.
    let app = Arc::new(App {
        souls: Souls::default(),
        index: horae::query_index().unwrap(),
        keyring: tessera::Keyring::Off,
        gate: Gate::for_paths(paths.clone(), Duration::ZERO),
        started: now(),
        port: 2220,
        cloud_models: Default::default(),
        sizes: Default::default(),
    });
    let (live_url, _) = spawn_server(router(app)).await;
    let bin = env!("CARGO_BIN_EXE_horae");

    let out = std::process::Command::new(bin)
        .args(["daemon", "status", "--json"])
        .env("HOME", &home)
        .env("HORAED_URL", &live_url)
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["port"], 2220);

    let out_human = std::process::Command::new(bin)
        .arg("status")
        .env("HOME", &home)
        .env("HORAED_URL", &live_url)
        .output()
        .unwrap();
    assert!(out_human.status.success());
    assert!(String::from_utf8_lossy(&out_human.stdout).contains("horaed running"));

    let out_down = std::process::Command::new(bin)
        .args(["daemon", "status"])
        .env("HOME", &home)
        .env("HORAED_URL", "http://127.0.0.1:1")
        .output()
        .unwrap();
    assert_eq!(out_down.status.code(), Some(1));
}
