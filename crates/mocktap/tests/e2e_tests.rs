use std::collections::BTreeMap;
use std::io::Cursor;
use std::net::SocketAddr;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use axum::Router;
use axum::http::{Method, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use flate2::read::GzDecoder;
use hyper::body::Bytes;
use mocktap::bench::run_bench;
use mocktap::client::UpstreamClient;
use mocktap::commands::{
    CheckArgs, Cli, Commands, DiffArgs, InitArgs, OutputFormat, check_from_reader, cmd_check,
    cmd_diff, run_cli,
};
use mocktap::metrics::build_metrics_router;
use mocktap::server::{
    FaultConfig, JsonServerState, MockServerState, ProxyServerState, build_json_router,
    build_mock_router, build_proxy_router, spawn_db_watcher, spawn_spec_watcher,
};
use mocktap::telemetry::{ServerMode, TelemetryStore};
use mocktap_core::{
    EXAMPLE_DB_JSON, EXAMPLE_OPENAPI_YAML, JsonDb, MockConfig, REDACTED_PLACEHOLDER,
    RedactionConfig, load_spec_from_str,
};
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

async fn send_json(
    client: &UpstreamClient,
    method: Method,
    url: &str,
    headers: BTreeMap<String, String>,
    body: Option<Value>,
) -> mocktap::client::UpstreamResponse {
    let mut hdrs = headers;
    let bytes = match body {
        Some(v) => {
            hdrs.entry("Content-Type".into())
                .or_insert_with(|| "application/json".into());
            Bytes::from(serde_json::to_vec(&v).unwrap())
        }
        None => Bytes::new(),
    };
    client.send(method, url, &hdrs, bytes).await.unwrap()
}

fn parse_json(resp: &mocktap::client::UpstreamResponse) -> Value {
    serde_json::from_slice(&resp.body).unwrap()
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
        RedactionConfig::default(),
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
        fault_config: FaultConfig::default(),
        validate_request: true,
        cors: true,
        quiet: true,
        telemetry: Arc::clone(&telemetry),
    });

    let (addr, shutdown) = spawn_router(router).await;
    let client = UpstreamClient::new().unwrap();
    let base = format!("http://{addr}");

    // 1. Static example + headers + CORS
    let r = send_json(
        &client,
        Method::GET,
        &format!("{base}/pets"),
        BTreeMap::new(),
        None,
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.headers.get("x-rate-limit").unwrap(), "1000");
    assert_eq!(r.headers.get("access-control-allow-origin").unwrap(), "*");
    let pets = parse_json(&r);
    assert_eq!(pets[0]["name"], "Milo");

    // 2. CORS preflight OPTIONS
    let opt = send_json(
        &client,
        Method::OPTIONS,
        &format!("{base}/pets"),
        BTreeMap::new(),
        None,
    )
    .await;
    assert_eq!(opt.status, 204);
    assert_eq!(opt.headers.get("access-control-allow-origin").unwrap(), "*");

    // 3. Prefer header selects 404 named example
    let r404 = send_json(
        &client,
        Method::GET,
        &format!("{base}/pets/550e8400-e29b-41d4-a716-446655440000"),
        BTreeMap::from([("Prefer".into(), "code=404, example=not_found".into())]),
        None,
    )
    .await;
    assert_eq!(r404.status, 404);
    assert_eq!(parse_json(&r404)["code"], "NOT_FOUND");

    // 4. Request validation catches invalid POST payload (422)
    let bad_post = send_json(
        &client,
        Method::POST,
        &format!("{base}/pets"),
        BTreeMap::new(),
        Some(json!({ "name": "X" })),
    )
    .await;
    assert_eq!(bad_post.status, 422);
    assert!(
        parse_json(&bad_post)["violations"]
            .as_array()
            .unwrap()
            .len()
            >= 2
    );

    // 5. Valid POST succeeds with 201 and dynamic override via query
    let ok_post = send_json(
        &client,
        Method::POST,
        &format!("{base}/pets?__dynamic=true"),
        BTreeMap::new(),
        Some(json!({ "name": "Milo", "status": "available", "age": 4 })),
    )
    .await;
    assert_eq!(ok_post.status, 201);
    assert!(parse_json(&ok_post)["id"].is_string());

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
        let resp = send_json(
            &client,
            Method::GET,
            &format!("{base}/health"),
            BTreeMap::new(),
            None,
        )
        .await;
        if resp.status == 200 && parse_json(&resp)["status"] == "reloaded" {
            reloaded_ok = true;
            break;
        }
    }
    assert!(reloaded_ok, "expected --watch to hot-reload OpenAPI spec");

    let _ = shutdown.send(());
}

