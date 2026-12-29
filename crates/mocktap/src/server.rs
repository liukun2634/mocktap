use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use mocktap_core::prng::DeterministicRng;
use mocktap_core::{
    HttpRequestData, HttpResponseData, JsonDb, MockConfig, OpenApiSpec, RouteMatch,
    generate_mock_for_request, load_spec_from_file, validate_request, validate_response,
};
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};

use crate::client::UpstreamClient;
use crate::http_util::{
    apply_cors_headers, cors_preflight_response, header_map_to_btree, is_hop_by_hop_header,
    parse_json_bytes, parse_query_map,
};
use crate::telemetry::{TelemetryStore, count_error_violations};

const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Default)]
pub struct FaultConfig {
    pub delay_ms: u64,
    pub jitter_ms: u64,
    pub error_rate: f64,
    pub seed: u64,
}

impl FaultConfig {
    pub async fn apply_delay(&self, req_seq: u64) {
        if self.delay_ms == 0 && self.jitter_ms == 0 {
            return;
        }
        let jitter = if self.jitter_ms > 0 {
            let mut rng = DeterministicRng::new(
                self.seed
                    .wrapping_add(req_seq.wrapping_mul(0x9e37_79b9_7f4a_7c15)),
            );
            rng.range_usize(0, self.jitter_ms as usize) as u64
        } else {
            0
        };
        let total = self.delay_ms.saturating_add(jitter);
        if total > 0 {
            tokio::time::sleep(Duration::from_millis(total)).await;
        }
    }

    pub fn should_inject_error(&self, req_seq: u64) -> bool {
        if self.error_rate <= 0.0 {
            return false;
        }
        if self.error_rate >= 1.0 {
            return true;
        }
        let mut rng = DeterministicRng::new(
            self.seed
                .wrapping_add(req_seq.wrapping_mul(0xbf58_476d_1ce4_e5b9)),
        );
        rng.next_f64() < self.error_rate
    }
}

fn injected_fault_response(
    mode_label: &str,
    error_rate: f64,
    cors: bool,
) -> (Response, serde_json::Value) {
    let body = serde_json::json!({
        "error": "Injected fault by mocktap",
        "fault": true,
        "error_rate": error_rate
    });
    let mut resp = Response::builder()
        .status(StatusCode::INTERNAL_SERVER_ERROR)
        .header("Content-Type", "application/json")
        .header("X-Mocktap-Mode", mode_label)
        .header("X-Mocktap-Fault", "injected")
        .body(Body::from(serde_json::to_vec(&body).unwrap_or_default()))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    if cors {
        apply_cors_headers(resp.headers_mut());
    }
    (resp, body)
}

#[derive(Clone)]
pub struct MockServerState {
    pub spec: Arc<RwLock<OpenApiSpec>>,
    pub mock_config: MockConfig,
    pub fault_config: FaultConfig,
    pub validate_request: bool,
    pub cors: bool,
    pub quiet: bool,
    pub telemetry: Arc<TelemetryStore>,
}

pub fn build_mock_router(state: MockServerState) -> Router {
    Router::new()
        .route("/", any(handle_mock_request))
        .route("/{*path}", any(handle_mock_request))
        .with_state(state)
}

