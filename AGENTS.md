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

Релиз v1.13.0 выпущен 2026-12-26 поверх v1.12.2 (выпущен 2026-12-25).

В него вошла система чатовых достижений из PR #66 (`migrations/0034_chat_achievements.sql`, `src/features/achievements.rs`, `src/db/achievements.rs`) с каталогом из 20 достижений, фоновым бэкфиллом, сводкой в `/me`, витриной в Mini App и режимами доставки `summary`, `rare` и `off`.

Также вошли обе волны правок UX-аудита (PR #64 и #67). Это админ-раздел настроек в Mini App со свежей проверкой прав без кэша (включая редактор словарей категорий), управление цитатами и играми дня в ЛС и группах, атомарный `quotes::patch_settings`, создание стикерпаков в один клик с автосохранением цитаты и переименованием через `ForceReply`, привязка раундов «Табу» к топикам форума, пакетный `/words_dict` и подтверждение возврата после `/unreg`. В футере лендингов добавлена атрибуция идеи (PR #65).

В `main` после `v1.13.0` вошли правки к `v1.14.0`. Это ремарки Словобота к историям вечерней сводки и полный учет токенов из PR #69 по задаче #62 (`migrations/0035_summary_remarks_and_tokens.sql`, `src/features/ai_summary.rs`, `src/bot/schedulers.rs`). Также расширен межчатовый inline-режим по задаче #61 (`migrations/0036_inline_public_media.sql`, `src/bot/inline.rs`, `src/db/media_pool.rs`). В него вошли явная публикация и отзыв медиа через `/gif pub|unpub` и `/sticker pub|unpub` с изоляцией от приватных архивов и Золотого фонда, выбор `CachedGif`, `CachedMpeg4Gif` или `CachedSticker` по метаданным, HMAC-подписанная пагинация `next_offset`, лимитер на пользователя, личные QuotLy-стикеры в ЛС (`qst`, `/start qinline_<token>`, `/q <текст>` в личке), безопасный маршрут callback по `inline_message_id` и доставка `guest_message` вместе с opt-in `chosen_inline_result` через webhook.

## Планы на v1.14+

Второй этап задачи #61 с шарингом личной карточки `/me` через `savePreparedInlineMessage` и проверка живых настроек `@BotFather` на тестовом боте, прогон промптов и таймаутов вечерней сводки из задачи #62, новые игровые режимы Mini App, короткие интерактивные демо на лендинге и дальнейшая полировка сценариев.
