# Changelog

All notable changes to `slovobot-pro` are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Multi-workflow GitHub security CI (`ci.yml`, `security.yml`, `deploy.yml`, `dependabot.yml`): 40-char SHA-pinned Actions, digest-pinned Docker base images, `actionlint`, `shellcheck`, `hadolint`, `trivy config` + `trivy image` gate and daily rescan, digest-pinned `BetterLeaks`, `cargo-audit`, `cargo-deny`, digest-pinned `OSV-Scanner`, `CodeQL` (`rust` + `actions`), `Semgrep OSS`, CycloneDX SBOM, and protected manual release-gated CD (`compose.prod.yml`).
- Public-repository governance files (`LICENSE`, `SECURITY.md`, `CHANGELOG.md`).
- Per-chat media pool isolation (`MEDIA_POOL_SCOPE=chat` default).

### Security
- Enforced fail-closed admin authorization across all group admin commands (`/rating_switch`, `/rating_commands`, `/gif_off`, `/qd`, `/qsettings`) and prevented forwarded-keyboard cross-chat/DM tampering in `/qsettings` callbacks.
- Restricted `/qs` `BOT_OWNER_USER_ID` fallback to chat administrators and bot owner, restricted `/qs` to group chats, and removed raw upstream error text from public chat replies.
- Added bounded streaming HTTP/Telegram downloads, bounded blocking-pool image decoding (decompression bomb defense), canvas pixel/height caps, and local-sized avatar/media clipping masks.
- Redacted secrets in custom `Debug` implementations (`TelegramConfig`, `DatabaseConfig`, `LlmConfig`), disabled redirects on LLM HTTP client, enforced `url::Url` loopback validation, and hardened `/healthz`/`/metrics` server, `/rule` symlink checks, `nofuck` SQL `LIMIT`, and `deploy/backup-postgres.sh`.

## [0.1.0] - 2026-12-06

### Added
- Initial Rust implementation combining Slovobot analytics, reputation, hidden toxic mechanics, anti-profanity challenge, jokes, media pools, and native QuotLy quote rendering on PostgreSQL 17.