#[tokio::test]
async fn e2e_fault_injection_latency_and_prometheus_metrics() {
    let spec = load_spec_from_str(EXAMPLE_OPENAPI_YAML).unwrap();
    let telemetry = TelemetryStore::new(
        ServerMode::Mock,
        "127.0.0.1:0".into(),
        "demo".into(),
        None,
        None,
        false,
        RedactionConfig::default(),
    )
    .unwrap();

    let router = build_mock_router(MockServerState {
        spec: Arc::new(RwLock::new(spec)),
        mock_config: MockConfig::default(),
        fault_config: FaultConfig {
            delay_ms: 25,
            jitter_ms: 10,
            error_rate: 1.0,
            seed: 42,
        },
        validate_request: false,
        cors: false,
        quiet: true,
        telemetry: Arc::clone(&telemetry),
    });

    let (addr, shutdown) = spawn_router(router).await;
    let (metrics_addr, metrics_shutdown) =
        spawn_router(build_metrics_router(Arc::clone(&telemetry))).await;

    let client = UpstreamClient::new().unwrap();
    let t0 = Instant::now();
    let r = send_json(
        &client,
        Method::GET,
        &format!("http://{addr}/pets"),
        BTreeMap::new(),
        None,
    )
    .await;
    assert!(t0.elapsed() >= Duration::from_millis(20));
    assert_eq!(r.status, 500);
    assert_eq!(r.headers.get("x-mocktap-fault").unwrap(), "injected");

    let health = send_json(
        &client,
        Method::GET,
        &format!("http://{metrics_addr}/healthz"),
        BTreeMap::new(),
        None,
    )
    .await;
    assert_eq!(health.status, 200);

    let metrics = send_json(
        &client,
        Method::GET,
        &format!("http://{metrics_addr}/metrics"),
        BTreeMap::new(),
        None,
    )
    .await;
    assert_eq!(metrics.status, 200);
    let body = String::from_utf8(metrics.body.to_vec()).unwrap();
    assert!(
        body.contains(
            "mocktap_requests_total{mode=\"mock\",method=\"GET\",status_class=\"5xx\"} 1"
        )
    );
    assert!(body.contains("mocktap_faults_injected_total{mode=\"mock\"} 1"));
    assert!(body.contains("mocktap_request_duration_ms{mode=\"mock\",quantile=\"0.99\"}"));

    let _ = shutdown.send(());
    let _ = metrics_shutdown.send(());
}

