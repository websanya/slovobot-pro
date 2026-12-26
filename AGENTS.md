# slovobot-pro

Telegram-бот для групповых чатов. Хранит статистику, делает цитаты и вечерние сводки, ведет игры дня и открывает Mini App.

Стек проекта включает Rust edition 2024, PostgreSQL 19, `teloxide` 0.17, `tg-raw` v0.4.0 и Axum 0.8 для Mini App. Аллокатор `mimalloc`, образ рантайма `Distroless static-debian13`.

## Карта проекта

- `src/bot/telegram/` содержит обвязку Telegram API.
- `src/bot/handlers/commands/` содержит обработчики команд.
- `src/bot/quote_handler/` отвечает за обработку запросов на цитаты.
- `src/db/` содержит запросы и слой хранения PostgreSQL, `migrations/` содержит миграции.
- `src/features/` содержит логику функций бота, `src/render/` отвечает за рендер.
- `src/webapp/` содержит Mini App, `src/observability/` отвечает за метрики и трассировку.
- `tests/telegram_e2e/` содержит сквозные проверки Telegram-сценариев.
- `deploy/monitoring/` содержит конфигурацию мониторинга, `site/` содержит лендинг.

## Локальные проверки

- Форматирование `cargo fmt --all -- --check`
- Clippy со всеми фичами `cargo clippy --all-targets --all-features -- -D warnings`
- Матрица feature-флагов (`--no-default-features` и отдельные наборы `stats,reputation`, `daily`, `quotes`, `fun`, `challenges`, `miniapp`)
- Библиотечные тесты без сетевой загрузки Twemoji `TWEMOJI_OFFLINE=1 cargo test --lib`
- Проверка лендинга `python3 scripts/build-site.py --check`
- Поиск потенциальных секретов в репозитории `make secrets`

## Инварианты

- Секреты не попадают в Git и логи.
- Проверки прав работают по принципу fail-closed. Ошибка `getChatMember` не дает доступ и не кэшируется.
- В `src/` не используется `std::env::temp_dir()`.
- Деплой только через `deploy.yml` с обязательным гейтом окружения `production`.
- В текстах используй «е» и «Е» без точек и кавычки «». Не ставь длинное тире, двойной дефис в прозе и `U+202F`.

## Текущее состояние

Релиз v1.13.0 выпущен 2026-12-26 поверх v1.12.2 (выпущен 2026-12-25). В `main` после `v1.13.0` вошли изменения к `v1.14.0`:

- PR #69 по задаче #62 добавил ремарки Словобота к историям вечерней сводки и полный учет токенов и стоимости (`migrations/0035_summary_remarks_and_tokens.sql`, `src/features/ai_summary.rs`, `src/bot/schedulers.rs`).
- PR #70 по задаче #61 (этап 1) расширил межчатовый inline-режим (`migrations/0036_inline_public_media.sql`, `src/bot/inline.rs`, `src/db/media_pool.rs`): явная публикация и отзыв `/gif pub|unpub` и `/sticker pub|unpub`, выбор `CachedGif`, `CachedMpeg4Gif` или `CachedSticker`, HMAC-пагинация `next_offset`, лимитер на пользователя, личные QuotLy-стикеры в личке (`/q <текст>`, `/start qinline_<token>`), маршрут callback по `inline_message_id`, доставка `guest_message` и opt-in `chosen_inline_result` через webhook.
- PR #71 закрыл задачу #68 и сделал фоновый бэкфилл достижений возобновляемым (`v1.14.0-mvp20-resumable`, фенсинг прогресса в `pg_locks`, догон по `chat_migrations`, отсутствие ретро-уведомлений).
- PR #72 (часть задачи #61) добавил fail-closed список доверенных чатов `inline_publish_chat_ids` (пустой список оставляет доступ владельцу бота, `none` в переменной окружения сбрасывает список из TOML, наследование по `chat_migrations`, отзыв владельцем из лички по `file_unique_id`) и настраиваемый диалог отправки карточки `/me` и достижений в Mini App (`<dialog>`, LRU-кеш JPEG на 64 МиБ в `axum::body::Bytes`, откат в `article`, приватность по умолчанию, гейт версии `8.0+`, логи `warn!` на ошибках БД и рендера).
- PR #73 обновляет продуктовый дашборд Grafana (колонки `analytics.ai_summary_runs_v`, панель Zabbix по inline и гостям, график токенов вечернего саммари по дням), `deploy/monitoring/README.md`, `docs/USER_GUIDE.md`, `docs/ADMIN_GUIDE.md`, `README.md`, `scripts/build-site.py` и `site/` (версия остается `1.13.0` до релизного тега).

## Планы на v1.14+

Релизный тег `v1.14.0` (повышение версии в `Cargo.toml`, `CHANGELOG.md`, `scripts/build-site.py` и синхронизация OSS-экосистемы), ручная проверка inline-режима и настроек `@BotFather` на отдельном тестовом боте на iOS и Desktop (остаток задачи #61), сравнение промптов, замеры задержек и проверка таймаута 180 секунд на тестовом чате (#62), новые игровые режимы Mini App и короткие интерактивные демо на лендинге.
