use std::net::SocketAddr;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::Router;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use mocktap::bench::run_bench;
use mocktap::commands::{CheckArgs, Cli, Commands, InitArgs, cmd_check, run_cli};
use mocktap::server::{
    JsonServerState, MockServerState, ProxyServerState, build_json_router, build_mock_router,
    build_proxy_router, spawn_db_watcher, spawn_spec_watcher,
};
use mocktap::telemetry::{ServerMode, TelemetryStore};
use mocktap_core::{EXAMPLE_DB_JSON, EXAMPLE_OPENAPI_YAML, JsonDb, MockConfig, load_spec_from_str};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;

async fn spawn_router(router: Router) -> (SocketAddr, tokio::sync::oneshot::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router)
            .with_graceful_shutdown(async {
                let _ = rx.await;
            })
            .await;
    });
    (addr, tx)
}

#[tokio::test]
async fn e2e_mock_static_dynamic_prefer_validation_cors_and_hot_reload() {
    let tmp = TempDir::new().unwrap();
    let spec_path = tmp.path().join("api.yaml");
    std::fs::write(&spec_path, EXAMPLE_OPENAPI_YAML).unwrap();

    let spec = load_spec_from_str(EXAMPLE_OPENAPI_YAML).unwrap();
    let spec_lock = Arc::new(RwLock::new(spec));
    let telemetry = TelemetryStore::new(
        ServerMode::Mock,
        "127.0.0.1:0".into(),
        spec_path.display().to_string(),
        None,
        None,
        false,
    )
    .unwrap();

    let _watcher = spawn_spec_watcher(
        spec_path.clone(),
        Arc::clone(&spec_lock),
        Arc::clone(&telemetry),
        true,
    )
    .unwrap();

    let router = build_mock_router(MockServerState {
        spec: Arc::clone(&spec_lock),
        mock_config: MockConfig {
            dynamic: false,
            seed: 42,
        },
        validate_request: true,
        cors: true,
        quiet: true,
        telemetry: Arc::clone(&telemetry),
    });

    let (addr, shutdown) = spawn_router(router).await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // 1. Static example + headers + CORS
    let r = client.get(format!("{base}/pets")).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers().get("x-rate-limit").unwrap(), "1000");
    assert_eq!(r.headers().get("access-control-allow-origin").unwrap(), "*");
    let pets: Value = r.json().await.unwrap();
    assert_eq!(pets[0]["name"], "Milo");

    // 2. CORS preflight OPTIONS
    let opt = client
        .request(reqwest::Method::OPTIONS, format!("{base}/pets"))
        .send()
        .await
        .unwrap();
    assert_eq!(opt.status(), 204);
    assert_eq!(
        opt.headers().get("access-control-allow-origin").unwrap(),
        "*"
    );

    // 3. Prefer header selects 404 named example
    let r404 = client
        .get(format!("{base}/pets/550e8400-e29b-41d4-a716-446655440000"))
        .header("Prefer", "code=404, example=not_found")
        .send()
        .await
        .unwrap();
    assert_eq!(r404.status(), 404);
    let err_json: Value = r404.json().await.unwrap();
    assert_eq!(err_json["code"], "NOT_FOUND");

    // 4. Request validation catches invalid POST payload (422)
    let bad_post = client
        .post(format!("{base}/pets"))
        .json(&json!({ "name": "X" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_post.status(), 422);
    let bad_json: Value = bad_post.json().await.unwrap();
    assert!(bad_json["violations"].as_array().unwrap().len() >= 2);

    // 5. Valid POST succeeds with 201 and dynamic override via query
    let ok_post = client
        .post(format!("{base}/pets?__dynamic=true"))
        .json(&json!({ "name": "Milo", "status": "available", "age": 4 }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_post.status(), 201);
    let created: Value = ok_post.json().await.unwrap();
    assert!(created["id"].is_string());

    // 6. Hot-reload spec file with a new `/health` route
    let updated_yaml = r#"
openapi: 3.1.0
info: { title: Reloaded API, version: "2.0.0" }
paths:
  /health:
    get:
      responses:
        "200":
          description: ok
          content:
            application/json:
              example: { "status": "reloaded" }
"#;
    tokio::time::sleep(Duration::from_millis(80)).await;
    std::fs::write(&spec_path, updated_yaml).unwrap();

    let mut reloaded_ok = false;
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(60)).await;
        let resp = client.get(format!("{base}/health")).send().await.unwrap();
        if resp.status() == 200 {
            let body: Value = resp.json().await.unwrap();
            if body["status"] == "reloaded" {
                reloaded_ok = true;
                break;
            }
        }
    }
    assert!(reloaded_ok, "expected --watch to hot-reload OpenAPI spec");

    let _ = shutdown.send(());
}