async fn handle_mock_request(State(state): State<MockServerState>, req: Request) -> Response {
    let start = Instant::now();
    if state.cors && req.method() == Method::OPTIONS {
        return cors_preflight_response();
    }

    let req_seq = state.telemetry.next_request_seq();
    state.fault_config.apply_delay(req_seq).await;

    let method = req.method().as_str().to_string();
    let path = req.uri().path().to_string();
    let query = parse_query_map(req.uri().query());
    let req_headers = header_map_to_btree(req.headers());

    let raw_body = to_bytes(req.into_body(), MAX_BODY_BYTES)
        .await
        .unwrap_or_default();
    let req_json = parse_json_bytes(&raw_body);

    if state.fault_config.should_inject_error(req_seq) {
        state.telemetry.note_fault_injected();
        let (resp, err_body) =
            injected_fault_response("mock", state.fault_config.error_rate, state.cors);
        let latency_ms = start.elapsed().as_secs_f64() * 1000.0;
        if !state.quiet {
            log_stdout_line(&method, &path, 500, latency_ms, 0);
        }
        state.telemetry.record_exchange(
            req_seq,
            method,
            path,
            None,
            None,
            query,
            req_headers,
            req_json,
            500,
            BTreeMap::from([
                ("content-type".into(), "application/json".into()),
                ("x-mocktap-fault".into(), "injected".into()),
            ]),
            Some(err_body),
            latency_ms,
            Vec::new(),
        );
        return resp;
    }

    let (status, content_type, resp_headers_map, resp_body, matched_route, violations) = {
        let spec = state.spec.read().expect("spec lock poisoned");
        let matched_route = match spec.match_route(&method, &path) {
            RouteMatch::Matched { operation, .. } => {
                Some((operation.method.clone(), operation.path.clone()))
            }
            _ => None,
        };

        let req_data = HttpRequestData {
            method: method.clone(),
            path: path.clone(),
            query: query.clone(),
            headers: req_headers.clone(),
            body: req_json.clone(),
            raw_body_present: !raw_body.is_empty(),
        };

        let mut violations = Vec::new();
        if state.validate_request {
            let val = validate_request(&spec, &req_data);
            violations = val.violations;
            if count_error_violations(&violations) > 0 {
                let err_body = serde_json::json!({
                    "error": "OpenAPI request validation failed",
                    "violations": violations
                });
                (
                    422u16,
                    Some("application/json".to_string()),
                    BTreeMap::new(),
                    Some(err_body),
                    matched_route,
                    violations,
                )
            } else {
                let generated = generate_mock_for_request(
                    &spec,
                    &method,
                    &path,
                    &req_headers,
                    &query,
                    &state.mock_config,
                    req_seq,
                );
                (
                    generated.status,
                    generated.content_type,
                    generated.headers,
                    generated.body,
                    matched_route,
                    violations,
                )
            }
        } else {
            let generated = generate_mock_for_request(
                &spec,
                &method,
                &path,
                &req_headers,
                &query,
                &state.mock_config,
                req_seq,
            );
            (
                generated.status,
                generated.content_type,
                generated.headers,
                generated.body,
                matched_route,
                violations,
            )
        }
    };

    let mut resp_headers_out = resp_headers_map.clone();
    if let Some(ref ct) = content_type {
        resp_headers_out.insert("content-type".into(), ct.clone());
    }
    resp_headers_out.insert("x-mocktap-mode".into(), "mock".into());
    resp_headers_out.insert("x-mocktap-violations".into(), violations.len().to_string());

    let mut builder = Response::builder()
        .status(StatusCode::from_u16(status).unwrap_or(StatusCode::OK))
        .header("X-Mocktap-Mode", "mock")
        .header("X-Mocktap-Violations", violations.len().to_string());

    if let Some(ref ct) = content_type {
        builder = builder.header("Content-Type", ct.as_str());
    }
    for (k, v) in &resp_headers_map {
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            builder = builder.header(hn, hv);
        }
    }

    let body_bytes = match &resp_body {
        Some(val) => serde_json::to_vec(val).unwrap_or_default(),
        None => Vec::new(),
    };
    let mut response = builder
        .body(Body::from(body_bytes))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());

    if state.cors {
        apply_cors_headers(response.headers_mut());
    }

    let latency_ms = start.elapsed().as_secs_f64() * 1000.0;
    if !state.quiet {
        log_stdout_line(&method, &path, status, latency_ms, violations.len());
    }

    state.telemetry.record_exchange(
        req_seq,
        method,
        path,
        matched_route,
        None,
        query,
        req_headers,
        req_json,
        status,
        resp_headers_out,
        resp_body,
        latency_ms,
        violations,
    );

    response
}

#[derive(Clone)]
pub struct ProxyServerState {
    pub spec: Arc<RwLock<OpenApiSpec>>,
    pub upstream: String,
    pub client: UpstreamClient,
    pub fail_on_errors: bool,
    pub cors: bool,
    pub quiet: bool,
    pub telemetry: Arc<TelemetryStore>,
}

pub fn build_proxy_router(state: ProxyServerState) -> Router {
    Router::new()
        .route("/", any(handle_proxy_request))
        .route("/{*path}", any(handle_proxy_request))
        .with_state(state)
}

