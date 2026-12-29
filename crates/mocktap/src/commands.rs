use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use anyhow::{Context, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use flate2::read::GzDecoder;
use mocktap_core::{
    ContractDiff, ContractReport, EXAMPLE_DB_JSON, EXAMPLE_OPENAPI_YAML, JsonDb, MockConfig,
    OpenApiSpec, RedactionConfig, TrafficRecord, load_spec_from_file, load_spec_from_str,
    validate_exchange,
};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use crate::bench::run_bench;
use crate::client::UpstreamClient;
use crate::metrics::build_metrics_router;
use crate::server::{
    FaultConfig, JsonServerState, MockServerState, ProxyServerState, build_json_router,
    build_mock_router, build_proxy_router, spawn_db_watcher, spawn_spec_watcher,
};
use crate::telemetry::{ServerMode, TelemetryStore};
use crate::tui::run_tui;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    Table,
    Json,
    Markdown,
    Junit,
    Github,
}

#[derive(Debug, Parser)]
#[command(
    name = "mocktap",
    version,
    about = "Blazing-fast single-binary Rust replacement for Stoplight Prism (OpenAPI 3.0/3.1 mock & contract validation proxy) and json-server"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Start an OpenAPI 3.0/3.1 mock server (drop-in replacement for `prism mock`)
    Mock(MockArgs),

    /// Start an OpenAPI contract-validating HTTP reverse proxy (drop-in replacement for `prism proxy`)
    Proxy(ProxyArgs),

    /// Start a zero-config REST CRUD server from db.json (drop-in replacement for `json-server`)
    Json(JsonArgs),

    /// Scaffold ready-to-run OpenAPI 3.1 + db.json example files
    Init(InitArgs),

    /// Offline CI contract gate: validate recorded JSONL / .jsonl.gz / stdin (-) HTTP traffic against an OpenAPI spec
    Check(CheckArgs),

    /// CI contract diff gate: compare two JSON contract reports to catch new or regressed violations
    Diff(DiffArgs),

    /// Run built-in throughput, cold-start, and P50/P99 latency benchmarks
    Bench(BenchArgs),
}

#[derive(Debug, Args)]
pub struct MockArgs {
    /// Path to OpenAPI 3.0/3.1 YAML or JSON specification (optional when --demo is set)
    pub spec: Option<PathBuf>,

    /// Built-in Petstore OpenAPI 3.1 demo mode with zero external files
    #[arg(long)]
    pub demo: bool,

    /// Address to bind the HTTP server
    #[arg(long, default_value = "127.0.0.1:4010")]
    pub listen: String,

    /// Generate realistic dynamic fake data instead of static examples
    #[arg(long)]
    pub dynamic: bool,

    /// Deterministic PRNG seed for --dynamic mode and fault/jitter simulation
    #[arg(long, default_value_t = 42)]
    pub seed: u64,

    /// Validate incoming requests against the OpenAPI spec and return 422 on violations
    #[arg(long)]
    pub validate_request: bool,

    /// Simulate fixed response latency in milliseconds
    #[arg(long, default_value_t = 0)]
    pub delay_ms: u64,

    /// Simulate additional random jitter latency in milliseconds (uniform 0..=jitter_ms)
    #[arg(long, default_value_t = 0)]
    pub jitter_ms: u64,

    /// Inject random HTTP 500 fault responses at the given probability (0.0 to 1.0)
    #[arg(long, default_value_t = 0.0)]
    pub error_rate: f64,

    /// Hot-reload the OpenAPI spec whenever the file changes
    #[arg(long)]
    pub watch: bool,

    /// Launch interactive live Ratatui TUI dashboard
    #[arg(long)]
    pub tui: bool,

    /// Enable permissive CORS headers and OPTIONS preflight handling
    #[arg(long)]
    pub cors: bool,

    /// Optional Prometheus /metrics & /healthz listen address (e.g. 127.0.0.1:9090)
    #[arg(long)]
    pub metrics_listen: Option<String>,

    /// Record traffic to a JSONL or gzipped .jsonl.gz file
    #[arg(long)]
    pub record: Option<PathBuf>,

