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

Актуальный релиз v1.17.4 (2027-01-02, PR #93, миграция `0042_remarks_always_enabled.sql`). Подробная хроника релизов v1.14.0–v1.17.4, миграций 0035–0042 и деталей поведения вынесена в [STATE.md](STATE.md).

## Планы

- Новые игровые режимы Mini App.
- Короткие интерактивные демо на лендинге.
- Докатка рендера цитат #86 в реальных группах. Нужно проверить макеты Compact, Wide и Baseline на разных экранах, замерить время рендера с закрепленными шрифтами и проверить переполнение в группах с активными паками.
