<p align="center">
  <img src="docs/hero-banner.svg" alt="mocktap v1.0.0 — One tiny 3.04 MB Rust binary replacing Stoplight Prism + json-server" width="100%" />
</p>

<p align="center">
  <a href="https://github.com/liukun2634/mocktap/actions/workflows/ci.yml"><img src="https://github.com/liukun2634/mocktap/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/liukun2634/mocktap/releases"><img src="https://img.shields.io/github/v/release/liukun2634/mocktap?label=release&color=22d3ee" alt="Release" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="License: MIT" /></a>
  <img src="https://img.shields.io/badge/rust-edition%202024-orange.svg" alt="Rust Edition 2024" />
  <img src="https://img.shields.io/badge/unsafe-forbidden-34d399.svg" alt="forbid(unsafe_code)" />
</p>

**`mocktap`** is a production-grade, **3.04 MB** single-binary Rust replacement for **[Stoplight Prism](https://stoplight.io/open-source/prism)** (OpenAPI 3.0/3.1 Mock Server & Contract Validation Proxy) and **[`json-server`](https://github.com/typicode/json-server)** (Zero-Config REST CRUD from `db.json`) — complete with a live Ratatui TUI, fault/latency simulation, PII redaction, gzipped traffic captures, Prometheus `/metrics`, and offline CI contract diff gates.

Zero Node.js runtime. Zero `node_modules`. `#![forbid(unsafe_code)]`. Starts in **< 5 ms** and sustains **26,000–27,400+ req/s**.

---

## Architecture

```mermaid
flowchart LR
    Client["HTTP Client / Frontend / Test Suite"]
    subgraph CLI["mocktap v1.0.0 (3.04 MB Single Binary)"]
        Mock["mocktap mock\nOpenAPI Mock + Fault Sim"]
        Proxy["mocktap proxy\nContract Proxy + --redact"]
        Json["mocktap json\njson-server REST CRUD"]
        Gate["mocktap check / diff\nJUnit · GitHub · Stdin · .gz"]
        Metrics["Prometheus /metrics\n& /healthz"]
        TUI["Ratatui Live TUI\nOverview · Stream · Drift · Routes"]
    end
    subgraph Core["mocktap-core (Pure Sans-IO, zero tokio)"]
        Loader["OpenAPI 3.0/3.1 Loader\nYAML/JSON + Cycle-Safe $ref"]
        Router["Deterministic Router\nstatic > param > wildcard"]
        Gen["Mock Generator\nStatic / Seeded --dynamic / Prefer"]
        Val["Contract Validator & Diff\nJSON Pointer · JUnit · Annotations"]
        Red["Redactor\nHeaders · Query · Nested JSON"]
        Db["JsonDb Engine\nCRUD · Filter · Sort · Page · Search"]
    end
    Upstream["Upstream API\n(HTTP & HTTPS via rustls)"]
    Files["openapi.yaml / db.json\n(--watch hot-reload · --write atomic)"]

    Client --> Mock & Proxy & Json
    Proxy --> Upstream
    Mock & Proxy --> Loader & Router & Gen & Val & Red
    Json --> Db
    Gate --> Loader & Val
    Mock & Proxy & Json --> TUI & Metrics
    Files -.-> Mock & Proxy & Json
```

---

## Interactive Ratatui TUI (`--tui`)

<p align="center">
  <img src="docs/tui-preview.svg" alt="mocktap Ratatui live TUI showing throughput, P99 latency, live request stream, and JSON Pointer contract violation inspector" width="100%" />
</p>

| Key | Action |
|---|---|
| `Tab` / `Shift+Tab` / `1`–`4` | Switch between **Overview**, **Live Requests**, **Contract Violations**, and **Routes / Collections** |
| `↑` `↓` / `j` `k` | Navigate table rows or scroll inside the JSON / violation inspector |
| `Enter` | Inspect full request/response JSON, headers, and exact JSON Pointer violations |
| `Space` | Pause / resume live stream updates |
| `/` | Filter requests or violations by path, method, status, or violation code |
| `r` | Reset counters and live buffers |
| `q` / `Ctrl+C` | Graceful shutdown & drain (flushes `.jsonl.gz`, `--write` `db.json`, and reports) |

---

## 1-Command Quickstarts

### Zero-file instant demo (`--demo`)

```bash
# Built-in Petstore OpenAPI 3.1 mock server with live TUI
mocktap mock --demo --tui

# Built-in json-server REST API with live TUI
mocktap json --demo --tui

# Or scaffold editable example files in the current directory
mocktap init --example
```

### Stoplight Prism Drop-In (OpenAPI 3.0 & 3.1)

```bash
# Mock server with hot-reload, CORS, deterministic fake data, latency/fault chaos & Prometheus
mocktap mock petstore.openapi.yaml \
  --listen 127.0.0.1:4010 \
  --dynamic --seed 42 \
  --validate-request \
  --delay-ms 20 --jitter-ms 15 --error-rate 0.02 \
  --metrics-listen 127.0.0.1:9090 \
  --watch --cors --tui

# Prism-compatible Prefer header & query overrides
curl -H "Prefer: code=404, example=not_found" \
  http://127.0.0.1:4010/pets/550e8400-e29b-41d4-a716-446655440000
curl "http://127.0.0.1:4010/pets?__dynamic=true"
```

### Live Contract Proxy, Redacted `.jsonl.gz` Capture & CI Diff Gate

```bash
# Forward to HTTP or HTTPS upstream, redact secrets, record gzipped JSONL, expose Prometheus /metrics
mocktap proxy petstore.openapi.yaml \
  --upstream https://staging.example.com \
  --listen 127.0.0.1:4010 \
  --record traffic.jsonl.gz \
  --redact --redact-field x-internal-key \
  --metrics-listen 127.0.0.1:9090 \
  --report-json current-report.json \
  --tui

# Offline CI check (reads .jsonl, .jsonl.gz, or stdin `-`) with JUnit XML & GitHub Annotations
mocktap check petstore.openapi.yaml traffic.jsonl.gz \
  --fail-on-violation \
  --format table \
  --github-annotations \
  --report-json current-report.json \
  --report-junit junit.xml

# Pipe directly from stdin
zcat traffic.jsonl.gz | mocktap check petstore.openapi.yaml - --format junit

# CI Contract Diff Gate: fail PR only on NEW or INCREASED contract regressions
mocktap diff baseline-report.json current-report.json \
  --fail-on-regression \
  --format markdown \
  --github-annotations
```

### `json-server` Drop-In (`db.json`)

```bash
# Full REST CRUD with external-edit hot-reload, atomic --write persistence & chaos simulation
mocktap json db.json --listen 127.0.0.1:3000 --watch --write --cors --tui

# Filtering, operators (_gte/_lte/_ne/_like), multi-field sort, pagination (X-Total-Count) & search
curl "http://127.0.0.1:3000/posts?author=alice&views_gte=500&_sort=views&_order=desc&_page=1&_limit=10"
curl "http://127.0.0.1:3000/posts?q=rust"
curl -X POST http://127.0.0.1:3000/posts -H "Content-Type: application/json" \
  -d '{"title":"Fast mocks in Rust","author":"alice","views":100}'
```

---

## Binary Size & Performance

### Release Binary Slimming (Measured Before → After)

By replacing `reqwest` (and its transitive ICU IDNA tables, `encoding_rs` charset tables, and `h2` stack) with a minimal `hyper-util` + `hyper-rustls` client, trimming `tokio`/`regex`/`clap`/`axum`/`ratatui`/`notify` features, and tuning `[profile.release]` (`opt-level = "z"`, `lto = "fat"`, `panic = "abort"`, `strip = true`), we cut the single release binary by **65.3%** while adding v1.0.0 features:

| Release | Binary Size (`mocktap.exe`) | Delta | Notes |
|---|---:|---:|---|
| `v0.1.0` | `8.76 MB` (`9,190,400 B`) | baseline | `reqwest` + `tokio/full` + `opt-level = 3` |
| **`v1.0.0`** | **`3.04 MB` (`3,185,664 B`)** | **`-65.3% (-5.72 MB)`** | `hyper-rustls` + trimmed features + `opt-level = "z"` + fat LTO + gzip + Prometheus + diff + redact |

### Verified Release Benchmarks (`mocktap bench`)

Measured directly on this machine (**AMD EPYC 7763, 16 logical cores, Windows x86_64**) running `mocktap bench --requests 50000 --clients 32` against the slimmed **3.04 MB** `--release` binary with full telemetry active:

| Scenario | Server Cold Start | Throughput | P50 Latency | P95 Latency | P99 Latency |
|---|---:|---:|---:|---:|---:|
| `mocktap mock (static)` *(measured)* | **4.04 ms** | **26,934 req/s** | **1.099 ms** | **1.893 ms** | **2.590 ms** |
| `mocktap mock --dynamic` *(measured)* | **1.13 ms** | **25,954 req/s** | **1.124 ms** | **1.998 ms** | **3.015 ms** |
| `mocktap json (filter+sort)` *(measured)* | **0.58 ms** | **27,402 req/s** | **1.081 ms** | **1.891 ms** | **2.671 ms** |

- **CLI process startup** (`mocktap --version`, warm median, *measured*): **~25.3 ms**
- **Typical Node.js reference** *(industry baseline, not measured on this host)*: Stoplight Prism & `json-server` typically require a ~80–150 MB Node.js runtime + `node_modules`, ~400–1,200 ms cold start, and ~80–160 MB RSS.

Reproduce the benchmark on your own hardware anytime:

```bash
mocktap bench --requests 50000 --clients 32
```

---

## Feature Comparison

| Feature | **mocktap v1.0.0** | Stoplight Prism | `json-server` |
|---|:---:|:---:|:---:|
| Single native binary, zero Node.js | **Yes (3.04 MB)** | No | No |
| OpenAPI 3.0 & 3.1 YAML/JSON mock server | **Yes** | Yes | No |
| Deterministic `--dynamic --seed <u64>` fake data | **Yes** | Random only | No |
| `Prefer: code=... / example=...` & `__code=` | **Yes** | Yes | No |
| HTTP/HTTPS contract proxy + strict 422/502 mode | **Yes** | Yes | No |
| Latency/jitter/error-rate chaos simulation | **Yes** | No | Delay only |
| PII `--redact` + gzipped `.jsonl.gz` + stdin `-` | **Yes** | No | No |
| Offline CI gate (`check` + `diff` + JUnit + GitHub) | **Yes** | No | No |
| Zero-config `db.json` CRUD, filter, sort, page, search | **Yes** | No | Yes |
| Atomic `--write` persist-back & `--read-only` mode | **Yes** | No | Partial |
| Prometheus `/metrics` & `/healthz` | **Yes** | No | No |
| Live Ratatui TUI (`--tui`) & hot-reload (`--watch`) | **Yes** | No | Watch only |

---

## Installation & Docker

### Prebuilt Binaries (Linux x86_64/arm64 · macOS arm64/x86_64 · Windows x86_64)

Download the archive for your platform from [GitHub Releases](https://github.com/liukun2634/mocktap/releases), verify against `SHA256SUMS.txt`, and place `mocktap` on your `PATH`.

### Distroless Docker Quickstart

```bash
# Build non-root distroless image
docker build -t mocktap:1.0.0 .

# Run OpenAPI mock server with Prometheus metrics
docker run --rm -p 4010:4010 -p 9090:9090 \
  -v "$(pwd)/petstore.openapi.yaml:/spec/api.yaml:ro" \
  mocktap:1.0.0 mock /spec/api.yaml --listen 0.0.0.0:4010 --metrics-listen 0.0.0.0:9090 --cors
```

### Build from Source (Rust 1.85+ / Edition 2024)

```bash
git clone https://github.com/liukun2634/mocktap.git
cd mocktap
cargo install --path crates/mocktap --locked
```

---

## CLI Cheatsheet

| Command | Description | Key Flags |
|---|---|---|
| `mocktap mock [spec]` | OpenAPI 3.0/3.1 mock server | `--demo`, `--listen`, `--dynamic`, `--seed`, `--validate-request`, `--delay-ms`, `--jitter-ms`, `--error-rate`, `--record`, `--redact`, `--metrics-listen`, `--watch`, `--cors`, `--tui` |
| `mocktap proxy [spec]` | Contract validation HTTP/HTTPS proxy | `--demo`, `--upstream`, `--listen`, `--errors` / `--strict`, `--record <jsonl[.gz]>`, `--redact`, `--redact-field`, `--report-json`, `--report-md`, `--report-junit`, `--metrics-listen`, `--watch`, `--cors`, `--tui` |
| `mocktap json [db.json]` | `json-server` REST CRUD engine | `--demo`, `--listen`, `--watch`, `--write`, `--read-only`, `--delay-ms`, `--jitter-ms`, `--error-rate`, `--seed`, `--metrics-listen`, `--cors`, `--tui` |
| `mocktap init` | Scaffold `petstore.openapi.yaml` + `db.json` | `--example`, `--dir <path>` |
| `mocktap check <spec> <traffic\|->` | Offline CI contract gate (`.jsonl`, `.jsonl.gz`, `-`) | `--fail-on-violation`, `--format table\|json\|markdown\|junit\|github`, `--github-annotations`, `--report-json`, `--report-md`, `--report-junit` |
| `mocktap diff <base.json> <curr.json>` | CI contract regression diff gate | `--fail-on-regression`, `--format table\|json\|markdown\|junit\|github`, `--github-annotations`, `--report-json`, `--report-md`, `--report-junit` |
| `mocktap bench` | Built-in HTTP/1.1 keep-alive benchmark | `--requests <n>`, `--clients <n>` |

---

## The `*-tap` Family

Ultra-fast, zero-runtime, single-binary Rust developer tools with pure Sans-IO cores, live Ratatui TUIs, and CI gates:

| Tool | Protocol / Domain | Replaces | Repository |
|---|---|---|---|
| **[`resp-tap`](https://github.com/liukun2634/resp-tap)** | Redis / Valkey (RESP2/RESP3) | `redis-cli --monitor`, ad-hoc sniffers | [`liukun2634/resp-tap`](https://github.com/liukun2634/resp-tap) |
| **[`grpc-tap`](https://github.com/liukun2634/grpc-tap)** | gRPC / HTTP/2 & Protobuf | `grpcurl` + Charles/mitmproxy | [`liukun2634/grpc-tap`](https://github.com/liukun2634/grpc-tap) |
| **`mocktap`** | OpenAPI 3.0/3.1 & `db.json` REST | Stoplight Prism + `json-server` | [`liukun2634/mocktap`](https://github.com/liukun2634/mocktap) |

---

## License

MIT — see [LICENSE](LICENSE). Security disclosures: [SECURITY.md](SECURITY.md). Contributions: [CONTRIBUTING.md](CONTRIBUTING.md).
