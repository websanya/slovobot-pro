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

Релиз v1.17.1 выпущен 2027-01-01 (PR #90, закрывает задачу #61). Новых миграций нет, откат бинарного образа к v1.17.0 безопасен. Пустой inline-запрос и `anek` без темы берут случайный seed и листают `anek_cache` через `read_inline_aneks_seeded` с курсором `(sort_hash, seed, last_id)` в двух полях `encode_inline_offset`, ответ уходит с `cache_time: 0` и `is_personal: true`. Запас `fresh` пополняет `warm_fresh_anek_cache_if_stale` при запуске и раз в 30 минут, если `fresh_unserved` равен нулю. Не добавляй внешние HTTP-запросы в `handle_inline_query`. Владелец бота публикует и отзывает медиа в личке ответом `/gif pub|unpub` и `/sticker pub|unpub`, новые записи получают `source_chat_id = 0`, существующие сохраняют исходный чат. При публикации проверка авторства бота учитывает `from`, `via_bot` и `forward_origin()`, рендеры `/q` с указанным автором ботом без записи об отправке не публикуются, а отзыв ответом на `via_bot` и пересылку идет по `file_unique_id`. Настройки `@BotFather` бот при запуске не меняет.

Релиз v1.17.0 выпущен 2026-12-31 (PR #89). Миграция `0040_telemetry_notices_and_remarks.sql` аддитивна, откат бинарного образа к v1.16.0 безопасен. Ремарки Словобота переписаны в спокойном инженерном тоне без роли кошки и эмодзи лапки, не возвращай их в промпт и подпись. В вечерних сводках `SummaryBatchBreaker` после двух сбоев Stage 1 подряд переводит остаток пачки на Stage 2, параллельность равна 2, а `busy_model` включается при `SUMMARY_BUSY_MIN_MESSAGES=200` и транскрипте от 18 000 символов (незаданный `SUMMARY_BUSY_EFFORT` равен `medium`). Очистка уведомлений снимает постоянные ошибки Telegram сразу и ограничивает повторы (максимум 6 попыток). Добавлены опциональные отчеты в GlitchTip или Sentry без персональных данных (`src/observability/glitchtip.rs`, `SENTRY_DSN`, `GLITCHTIP_DSN`, `SENTRY_ENVIRONMENT`), HSTS для HTTPS-запросов Mini App, отступ под время Telegram в `WebpSticker` и новые метрики. Деплой один раз пересоздает контейнер `postgres` ради `pg_stat_statements` (`deploy.yml` ждет готовности 60 с, `backup-postgres.sh` ждет `pg_isready` 30 с).

Релиз v1.16.0 выпущен 2026-12-30. PR #87 закрыл задачу #86. В релиз также вошли Dependabot-обновления #77 (базовый Rust-образ `df62ac7` -> `d8efef4`), #78 (`tokio` `1.54.2` -> `1.55.0`) и #79 (5 GitHub Actions), а в `release.yml` закреплен набор из 11 шрифтов из `Dockerfile` через `FONT_DIR`.

Задача #86 (этапы 1 и 2) обновила рендер цитат. Этап 1: двухфазный макет Compact/Wide/Baseline, мини-чип бейдж роли, двухстрочный author-заголовок с flex-wrap и стеклянной волосяной линией-разделителем, флаг `/q na` для отключения аватара, приоритет lossless VP8L и строгий лимит WebP 512 КиБ, фиксированный набор из 11 шрифтов из `Dockerfile` в CI (`FONT_DIR`), разбиение чанков по UTF-16. Этап 2: интерактивные панели подтверждения переполнения для `/q` и `/qs`, общее голосование за серию в пак с атомарной проверкой «120 - count >= N» под `pack_locks`, обратная совместимость `layout_v2=false` для пред-релизных контекстов, атрибуты OTel `quote.render` (`quotly.preset`, `show_avatar`, `fits_budget`).

После v1.14.1 в личное меню и под карточку статистики Mini App добавлена добровольная поддержка через Stars. Прием выключен по умолчанию. Настройки и возвраты описаны в README. Миграция 0037 ведет чеки отдельно от архива. При отключении новых счетов сохраняйте доступ к `/paysupport` и `/refund`.

Релиз v1.14.1 выпущен 2026-12-27 поверх v1.14.0 (выпущен 2026-12-27). В v1.14.1 вошли:

- PR #75 (закрывает задачу #62) починил `/tag` и `/untag` на ответах к корневым сообщениям не-форумных супергрупп (`src/bot/tag_votes.rs`, `src/bot/telegram/rich.rs`), поднял `Tag` и `Untag` выше `Taboo` в `GROUP_COMMANDS` (`src/bot/modules.rs`), добавил рендер группового `/q <текст>` без реплая с кнопкой удаления и без кнопок Золотого фонда (`is_pure_quote_flags` в `src/bot/commands.rs`, `src/bot/quote_handler/render.rs`, `src/bot/handlers/commands/mod.rs`), сменил подпись ремарок на `<i>🐾 Словобот. ...</i>`, уточнил промпт ремарок и поднял дефолт `SUMMARY_TIMEOUT_SECS` до `180` секунд.

В v1.14.0 вошли:

- PR #69 (часть задачи #62) добавил ремарки Словобота к историям вечерней сводки и полный учет токенов и стоимости (`migrations/0035_summary_remarks_and_tokens.sql`, `src/features/ai_summary.rs`, `src/bot/schedulers.rs`).
- PR #70 (часть задачи #61, этап 1) расширил межчатовый inline-режим (`migrations/0036_inline_public_media.sql`, `src/bot/inline.rs`, `src/db/media_pool.rs`): явная публикация и отзыв `/gif pub|unpub` и `/sticker pub|unpub`, выбор `CachedGif`, `CachedMpeg4Gif` или `CachedSticker`, HMAC-пагинация `next_offset`, лимитер на пользователя, личные QuotLy-стикеры в личке (`/q <текст>`, `/start qinline_<token>`), маршрут callback по `inline_message_id`, доставка `guest_message` и opt-in `chosen_inline_result` через webhook.
- PR #71 закрыл задачу #68 и сделал фоновый бэкфилл достижений возобновляемым (`v1.14.0-mvp20-resumable`, фенсинг прогресса в `pg_locks`, догон по `chat_migrations`, отсутствие ретро-уведомлений).
- PR #72 (часть задачи #61) добавил fail-closed список доверенных чатов `inline_publish_chat_ids` (пустой список оставляет доступ владельцу бота, `none` в переменной окружения сбрасывает список из TOML, наследование по `chat_migrations`, отзыв владельцем из лички по `file_unique_id`) и настраиваемый диалог отправки карточки `/me` и достижений в Mini App (`<dialog>`, LRU-кеш JPEG на 64 МиБ в `axum::body::Bytes`, откат в `article`, приватность по умолчанию, гейт версии `8.0+`, логи `warn!` на ошибках БД и рендера).
- PR #73 обновил продуктовый дашборд Grafana (колонки `analytics.ai_summary_runs_v`, панель Zabbix по inline и гостям, гистограмма токенов вечернего саммари по дням, `DS_ZABBIX`), `deploy/monitoring/README.md`, `docs/USER_GUIDE.md`, `docs/ADMIN_GUIDE.md`, `README.md`, `scripts/build-site.py` и `site/`.

## Планы

- Новые игровые режимы Mini App.
- Короткие интерактивные демо на лендинге.
- Докатка рендера цитат #86 в реальных группах. Нужно проверить макеты Compact, Wide и Baseline на разных экранах, замерить время рендера с закрепленными шрифтами и проверить переполнение в группах с активными паками.
