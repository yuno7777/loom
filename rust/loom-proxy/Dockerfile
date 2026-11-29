FROM rust:slim AS builder
WORKDIR /app
RUN apt-get update && apt-get install -y pkg-config libssl-dev && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
COPY rust ./rust
RUN cargo build --release --bin loom-proxy

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y ca-certificates curl && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=builder /app/target/release/loom-proxy /usr/local/bin/loom-proxy
COPY configs ./configs
EXPOSE 8080
ENTRYPOINT ["loom-proxy"]
