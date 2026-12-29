# syntax=docker/dockerfile:1

FROM rust:1-bookworm AS builder
WORKDIR /src

COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

RUN cargo build --release --locked --bin mocktap

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=builder /src/target/release/mocktap /usr/local/bin/mocktap

EXPOSE 4010 3000 9090
USER nonroot:nonroot

ENTRYPOINT ["/usr/local/bin/mocktap"]
CMD ["--help"]