async fn handle_proxy_request(State(state): State<ProxyServerState>, req: Request) -> Response {
    let start = Instant::now();
    if state.cors && req.method() == Method::OPTIONS {
        return cors_preflight_response();
    }

    let req_seq = state.telemetry.next_request_seq();
    let method_str = req.method().as_str().to_string();
    let path = req.uri().path().to_string();
    let raw_query = req.uri().query().map(str::to_string);
    let query = parse_query_map(raw_query.as_deref());
    let req_headers_map = header_map_to_btree(req.headers());
    let orig_headers = req.headers().clone();

    let raw_req_body = to_bytes(req.into_body(), MAX_BODY_BYTES)
        .await
        .unwrap_or_default();
    let req_json = parse_json_bytes(&raw_req_body);

    let req_data = HttpRequestData {
        method: method_str.clone(),
        path: path.clone(),
        query: query.clone(),
        headers: req_headers_map.clone(),
        body: req_json.clone(),
        raw_body_present: !raw_req_body.is_empty(),
    };

    let (matched_route, req_violations) = {
        let spec = state.spec.read().expect("spec lock poisoned");
        let matched = match spec.match_route(&method_str, &path) {
            RouteMatch::Matched { operation, .. } => {
                Some((operation.method.clone(), operation.path.clone()))
            }
            _ => None,
        };
        let v = validate_request(&spec, &req_data).violations;
        (matched, v)
    };

    // In `--errors` / `--strict` mode, reject invalid requests before forwarding
    if state.fail_on_errors && count_error_violations(&req_violations) > 0 {
        let err_body = serde_json::json!({
            "error": "OpenAPI request contract violation",
            "violations": req_violations
        });
        let latency_ms = start.elapsed().as_secs_f64() * 1000.0;
        if !state.quiet {
            log_stdout_line(&method_str, &path, 422, latency_ms, req_violations.len());
        }
        let mut resp_hdrs = BTreeMap::new();
        resp_hdrs.insert("content-type".into(), "application/json".into());
        resp_hdrs.insert(
            "x-mocktap-violations".into(),
            req_violations.len().to_string(),
        );
        state.telemetry.record_exchange(
            req_seq,
            method_str,
            path,
            matched_route,
            None,
            query,
            req_headers_map,
            req_json,
            422,
            resp_hdrs,
            Some(err_body.clone()),
            latency_ms,
            req_violations.clone(),
        );
        let mut response = Response::builder()
            .status(StatusCode::UNPROCESSABLE_ENTITY)
            .header("Content-Type", "application/json")
            .header("X-Mocktap-Mode", "proxy")
            .header("X-Mocktap-Violations", req_violations.len().to_string())
            .body(Body::from(
                serde_json::to_vec(&err_body).unwrap_or_default(),
            ))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
        if state.cors {
            apply_cors_headers(response.headers_mut());
        }
        return response;
    }

    // Build upstream URL
    let base = state.upstream.trim_end_matches('/');
    let upstream_url = match &raw_query {
        Some(q) if !q.is_empty() => format!("{base}{path}?{q}"),
        _ => format!("{base}{path}"),
    };

    let forward_method = Method::from_bytes(method_str.as_bytes()).unwrap_or(Method::GET);
    let mut forward_headers = BTreeMap::new();
    for (name, value) in &orig_headers {
        if !is_hop_by_hop_header(name.as_str())
            && let Ok(val_str) = value.to_str()
        {
            forward_headers.insert(name.as_str().to_string(), val_str.to_string());
        }
    }

    let upstream_resp = match state
        .client
        .send(
            forward_method,
            &upstream_url,
            &forward_headers,
            raw_req_body,
        )
        .await
    {
        Ok(r) => r,
        Err(err) => {
            let err_body = serde_json::json!({
                "error": "Failed to reach upstream server",
                "upstream": upstream_url,
                "detail": err.to_string()
            });
            let latency_ms = start.elapsed().as_secs_f64() * 1000.0;
            if !state.quiet {
                log_stdout_line(&method_str, &path, 502, latency_ms, req_violations.len());
            }
            state.telemetry.record_exchange(
                req_seq,
                method_str,
                path,
                matched_route,
                None,
                query,
                req_headers_map,
                req_json,
                502,
                BTreeMap::from([("content-type".into(), "application/json".into())]),
                Some(err_body.clone()),
                latency_ms,
                req_violations,
            );
            let mut resp = Response::builder()
                .status(StatusCode::BAD_GATEWAY)
                .header("Content-Type", "application/json")
                .body(Body::from(
                    serde_json::to_vec(&err_body).unwrap_or_default(),
                ))
                .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response());
            if state.cors {
                apply_cors_headers(resp.headers_mut());
            }
            return resp;
        }
    };

    let up_status = upstream_resp.status.as_u16();
    let up_headers = upstream_resp.headers;
    let up_headers_map = header_map_to_btree(&up_headers);
    let up_body_bytes = upstream_resp.body;
    let up_json = parse_json_bytes(&up_body_bytes);

    let resp_data = HttpResponseData {
        status: up_status,
        headers: up_headers_map.clone(),
        body: up_json.clone(),
        raw_body_present: !up_body_bytes.is_empty(),
    };

    let resp_violations = {
        let spec = state.spec.read().expect("spec lock poisoned");
        validate_response(&spec, &req_data, &resp_data).violations
    };

    let mut all_violations = req_violations;
    all_violations.extend(resp_violations.clone());

    let latency_ms = start.elapsed().as_secs_f64() * 1000.0;

    // In `--errors` / `--strict` mode, convert upstream response contract violations into 502
    if state.fail_on_errors && count_error_violations(&resp_violations) > 0 {
        let err_body = serde_json::json!({
            "error": "Upstream response violated OpenAPI contract",
            "upstream_status": up_status,
            "violations": all_violations
        });
        if !state.quiet {
            log_stdout_line(&method_str, &path, 502, latency_ms, all_violations.len());
        }
        state.telemetry.record_exchange(
            req_seq,
            method_str,
            path,
            matched_route,
            None,
            query,
            req_headers_map,
            req_json,
            502,
            BTreeMap::from([("content-type".into(), "application/json".into())]),
            Some(err_body.clone()),
            latency_ms,
            all_violations.clone(),
        );
        let mut resp = Response::builder()
            .status(StatusCode::BAD_GATEWAY)
            .header("Content-Type", "application/json")
            .header("X-Mocktap-Mode", "proxy")
            .header("X-Mocktap-Violations", all_violations.len().to_string())
            .body(Body::from(
                serde_json::to_vec(&err_body).unwrap_or_default(),
            ))
            .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response());
        if state.cors {
            apply_cors_headers(resp.headers_mut());
        }
        return resp;
    }

    if !state.quiet {
        log_stdout_line(
            &method_str,
            &path,
            up_status,
            latency_ms,
            all_violations.len(),
        );
    }

    let mut builder = Response::builder()
        .status(StatusCode::from_u16(up_status).unwrap_or(StatusCode::OK))
        .header("X-Mocktap-Mode", "proxy")
        .header("X-Mocktap-Violations", all_violations.len().to_string());

    if let Some(first_v) = all_violations.first() {
        let summary = format!(
            "{} {} ({})",
            first_v.code,
            if first_v.pointer.is_empty() {
                "/"
            } else {
                &first_v.pointer
            },
            first_v.location
        );
        if let Ok(hv) = HeaderValue::from_str(&summary) {
            builder = builder.header("X-Mocktap-Violation-Summary", hv);
        }
    }

    for (name, value) in &up_headers {
        if !is_hop_by_hop_header(name.as_str())
            && let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(name.as_str().as_bytes()),
                HeaderValue::from_bytes(value.as_bytes()),
            )
        {
            builder = builder.header(hn, hv);
        }
    }

    let mut response = builder
        .body(Body::from(up_body_bytes.to_vec()))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    if state.cors {
        apply_cors_headers(response.headers_mut());
    }

    state.telemetry.record_exchange(
        req_seq,
        method_str,
        path,
        matched_route,
        None,
        query,
        req_headers_map,
        req_json,
        up_status,
        up_headers_map,
        up_json,
        latency_ms,
        all_violations,
    );

    response
}