#[tokio::test]
async fn e2e_proxy_detects_drift_enforces_strict_records_jsonl_and_passes_offline_check() {
    let tmp = TempDir::new().unwrap();
    let spec_path = tmp.path().join("petstore.yaml");
    let record_path = tmp.path().join("traffic.jsonl");
    let report_json_path = tmp.path().join("report.json");
    let report_md_path = tmp.path().join("report.md");
    std::fs::write(&spec_path, EXAMPLE_OPENAPI_YAML).unwrap();

    // Upstream server with:
    // - `/pets` returning a broken response (missing required `status`, invalid `age` type)
    // - `/pets/{petId}` returning an undocumented 418 status code
    let upstream_router = Router::new()
        .route(
            "/pets",
            get(|| async {
                (
                    StatusCode::OK,
                    axum::Json(json!([
                        { "id": "not-a-uuid", "name": "DriftPet", "age": "wrong-type" }
                    ])),
                )
            }),
        )
        .route(
            "/pets/{petId}",
            get(|| async {
                (
                    StatusCode::IM_A_TEAPOT,
                    axum::Json(json!({ "brew": "tea" })),
                )
                    .into_response()
            }),
        );
    let (up_addr, up_shutdown) = spawn_router(upstream_router).await;

    let spec = load_spec_from_str(EXAMPLE_OPENAPI_YAML).unwrap();
    let spec_lock = Arc::new(RwLock::new(spec));

    // Passive proxy with JSONL recording
    let passive_telemetry = TelemetryStore::new(
        ServerMode::Proxy,
        "127.0.0.1:0".into(),
        "petstore".into(),
        Some(format!("http://{up_addr}")),
        Some(record_path.clone()),
        true,
    )
    .unwrap();
    let passive_router = build_proxy_router(ProxyServerState {
        spec: Arc::clone(&spec_lock),
        upstream: format!("http://{up_addr}"),
        client: reqwest::Client::new(),
        fail_on_errors: false,
        cors: false,
        quiet: true,
        telemetry: Arc::clone(&passive_telemetry),
    });
    let (proxy_addr, proxy_shutdown) = spawn_router(passive_router).await;

    // Strict proxy
    let strict_telemetry = TelemetryStore::new(
        ServerMode::Proxy,
        "127.0.0.1:0".into(),
        "petstore".into(),
        Some(format!("http://{up_addr}")),
        None,
        false,
    )
    .unwrap();
    let strict_router = build_proxy_router(ProxyServerState {
        spec: Arc::clone(&spec_lock),
        upstream: format!("http://{up_addr}"),
        client: reqwest::Client::new(),
        fail_on_errors: true,
        cors: false,
        quiet: true,
        telemetry: strict_telemetry,
    });
    let (strict_addr, strict_shutdown) = spawn_router(strict_router).await;

    let client = reqwest::Client::new();

    // 1. Passive proxy forwards upstream 200 but injects X-Mocktap-Violations header
    let r1 = client
        .get(format!("http://{proxy_addr}/pets"))
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), 200);
    let v_count: usize = r1
        .headers()
        .get("x-mocktap-violations")
        .unwrap()
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(v_count >= 3, "expected >=3 violations, got {v_count}");
    assert!(r1.headers().contains_key("x-mocktap-violation-summary"));

    // 2. Passive proxy forwards undocumented 418 and records violation
    let r2 = client
        .get(format!(
            "http://{proxy_addr}/pets/550e8400-e29b-41d4-a716-446655440000"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), 418);
    assert_eq!(r2.headers().get("x-mocktap-violations").unwrap(), "1");

    // 3. Strict proxy rejects invalid request with 422
    let r3 = client
        .get(format!("http://{strict_addr}/pets?limit=oops"))
        .send()
        .await
        .unwrap();
    assert_eq!(r3.status(), 422);

    // 4. Strict proxy converts upstream response drift into 502
    let r4 = client
        .get(format!("http://{strict_addr}/pets"))
        .send()
        .await
        .unwrap();
    assert_eq!(r4.status(), 502);
    let r4_body: Value = r4.json().await.unwrap();
    assert_eq!(r4_body["upstream_status"], 200);
    assert!(!r4_body["violations"].as_array().unwrap().is_empty());

    // 5. Offline CI gate (`mocktap check`) fails with exit code 1 and writes JSON + Markdown reports
    let exit_code = cmd_check(CheckArgs {
        spec: spec_path,
        traffic: record_path,
        fail_on_violation: true,
        report_json: Some(report_json_path.clone()),
        report_md: Some(report_md_path.clone()),
    })
    .unwrap();
    assert_eq!(exit_code, 1);

    let report_json: Value =
        serde_json::from_str(&std::fs::read_to_string(&report_json_path).unwrap()).unwrap();
    assert_eq!(report_json["total_requests"], 2);
    assert_eq!(report_json["requests_with_violations"], 2);
    let report_md = std::fs::read_to_string(&report_md_path).unwrap();
    assert!(report_md.contains("UNDOCUMENTED_STATUS"));
    assert!(report_md.contains("MISSING_REQUIRED_FIELD"));

    let _ = proxy_shutdown.send(());
    let _ = strict_shutdown.send(());
    let _ = up_shutdown.send(());
}

