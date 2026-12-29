use std::collections::{BTreeMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use flate2::Compression;
use flate2::write::GzEncoder;
use mocktap_core::{
    CollectionSummary, ContractReport, EndpointViolationGroup, OpenApiSpec, RedactionConfig,
    RouteSummary, Severity, TrafficRecord, Violation, ViolationDirection,
};
use serde_json::Value;

const MAX_LOG_ENTRIES: usize = 500;
const MAX_LATENCY_SAMPLES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerMode {
    Mock,
    Proxy,
    Json,
}

impl ServerMode {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Mock => "OPENAPI MOCK",
            Self::Proxy => "CONTRACT PROXY",
            Self::Json => "JSON-SERVER",
        }
    }

    pub fn metric_label(&self) -> &'static str {
        match self {
            Self::Mock => "mock",
            Self::Proxy => "proxy",
            Self::Json => "json",
        }
    }
}

enum RecordSink {
    Plain(BufWriter<File>),
    Gzip(Option<GzEncoder<File>>),
}

impl RecordSink {
    fn open(path: &PathBuf) -> anyhow::Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let is_gz = path
            .to_str()
            .is_some_and(|s| s.to_ascii_lowercase().ends_with(".gz"));
        if is_gz {
            let file = File::create(path)?;
            Ok(Self::Gzip(Some(GzEncoder::new(file, Compression::fast()))))
        } else {
            let file = OpenOptions::new().create(true).append(true).open(path)?;
            Ok(Self::Plain(BufWriter::new(file)))
        }
    }

    fn write_line(&mut self, line: &str) {
        match self {
            Self::Plain(w) => {
                let _ = writeln!(w, "{line}");
                let _ = w.flush();
            }
            Self::Gzip(Some(enc)) => {
                let _ = writeln!(enc, "{line}");
            }
            Self::Gzip(None) => {}
        }
    }

    fn finish(&mut self) {
        match self {
            Self::Plain(w) => {
                let _ = w.flush();
            }
            Self::Gzip(opt) => {
                if let Some(enc) = opt.take() {
                    let _ = enc.finish();
                }
            }
        }
    }
}

impl Drop for RecordSink {
    fn drop(&mut self) {
        self.finish();
    }
}

#[derive(Debug, Clone)]
pub struct RequestLogEntry {
    pub id: u64,
    pub timestamp: String,
    pub method: String,
    pub path: String,
    pub query: BTreeMap<String, String>,
    pub status: u16,
    pub latency_ms: f64,
    pub request_headers: BTreeMap<String, String>,
    pub request_body: Option<Value>,
    pub response_headers: BTreeMap<String, String>,
    pub response_body: Option<Value>,
    pub violations: Vec<Violation>,
}

