# syntax=docker/dockerfile:1.7

FROM rust:1-bookworm@sha256:e8e9a26557403bec5a37ba8b0c3f57ec0992f984ade7dee820071ab418a86b85 AS builder

WORKDIR /build

# Build tools required only for static compilation of libwebp-sys
# hadolint ignore=DL3008
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        build-essential \
        clang \
        pkg-config \
    && rm -rf /var/lib/apt/lists/*

# Cache dependency compilation separately from application source
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src migrations \
    && printf 'fn main() {}\n' > src/main.rs \
    && printf '' > src/lib.rs \
    && cargo build --release --locked \
    && rm -rf src

COPY migrations ./migrations
COPY src ./src

# Touch source files so cargo rebuilds the crate after dependency prebuild
RUN touch src/lib.rs src/main.rs \
    && cargo build --release --locked --bin slovobot-pro

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS runtime

LABEL org.opencontainers.image.source="https://github.com/websanya/slovobot-pro" \
      org.opencontainers.image.description="Rust Telegram bot combining Slovobot analytics, reputation, toxic mechanics, anti-profanity, jokes, media pools, and native QuotLy quote rendering" \
      org.opencontainers.image.licenses="MIT"

# Apply latest Debian security patches on top of the pinned base image so
# runtime OS libraries remain free of fixable HIGH/CRITICAL CVEs.
# hadolint ignore=DL3005,DL3008
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get upgrade -y --no-install-recommends \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        ca-certificates \
        fonts-dejavu-core \
        fonts-liberation2 \
        fonts-noto-core \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 slovobot \
    && useradd --uid 10001 --gid 10001 --home-dir /var/lib/slovobot --shell /usr/sbin/nologin slovobot \
    && mkdir -p /var/lib/slovobot/cache \
    && chown -R 10001:10001 /var/lib/slovobot

COPY --from=builder /build/target/release/slovobot-pro /usr/local/bin/slovobot-pro

ENV CACHE_DIR=/var/lib/slovobot/cache \
    LOG_FORMAT=json \
    METRICS_BIND=127.0.0.1:9095

USER 10001:10001
WORKDIR /var/lib/slovobot

HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 \
    CMD ["/usr/local/bin/slovobot-pro", "--healthcheck"]

ENTRYPOINT ["/usr/local/bin/slovobot-pro"]
