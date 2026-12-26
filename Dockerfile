# Multi-stage build for quicshare-server (Debian slim runtime, non-root user)
FROM rust:1-bookworm AS builder

RUN apt-get update && \
    apt-get install -y --no-install-recommends cmake && \
    rm -rf /var/lib/apt/lists/*

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates/quicshare-core ./crates/quicshare-core
COPY crates/quicshare-cli ./crates/quicshare-cli
COPY crates/quicshare-server ./crates/quicshare-server
COPY crates/quicshare-ffi ./crates/quicshare-ffi
COPY apps/desktop/src-tauri/Cargo.toml ./apps/desktop/src-tauri/Cargo.toml
COPY apps/desktop/src-tauri/build.rs ./apps/desktop/src-tauri/build.rs

# Minimal stub so workspace manifest parsing succeeds without desktop system libs.
RUN mkdir -p apps/desktop/src-tauri/src && \
    printf "pub fn run() {}\n" > apps/desktop/src-tauri/src/lib.rs && \
    printf "fn main() {}\n" > apps/desktop/src-tauri/src/main.rs

RUN cargo build --release --locked -p quicshare-server

FROM debian:bookworm-slim AS runtime

RUN apt-get update && \
    apt-get install -y --no-install-recommends ca-certificates curl && \
    rm -rf /var/lib/apt/lists/* && \
    useradd --system --create-home --home-dir /data --shell /usr/sbin/nologin quicshare

COPY --from=builder /src/target/release/quicshare-server /usr/local/bin/quicshare-server

USER quicshare
WORKDIR /data
VOLUME ["/data"]

ENV QUICSHARE_SERVER_BIND=0.0.0.0:8080
ENV QUICSHARE_SERVER_DATA_DIR=/data

EXPOSE 8080

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -fsS http://127.0.0.1:8080/healthz || exit 1

ENTRYPOINT ["/usr/local/bin/quicshare-server"]
