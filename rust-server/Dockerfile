# Stage 1: Build optimized Rust binary
FROM rust:1-bookworm AS builder
WORKDIR /app
COPY rust-server/Cargo.toml ./Cargo.toml
COPY rust-server/src ./src
RUN cargo build --release

# Stage 2: Minimal runtime image with FFmpeg
FROM debian:bookworm-slim
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends \
    ffmpeg ca-certificates && \
    rm -rf /var/lib/apt/lists/*

WORKDIR /srv/xdown
COPY --from=builder /app/target/release/xdown-server /usr/local/bin/xdown-server
COPY index.html app.js style.css download.svg manifest.json ./
COPY js ./js

ENV HOST=0.0.0.0
ENV PORT=3000
ENV STATIC_DIR=/srv/xdown
ENV DOWNLOADS_DIR=/data/downloads
ENV MAX_CONCURRENT_TASKS=4
ENV MAX_GLOBAL_CONNECTIONS=32

VOLUME ["/data/downloads"]
EXPOSE 3000
CMD ["xdown-server"]
