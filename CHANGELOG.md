# Changelog

All notable changes to `slovobot-pro` are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Multi-workflow GitHub security CI (`ci.yml`, `security.yml`, `deploy.yml`, `dependabot.yml`): 40-char SHA-pinned Actions, digest-pinned Docker base images, native `linux/amd64` + `linux/arm64` zero-QEMU multi-arch OCI builds (`ubuntu-24.04` + `ubuntu-24.04-arm`), `actionlint`, `shellcheck`, `hadolint`, `trivy config` + `trivy image` gate and daily rescan, digest-pinned `BetterLeaks`, `cargo-audit`, `cargo-deny`, digest-pinned `OSV-Scanner`, `CodeQL` (`rust` + `actions`), `Semgrep OSS`, per-arch CycloneDX SBOMs, and protected manual release-gated CD (`compose.prod.yml`).
- Public-repository governance files (`LICENSE`, `SECURITY.md`, `CHANGELOG.md`).
- Per-chat media pool isolation (`MEDIA_POOL_SCOPE=chat` default).
- Graceful `SIGTERM`/`SIGINT` shutdown draining Telegram long-polling updates, `/healthz`/`/metrics` HTTP server, and PostgreSQL pool cleanly (`stop_grace_period: 15s`).

### Changed
- Upgraded container base images to Debian 13 Trixie (`rust:1-trixie` + `debian:trixie-slim`) with BuildKit Cargo cache mounts and PostgreSQL 19 (`postgres:19-alpine`, `/var/lib/postgresql` volume layout).
- Switched TLS cryptography provider from `ring` to `aws-lc-rs` (with post-quantum `X25519MLKEM768` support) and upgraded `toml` to `1.2` and `sha2` to `0.11`.
- Replaced per-render `FontSystem::new()` with a shared `OnceLock<Mutex<FontSystem>>` singleton, switched cached quote images to zero-copy `Arc<RgbaImage>`, deduplicated/cached resized inline emoji pixmaps, migrated LLM cooldowns to bounded `moka::sync::Cache`, added 24h avatar refresh TTL, and added startup stale disk cache pruning.

### Security
- Enforced fail-closed admin authorization across all group admin commands (`/rating_switch`, `/rating_commands`, `/gif_off`, `/qd`, `/qsettings`) and prevented forwarded-keyboard cross-chat/DM tampering in `/qsettings` callbacks.
- Restricted `/qs` `BOT_OWNER_USER_ID` fallback to chat administrators and bot owner, restricted `/qs` to group chats, and removed raw upstream error text from public chat replies.
- Added bounded streaming HTTP/Telegram downloads, bounded blocking-pool image decoding (decompression bomb defense), canvas pixel/height caps, and local-sized avatar/media clipping masks.
- Redacted secrets in custom `Debug` implementations (`TelegramConfig`, `DatabaseConfig`, `LlmConfig`), disabled redirects on LLM HTTP client, enforced `url::Url` loopback validation, and hardened `/healthz`/`/metrics` server, `/rule` symlink checks, `nofuck` SQL `LIMIT`, and `deploy/backup-postgres.sh`.

## [0.1.0] - 2026-12-06

### Added
- Initial Rust implementation combining Slovobot analytics, reputation, hidden toxic mechanics, anti-profanity challenge, jokes, media pools, and native QuotLy quote rendering on PostgreSQL 17.
