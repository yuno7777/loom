# syntax=docker/dockerfile:1.7
FROM lukemathwalker/cargo-chef:latest-rust-1.85-slim-bookworm AS chef
WORKDIR /app

FROM chef AS planner
COPY Cargo.toml Cargo.lock ./
COPY rust ./rust
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config libssl-dev \
    && rm -rf /var/lib/apt/lists/*
COPY --from=planner /app/recipe.json recipe.json
RUN cargo chef cook --release --recipe-path recipe.json
COPY Cargo.toml Cargo.lock ./
COPY rust ./rust
RUN cargo build --release --bin mock-upstream

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 loom \
    && useradd --system --uid 10001 --gid loom --home-dir /app --shell /usr/sbin/nologin loom
WORKDIR /app
COPY --from=builder /app/target/release/mock-upstream /usr/local/bin/mock-upstream
COPY --chown=loom:loom configs ./configs
USER loom:loom
EXPOSE 8081
ENTRYPOINT ["mock-upstream"]