    /// Redact sensitive headers, query params, and JSON fields in recorded captures
    #[arg(long)]
    pub redact: bool,

    /// Additional header or JSON field names to redact (repeatable; implies --redact)
    #[arg(long = "redact-field")]
    pub redact_fields: Vec<String>,
}

#[derive(Debug, Args)]
pub struct ProxyArgs {
    /// Path to OpenAPI 3.0/3.1 YAML or JSON specification (optional when --demo is set)
    pub spec: Option<PathBuf>,

    /// Built-in Petstore OpenAPI 3.1 demo mode with zero external files
    #[arg(long)]
    pub demo: bool,

    /// Upstream server base URL to forward requests to (e.g. http://127.0.0.1:8080 or https://api.example.com)
    #[arg(long)]
    pub upstream: String,

    /// Address to bind the proxy server
    #[arg(long, default_value = "127.0.0.1:4010")]
    pub listen: String,

    /// Return 422/502 error responses when request or response contract violations occur
    #[arg(long)]
    pub errors: bool,

    /// Alias for --errors (strict contract enforcement)
    #[arg(long)]
    pub strict: bool,

    /// Hot-reload the OpenAPI spec whenever the file changes
    #[arg(long)]
    pub watch: bool,

    /// Launch interactive live Ratatui TUI dashboard
    #[arg(long)]
    pub tui: bool,

    /// Enable permissive CORS headers and OPTIONS preflight handling
    #[arg(long)]
    pub cors: bool,

    /// Record HTTP traffic and contract violations to a JSONL or gzipped .jsonl.gz file
    #[arg(long)]
    pub record: Option<PathBuf>,

    /// Redact sensitive headers (Authorization, Cookie, X-API-Key) and JSON fields (password, token, secret)
    #[arg(long)]
    pub redact: bool,

    /// Additional header or JSON field names to redact (repeatable; implies --redact)
    #[arg(long = "redact-field")]
    pub redact_fields: Vec<String>,

    /// Write a JSON contract summary report on shutdown
    #[arg(long)]
    pub report_json: Option<PathBuf>,

    /// Write a Markdown contract summary report on shutdown
    #[arg(long)]
    pub report_md: Option<PathBuf>,

    /// Write a JUnit XML contract summary report on shutdown
    #[arg(long)]
    pub report_junit: Option<PathBuf>,

    /// Optional Prometheus /metrics & /healthz listen address (e.g. 127.0.0.1:9090)
    #[arg(long)]
    pub metrics_listen: Option<String>,
}

#[derive(Debug, Args)]
pub struct JsonArgs {
    /// Path to db.json file (optional when --demo is set)
    pub db: Option<PathBuf>,

    /// Built-in demo database with zero external files
    #[arg(long)]
    pub demo: bool,

    /// Address to bind the HTTP server
    #[arg(long, default_value = "127.0.0.1:3000")]
    pub listen: String,

    /// Hot-reload db.json whenever edited externally
    #[arg(long)]
    pub watch: bool,

    /// Atomically persist POST/PUT/PATCH/DELETE mutations back to db.json
    #[arg(long)]
    pub write: bool,

    /// Reject all mutating requests (POST/PUT/PATCH/DELETE) with 403 Forbidden
    #[arg(long)]
    pub read_only: bool,

    /// Simulate fixed response latency in milliseconds
    #[arg(long, default_value_t = 0)]
    pub delay_ms: u64,

    /// Simulate additional random jitter latency in milliseconds (uniform 0..=jitter_ms)
    #[arg(long, default_value_t = 0)]
    pub jitter_ms: u64,

    /// Inject random HTTP 500 fault responses at the given probability (0.0 to 1.0)
    #[arg(long, default_value_t = 0.0)]
    pub error_rate: f64,

    /// Deterministic PRNG seed for jitter and fault injection
    #[arg(long, default_value_t = 42)]
    pub seed: u64,

    /// Launch interactive live Ratatui TUI dashboard
    #[arg(long)]
    pub tui: bool,

    /// Enable permissive CORS headers and OPTIONS preflight handling
    #[arg(long)]
    pub cors: bool,