#[derive(Clone)]
pub struct JsonServerState {
    pub db: Arc<RwLock<JsonDb>>,
    pub db_path: Option<PathBuf>,
    pub persist_writes: bool,
    pub fault_config: FaultConfig,
    pub cors: bool,
    pub quiet: bool,
    pub last_self_write: Arc<RwLock<Option<Instant>>>,
    pub telemetry: Arc<TelemetryStore>,
}

pub fn build_json_router(state: JsonServerState) -> Router {
    Router::new()
        .route("/", any(handle_json_request))
        .route("/{*path}", any(handle_json_request))
        .with_state(state)
}

async fn handle_json_request(State(state): State<JsonServerState>, req: Request) -> Response {
    let start = Instant::now();
    if state.cors && req.method() == Method::OPTIONS {
        return cors_preflight_response();
    }

    let req_seq = state.telemetry.next_request_seq();
    state.fault_config.apply_delay(req_seq).await;

    let method = req.method().as_str().to_string();
    let path = req.uri().path().to_string();
    let query = parse_query_map(req.uri().query());
    let req_headers = header_map_to_btree(req.headers());
    let collection_key = path
        .trim_matches('/')
        .split('/')
        .next()
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let raw_body = to_bytes(req.into_body(), MAX_BODY_BYTES)
        .await
        .unwrap_or_default();
    let req_json = parse_json_bytes(&raw_body);

    if state.fault_config.should_inject_error(req_seq) {
        state.telemetry.note_fault_injected();
        let (resp, err_body) =
            injected_fault_response("json-server", state.fault_config.error_rate, state.cors);
        let latency_ms = start.elapsed().as_secs_f64() * 1000.0;
        if !state.quiet {
            log_stdout_line(&method, &path, 500, latency_ms, 0);
        }
        state.telemetry.record_exchange(
            req_seq,
            method,
            path,
            None,
            collection_key,
            query,
            req_headers,
            req_json,
            500,
            BTreeMap::from([
                ("content-type".into(), "application/json".into()),
                ("x-mocktap-fault".into(), "injected".into()),
            ]),
            Some(err_body),
            latency_ms,
            Vec::new(),
        );
        return resp;
    }

    let (db_resp, updated_collections) = {
        let mut db = state.db.write().expect("db lock poisoned");
        let resp = db.handle_request(&method, &path, &query, req_json.clone());
        if resp.mutated
            && state.persist_writes
            && let Some(ref db_path) = state.db_path
        {
            if let Ok(mut guard) = state.last_self_write.write() {
                *guard = Some(Instant::now());
            }
            if let Err(err) = db.write_to_file_atomic(db_path) {
                state
                    .telemetry
                    .note_error(format!("Failed to persist db.json: {err}"));
            }
        }
        let cols = if resp.mutated {
            Some(db.collections())
        } else {
            None
        };
        (resp, cols)
    };

    if let Some(cols) = updated_collections {
        state.telemetry.set_collections(cols);
    }

    let mut builder = Response::builder()
        .status(StatusCode::from_u16(db_resp.status).unwrap_or(StatusCode::OK))
        .header("Content-Type", "application/json")
        .header("X-Mocktap-Mode", "json-server");

    for (k, v) in &db_resp.headers {
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            builder = builder.header(hn, hv);
        }
    }

    let body_bytes = if method == "HEAD" {
        Vec::new()
    } else {
        serde_json::to_vec(&db_resp.body).unwrap_or_default()
    };

    let mut response = builder
        .body(Body::from(body_bytes))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    if state.cors {
        apply_cors_headers(response.headers_mut());
    }

    let latency_ms = start.elapsed().as_secs_f64() * 1000.0;
    if !state.quiet {
        log_stdout_line(&method, &path, db_resp.status, latency_ms, 0);
    }

    let mut resp_headers_out = db_resp.headers;
    resp_headers_out.insert("content-type".into(), "application/json".into());

    state.telemetry.record_exchange(
        req_seq,
        method,
        path,
        None,
        collection_key,
        query,
        req_headers,
        req_json,
        db_resp.status,
        resp_headers_out,
        Some(db_resp.body),
        latency_ms,
        Vec::new(),
    );

    response
}