#[derive(Debug, Clone)]
pub struct TelemetrySnapshot {
    pub mode: ServerMode,
    pub listen_addr: String,
    pub source_label: String,
    pub upstream_label: Option<String>,
    pub total_requests: u64,
    pub requests_with_violations: u64,
    pub total_violations: u64,
    pub qps: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub status_2xx: u64,
    pub status_3xx: u64,
    pub status_4xx: u64,
    pub status_5xx: u64,
    pub recent_requests: Vec<RequestLogEntry>,
    pub violation_groups: Vec<EndpointViolationGroup>,
    pub route_stats: Vec<RouteStatRow>,
    pub collection_stats: Vec<CollectionStatRow>,
    pub reload_count: u64,
    pub last_notice: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RouteStatRow {
    pub method: String,
    pub path: String,
    pub summary: String,
    pub hits: u64,
    pub violations: u64,
}

#[derive(Debug, Clone)]
pub struct CollectionStatRow {
    pub name: String,
    pub kind: String,
    pub count: usize,
    pub hits: u64,
}

struct TelemetryInner {
    total_requests: u64,
    requests_with_violations: u64,
    total_violations: u64,
    faults_injected: u64,
    status_2xx: u64,
    status_3xx: u64,
    status_4xx: u64,
    status_5xx: u64,
    method_status_counts: BTreeMap<(String, String), u64>,
    recent_timestamps: VecDeque<Instant>,
    latency_samples: VecDeque<f64>,
    recent_requests: VecDeque<RequestLogEntry>,
    all_records_for_report: Vec<TrafficRecord>,
    route_catalog: Vec<RouteSummary>,
    route_hits: BTreeMap<(String, String), (u64, u64)>,
    collection_catalog: Vec<CollectionSummary>,
    collection_hits: BTreeMap<String, u64>,
    violation_groups: BTreeMap<(String, String, String, String, String), EndpointViolationGroup>,
    reload_count: u64,
    last_notice: Option<String>,
}

pub struct TelemetryStore {
    mode: ServerMode,
    listen_addr: String,
    source_label: String,
    upstream_label: Option<String>,
    keep_report_records: bool,
    redaction: RedactionConfig,
    record_sink: Option<Mutex<RecordSink>>,
    next_id: AtomicU64,
    inner: RwLock<TelemetryInner>,
}

impl TelemetryStore {
    pub fn new(
        mode: ServerMode,
        listen_addr: String,
        source_label: String,
        upstream_label: Option<String>,
        record_path: Option<PathBuf>,
        keep_report_records: bool,
        redaction: RedactionConfig,
    ) -> anyhow::Result<Arc<Self>> {
        let record_sink = match record_path {
            Some(path) => Some(Mutex::new(RecordSink::open(&path)?)),
            None => None,
        };

        Ok(Arc::new(Self {
            mode,
            listen_addr,
            source_label,
            upstream_label,
            keep_report_records,
            redaction,
            record_sink,
            next_id: AtomicU64::new(1),
            inner: RwLock::new(TelemetryInner {
                total_requests: 0,
                requests_with_violations: 0,
                total_violations: 0,
                faults_injected: 0,
                status_2xx: 0,
                status_3xx: 0,
                status_4xx: 0,
                status_5xx: 0,
                method_status_counts: BTreeMap::new(),
                recent_timestamps: VecDeque::with_capacity(1024),
                latency_samples: VecDeque::with_capacity(MAX_LATENCY_SAMPLES),
                recent_requests: VecDeque::with_capacity(MAX_LOG_ENTRIES),
                all_records_for_report: Vec::new(),
                route_catalog: Vec::new(),
                route_hits: BTreeMap::new(),
                collection_catalog: Vec::new(),
                collection_hits: BTreeMap::new(),
                violation_groups: BTreeMap::new(),
                reload_count: 0,
                last_notice: None,
            }),
        }))
    }

    pub fn set_routes(&self, routes: Vec<RouteSummary>) {
        if let Ok(mut inner) = self.inner.write() {
            inner.route_catalog = routes;
        }
    }

    pub fn set_collections(&self, collections: Vec<CollectionSummary>) {
        if let Ok(mut inner) = self.inner.write() {
            inner.collection_catalog = collections;
        }
    }

    pub fn note_reload(&self, message: String) {
        if let Ok(mut inner) = self.inner.write() {
            inner.reload_count += 1;
            inner.last_notice = Some(message);
        }
    }

    pub fn note_error(&self, message: String) {
        if let Ok(mut inner) = self.inner.write() {
            inner.last_notice = Some(message);
        }
    }

    pub fn note_fault_injected(&self) {
        if let Ok(mut inner) = self.inner.write() {
            inner.faults_injected += 1;
        }
    }

    pub fn finish_recording(&self) {
        if let Some(ref sink) = self.record_sink
            && let Ok(mut guard) = sink.lock()
        {
            guard.finish();
        }
    }