    /// Optional Prometheus /metrics & /healthz listen address (e.g. 127.0.0.1:9090)
    #[arg(long)]
    pub metrics_listen: Option<String>,
}

#[derive(Debug, Args)]
pub struct InitArgs {
    /// Scaffold example petstore.openapi.yaml and db.json files
    #[arg(long, default_value_t = true)]
    pub example: bool,

    /// Target directory to scaffold files into
    #[arg(long, default_value = ".")]
    pub dir: PathBuf,
}

#[derive(Debug, Args)]
pub struct CheckArgs {
    /// Path to OpenAPI 3.0/3.1 YAML or JSON specification
    pub spec: PathBuf,

    /// Path to recorded JSONL / .jsonl.gz traffic file, or '-' to read from stdin
    pub traffic: PathBuf,

    /// Exit with non-zero status code (1) if any error-severity contract violation is detected
    #[arg(long)]
    pub fail_on_violation: bool,

    /// Output format printed to stdout
    #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
    pub format: OutputFormat,

    /// Emit GitHub Actions workflow annotations (`::error ...::`) for each violation group
    #[arg(long)]
    pub github_annotations: bool,

    /// Write structured JSON contract report to file
    #[arg(long)]
    pub report_json: Option<PathBuf>,

    /// Write Markdown contract report to file
    #[arg(long)]
    pub report_md: Option<PathBuf>,

    /// Write JUnit XML contract report to file
    #[arg(long)]
    pub report_junit: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct DiffArgs {
    /// Path to baseline JSON contract report
    pub baseline: PathBuf,

    /// Path to current JSON contract report
    pub current: PathBuf,

    /// Exit with non-zero status code (1) if new or increased error violations are detected
    #[arg(long)]
    pub fail_on_regression: bool,

    /// Output format printed to stdout
    #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
    pub format: OutputFormat,

    /// Emit GitHub Actions workflow annotations for regressions
    #[arg(long)]
    pub github_annotations: bool,

    /// Write JSON diff report to file
    #[arg(long)]
    pub report_json: Option<PathBuf>,

    /// Write Markdown diff report to file
    #[arg(long)]
    pub report_md: Option<PathBuf>,

    /// Write JUnit XML diff report to file
    #[arg(long)]
    pub report_junit: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct BenchArgs {
    /// Total number of requests per benchmark scenario
    #[arg(long, default_value_t = 50_000)]
    pub requests: usize,

    /// Number of concurrent HTTP/1.1 keep-alive clients
    #[arg(long, default_value_t = 32)]
    pub clients: usize,
}

pub async fn run_cli(cli: Cli) -> anyhow::Result<i32> {
    match cli.command {
        Commands::Mock(args) => {
            cmd_mock(args).await?;
            Ok(0)
        }
        Commands::Proxy(args) => {
            cmd_proxy(args).await?;
            Ok(0)
        }
        Commands::Json(args) => {
            cmd_json(args).await?;
            Ok(0)
        }
        Commands::Init(args) => {
            cmd_init(args)?;
            Ok(0)
        }
        Commands::Check(args) => cmd_check(args),
        Commands::Diff(args) => cmd_diff(args),
        Commands::Bench(args) => {
            run_bench(args.requests, args.clients).await?;
            Ok(0)
        }
    }
}

fn validate_error_rate(rate: f64) -> anyhow::Result<f64> {
    if !(0.0..=1.0).contains(&rate) || rate.is_nan() {
        bail!("--error-rate must be between 0.0 and 1.0 (got {rate})");
    }
    Ok(rate)
}

fn build_redaction_config(redact: bool, extra_fields: Vec<String>) -> RedactionConfig {
    if redact || !extra_fields.is_empty() {
        RedactionConfig::enabled_with_extra(extra_fields)
    } else {
        RedactionConfig::default()
    }
}

async fn spawn_optional_metrics_server(
    listen: Option<&str>,
    telemetry: Arc<TelemetryStore>,
    quiet: bool,
) -> anyhow::Result<Option<(oneshot::Sender<()>, tokio::task::JoinHandle<()>)>> {
    let Some(addr_str) = listen else {
        return Ok(None);
    };
    let listener = TcpListener::bind(addr_str)
        .await
        .with_context(|| format!("failed to bind --metrics-listen '{addr_str}'"))?;
    let bound = listener.local_addr()?;
    if !quiet {
        println!("  metrics: http://{bound}/metrics (health: /healthz)");
    }
    let router = build_metrics_router(telemetry);
    let (tx, rx) = oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router)
            .with_graceful_shutdown(async {
                let _ = rx.await;
            })
            .await;
    });
    Ok(Some((tx, handle)))
}

