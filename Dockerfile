# Stage 1: Build Vite + React Web UI
FROM node:22-alpine AS web-builder
WORKDIR /app/web
COPY web/package*.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

# Stage 2: Build static Rust binary
FROM rust:alpine AS rust-builder
RUN apk add --no-cache musl-dev clang-dev
WORKDIR /app
COPY Cargo.toml ./
COPY src ./src
COPY config.example.toml ./
COPY --from=web-builder /app/web/dist ./web/dist
RUN cargo build --release

# Stage 3: Minimal runtime image
FROM alpine:3.20
RUN apk add --no-cache ca-certificates tzdata
WORKDIR /app

COPY --from=rust-builder /app/target/release/checkin-hub-rs /usr/local/bin/checkin-hub-rs
COPY config.example.toml /app/config.example.toml
COPY plugins /app/plugins

RUN printf '#!/bin/sh\nif [ ! -f /app/config.toml ]; then\n  cp /app/config.example.toml /app/config.toml\nfi\nexec checkin-hub-rs -c /app/config.toml daemon --host 0.0.0.0 --port 5700\n' > /app/entrypoint.sh && chmod +x /app/entrypoint.sh

ENV TZ=Asia/Shanghai
EXPOSE 5700
VOLUME ["/app/data", "/app/plugins"]

ENTRYPOINT ["/app/entrypoint.sh"]
