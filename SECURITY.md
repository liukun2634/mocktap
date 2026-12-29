# Security Policy

## Supported Versions

| Version | Supported |
|---|---|
| `1.0.x` | Yes |
| `< 1.0.0` | No (upgrade to `1.0.0+`) |

## Security Practices in `mocktap`

- `#![forbid(unsafe_code)]` is enforced across all workspace crates.
- Request and response body buffers are strictly size-bounded (16 MiB cap).
- OpenAPI `$ref` resolution only allows local JSON Pointers (`#/...`) with cycle detection and depth caps (no SSRF via remote `$ref` fetching).
- Use `--redact` (and `--redact-field`) whenever recording HTTP traffic with `--record` in shared or CI environments.
- Official Docker images run on `gcr.io/distroless/cc-debian12:nonroot` as `nonroot:nonroot`.

## Reporting a Vulnerability

Please **do not** open a public GitHub issue for security vulnerabilities.
Instead, use GitHub's private vulnerability reporting on [`liukun2634/mocktap`](https://github.com/liukun2634/mocktap/security/advisories/new) with reproduction steps and affected versions. We aim to acknowledge reports within 48 hours.