async fn stop_metrics_server(
    metrics_handle: Option<(oneshot::Sender<()>, tokio::task::JoinHandle<()>)>,
) {
    if let Some((tx, handle)) = metrics_handle {
        let _ = tx.send(());
        let _ = handle.await;
    }
}

fn load_spec_or_demo(spec: Option<&PathBuf>, demo: bool) -> anyhow::Result<(OpenApiSpec, String)> {
    if demo {
        let parsed = load_spec_from_str(EXAMPLE_OPENAPI_YAML)?;
        return Ok((parsed, "built-in petstore demo".into()));
    }
    let Some(path) = spec else {
        bail!("provide an OpenAPI spec path or pass --demo");
    };
    let parsed = load_spec_from_file(path)
        .with_context(|| format!("failed to load OpenAPI spec '{}'", path.display()))?;
    Ok((parsed, path.display().to_string()))
}

async fn cmd_mock(args: MockArgs) -> anyhow::Result<()> {
    let start = Instant::now();
    let error_rate = validate_error_rate(args.error_rate)?;
    let (spec, source_label) = load_spec_or_demo(args.spec.as_ref(), args.demo)?;
    let routes = spec.route_summaries();
    let route_count = routes.len();
    let spec_title = spec.title.clone();
    let spec_version = spec.version.as_str().to_string();

    let listener = TcpListener::bind(&args.listen)
        .await
        .with_context(|| format!("failed to bind '{}'", args.listen))?;
    let local_addr = listener.local_addr()?.to_string();

    let redaction = build_redaction_config(args.redact, args.redact_fields);
    let telemetry = TelemetryStore::new(
        ServerMode::Mock,
        local_addr.clone(),
        source_label,
        None,
        args.record,
        false,
        redaction,
    )?;
    telemetry.set_routes(routes);

    let spec_lock = Arc::new(RwLock::new(spec));
    let _watcher = if args.watch
        && let Some(ref path) = args.spec
    {
        Some(spawn_spec_watcher(
            path.clone(),
            Arc::clone(&spec_lock),
            Arc::clone(&telemetry),
            args.tui,
        )?)
    } else {
        None
    };

    let router = build_mock_router(MockServerState {
        spec: spec_lock,
        mock_config: MockConfig {
            dynamic: args.dynamic,
            seed: args.seed,
        },
        fault_config: FaultConfig {
            delay_ms: args.delay_ms,
            jitter_ms: args.jitter_ms,
            error_rate,
            seed: args.seed,
        },
        validate_request: args.validate_request,
        cors: args.cors,
        quiet: args.tui,
        telemetry: Arc::clone(&telemetry),
    });

    if !args.tui {
        println!(
            "mocktap mock ready in {:.2} ms -> http://{local_addr}",
            start.elapsed().as_secs_f64() * 1000.0
        );
        println!(
            "  spec: {spec_title} (OpenAPI {spec_version}, {route_count} routes) | mode: {}",
            if args.dynamic {
                format!("dynamic (seed={})", args.seed)
            } else {
                "static examples".into()
            }
        );
    }

    let metrics_handle = spawn_optional_metrics_server(
        args.metrics_listen.as_deref(),
        Arc::clone(&telemetry),
        args.tui,
    )
    .await?;

    if !args.tui {
        axum::serve(listener, router)
            .with_graceful_shutdown(shutdown_signal())
            .await?;
    } else {
        serve_with_tui(listener, router, Arc::clone(&telemetry)).await?;
    }

    stop_metrics_server(metrics_handle).await;
    telemetry.finish_recording();
    Ok(())
}