fn log_stdout_line(method: &str, path: &str, status: u16, latency_ms: f64, violations: usize) {
    if violations > 0 {
        println!(
            "{:<7} {:<36} -> {} ({:.2} ms) [! {} violation(s)]",
            method, path, status, latency_ms, violations
        );
    } else {
        println!(
            "{:<7} {:<36} -> {} ({:.2} ms)",
            method, path, status, latency_ms
        );
    }
}

/// Spawns a background file watcher that hot-reloads an OpenAPI specification on edits.
pub fn spawn_spec_watcher(
    path: PathBuf,
    spec_lock: Arc<RwLock<OpenApiSpec>>,
    telemetry: Arc<TelemetryStore>,
    quiet: bool,
) -> anyhow::Result<RecommendedWatcher> {
    let watch_file = path.clone();
    let target_name = path.file_name().map(|n| n.to_os_string());
    let watch_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));

    let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
        let Ok(event) = res else {
            return;
        };
        let matches_target = event.paths.iter().any(|p| {
            p == &path
                || target_name
                    .as_ref()
                    .is_some_and(|tn| p.file_name().is_some_and(|fnm| fnm == tn.as_os_str()))
        });
        if !matches_target {
            return;
        }
        if matches!(
            event.kind,
            notify::EventKind::Modify(_) | notify::EventKind::Create(_)
        ) {
            // Brief retry for atomic editors saving via rename/truncate
            for _ in 0..3 {
                match load_spec_from_file(&path) {
                    Ok(new_spec) => {
                        let route_count = new_spec.operations.len();
                        let summaries = new_spec.route_summaries();
                        if let Ok(mut guard) = spec_lock.write() {
                            *guard = new_spec;
                        }
                        telemetry.set_routes(summaries);
                        let msg = format!("Hot-reloaded spec ({route_count} routes)");
                        telemetry.note_reload(msg.clone());
                        if !quiet {
                            println!("[watch] {msg}");
                        }
                        break;
                    }
                    Err(err) => {
                        std::thread::sleep(Duration::from_millis(40));
                        telemetry.note_error(format!("Reload error: {err}"));
                    }
                }
            }
        }
    })?;

    watcher.watch(&watch_dir, RecursiveMode::NonRecursive)?;
    let _ = watcher.watch(&watch_file, RecursiveMode::NonRecursive);
    Ok(watcher)
}