    pub fn next_request_seq(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_exchange(
        &self,
        id: u64,
        method: String,
        path: String,
        matched_route_key: Option<(String, String)>,
        collection_key: Option<String>,
        query: BTreeMap<String, String>,
        request_headers: BTreeMap<String, String>,
        request_body: Option<Value>,
        status: u16,
        response_headers: BTreeMap<String, String>,
        response_body: Option<Value>,
        latency_ms: f64,
        violations: Vec<Violation>,
    ) {
        let timestamp = utc_now_rfc3339();
        let now = Instant::now();

        let (
            logged_query,
            logged_req_headers,
            logged_req_body,
            logged_resp_headers,
            logged_resp_body,
        ) = if self.redaction.enabled {
            (
                self.redaction.redact_query(&query),
                self.redaction.redact_headers(&request_headers),
                request_body.as_ref().map(|v| self.redaction.redact_json(v)),
                self.redaction.redact_headers(&response_headers),
                response_body
                    .as_ref()
                    .map(|v| self.redaction.redact_json(v)),
            )
        } else {
            (
                query,
                request_headers,
                request_body,
                response_headers,
                response_body,
            )
        };

        if self.record_sink.is_some() || self.keep_report_records {
            let rec = TrafficRecord {
                timestamp: timestamp.clone(),
                method: method.clone(),
                path: path.clone(),
                query: logged_query.clone(),
                request_headers: logged_req_headers.clone(),
                request_body: logged_req_body.clone(),
                status,
                response_headers: logged_resp_headers.clone(),
                response_body: logged_resp_body.clone(),
                latency_ms,
                violations: violations.clone(),
            };
            if let Some(ref sink_mtx) = self.record_sink
                && let Ok(line) = serde_json::to_string(&rec)
                && let Ok(mut sink) = sink_mtx.lock()
            {
                sink.write_line(&line);
            }
            if self.keep_report_records
                && let Ok(mut inner) = self.inner.write()
            {
                inner.all_records_for_report.push(rec);
            }
        }

        if let Ok(mut inner) = self.inner.write() {
            inner.total_requests += 1;
            let status_class = match status {
                200..=299 => {
                    inner.status_2xx += 1;
                    "2xx"
                }
                300..=399 => {
                    inner.status_3xx += 1;
                    "3xx"
                }
                400..=499 => {
                    inner.status_4xx += 1;
                    "4xx"
                }
                500..=599 => {
                    inner.status_5xx += 1;
                    "5xx"
                }
                _ => "other",
            };
            *inner
                .method_status_counts
                .entry((method.clone(), status_class.to_string()))
                .or_insert(0) += 1;

            inner.recent_timestamps.push_back(now);
            let cutoff = now.checked_sub(Duration::from_secs(5)).unwrap_or(now);
            while inner.recent_timestamps.front().is_some_and(|t| *t < cutoff) {
                inner.recent_timestamps.pop_front();
            }

            if inner.latency_samples.len() >= MAX_LATENCY_SAMPLES {
                inner.latency_samples.pop_front();
            }
            inner.latency_samples.push_back(latency_ms);

            let v_count = violations.len() as u64;
            if v_count > 0 {
                inner.requests_with_violations += 1;
                inner.total_violations += v_count;
                for v in &violations {
                    let dir_str = match v.direction {
                        ViolationDirection::Request => "request",
                        ViolationDirection::Response => "response",
                    };
                    let key = (
                        method.clone(),
                        matched_route_key
                            .as_ref()
                            .map(|(_, p)| p.clone())
                            .unwrap_or_else(|| path.clone()),
                        dir_str.to_string(),
                        v.pointer.clone(),
                        v.code.clone(),
                    );
                    let group_path = key.1.clone();
                    inner
                        .violation_groups
                        .entry(key)
                        .and_modify(|g| g.count += 1)
                        .or_insert_with(|| EndpointViolationGroup {
                            method: method.clone(),
                            path: group_path,
                            direction: v.direction,
                            severity: v.severity,
                            pointer: v.pointer.clone(),
                            code: v.code.clone(),
                            count: 1,
                            sample_message: v.message.clone(),
                            expected: v.expected.clone(),
                            actual: v.actual.clone(),
                        });
                }
            }

            if let Some(rk) = matched_route_key {
                let entry = inner.route_hits.entry(rk).or_insert((0, 0));
                entry.0 += 1;
                entry.1 += v_count;
            }

            if let Some(ck) = collection_key {
                *inner.collection_hits.entry(ck).or_insert(0) += 1;
            }

            if inner.recent_requests.len() >= MAX_LOG_ENTRIES {
                inner.recent_requests.pop_front();
            }
            inner.recent_requests.push_back(RequestLogEntry {
                id,
                timestamp,
                method,
                path,
                query: logged_query,
                status,
                latency_ms,
                request_headers: logged_req_headers,
                request_body: logged_req_body,
                response_headers: logged_resp_headers,
                response_body: logged_resp_body,
                violations,
            });
        }
    }

    pub fn reset(&self) {
        if let Ok(mut inner) = self.inner.write() {
            inner.total_requests = 0;
            inner.requests_with_violations = 0;
            inner.total_violations = 0;
            inner.faults_injected = 0;
            inner.status_2xx = 0;
            inner.status_3xx = 0;
            inner.status_4xx = 0;
            inner.status_5xx = 0;
            inner.method_status_counts.clear();
            inner.recent_timestamps.clear();
            inner.latency_samples.clear();
            inner.recent_requests.clear();
            inner.route_hits.clear();
            inner.collection_hits.clear();
            inner.violation_groups.clear();
            inner.last_notice = Some("Metrics cleared".into());
        }
    }

    pub fn build_contract_report(&self, spec: &OpenApiSpec) -> ContractReport {
        let records = self
            .inner
            .read()
            .map(|i| i.all_records_for_report.clone())
            .unwrap_or_default();
        ContractReport::from_records(spec, &records)
    }

    pub fn render_prometheus_metrics(&self) -> String {
        let inner = self.inner.read().expect("telemetry lock poisoned");
        let mode = self.mode.metric_label();
        let mut sorted_lat: Vec<f64> = inner.latency_samples.iter().copied().collect();
        sorted_lat.sort_by(|a, b| a.total_cmp(b));
        let p50 = percentile(&sorted_lat, 50.0);
        let p95 = percentile(&sorted_lat, 95.0);
        let p99 = percentile(&sorted_lat, 99.0);

        let mut out = String::new();
        out.push_str("# HELP mocktap_requests_total Total HTTP requests handled by mocktap.\n");
        out.push_str("# TYPE mocktap_requests_total counter\n");
        for ((method, status_class), count) in &inner.method_status_counts {
            out.push_str(&format!(
                "mocktap_requests_total{{mode=\"{mode}\",method=\"{}\",status_class=\"{}\"}} {count}\n",
                prom_escape(method),
                prom_escape(status_class)
            ));
        }

        out.push_str(
            "# HELP mocktap_request_duration_ms Request latency quantiles in milliseconds.\n",
        );
        out.push_str("# TYPE mocktap_request_duration_ms gauge\n");
        out.push_str(&format!(
            "mocktap_request_duration_ms{{mode=\"{mode}\",quantile=\"0.5\"}} {p50:.4}\n"
        ));
        out.push_str(&format!(
            "mocktap_request_duration_ms{{mode=\"{mode}\",quantile=\"0.95\"}} {p95:.4}\n"
        ));
        out.push_str(&format!(
            "mocktap_request_duration_ms{{mode=\"{mode}\",quantile=\"0.99\"}} {p99:.4}\n"
        ));

        out.push_str("# HELP mocktap_route_requests_total Total requests per OpenAPI route.\n");
        out.push_str("# TYPE mocktap_route_requests_total counter\n");
        for ((method, route), (hits, _)) in &inner.route_hits {
            out.push_str(&format!(
                "mocktap_route_requests_total{{mode=\"{mode}\",method=\"{}\",route=\"{}\"}} {hits}\n",
                prom_escape(method),
                prom_escape(route)
            ));
        }

        out.push_str(
            "# HELP mocktap_violations_total Total OpenAPI contract violations detected.\n",
        );
        out.push_str("# TYPE mocktap_violations_total counter\n");
        for g in inner.violation_groups.values() {
            let dir = match g.direction {
                ViolationDirection::Request => "request",
                ViolationDirection::Response => "response",
            };
            let sev = match g.severity {
                Severity::Error => "error",
                Severity::Warning => "warning",
            };
            out.push_str(&format!(
                "mocktap_violations_total{{mode=\"{mode}\",method=\"{}\",route=\"{}\",direction=\"{dir}\",severity=\"{sev}\",code=\"{}\"}} {}\n",
                prom_escape(&g.method),
                prom_escape(&g.path),
                prom_escape(&g.code),
                g.count
            ));
        }

        out.push_str(
            "# HELP mocktap_faults_injected_total Total simulated error faults injected.\n",
        );
        out.push_str("# TYPE mocktap_faults_injected_total counter\n");
        out.push_str(&format!(
            "mocktap_faults_injected_total{{mode=\"{mode}\"}} {}\n",
            inner.faults_injected
        ));

        out.push_str("# HELP mocktap_reloads_total Total spec/database hot reloads performed.\n");
        out.push_str("# TYPE mocktap_reloads_total counter\n");
        out.push_str(&format!(
            "mocktap_reloads_total{{mode=\"{mode}\"}} {}\n",
            inner.reload_count
        ));

        out
    }

    pub fn snapshot(&self) -> TelemetrySnapshot {
        let inner = self.inner.read().expect("telemetry lock poisoned");
        let now = Instant::now();
        let cutoff_5s = now.checked_sub(Duration::from_secs(5)).unwrap_or(now);
        let recent_count = inner
            .recent_timestamps
            .iter()
            .filter(|t| **t >= cutoff_5s)
            .count();
        let qps = recent_count as f64 / 5.0;

        let mut sorted_lat: Vec<f64> = inner.latency_samples.iter().copied().collect();
        sorted_lat.sort_by(|a, b| a.total_cmp(b));
        let p50_ms = percentile(&sorted_lat, 50.0);
        let p95_ms = percentile(&sorted_lat, 95.0);
        let p99_ms = percentile(&sorted_lat, 99.0);

        let mut violation_groups: Vec<EndpointViolationGroup> =
            inner.violation_groups.values().cloned().collect();
        violation_groups.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.path.cmp(&b.path)));