async fn cmd_proxy(args: ProxyArgs) -> anyhow::Result<()> {
    let start = Instant::now();
    let (spec, source_label) = load_spec_or_demo(args.spec.as_ref(), args.demo)?;
    let routes = spec.route_summaries();
    let route_count = routes.len();
    let spec_title = spec.title.clone();
    let spec_version = spec.version.as_str().to_string();

    let listener = TcpListener::bind(&args.listen)
        .await
        .with_context(|| format!("failed to bind '{}'", args.listen))?;
    let local_addr = listener.local_addr()?.to_string();

    let keep_report_records =
        args.report_json.is_some() || args.report_md.is_some() || args.report_junit.is_some();
    let redaction = build_redaction_config(args.redact, args.redact_fields);
    let telemetry = TelemetryStore::new(
        ServerMode::Proxy,
        local_addr.clone(),
        source_label,
        Some(args.upstream.clone()),
        args.record.clone(),
        keep_report_records,
        redaction,
    )?;
    telemetry.set_routes(routes);

    let spec_lock = Arc::new(RwLock::new(spec));
    let _watcher = if args.watch
        && let Some(ref path) = args.spec
    {
        Some(spawn_spec_watcher(
            path.clone(),
            Arc::clone(&spec_lock),
            Arc::clone(&telemetry),
            args.tui,
        )?)
    } else {
        None
    };

    let client = UpstreamClient::new()?;
    let fail_on_errors = args.errors || args.strict;
    let router = build_proxy_router(ProxyServerState {
        spec: Arc::clone(&spec_lock),
        upstream: args.upstream.clone(),
        client,
        fail_on_errors,
        cors: args.cors,
        quiet: args.tui,
        telemetry: Arc::clone(&telemetry),
    });

    if !args.tui {
        println!(
            "mocktap proxy ready in {:.2} ms -> http://{local_addr} ==> {}",
            start.elapsed().as_secs_f64() * 1000.0,
            args.upstream
        );
        println!(
            "  spec: {spec_title} (OpenAPI {spec_version}, {route_count} routes) | enforcement: {}",
            if fail_on_errors {
                "strict (422/502 on violation)"
            } else {
                "passive (X-Mocktap-Violations header)"
            }
        );
    }

    let metrics_handle = spawn_optional_metrics_server(
        args.metrics_listen.as_deref(),
        Arc::clone(&telemetry),
        args.tui,
    )
    .await?;

    if !args.tui {
        axum::serve(listener, router)
            .with_graceful_shutdown(shutdown_signal())
            .await?;
    } else {
        serve_with_tui(listener, router, Arc::clone(&telemetry)).await?;
    }

    stop_metrics_server(metrics_handle).await;
    telemetry.finish_recording();

    if keep_report_records {
        let spec_snapshot = spec_lock.read().expect("spec lock poisoned").clone();
        let report = telemetry.build_contract_report(&spec_snapshot);
        write_reports(
            &report,
            args.report_json.as_deref(),
            args.report_md.as_deref(),
            args.report_junit.as_deref(),
        )?;
    }

    Ok(())
}

