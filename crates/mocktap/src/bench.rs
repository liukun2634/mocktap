use std::net::SocketAddr;
use std::sync::{Arc, RwLock};
use std::time::Instant;

use http_body_util::{BodyExt, Empty};
use hyper::Request;
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use mocktap_core::{
    EXAMPLE_DB_JSON, EXAMPLE_OPENAPI_YAML, JsonDb, MockConfig, RedactionConfig, load_spec_from_str,
};
use tokio::net::{TcpListener, TcpStream};

use crate::server::{
    FaultConfig, JsonServerState, MockServerState, build_json_router, build_mock_router,
};
use crate::telemetry::{ServerMode, TelemetryStore, percentile};

#[derive(Debug, Clone)]
pub struct BenchCaseResult {
    pub name: String,
    pub requests: usize,
    pub clients: usize,
    pub cold_start_ms: f64,
    pub total_secs: f64,
    pub rps: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
}

pub async fn run_bench(requests: usize, clients: usize) -> anyhow::Result<Vec<BenchCaseResult>> {
    let clients = clients.max(1);
    let requests = requests.max(clients);

    println!(
        "Running mocktap built-in benchmark ({requests} requests, {clients} concurrent HTTP/1.1 keep-alive clients)...\n"
    );

    let mut results = Vec::new();

    // 1. OpenAPI mock (static example)
    results.push(bench_mock_case("mocktap mock (static)", false, requests, clients).await?);

    // 2. OpenAPI mock (--dynamic --seed 42)
    results.push(bench_mock_case("mocktap mock --dynamic", true, requests, clients).await?);

    // 3. json-server (GET /posts?author=alice&_sort=views&_order=desc)
    results.push(bench_json_case("mocktap json (filter+sort)", requests, clients).await?);

    println!(
        "{:<30} {:>10} {:>12} {:>10} {:>10} {:>10}",
        "Benchmark", "ColdStart", "Throughput", "P50", "P95", "P99"
    );
    println!("{}", "-".repeat(86));
    for r in &results {
        println!(
            "{:<30} {:>8.2}ms {:>9.0} r/s {:>8.3}ms {:>8.3}ms {:>8.3}ms",
            r.name, r.cold_start_ms, r.rps, r.p50_ms, r.p95_ms, r.p99_ms
        );
    }

    Ok(results)
}

async fn bench_mock_case(
    name: &str,
    dynamic: bool,
    requests: usize,
    clients: usize,
) -> anyhow::Result<BenchCaseResult> {
    let cold_start = Instant::now();
    let spec = load_spec_from_str(EXAMPLE_OPENAPI_YAML)?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let telemetry = TelemetryStore::new(
        ServerMode::Mock,
        addr.to_string(),
        "bench".into(),
        None,
        None,
        false,
        RedactionConfig::default(),
    )?;
    let app = build_mock_router(MockServerState {
        spec: Arc::new(RwLock::new(spec)),
        mock_config: MockConfig { dynamic, seed: 42 },
        fault_config: FaultConfig::default(),
        validate_request: false,
        cors: false,
        quiet: true,
        telemetry,
    });
    let cold_start_ms = cold_start.elapsed().as_secs_f64() * 1000.0;

    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = rx.await;
            })
            .await;
    });

    let result =
        drive_http1_keepalive(name, addr, "/pets", requests, clients, cold_start_ms).await?;

    let _ = tx.send(());
    let _ = server_handle.await;
    Ok(result)
}

async fn bench_json_case(
    name: &str,
    requests: usize,
    clients: usize,
) -> anyhow::Result<BenchCaseResult> {
    let cold_start = Instant::now();
    let db = JsonDb::from_str(EXAMPLE_DB_JSON, false)?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let telemetry = TelemetryStore::new(
        ServerMode::Json,
        addr.to_string(),
        "bench".into(),
        None,
        None,
        false,
        RedactionConfig::default(),
    )?;
    let app = build_json_router(JsonServerState {
        db: Arc::new(RwLock::new(db)),
        db_path: None,
        persist_writes: false,
        fault_config: FaultConfig::default(),
        cors: false,
        quiet: true,
        last_self_write: Arc::new(RwLock::new(None)),
        telemetry,
    });
    let cold_start_ms = cold_start.elapsed().as_secs_f64() * 1000.0;

    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = rx.await;
            })
            .await;
    });

    let result = drive_http1_keepalive(
        name,
        addr,
        "/posts?author=alice&_sort=views&_order=desc",
        requests,
        clients,
        cold_start_ms,
    )
    .await?;

    let _ = tx.send(());
    let _ = server_handle.await;
    Ok(result)
}

async fn drive_http1_keepalive(
    name: &str,
    addr: SocketAddr,
    uri_path: &str,
    total_requests: usize,
    clients: usize,
    cold_start_ms: f64,
) -> anyhow::Result<BenchCaseResult> {
    let per_client = total_requests / clients;
    let remainder = total_requests % clients;
    let host_header = addr.to_string();

    let wall_start = Instant::now();
    let mut handles = Vec::with_capacity(clients);

    for worker_idx in 0..clients {
        let count = per_client + usize::from(worker_idx < remainder);
        let uri_owned = uri_path.to_string();
        let host_owned = host_header.clone();

        handles.push(tokio::spawn(async move {
            let stream = TcpStream::connect(addr).await?;
            stream.set_nodelay(true)?;
            let io = TokioIo::new(stream);
            let (mut sender, conn) = http1::handshake(io).await?;
            tokio::spawn(async move {
                let _ = conn.await;
            });

            let mut latencies_ms = Vec::with_capacity(count);
            for _ in 0..count {
                let req = Request::builder()
                    .method("GET")
                    .uri(&uri_owned)
                    .header("Host", &host_owned)
                    .header("Connection", "keep-alive")
                    .body(Empty::<Bytes>::new())?;

                let t0 = Instant::now();
                let resp = sender.send_request(req).await?;
                let _ = resp.into_body().collect().await?;
                latencies_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
            anyhow::Ok(latencies_ms)
        }));
    }

    let mut all_latencies = Vec::with_capacity(total_requests);
    for h in handles {
        let worker_lats = h.await??;
        all_latencies.extend(worker_lats);
    }
    let total_secs = wall_start.elapsed().as_secs_f64().max(1e-9);

    all_latencies.sort_by(|a, b| a.total_cmp(b));
    let rps = total_requests as f64 / total_secs;

    Ok(BenchCaseResult {
        name: name.to_string(),
        requests: total_requests,
        clients,
        cold_start_ms,
        total_secs,
        rps,
        p50_ms: percentile(&all_latencies, 50.0),
        p95_ms: percentile(&all_latencies, 95.0),
        p99_ms: percentile(&all_latencies, 99.0),
    })
}
