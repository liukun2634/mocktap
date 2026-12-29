# Contributing to mocktap

Thanks for helping make `mocktap` faster, leaner, and more reliable!

## Architecture Rules

1. **Keep `crates/mocktap-core` pure Sans-IO**: zero `tokio`, zero networking, zero terminal I/O. Every parser, router, generator, validator, diff, redactor, and `json-server` rule should be unit-testable instantaneously.
2. **Zero `unsafe` code**: `#![forbid(unsafe_code)]` is enforced on every crate.
3. **Guard binary size**: avoid pulling heavy transitive crates (e.g., ICU tables or full charset converters) unless strictly justified. Verify `cargo build --release --locked --bin mocktap` binary size and `mocktap bench` numbers when modifying dependencies.

## Local Development Workflow

```bash
# Format check
cargo fmt --all -- --check

# Strict lints
cargo clippy --workspace --all-targets -- -D warnings

# Run all unit + async E2E integration tests
cargo test --workspace

# Build slimmed release binary & run built-in benchmark
cargo build --release --locked --bin mocktap
./target/release/mocktap bench --requests 50000 --clients 32
```

## Pull Request Checklist

- Tests added for every new feature or bug fix.
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` all pass cleanly.
- `Cargo.lock` updated if dependencies changed.
- `README.md` / `CHANGELOG.md` updated for user-facing changes.
