# syntax=docker/dockerfile:1
FROM rust:1.99-bookworm AS builder
RUN apt-get update && apt-get install -y --no-install-recommends \
    cmake clang libclang-dev perl make pkg-config && \
    rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY warp-docker-cli ./warp-docker-cli
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && \
    rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=builder /src/target/release/opencode-ip-rotator /usr/local/bin/
ENV BIND_ADDR=0.0.0.0 \
    PORT=8000 \
    ROTATOR_BIND=0.0.0.0 \
    ROTATOR_PORT=8001 \
    METRICS_DB_PATH=/app/data/metrics.db
EXPOSE 8000 8001
VOLUME ["/app/data"]
ENTRYPOINT ["opencode-ip-rotator"]
