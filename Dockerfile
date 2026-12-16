# Stage 1: Build Vite + React Web UI
FROM node:22-alpine AS web-builder
WORKDIR /app/web
COPY web/package*.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

# Stage 2: Build Rust binary
FROM rust:1-slim AS rust-builder
RUN apt-get update -qq && apt-get install -y -qq libclang-dev pkg-config && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY Cargo.toml ./
COPY src ./src
COPY config.example.toml ./
COPY --from=web-builder /app/web/dist ./web/dist
RUN cargo build --release

# Stage 3: Minimal runtime image
FROM debian:bookworm-slim
RUN apt-get update -qq && apt-get install -y -qq ca-certificates tzdata && rm -rf /var/lib/apt/lists/*
WORKDIR /app

COPY --from=rust-builder /app/target/release/checkin-hub-rs /usr/local/bin/checkin-hub-rs
COPY config.example.toml /app/config.example.toml
COPY plugins /app/plugins

RUN printf '#!/bin/sh\nif [ ! -f /app/config.toml ]; then\n  cp /app/config.example.toml /app/config.toml\nfi\nexec checkin-hub-rs -c /app/config.toml daemon --host 0.0.0.0 --port 5700\n' > /app/entrypoint.sh && chmod +x /app/entrypoint.sh

ENV TZ=Asia/Shanghai
EXPOSE 5700
VOLUME ["/app/data", "/app/plugins"]

ENTRYPOINT ["/app/entrypoint.sh"]
