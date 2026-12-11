# Changelog

All notable changes to `slovobot-pro` are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [1.0.3] - 2026-12-11

### Added

- `/changelog` shows the two most recent releases and links to the full changelog.
- Group admins can opt in to release posts. The bot announces new versions when it starts after a deployment.
- `/service` lists release commands and settings separately from everyday commands.
- Quotes can display document thumbnails, JPEG, PNG, and WebP files, and audio cover art.

### Changed

- Chat notices for reputation, toxic crown changes, media votes, and profanity challenges replace the previous notice of the same kind in that topic.
- Message bubbles in a quote share the width of the widest bubble.
- Passive toxic crown rolls occur only after a successful reputation decrease. Manual nominations remain available.

### Fixed

- Configured emoji now count as reputation votes when added as Telegram reactions.
- Replies like `3/10` and `-3/10` change reputation by three points. Multi-point votes cost the giver the same number of points in either direction and use a proportional cooldown.
- Quote rendering bounds file downloads, image decoding, retained previews, and concurrent jobs. Files without a supported preview use metadata cards.

## [1.0.2] - 2026-12-10

### Changed

- Reworded Russian replies and help for commands, reputation, quotes, sticker packs, and media pools.
- When AI jokes are unavailable, the bot points readers to `/anek`. Temporary provider errors use plain language.
- Formatted counts, durations, and toxic crown probabilities for Russian readers.

## [1.0.1] - 2026-12-10

### Fixed

- A reputation trigger configured for both signs now chooses `+1` or `-1` with equal probability.

## [1.0.0] - 2026-12-10

### Added

- `/anek` and `/анек` accept daily, weekly, archive, month, year, and topic requests. Migration `0007` keeps existing jokes in the random pool and lets each category rotate independently. Topic search filters out stories and other content types.
- «Без мата» detects disguised Russian profanity with Unicode lookalikes, transliteration, masks, and words split across tokens. Skipped Telegram entities break fragment matching.
- `/livez` reports process liveness. `/readyz` checks bot readiness and PostgreSQL and returns 503 during shutdown.
- Prometheus reports command, ingest, and quote render latency, Telegram API failures and 429s, runtime and cache sizes, and dependency outcomes. The `anek_searches` cache gauge exposes the number of cached result sets.
- Optional OTLP/HTTP JSON export sends traces to Alloy for Tempo. JSON log entries carry trace identifiers for correlation with Loki.

### Changed

- Removed `/hot` and `/rule`. Reputation defaults to `+` and `-`. Group admins can add triggers with `/rating_commands`.
- Simplified QuotLy settings and sticker pack controls. DM forwards form a single quote batch over at most six seconds.
- Split update handling, quote commands, and image painting into focused modules. The crate forbids unsafe code.

### Fixed

- Corrected Russian gender and plurals in GIF and sticker rating replies, `/me`, and `/qpack link`.
- Read Linux auxiliary vector entries in fixed-size chunks when looking up the page size for the resident memory metric.

## [0.3.0] - 2026-12-10

### Added

- Track bot membership and admin status through `my_chat_member`. Evict chat caches on removal and reload active profanity challenges on rejoin.
- Add `migrations/0005_chat_lifecycle_and_edits.sql` for message edit timestamps and bot membership.

### Fixed

- Handle `edited_message` so `/q` uses updated text and formatting, and `/nofuck_challenge` checks edits without counting them again in analytics.
- Leave transient Twemoji download failures uncached in `src/render/assets.rs` so the next request can retry.
- Isolate SSH deploy input in `deploy.yml` and `deploy/backup-postgres.sh` so the backup cannot consume the rest of the deploy script.

### Documentation

- Record the v1.0 compatibility contract, add a PostgreSQL restore check, and update the guides and roadmap.

## [0.2.1] - 2026-12-09

### Security
- Switched production container runtime from `gcr.io/distroless/cc-debian13:nonroot` to `gcr.io/distroless/static-debian13:nonroot` with fully static musl + `mimalloc` builds (`amd64` + `arm64`), eliminating `libc6` (`CVE-2026-136270`) and reducing runtime image size from 87.5 MB to ~40 MB.

### Fixed
- Scoped `TELEGRAM_PROXY` strictly to the Telegram Bot API client so Twemoji CDN, `anekdot.ru`, and LLM requests continue directly (or via standard `HTTPS_PROXY`/`NO_PROXY`) when using an allowlisted Telegram-only proxy.

## [0.2.0] - 2026-12-09

