# syntax=docker/dockerfile:1.7

FROM rust:1-trixie@sha256:df62ac7989cb1de3fe91497ed50fdb5148534baafcb75bdabef0a5f7b965f7a2 AS builder

ARG TARGETARCH
WORKDIR /build

# Build tools (for static libwebp-sys, aws-lc-sys, mimalloc), cargo-auditable (embeds dependency SBOM
# into the ELF binary), and curated fonts copied selectively into the Distroless runtime image.
# hadolint ignore=DL3008
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        build-essential \
        cargo-auditable \
        clang \
        cmake \
        fonts-dejavu-core \
        fonts-noto-core \
        pkg-config \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /out/fonts /out/var/lib/slovobot/cache \
    && cp \
        /usr/share/fonts/truetype/noto/NotoSans-Regular.ttf \
        /usr/share/fonts/truetype/noto/NotoSans-Bold.ttf \
        /usr/share/fonts/truetype/noto/NotoSans-Italic.ttf \
        /usr/share/fonts/truetype/noto/NotoSans-BoldItalic.ttf \
        /usr/share/fonts/truetype/noto/NotoSansSymbols-Regular.ttf \
        /usr/share/fonts/truetype/noto/NotoSansSymbols2-Regular.ttf \
        /usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf \
        /usr/share/fonts/truetype/dejavu/DejaVuSansMono-Bold.ttf \
        /usr/share/fonts/truetype/dejavu/DejaVuSansMono-Oblique.ttf \
        /usr/share/fonts/truetype/dejavu/DejaVuSansMono-BoldOblique.ttf \
        /out/fonts/

# Cache dependency compilation separately from application source
COPY Cargo.toml Cargo.lock ./
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=slovobot-target-${TARGETARCH},target=/build/target,sharing=locked \
    mkdir -p src migrations \
    && printf 'fn main() {}\n' > src/main.rs \
    && printf '' > src/lib.rs \
    && cargo auditable build --release --locked \
    && rm -rf src

COPY migrations ./migrations
COPY src ./src

# Touch source files so cargo rebuilds the crate after dependency prebuild, then copy binary out of cache mount
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=slovobot-target-${TARGETARCH},target=/build/target,sharing=locked \
    touch src/lib.rs src/main.rs \
    && cargo auditable build --release --locked --bin slovobot-pro \
    && cp /build/target/release/slovobot-pro /out/slovobot-pro

FROM gcr.io/distroless/cc-debian13:nonroot@sha256:46bae1955087b0be4992274c775bbc94896c664fad4a45c0ab0cbbb6d4cf47ea AS runtime

LABEL org.opencontainers.image.source="https://github.com/websanya/slovobot-pro" \
      org.opencontainers.image.description="Rust Telegram bot combining Slovobot analytics, reputation, toxic mechanics, anti-profanity, jokes, media pools, and native QuotLy quote rendering" \
      org.opencontainers.image.licenses="MIT"

COPY --from=builder --chown=10001:10001 /out/var/lib/slovobot /var/lib/slovobot
COPY --from=builder /out/fonts /usr/share/fonts/slovobot
COPY --from=builder --chmod=0755 /out/slovobot-pro /usr/local/bin/slovobot-pro

ENV CACHE_DIR=/var/lib/slovobot/cache \
    FONT_DIR=/usr/share/fonts/slovobot \
    LOG_FORMAT=json \
    METRICS_BIND=127.0.0.1:9095

USER 10001:10001
WORKDIR /var/lib/slovobot

HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 \
    CMD ["/usr/local/bin/slovobot-pro", "--healthcheck"]

ENTRYPOINT ["/usr/local/bin/slovobot-pro"]
