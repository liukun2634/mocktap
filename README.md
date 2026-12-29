# mocktap

**Blazing-fast single-binary Rust replacement for [Stoplight Prism](https://stoplight.io/open-source/prism) (OpenAPI 3.0/3.1 Mock Server & Contract Validation Proxy) + [`json-server`](https://github.com/typicode/json-server) (Zero-Config REST CRUD from `db.json`), with a real-time Ratatui TUI and CI contract gate.**

[![CI](https://github.com/liukun2634/mocktap/actions/workflows/ci.yml/badge.svg)](https://github.com/liukun2634/mocktap/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Rust 2024](https://img.shields.io/badge/rust-edition%202024-orange.svg)](https://www.rust-lang.org/)

Zero Node.js runtime. Zero `node_modules`. One ~8.8 MB native binary that starts in milliseconds, sustains **24,000–28,000+ req/s**, hot-reloads specs & `db.json` on save, catches OpenAPI contract drift live in a terminal dashboard, and gates CI pipelines offline.

---

## Architecture

```mermaid
flowchart LR
    Client["HTTP Client / Frontend / Test Suite"]
    subgraph CLI["mocktap (Single Binary CLI)"]
        Mock["mocktap mock\nOpenAPI Mock Server"]
        Proxy["mocktap proxy\nContract Validation Proxy"]
        Json["mocktap json\njson-server REST CRUD"]
        Check["mocktap check\nOffline CI Gate"]
        TUI["Ratatui Live TUI\nOverview · Requests · Drift · Routes"]
    end
    subgraph Core["mocktap-core (Pure Sans-IO, zero tokio)"]
        Loader["OpenAPI 3.0/3.1 Loader\nYAML/JSON + Cycle-Safe $ref"]
        Router["Deterministic Router\nstatic > param > wildcard"]
        Gen["Mock Generator\nStatic / Seeded --dynamic / Prefer"]
        Val["Contract Validator\nReq & Resp JSON Pointer Drift"]
        Db["JsonDb Engine\nCRUD · Filter · Sort · Page · Search"]
    end
    Upstream["Real Upstream API\n(--upstream)"]
    Files["openapi.yaml / db.json\n(--watch hot-reload · --write atomic)"]

    Client --> Mock & Proxy & Json
    Proxy --> Upstream
    Mock & Proxy --> Loader & Router & Gen & Val
    Json --> Db
    Check --> Loader & Val
    Mock & Proxy & Json --> TUI
    Files -.-> Mock & Proxy & Json
```

---

## 1-Command Quickstarts

### Try immediately with zero external files (`--demo`)

```bash
# Built-in Petstore OpenAPI 3.1 mock server with live TUI
mocktap mock --demo --tui

# Built-in json-server REST API with live TUI
mocktap json --demo --tui
```

### Scaffold ready-to-run examples

```bash
mocktap init --example
# Creates ./petstore.openapi.yaml and ./db.json
```

### For Stoplight Prism Users (OpenAPI 3.0 / 3.1)

```bash
# Drop-in replacement for `prism mock`
mocktap mock petstore.openapi.yaml --listen 127.0.0.1:4010 --watch --cors --tui

# Seeded deterministic fake data + strict request validation
mocktap mock petstore.openapi.yaml --dynamic --seed 42 --validate-request

# Prism-compatible response selection via Prefer header or query params
curl -H "Prefer: code=404, example=not_found" http://127.0.0.1:4010/pets/550e8400-e29b-41d4-a716-446655440000
curl "http://127.0.0.1:4010/pets?__dynamic=true"
```

### Live Contract Drift Proxy + CI Gate

```bash
# Drop-in replacement for `prism proxy` — forwards transparently, injects X-Mocktap-Violations
mocktap proxy petstore.openapi.yaml \
  --upstream http://127.0.0.1:8080 \
  --listen 127.0.0.1:4010 \
  --record traffic.jsonl \
  --report-md contract-report.md \
  --tui

# Strict mode: fail immediately with 422 (bad request) or 502 (drifted upstream response)
mocktap proxy petstore.openapi.yaml --upstream http://127.0.0.1:8080 --strict

# Offline CI contract gate: fail pipeline on schema drift
mocktap check petstore.openapi.yaml traffic.jsonl --fail-on-violation --report-md report.md
```

### For `json-server` Users (`db.json`)

```bash
# Drop-in replacement for `npx json-server db.json`
mocktap json db.json --listen 127.0.0.1:3000 --watch --write --cors --tui

# Full REST CRUD + filtering, sorting, pagination (X-Total-Count), and full-text search
curl "http://127.0.0.1:3000/posts?author=alice&_sort=views&_order=desc&_page=1&_limit=10"
curl "http://127.0.0.1:3000/posts?q=rust"
curl -X POST http://127.0.0.1:3000/posts -H "Content-Type: application/json" \
  -d '{"title":"Fast mocks in Rust","author":"alice","views":100}'
```

---

## Benchmarks (Verified)

Measured directly with the built-in reproducible benchmark (`mocktap bench --requests 50000 --clients 32`) using `--release` on **AMD EPYC 7763 (16 logical cores, Windows x86_64)** with full telemetry recording active:

| Scenario | Server Cold Start | Throughput | P50 Latency | P95 Latency | P99 Latency |
|---|---:|---:|---:|---:|---:|
| `mocktap mock (static)` | **3.85 ms** | **27,307 req/s** | **1.099 ms** | **1.841 ms** | **2.447 ms** |
| `mocktap mock --dynamic` (`--seed 42`) | **0.85 ms** | **28,407 req/s** | **1.050 ms** | **1.765 ms** | **2.435 ms** |
| `mocktap json` (`filter + sort`) | **0.39 ms** | **24,382 req/s** | **1.230 ms** | **2.079 ms** | **2.738 ms** |

- **Single release binary size**: **8.76 MB** (`target/release/mocktap.exe`, LTO + stripped, zero runtime dependencies)
- **CLI process startup** (`mocktap --version`, warm median): **~29 ms**

Reproduce on your own machine anytime:

```bash
mocktap bench --requests 50000 --clients 32
```

---

## Feature Comparison

| Feature | **mocktap** (Rust) | Stoplight Prism (Node.js) | `json-server` (Node.js) |
|---|:---:|:---:|:---:|
| Single static binary, zero Node.js | **Yes (~8.8 MB)** | No | No |
| OpenAPI 3.0 & 3.1 YAML/JSON mock server | **Yes** | Yes | No |
| Deterministic `--dynamic --seed <u64>` fake data | **Yes** | Random only | No |
| `Prefer: code=... / example=...` & `__code=` | **Yes** | Yes | No |
| Reverse proxy request + response contract validation | **Yes** | Yes | No |
| Offline CI contract gate (`mocktap check` + MD/JSON) | **Yes** | No | No |
| Zero-config `db.json` CRUD, filter, sort, page, search | **Yes** | No | Yes |
| Atomic `--write` persist-back & `--read-only` mode | **Yes** | No | Partial |
| Hot-reload (`--watch`) for both OpenAPI & `db.json` | **Yes** | No | Yes |
| Built-in real-time Ratatui TUI (`--tui`) | **Yes** | No | No |
| Built-in throughput/latency benchmark (`mocktap bench`) | **Yes** | No | No |

---

## CLI Cheatsheet

| Command | Description | Key Flags |
|---|---|---|
| `mocktap mock [spec]` | OpenAPI 3.0/3.1 mock server | `--demo`, `--listen`, `--dynamic`, `--seed`, `--validate-request`, `--watch`, `--cors`, `--tui` |
| `mocktap proxy [spec]` | Contract validation reverse proxy | `--demo`, `--upstream`, `--listen`, `--errors` / `--strict`, `--record <jsonl>`, `--report-json`, `--report-md`, `--watch`, `--cors`, `--tui` |
| `mocktap json [db.json]` | `json-server` REST CRUD engine | `--demo`, `--listen`, `--watch`, `--write`, `--read-only`, `--delay-ms`, `--cors`, `--tui` |
| `mocktap init` | Scaffold `petstore.openapi.yaml` + `db.json` | `--example`, `--dir <path>` |
| `mocktap check <spec> <traffic.jsonl>` | Offline CI contract gate | `--fail-on-violation`, `--report-json`, `--report-md` |
| `mocktap bench` | Built-in HTTP/1.1 keep-alive benchmark | `--requests <n>`, `--clients <n>` |

### Interactive TUI Shortcuts (`--tui`)

| Key | Action |
|---|---|
| `Tab` / `Shift+Tab` / `1`–`4` | Switch between **Overview**, **Live Requests**, **Contract Violations**, and **Routes / Collections** |
| `↑` `↓` / `j` `k` | Navigate table rows (or scroll inside the inspect modal) |
| `Enter` | Inspect full request/response JSON, headers, and exact JSON Pointer violations |
| `Space` | Pause / resume live stream updates |
| `/` | Filter requests or violations by path, method, status, or violation code |
| `r` | Reset counters and live buffers |
| `q` / `Ctrl+C` | Quit cleanly (and flush `--report-json` / `--report-md` if configured) |

---

## Installation

### Build from source (Rust 1.85+ / Edition 2024)

```bash
git clone https://github.com/liukun2634/mocktap.git
cd mocktap
cargo install --path crates/mocktap
```

### Prebuilt Binaries

Download prebuilt binaries for Linux, macOS, and Windows from the [GitHub Releases](https://github.com/liukun2634/mocktap/releases) page.

---

## Workspace Layout

- `crates/mocktap-core` — Pure Sans-IO library (zero `tokio`): OpenAPI 3.0/3.1 parser, cycle-safe `$ref` resolver, deterministic route matcher, static/dynamic mock generator, JSON Schema contract validator, and `json-server` engine.
- `crates/mocktap` — Single-binary CLI, Axum/Hyper HTTP servers, `reqwest` reverse proxy, `notify` file watcher, Ratatui live TUI, offline CI checker, and built-in benchmark harness.

## License

MIT — see [LICENSE](LICENSE).
