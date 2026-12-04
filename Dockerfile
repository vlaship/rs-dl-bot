# Multi-arch (linux/amd64, linux/arm64) image for Oracle Cloud Ampere/x86.
FROM rust:1-bookworm AS builder
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
RUN mkdir src \
    && echo "pub fn _dummy() {}" > src/lib.rs \
    && echo "fn main() {}" > src/main.rs \
    && cargo build --release \
    && rm -rf src
COPY src ./src
RUN touch src/lib.rs src/main.rs \
    && cargo build --release

FROM debian:bookworm-slim
COPY --from=denoland/deno:bin /deno /usr/local/bin/deno
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates \
        curl \
        ffmpeg \
        python3 \
        python3-pip \
    && pip3 install --break-system-packages --no-cache-dir \
        "yt-dlp[default]" \
        gallery-dl \
        bgutil-ytdlp-pot-provider \
        curl_cffi \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /app/target/release/rs-dl-bot /usr/local/bin/rs-dl-bot

RUN mkdir -p /data /cookies
VOLUME ["/data", "/cookies"]
WORKDIR /data

ENV DB_PATH=/data/bot.db \
    COOKIES_DIR=/cookies

ENTRYPOINT ["rs-dl-bot"]