#[tokio::test]
async fn e2e_json_server_crud_query_persist_and_hot_reload() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("db.json");
    std::fs::write(&db_path, EXAMPLE_DB_JSON).unwrap();

    let db = JsonDb::from_file(&db_path, false).unwrap();
    let db_lock = Arc::new(RwLock::new(db));
    let last_self_write = Arc::new(RwLock::new(None));
    let telemetry = TelemetryStore::new(
        ServerMode::Json,
        "127.0.0.1:0".into(),
        db_path.display().to_string(),
        None,
        None,
        false,
    )
    .unwrap();

    let _watcher = spawn_db_watcher(
        db_path.clone(),
        Arc::clone(&db_lock),
        Arc::clone(&last_self_write),
        Arc::clone(&telemetry),
        true,
    )
    .unwrap();

    let router = build_json_router(JsonServerState {
        db: Arc::clone(&db_lock),
        db_path: Some(db_path.clone()),
        persist_writes: true,
        delay_ms: 0,
        cors: true,
        quiet: true,
        last_self_write,
        telemetry,
    });
    let (addr, shutdown) = spawn_router(router).await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // Filter + Sort + Pagination + X-Total-Count
    let list = client
        .get(format!(
            "{base}/posts?author=alice&_sort=views&_order=desc&_page=1&_limit=1"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(list.status(), 200);
    assert_eq!(list.headers().get("x-total-count").unwrap(), "2");
    let items: Value = list.json().await.unwrap();
    assert_eq!(items.as_array().unwrap().len(), 1);
    assert_eq!(items[0]["id"], 3);

    // Full-text search
    let q_resp = client
        .get(format!("{base}/posts?q=rust"))
        .send()
        .await
        .unwrap();
    let q_items: Value = q_resp.json().await.unwrap();
    assert_eq!(q_items.as_array().unwrap().len(), 1);

    // POST -> persisted atomically to db.json
    let created = client
        .post(format!("{base}/posts"))
        .json(&json!({ "title": "Persisted Post", "author": "eve", "views": 50 }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let created_json: Value = created.json().await.unwrap();
    assert_eq!(created_json["id"], 5);

    // Verify file on disk actually persisted id=5
    let on_disk: Value = serde_json::from_str(&std::fs::read_to_string(&db_path).unwrap()).unwrap();
    assert_eq!(on_disk["posts"].as_array().unwrap().len(), 5);

    // PATCH + PUT + DELETE
    let patched = client
        .patch(format!("{base}/posts/5"))
        .json(&json!({ "views": 123 }))
        .send()
        .await
        .unwrap();
    assert_eq!(patched.status(), 200);
    assert_eq!(patched.json::<Value>().await.unwrap()["views"], 123);

    let put_r = client
        .put(format!("{base}/posts/5"))
        .json(&json!({ "title": "Replaced Title", "author": "eve", "views": 200 }))
        .send()
        .await
        .unwrap();
    assert_eq!(put_r.status(), 200);
    assert_eq!(
        put_r.json::<Value>().await.unwrap()["title"],
        "Replaced Title"
    );

    let del_r = client
        .delete(format!("{base}/posts/5"))
        .send()
        .await
        .unwrap();
    assert_eq!(del_r.status(), 200);

    // External edit hot-reload
    tokio::time::sleep(Duration::from_millis(350)).await;
    std::fs::write(
        &db_path,
        r#"{ "widgets": [ { "id": 1, "name": "gear" } ] }"#,
    )
    .unwrap();

    let mut reloaded = false;
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(60)).await;
        let r = client
            .get(format!("{base}/widgets/1"))
            .send()
            .await
            .unwrap();
        if r.status() == 200 {
            let w: Value = r.json().await.unwrap();
            if w["name"] == "gear" {
                reloaded = true;
                break;
            }
        }
    }
    assert!(reloaded, "expected --watch to hot-reload db.json");

    let _ = shutdown.send(());
}

#[tokio::test]
async fn e2e_init_scaffolds_examples_and_bench_smoke_runs() {
    let tmp = TempDir::new().unwrap();
    let code = run_cli(Cli {
        command: Commands::Init(InitArgs {
            example: true,
            dir: tmp.path().to_path_buf(),
        }),
    })
    .await
    .unwrap();
    assert_eq!(code, 0);
    assert!(tmp.path().join("petstore.openapi.yaml").exists());
    assert!(tmp.path().join("db.json").exists());

    let bench_results = run_bench(200, 4).await.unwrap();
    assert_eq!(bench_results.len(), 3);
    for r in bench_results {
        assert!(r.rps > 0.0);
        assert!(r.p99_ms >= r.p50_ms);
    }
}
