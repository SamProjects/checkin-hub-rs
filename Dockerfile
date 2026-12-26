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
COPY Cargo.toml LICENSE ./
COPY src ./src
COPY config.example.toml ./
COPY --from=web-builder /app/web/dist ./web/dist
RUN cargo build --release

# Stage 3: Minimal runtime image
FROM debian:bookworm-slim
RUN apt-get update -qq && apt-get install -y -qq ca-certificates tzdata && rm -rf /var/lib/apt/lists/*
WORKDIR /app

COPY --chmod=0755 --from=rust-builder /app/target/release/checkin-hub-rs /usr/local/bin/checkin-hub-rs
COPY --chmod=0644 LICENSE /app/LICENSE
COPY --chmod=0644 config.example.toml /app/config.example.toml
COPY --chown=10001:10001 plugins /app/plugins
RUN mkdir -p /app/data /app/plugins && chown 10001:10001 /app/data /app/plugins && \
    cp /app/config.example.toml /app/config.toml

ENV TZ=Asia/Shanghai
EXPOSE 5700
VOLUME ["/app/data", "/app/plugins"]
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/checkin-hub-rs", "-c", "/app/config.toml", "daemon", "--host", "0.0.0.0", "--port", "5700"]
