use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use anyhow::{Context, bail};
use clap::{Args, Parser, Subcommand};
use mocktap_core::{
    ContractReport, EXAMPLE_DB_JSON, EXAMPLE_OPENAPI_YAML, JsonDb, MockConfig, OpenApiSpec,
    TrafficRecord, load_spec_from_file, load_spec_from_str, validate_exchange,
};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use crate::bench::run_bench;
use crate::server::{
    JsonServerState, MockServerState, ProxyServerState, build_json_router, build_mock_router,
    build_proxy_router, spawn_db_watcher, spawn_spec_watcher,
};
use crate::telemetry::{ServerMode, TelemetryStore};
use crate::tui::run_tui;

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

    /// Offline CI contract gate: validate recorded JSONL HTTP traffic against an OpenAPI spec
    Check(CheckArgs),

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

    /// Deterministic PRNG seed for --dynamic mode (ideal for reproducible CI)
    #[arg(long, default_value_t = 42)]
    pub seed: u64,

    /// Validate incoming requests against the OpenAPI spec and return 422 on violations
    #[arg(long)]
    pub validate_request: bool,

    /// Hot-reload the OpenAPI spec whenever the file changes
    #[arg(long)]
    pub watch: bool,

    /// Launch interactive live Ratatui TUI dashboard
    #[arg(long)]
    pub tui: bool,

    /// Enable permissive CORS headers and OPTIONS preflight handling
    #[arg(long)]
    pub cors: bool,
}

#[derive(Debug, Args)]
pub struct ProxyArgs {
    /// Path to OpenAPI 3.0/3.1 YAML or JSON specification (optional when --demo is set)
    pub spec: Option<PathBuf>,

    /// Built-in Petstore OpenAPI 3.1 demo mode with zero external files
    #[arg(long)]
    pub demo: bool,

    /// Upstream server base URL to forward requests to (e.g. http://127.0.0.1:8080)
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

    /// Append recorded HTTP traffic and contract violations to a JSONL file
    #[arg(long)]
    pub record: Option<PathBuf>,

    /// Write a JSON contract summary report on shutdown
    #[arg(long)]
    pub report_json: Option<PathBuf>,

    /// Write a Markdown contract summary report on shutdown
    #[arg(long)]
    pub report_md: Option<PathBuf>,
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

    /// Simulate artificial response latency in milliseconds
    #[arg(long, default_value_t = 0)]
    pub delay_ms: u64,

    /// Launch interactive live Ratatui TUI dashboard
    #[arg(long)]
    pub tui: bool,

    /// Enable permissive CORS headers and OPTIONS preflight handling
    #[arg(long)]
    pub cors: bool,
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

    /// Path to recorded JSONL traffic file (from `mocktap proxy --record`)
    pub traffic: PathBuf,

    /// Exit with non-zero status code (1) if any error-severity contract violation is detected
    #[arg(long)]
    pub fail_on_violation: bool,

    /// Write structured JSON contract report to file
    #[arg(long)]
    pub report_json: Option<PathBuf>,

    /// Write Markdown contract report to file
    #[arg(long)]
    pub report_md: Option<PathBuf>,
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
        Commands::Bench(args) => {
            run_bench(args.requests, args.clients).await?;
            Ok(0)
        }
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
    let (spec, source_label) = load_spec_or_demo(args.spec.as_ref(), args.demo)?;
    let routes = spec.route_summaries();
    let route_count = routes.len();
    let spec_title = spec.title.clone();
    let spec_version = spec.version.as_str().to_string();

    let listener = TcpListener::bind(&args.listen)
        .await
        .with_context(|| format!("failed to bind '{}'", args.listen))?;
    let local_addr = listener.local_addr()?.to_string();

    let telemetry = TelemetryStore::new(
        ServerMode::Mock,
        local_addr.clone(),
        source_label,
        None,
        None,
        false,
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
        axum::serve(listener, router)
            .with_graceful_shutdown(shutdown_signal())
            .await?;
    } else {
        serve_with_tui(listener, router, telemetry).await?;
    }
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

    let keep_report_records = args.report_json.is_some() || args.report_md.is_some();
    let telemetry = TelemetryStore::new(
        ServerMode::Proxy,
        local_addr.clone(),
        source_label,
        Some(args.upstream.clone()),
        args.record.clone(),
        keep_report_records,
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

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;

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
        axum::serve(listener, router)
            .with_graceful_shutdown(shutdown_signal())
            .await?;
    } else {
        serve_with_tui(listener, router, Arc::clone(&telemetry)).await?;
    }

    if keep_report_records {
        let spec_snapshot = spec_lock.read().expect("spec lock poisoned").clone();
        let report = telemetry.build_contract_report(&spec_snapshot);
        write_reports(
            &report,
            args.report_json.as_deref(),
            args.report_md.as_deref(),
        )?;
    }

    Ok(())
}

async fn cmd_json(args: JsonArgs) -> anyhow::Result<()> {
    let start = Instant::now();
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

    let router = build_json_router(JsonServerState {
        db: db_lock,
        db_path: args.db.clone(),
        persist_writes: args.write && !args.read_only,
        delay_ms: args.delay_ms,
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
        axum::serve(listener, router)
            .with_graceful_shutdown(shutdown_signal())
            .await?;
    } else {
        serve_with_tui(listener, router, telemetry).await?;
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

pub fn cmd_check(args: CheckArgs) -> anyhow::Result<i32> {
    let spec = load_spec_from_file(&args.spec)
        .with_context(|| format!("failed to load OpenAPI spec '{}'", args.spec.display()))?;
    let file = File::open(&args.traffic)
        .with_context(|| format!("failed to open traffic JSONL '{}'", args.traffic.display()))?;
    let reader = BufReader::new(file);

    let mut evaluated_records = Vec::new();
    for (line_idx, line_res) in reader.lines().enumerate() {
        let line = line_res?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut rec: TrafficRecord = serde_json::from_str(trimmed).with_context(|| {
            format!(
                "invalid JSONL record at {}:{}",
                args.traffic.display(),
                line_idx + 1
            )
        })?;
        rec.violations = validate_exchange(&spec, &rec).violations;
        evaluated_records.push(rec);
    }

    let report = ContractReport::from_records(&spec, &evaluated_records);
    write_reports(
        &report,
        args.report_json.as_deref(),
        args.report_md.as_deref(),
    )?;

    println!(
        "mocktap check — {} ({})",
        report.spec_title, report.spec_version
    );
    println!(
        "  checked {} exchange(s): {} with violations, {} total ({} error, {} warning)",
        report.total_requests,
        report.requests_with_violations,
        report.total_violations,
        report.error_violations,
        report.warning_violations
    );

    for g in &report.groups {
        let ptr = if g.pointer.is_empty() {
            "/"
        } else {
            &g.pointer
        };
        println!(
            "  [{:>3}x] {:?} {} {} ({}) [{}] {}",
            g.count, g.direction, g.method, g.path, ptr, g.code, g.sample_message
        );
    }

    if args.fail_on_violation && report.error_violations > 0 {
        return Ok(1);
    }
    Ok(0)
}

fn write_reports(
    report: &ContractReport,
    json_path: Option<&Path>,
    md_path: Option<&Path>,
) -> anyhow::Result<()> {
    if let Some(path) = json_path {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, serde_json::to_string_pretty(report)?)?;
    }
    if let Some(path) = md_path {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, report.to_markdown())?;
    }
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
    let _ = tokio::signal::ctrl_c().await;
}