        let route_stats = inner
            .route_catalog
            .iter()
            .map(|r| {
                let (hits, violations) = inner
                    .route_hits
                    .get(&(r.method.clone(), r.path.clone()))
                    .copied()
                    .unwrap_or((0, 0));
                RouteStatRow {
                    method: r.method.clone(),
                    path: r.path.clone(),
                    summary: r
                        .summary
                        .clone()
                        .or_else(|| r.operation_id.clone())
                        .unwrap_or_default(),
                    hits,
                    violations,
                }
            })
            .collect();

        let collection_stats = inner
            .collection_catalog
            .iter()
            .map(|c| CollectionStatRow {
                name: c.name.clone(),
                kind: c.kind.clone(),
                count: c.count,
                hits: inner.collection_hits.get(&c.name).copied().unwrap_or(0),
            })
            .collect();

        TelemetrySnapshot {
            mode: self.mode,
            listen_addr: self.listen_addr.clone(),
            source_label: self.source_label.clone(),
            upstream_label: self.upstream_label.clone(),
            total_requests: inner.total_requests,
            requests_with_violations: inner.requests_with_violations,
            total_violations: inner.total_violations,
            qps,
            p50_ms,
            p95_ms,
            p99_ms,
            status_2xx: inner.status_2xx,
            status_3xx: inner.status_3xx,
            status_4xx: inner.status_4xx,
            status_5xx: inner.status_5xx,
            recent_requests: inner.recent_requests.iter().rev().cloned().collect(),
            violation_groups,
            route_stats,
            collection_stats,
            reload_count: inner.reload_count,
            last_notice: inner.last_notice.clone(),
        }
    }
}

fn prom_escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

pub fn percentile(sorted: &[f64], pct: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((pct / 100.0) * (sorted.len() - 1) as f64).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

pub fn count_error_violations(violations: &[Violation]) -> usize {
    violations
        .iter()
        .filter(|v| v.severity == Severity::Error)
        .count()
}

/// Formats current UTC wall-clock time as RFC 3339 (`YYYY-MM-DDTHH:MM:SS.mmmZ`) without external crates.
pub fn utc_now_rfc3339() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = dur.as_secs();
    let millis = dur.subsec_millis();
    let days = (total_secs / 86_400) as i64;
    let secs_of_day = total_secs % 86_400;
    let hour = secs_of_day / 3_600;
    let min = (secs_of_day % 3_600) / 60;
    let sec = secs_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}.{millis:03}Z")
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}