#[tokio::test]
async fn e2e_proxy_redaction_gzip_record_strict_check_and_diff_gate() {
    let tmp = TempDir::new().unwrap();
    let spec_path = tmp.path().join("petstore.yaml");
    let gz_record_path = tmp.path().join("traffic.jsonl.gz");
    let baseline_json = tmp.path().join("baseline.json");
    let current_json = tmp.path().join("current.json");
    let report_md_path = tmp.path().join("report.md");
    let report_junit_path = tmp.path().join("report.junit.xml");
    let diff_junit_path = tmp.path().join("diff.junit.xml");
    std::fs::write(&spec_path, EXAMPLE_OPENAPI_YAML).unwrap();

    let upstream_router = Router::new()
        .route(
            "/pets",
            get(|| async {
                (
                    StatusCode::OK,
                    [("content-type", "application/json")],
                    serde_json::to_string(&json!([
                        {
                            "id": "not-a-uuid",
                            "name": "DriftPet",
                            "age": "wrong-type",
                            "api_key": "super-secret-key"
                        }
                    ]))
                    .unwrap(),
                )
            }),
        )
        .route(
            "/pets/{petId}",
            get(|| async {
                (
                    StatusCode::IM_A_TEAPOT,
                    [("content-type", "application/json")],
                    serde_json::to_string(&json!({ "brew": "tea" })).unwrap(),
                )
                    .into_response()
            }),
        );
    let (up_addr, up_shutdown) = spawn_router(upstream_router).await;

    let spec = load_spec_from_str(EXAMPLE_OPENAPI_YAML).unwrap();
    let spec_lock = Arc::new(RwLock::new(spec));

    // Passive proxy with `--redact` + gzipped `.jsonl.gz` recording
    let passive_telemetry = TelemetryStore::new(
        ServerMode::Proxy,
        "127.0.0.1:0".into(),
        "petstore".into(),
        Some(format!("http://{up_addr}")),
        Some(gz_record_path.clone()),
        true,
        RedactionConfig::enabled_with_extra(vec![]),
    )
    .unwrap();
    let passive_router = build_proxy_router(ProxyServerState {
        spec: Arc::clone(&spec_lock),
        upstream: format!("http://{up_addr}"),
        client: UpstreamClient::new().unwrap(),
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
        RedactionConfig::default(),
    )
    .unwrap();
    let strict_router = build_proxy_router(ProxyServerState {
        spec: Arc::clone(&spec_lock),
        upstream: format!("http://{up_addr}"),
        client: UpstreamClient::new().unwrap(),
        fail_on_errors: true,
        cors: false,
        quiet: true,
        telemetry: strict_telemetry,
    });
    let (strict_addr, strict_shutdown) = spawn_router(strict_router).await;

    let client = UpstreamClient::new().unwrap();

    // 1. Passive proxy with sensitive Authorization header -> redacted in `.jsonl.gz`
    let r1 = send_json(
        &client,
        Method::GET,
        &format!("http://{proxy_addr}/pets"),
        BTreeMap::from([("Authorization".into(), "Bearer live-secret-jwt".into())]),
        None,
    )
    .await;
    assert_eq!(r1.status, 200);
    let v_count: usize = r1
        .headers
        .get("x-mocktap-violations")
        .unwrap()
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(v_count >= 3);

    // 2. Undocumented 418
    let r2 = send_json(
        &client,
        Method::GET,
        &format!("http://{proxy_addr}/pets/550e8400-e29b-41d4-a716-446655440000"),
        BTreeMap::new(),
        None,
    )
    .await;
    assert_eq!(r2.status, 418);

    // 3. Strict proxy rejects invalid request with 422 and drifted response with 502
    let r3 = send_json(
        &client,
        Method::GET,
        &format!("http://{strict_addr}/pets?limit=oops"),
        BTreeMap::new(),
        None,
    )
    .await;
    assert_eq!(r3.status, 422);

    let r4 = send_json(
        &client,
        Method::GET,
        &format!("http://{strict_addr}/pets"),
        BTreeMap::new(),
        None,
    )
    .await;
    assert_eq!(r4.status, 502);
    assert_eq!(parse_json(&r4)["upstream_status"], 200);

    // Finalize gzip stream before reading
    passive_telemetry.finish_recording();

    // Verify redaction inside `.jsonl.gz`
    let gz_file = std::fs::File::open(&gz_record_path).unwrap();
    let mut decompressed = String::new();
    std::io::Read::read_to_string(&mut GzDecoder::new(gz_file), &mut decompressed).unwrap();
    assert!(!decompressed.contains("live-secret-jwt"));
    assert!(!decompressed.contains("super-secret-key"));
    assert!(decompressed.contains(REDACTED_PLACEHOLDER));

    // Verify `check_from_reader` (stdin path) works identically
    let stdin_report = check_from_reader(
        &spec_lock.read().unwrap(),
        Cursor::new(decompressed.as_bytes()),
        "<stdin>",
    )
    .unwrap();
    assert_eq!(stdin_report.total_requests, 2);
    assert!(stdin_report.error_violations >= 4);

    // 4. Offline CI gate (`mocktap check`) reads `.jsonl.gz`, fails with 1, writes JSON/MD/JUnit
    let exit_code = cmd_check(CheckArgs {
        spec: spec_path.clone(),
        traffic: gz_record_path,
        fail_on_violation: true,
        format: OutputFormat::Junit,
        github_annotations: true,
        report_json: Some(current_json.clone()),
        report_md: Some(report_md_path.clone()),
        report_junit: Some(report_junit_path.clone()),
    })
    .unwrap();
    assert_eq!(exit_code, 1);

    let junit_xml = std::fs::read_to_string(&report_junit_path).unwrap();
    assert!(junit_xml.contains("<testsuites"));
    assert!(junit_xml.contains("UNDOCUMENTED_STATUS"));
    assert!(
        std::fs::read_to_string(&report_md_path)
            .unwrap()
            .contains("MISSING_REQUIRED_FIELD")
    );

    // 5. `mocktap diff` detects regressions against a clean baseline report
    let clean_baseline = serde_json::json!({
        "spec_title": "Mocktap Petstore API",
        "spec_version": "1.0.0",
        "total_requests": 2,
        "requests_with_violations": 0,
        "total_violations": 0,
        "error_violations": 0,
        "warning_violations": 0,
        "groups": []
    });
    std::fs::write(
        &baseline_json,
        serde_json::to_string_pretty(&clean_baseline).unwrap(),
    )
    .unwrap();

    let diff_code = cmd_diff(DiffArgs {
        baseline: baseline_json,
        current: current_json.clone(),
        fail_on_regression: true,
        format: OutputFormat::Markdown,
        github_annotations: true,
        report_json: None,
        report_md: None,
        report_junit: Some(diff_junit_path.clone()),
    })
    .unwrap();
    assert_eq!(diff_code, 1);
    assert!(
        std::fs::read_to_string(&diff_junit_path)
            .unwrap()
            .contains("NEW GET /pets")
    );

    // Same report vs itself -> 0 regressions, exit code 0
    let same_code = cmd_diff(DiffArgs {
        baseline: current_json.clone(),
        current: current_json,
        fail_on_regression: true,
        format: OutputFormat::Table,
        github_annotations: false,
        report_json: None,
        report_md: None,
        report_junit: None,
    })
    .unwrap();
    assert_eq!(same_code, 0);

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
        RedactionConfig::default(),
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
        fault_config: FaultConfig::default(),
        cors: true,
        quiet: true,
        last_self_write,
        telemetry,
    });
    let (addr, shutdown) = spawn_router(router).await;
    let client = UpstreamClient::new().unwrap();
    let base = format!("http://{addr}");

    // Filter + Sort + Pagination + X-Total-Count
    let list = send_json(
        &client,
        Method::GET,
        &format!("{base}/posts?author=alice&_sort=views&_order=desc&_page=1&_limit=1"),
        BTreeMap::new(),
        None,
    )
    .await;
    assert_eq!(list.status, 200);
    assert_eq!(list.headers.get("x-total-count").unwrap(), "2");
    let items = parse_json(&list);
    assert_eq!(items.as_array().unwrap().len(), 1);
    assert_eq!(items[0]["id"], 3);

    // Full-text search
    let q_resp = send_json(
        &client,
        Method::GET,
        &format!("{base}/posts?q=rust"),
        BTreeMap::new(),
        None,
    )
    .await;
    assert_eq!(parse_json(&q_resp).as_array().unwrap().len(), 1);

    // POST -> persisted atomically to db.json
    let created = send_json(
        &client,
        Method::POST,
        &format!("{base}/posts"),
        BTreeMap::new(),
        Some(json!({ "title": "Persisted Post", "author": "eve", "views": 50 })),
    )
    .await;
    assert_eq!(created.status, 201);
    assert_eq!(parse_json(&created)["id"], 5);

    let on_disk: Value = serde_json::from_str(&std::fs::read_to_string(&db_path).unwrap()).unwrap();
    assert_eq!(on_disk["posts"].as_array().unwrap().len(), 5);

    // PATCH + PUT + DELETE
    let patched = send_json(
        &client,
        Method::PATCH,
        &format!("{base}/posts/5"),
        BTreeMap::new(),
        Some(json!({ "views": 123 })),
    )
    .await;
    assert_eq!(patched.status, 200);
    assert_eq!(parse_json(&patched)["views"], 123);

    let put_r = send_json(
        &client,
        Method::PUT,
        &format!("{base}/posts/5"),
        BTreeMap::new(),
        Some(json!({ "title": "Replaced Title", "author": "eve", "views": 200 })),
    )
    .await;
    assert_eq!(put_r.status, 200);
    assert_eq!(parse_json(&put_r)["title"], "Replaced Title");

    let del_r = send_json(
        &client,
        Method::DELETE,
        &format!("{base}/posts/5"),
        BTreeMap::new(),
        None,
    )
    .await;
    assert_eq!(del_r.status, 200);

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
        let r = send_json(
            &client,
            Method::GET,
            &format!("{base}/widgets/1"),
            BTreeMap::new(),
            None,
        )
        .await;
        if r.status == 200 && parse_json(&r)["name"] == "gear" {
            reloaded = true;
            break;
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