### Added
- Rich QuotLy rendering and group sticker utilities (`migrations/0004_quotly_rich_features.sql`): frosted `glass` bubble chrome (with `classic` option) and decorative `aurora`/`mesh`/`doodle` backdrops, framed partial quoting (`Message.quote` / `TextQuote` with `framed`/`plain`/`off` setting and full UTF-16 entity/custom-emoji preservation), rich special-type cards (`Poll`, `Voice`, `Audio`, `VideoNote`, `Contact`, `Location`/`Venue` vector map, `Document`, `Giveaway`, `Story`, centered `Service` pills), `media_group_id` album collage grids (2..10 items with `+N` overflow badge), Forum topic pills (`forum_topics` table), `/q t` (text-only) and `/q s` (`1080x1920` 9:16 Telegram Stories) flags, usage-based group sticker top (`/qtop [7d|30d|pack|packs]`, zero ratings/voting), and `/qpack link` / `/qpack import` (direct re-linking for bot-owned sets with self-healing owner fallback + 1-click clone import up to 120 static stickers for external packs).
- Multi-workflow GitHub security CI (`ci.yml`, `security.yml`, `deploy.yml`, `dependabot.yml`): 40-char SHA-pinned Actions, digest-pinned Docker base images, native `linux/amd64` + `linux/arm64` zero-QEMU multi-arch OCI builds (`ubuntu-24.04` + `ubuntu-24.04-arm`), `actionlint`, `shellcheck`, `hadolint`, `trivy config` + `trivy image` gate and daily rescan, digest-pinned `BetterLeaks`, `cargo-audit`, `cargo-deny`, digest-pinned `OSV-Scanner`, `CodeQL` (`rust` + `actions`), `Semgrep OSS`, per-arch CycloneDX SBOMs, and protected manual release-gated CD (`compose.prod.yml`).
- QuotLy 1:1 group stickerpack management (`migrations/0003_stickerpack_redesign.sql`): admin-only `/qs` (static stickers, photos, JPEG/PNG documents, and auto-rendered quotes with up to 20 emojis), explicit confirmation workflow at the 120-sticker Telegram limit (no silent auto-rotation; warns and offers `/qd` cleanup or explicit pack `#2`/`#3` creation), `/qpack` (`list`, `rename [#N] <title>` via `setStickerSetTitle`, `use <N>`, `new [title]`), `/qpos <N>` (`setStickerPositionInSet`), live `getStickerSet` count reconciliation, anonymous-admin (`1087968824`) and unreachable-owner handling, `AllChatAdministrators` command scoping, and atomic idempotent `group -> supergroup` (`migrate_to_chat_id` / `migrate_from_chat_id`) chat migration preserving stickerpacks and all chat history/state.
- Public-repository governance files (`LICENSE`, `SECURITY.md`, `CHANGELOG.md`) and full user/admin/roadmap documentation with editable `draw.io` architecture diagrams.
- Per-chat media pool isolation (`MEDIA_POOL_SCOPE=chat` default) backed by composite `UNIQUE (source_chat_id, file_unique_id)` (`migrations/0002_perf_and_isolation.sql`).
- Global Telegram outbound rate-limiting (`teloxide` `Throttle<Bot>`), UTF-16-safe 4096-char HTML message splitting, `ChatAction` feedback, and `TaskTracker` heavy-command offloading with graceful `SIGTERM`/`SIGINT` draining (`stop_grace_period: 30s`) including DM forward batch flushing and periodic 24h GC (`bot_sent_media` + disk cache).

### Changed
- Migrated production runtime container from `debian:trixie-slim` to `gcr.io/distroless/cc-debian13:nonroot` with `cargo-auditable` ELF dependency embedding, BuildKit `/build/target` cache mounts, and 10 curated static TTF fonts (`FONT_DIR=/usr/share/fonts/slovobot`, 4.1 MB).
- Hardened and tuned `postgres:19-alpine` (`read_only: true`, `tmpfs` on `/tmp` and `/var/run/postgresql`, `io_method=worker`, `wal_compression=zstd`, 512m cgroup memory tuning) and migrated message ingestion to a single-RTT idempotent multi-CTE transaction with `SET LOCAL synchronous_commit = off`, HOT `fillfactor` tuning, `WITH RECURSIVE` `/hot` thread resolution, `O(1)` `anek` LRU + `UNNEST`, and indexed `rand_key` media selection.
- Upgraded runtime allocator to `mimalloc`, enabled `reqwest` HTTP/2 multiplexing and TCP/pool tuning, added bounded `moka`/`DashSet` caches (dirty-checked chat/user upserts, `active_nofuck`, triggers, toxic holders, chat ranks), and optimized `profanity.rs`/`text.rs`/`jokes.rs` allocations.
- Upgraded quote rendering pipeline with a lock-free `(FontSystem, SwashCache)` worker pool, `fast_image_resize` SIMD zero-copy cropping and resizing, fixed-point alpha LUTs, smart photo/text WebP encoding, byte-weighted 24 MiB RAM asset cache with pre-downscaled avatars/custom emojis, and batched concurrent bubble hydration.
- Fixed `/q r` single-message reply lookup, Forum General-topic `/q N` isolation, DM forward batching debounce race, `/qs` concurrent creation and broken/full pack auto-rotation, DM-only `/rule` enforcement, and scoped `TELEGRAM_PROXY` strictly to the Telegram Bot API client (allowing direct Twemoji/`anekdot.ru`/LLM requests when using an allowlisted Telegram-only proxy).
- Switched TLS cryptography provider from `ring` to `aws-lc-rs` (with post-quantum `X25519MLKEM768` support) and upgraded `toml` to `1.2` and `sha2` to `0.11`.

### Security
- Enforced fail-closed admin authorization across all group admin commands (`/rating_switch`, `/rating_commands`, `/gif_off`, `/qd`, `/qsettings`) and prevented forwarded-keyboard cross-chat/DM tampering in `/qsettings` callbacks.
- Restricted `/qs` `BOT_OWNER_USER_ID` fallback to chat administrators and bot owner, restricted `/qs` to group chats, and removed raw upstream error text from public chat replies.
- Added bounded streaming HTTP/Telegram downloads, bounded blocking-pool image decoding (decompression bomb defense), canvas pixel/height caps, and local-sized avatar/media clipping masks.
- Redacted secrets in custom `Debug` implementations (`TelegramConfig`, `DatabaseConfig`, `LlmConfig`), disabled redirects on LLM HTTP client, enforced `url::Url` loopback validation, and hardened `/healthz`/`/metrics` server, `/rule` symlink checks, `nofuck` SQL `LIMIT`, and `deploy/backup-postgres.sh`.

## [0.1.0] - 2026-12-06

### Added
- Initial Rust implementation combining Slovobot analytics, reputation, hidden toxic mechanics, anti-profanity challenge, jokes, media pools, and native QuotLy quote rendering on PostgreSQL 17.
