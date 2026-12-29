# Changelog

All notable changes to `mocktap` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [1.0.0] - 2026-12-29

### Added
- **Latency & Fault Injection** (`--delay-ms`, `--jitter-ms`, `--error-rate`) on both `mocktap mock` and `mocktap json` with deterministic PRNG seeding and `X-Mocktap-Fault: injected` headers.
- **Sensitive Data Redaction** (`--redact`, `--redact-field`) masking sensitive headers (`Authorization`, `Cookie`, `X-API-Key`, etc.), query parameters, and nested JSON fields (`password`, `token`, `secret`, `api_key`, etc.) before writing captures.
- **Gzipped JSONL (`.jsonl.gz`) & Stdin (`-`)** support in `--record` and `mocktap check`.
- **Prometheus Observability Endpoint** (`--metrics-listen <addr>`) exposing `/metrics` (`mocktap_requests_total`, `mocktap_request_duration_ms`, `mocktap_route_requests_total`, `mocktap_violations_total`, `mocktap_faults_injected_total`, `mocktap_reloads_total`) and `/healthz`.
- **CI Contract Diff Gate** (`mocktap diff <baseline.json> <current.json> --fail-on-regression`) detecting newly introduced and regressed contract violations across builds.
- **CI Output Formats**: `--format table|json|markdown|junit|github` and `--github-annotations` (`::error ...::`) + `--report-junit` on `mocktap check` and `mocktap diff`.
- **Graceful Shutdown & Drain**: handles both `Ctrl+C` and Unix `SIGTERM`, atomically flushing `--write` `db.json`, `.jsonl.gz` streams, and shutdown reports.
- **Deployment & Community**: distroless non-root `Dockerfile`, `.dockerignore`, `CONTRIBUTING.md`, `SECURITY.md`, 5-target GitHub Actions release matrix, and SVG preview assets (`docs/hero-banner.svg`, `docs/tui-preview.svg`).

### Changed
- **Aggressive Binary Size Slimming (-65.3%)**: replaced `reqwest` with a minimal `hyper-util` + `hyper-rustls` client, trimmed `tokio`/`regex`/`clap`/`axum`/`ratatui`/`notify` features, and tuned `[profile.release]` (`opt-level = "z"`, `lto = "fat"`, `panic = "abort"`, `strip = true`), shrinking the release binary from **8.76 MB → 3.04 MB** while maintaining **26k–27.4k req/s**.
- Enforced `#![forbid(unsafe_code)]` across every crate in the workspace.
- Hardened OpenAPI 3.0 & 3.1 validation edge cases (`nullable`, `type: ["string", "null"]`, `anyOf`/`oneOf` with `null`, `multipleOf`, `additionalProperties`, `pattern`, `uniqueItems`, calendar-aware `date`, RFC 3986 `uri`, and query/header coercion).

## [0.1.0] - 2026-12-29

### Added
- Initial release of `mocktap` and `mocktap-core` (pure Sans-IO OpenAPI 3.0/3.1 mock generator, contract validator, and `json-server` engine).
- Single-binary CLI with `mock`, `proxy`, `json`, `init`, `check`, `bench`, `--watch` hot-reload, `--demo`, and interactive 4-tab Ratatui TUI.