async fn cmd_json(args: JsonArgs) -> anyhow::Result<()> {
    let start = Instant::now();
    let error_rate = validate_error_rate(args.error_rate)?;
    let (db, source_label) = if args.demo {
        (
            JsonDb::from_str(EXAMPLE_DB_JSON, args.read_only)?,
            "built-in db.json demo".into(),
        )
    } else {
        let Some(ref path) = args.db else {
            bail!("provide a db.json path or pass --demo");
        };
        (
            JsonDb::from_file(path, args.read_only)
                .with_context(|| format!("failed to load '{}'", path.display()))?,
            path.display().to_string(),
        )
    };

    let collections = db.collections();
    let listener = TcpListener::bind(&args.listen)
        .await
        .with_context(|| format!("failed to bind '{}'", args.listen))?;
    let local_addr = listener.local_addr()?.to_string();

    let telemetry = TelemetryStore::new(
        ServerMode::Json,
        local_addr.clone(),
        source_label,
        None,
        None,
        false,
        RedactionConfig::default(),
    )?;
    telemetry.set_collections(collections.clone());

    let db_lock = Arc::new(RwLock::new(db));
    let last_self_write = Arc::new(RwLock::new(None));

    let _watcher = if args.watch
        && let Some(ref path) = args.db
    {
        Some(spawn_db_watcher(
            path.clone(),
            Arc::clone(&db_lock),
            Arc::clone(&last_self_write),
            Arc::clone(&telemetry),
            args.tui,
        )?)
    } else {
        None
    };

    let persist_writes = args.write && !args.read_only;
    let router = build_json_router(JsonServerState {
        db: Arc::clone(&db_lock),
        db_path: args.db.clone(),
        persist_writes,
        fault_config: FaultConfig {
            delay_ms: args.delay_ms,
            jitter_ms: args.jitter_ms,
            error_rate,
            seed: args.seed,
        },
        cors: args.cors,
        quiet: args.tui,
        last_self_write,
        telemetry: Arc::clone(&telemetry),
    });

    if !args.tui {
        println!(
            "mocktap json ready in {:.2} ms -> http://{local_addr}",
            start.elapsed().as_secs_f64() * 1000.0
        );
        for col in &collections {
            println!("  /{} ({}, {} item(s))", col.name, col.kind, col.count);
        }
    }

    let metrics_handle = spawn_optional_metrics_server(
        args.metrics_listen.as_deref(),
        Arc::clone(&telemetry),
        args.tui,
    )
    .await?;

    if !args.tui {
        axum::serve(listener, router)
            .with_graceful_shutdown(shutdown_signal())
            .await?;
    } else {
        serve_with_tui(listener, router, Arc::clone(&telemetry)).await?;
    }

    stop_metrics_server(metrics_handle).await;

    // Final atomic persist on graceful shutdown if `--write` is active
    if persist_writes
        && let Some(ref path) = args.db
        && let Ok(db_guard) = db_lock.read()
    {
        db_guard.write_to_file_atomic(path)?;
    }

    Ok(())
}

fn cmd_init(args: InitArgs) -> anyhow::Result<()> {
    std::fs::create_dir_all(&args.dir)?;
    let spec_path = args.dir.join("petstore.openapi.yaml");
    let db_path = args.dir.join("db.json");

    std::fs::write(&spec_path, EXAMPLE_OPENAPI_YAML)?;
    std::fs::write(&db_path, EXAMPLE_DB_JSON)?;

    println!("Scaffolded mocktap example files:");
    println!("  - {}", spec_path.display());
    println!("  - {}", db_path.display());
    println!("\nTry running:");
    println!("  mocktap mock {} --tui", spec_path.display());
    println!("  mocktap json {} --write --tui", db_path.display());
    Ok(())
}

pub fn check_from_reader<R: BufRead>(
    spec: &OpenApiSpec,
    reader: R,
    source_name: &str,
) -> anyhow::Result<ContractReport> {
    let mut evaluated_records = Vec::new();
    for (line_idx, line_res) in reader.lines().enumerate() {
        let line = line_res?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut rec: TrafficRecord = serde_json::from_str(trimmed)
            .with_context(|| format!("invalid JSONL record at {source_name}:{}", line_idx + 1))?;
        rec.violations = validate_exchange(spec, &rec).violations;
        evaluated_records.push(rec);
    }
    Ok(ContractReport::from_records(spec, &evaluated_records))
}