/// Spawns a background file watcher that hot-reloads `db.json` on external edits.
pub fn spawn_db_watcher(
    path: PathBuf,
    db_lock: Arc<RwLock<JsonDb>>,
    last_self_write: Arc<RwLock<Option<Instant>>>,
    telemetry: Arc<TelemetryStore>,
    quiet: bool,
) -> anyhow::Result<RecommendedWatcher> {
    let watch_file = path.clone();
    let target_name = path.file_name().map(|n| n.to_os_string());
    let watch_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));

    let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
        let Ok(event) = res else {
            return;
        };
        let matches_target = event.paths.iter().any(|p| {
            p == &path
                || target_name
                    .as_ref()
                    .is_some_and(|tn| p.file_name().is_some_and(|fnm| fnm == tn.as_os_str()))
        });
        if !matches_target {
            return;
        }
        if matches!(
            event.kind,
            notify::EventKind::Modify(_) | notify::EventKind::Create(_)
        ) {
            // Skip events caused by our own `--write` persist-back
            if let Ok(guard) = last_self_write.read()
                && guard.is_some_and(|ts| ts.elapsed() < Duration::from_millis(300))
            {
                return;
            }
            for _ in 0..3 {
                if let Ok(content) = std::fs::read_to_string(&path)
                    && let Ok(mut db) = db_lock.write()
                    && db.reload_from_str(&content).is_ok()
                {
                    let cols = db.collections();
                    let col_count = cols.len();
                    telemetry.set_collections(cols);
                    let msg = format!("Hot-reloaded db.json ({col_count} collections)");
                    telemetry.note_reload(msg.clone());
                    if !quiet {
                        println!("[watch] {msg}");
                    }
                    break;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
        }
    })?;

    watcher.watch(&watch_dir, RecursiveMode::NonRecursive)?;
    let _ = watcher.watch(&watch_file, RecursiveMode::NonRecursive);
    Ok(watcher)
}
