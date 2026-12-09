# syntax=docker/dockerfile:1
FROM rust:1.100-bookworm AS builder

WORKDIR /app

# Install pinned topcoat-cli for asset + Tailwind bundling
RUN cargo install topcoat-cli --version 0.12.1 --locked

COPY Cargo.toml Cargo.lock build.rs rustfmt.toml styles.css ./
COPY workflows ./workflows
COPY src ./src

# Compile release binary and generate matched content-hashed `target/release/assets/` bundle
RUN topcoat asset bundle --release --bin frank-media-generation

FROM debian:bookworm-slim

RUN apt-get update && apt-get install --no-install-recommends -y \
    ca-certificates \
    curl \
    ffmpeg \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /opt/frank-media

COPY --from=builder /app/target/release/frank-media-generation /opt/frank-media/frank-media-generation
COPY --from=builder /app/target/release/assets /opt/frank-media/assets

ENV HOST=0.0.0.0 \
    PORT=3110 \
    DB_PATH=/data/db/frank-media.sqlite3 \
    MEDIA_DIR=/data/media \
    BACKEND_MODE=comfyui

EXPOSE 3110

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -fsS http://127.0.0.1:3110/api/health >/dev/null || exit 1

CMD ["/opt/frank-media/frank-media-generation"]