pub fn cmd_check(args: CheckArgs) -> anyhow::Result<i32> {
    let spec = load_spec_from_file(&args.spec)
        .with_context(|| format!("failed to load OpenAPI spec '{}'", args.spec.display()))?;

    let traffic_str = args.traffic.to_string_lossy().to_string();
    let report = if traffic_str == "-" {
        let stdin = io::stdin();
        check_from_reader(&spec, stdin.lock(), "<stdin>")?
    } else if traffic_str.to_ascii_lowercase().ends_with(".gz") {
        let file = File::open(&args.traffic).with_context(|| {
            format!(
                "failed to open gzipped traffic file '{}'",
                args.traffic.display()
            )
        })?;
        let reader = BufReader::new(GzDecoder::new(file));
        check_from_reader(&spec, reader, &traffic_str)?
    } else {
        let file = File::open(&args.traffic).with_context(|| {
            format!("failed to open traffic JSONL '{}'", args.traffic.display())
        })?;
        let reader = BufReader::new(file);
        check_from_reader(&spec, reader, &traffic_str)?
    };

    write_reports(
        &report,
        args.report_json.as_deref(),
        args.report_md.as_deref(),
        args.report_junit.as_deref(),
    )?;

    match args.format {
        OutputFormat::Table => print!("{}", report.to_table()),
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&report)?),
        OutputFormat::Markdown => print!("{}", report.to_markdown()),
        OutputFormat::Junit => print!("{}", report.to_junit_xml()),
        OutputFormat::Github => print!("{}", report.to_github_annotations()),
    }

    if args.github_annotations && args.format != OutputFormat::Github {
        print!("{}", report.to_github_annotations());
    }

    if args.fail_on_violation && report.error_violations > 0 {
        return Ok(1);
    }
    Ok(0)
}

pub fn cmd_diff(args: DiffArgs) -> anyhow::Result<i32> {
    let base_raw = std::fs::read_to_string(&args.baseline)
        .with_context(|| format!("failed to read baseline '{}'", args.baseline.display()))?;
    let curr_raw = std::fs::read_to_string(&args.current)
        .with_context(|| format!("failed to read current '{}'", args.current.display()))?;

    let baseline: ContractReport = serde_json::from_str(&base_raw)
        .with_context(|| format!("invalid baseline JSON report '{}'", args.baseline.display()))?;
    let current: ContractReport = serde_json::from_str(&curr_raw)
        .with_context(|| format!("invalid current JSON report '{}'", args.current.display()))?;

    let diff = ContractDiff::compare(&baseline, &current);

    if let Some(ref path) = args.report_json {
        write_text_atomic(path, &serde_json::to_string_pretty(&diff)?)?;
    }
    if let Some(ref path) = args.report_md {
        write_text_atomic(path, &diff.to_markdown())?;
    }
    if let Some(ref path) = args.report_junit {
        write_text_atomic(path, &diff.to_junit_xml())?;
    }

    match args.format {
        OutputFormat::Table => print!("{}", diff.to_table()),
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&diff)?),
        OutputFormat::Markdown => print!("{}", diff.to_markdown()),
        OutputFormat::Junit => print!("{}", diff.to_junit_xml()),
        OutputFormat::Github => print!("{}", diff.to_github_annotations()),
    }

    if args.github_annotations && args.format != OutputFormat::Github {
        print!("{}", diff.to_github_annotations());
    }

    if args.fail_on_regression && diff.has_regressions() {
        return Ok(1);
    }
    Ok(0)
}

fn write_reports(
    report: &ContractReport,
    json_path: Option<&Path>,
    md_path: Option<&Path>,
    junit_path: Option<&Path>,
) -> anyhow::Result<()> {
    if let Some(path) = json_path {
        write_text_atomic(path, &serde_json::to_string_pretty(report)?)?;
    }
    if let Some(path) = md_path {
        write_text_atomic(path, &report.to_markdown())?;
    }
    if let Some(path) = junit_path {
        write_text_atomic(path, &report.to_junit_xml())?;
    }
    Ok(())
}

fn write_text_atomic(path: &Path, content: &str) -> anyhow::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let fname = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("report");
    let tmp = parent.join(format!(".{fname}.mocktap.tmp.{}", std::process::id()));
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

async fn serve_with_tui(
    listener: TcpListener,
    router: axum::Router,
    telemetry: Arc<TelemetryStore>,
) -> anyhow::Result<()> {
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, router)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await;
    });

    let tui_res = tokio::task::spawn_blocking(move || run_tui(telemetry, shutdown_tx)).await?;
    let _ = server_task.await;
    tui_res
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sigterm) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            let _ = sigterm.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
