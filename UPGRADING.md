# Руководство по обновлению slovobot-pro

Здесь собраны правила безопасного обновления и заметки о несовместимых изменениях между версиями.

## Общий порядок обновления

1. Перед любым обновлением снимите логический дамп PostgreSQL (`./deploy/backup-postgres.sh`). В штатном пайплайне `deploy.yml` это делается автоматически до запуска нового контейнера.
2. Миграции БД (`migrations/0001..0038`) применяются автоматически при старте бота и идут только вперед по принципу expand/contract.
3. Откат выполняется только на уровне бинарного образа и `compose.prod.yml` с проверкой `/readyz` (для целей `>= v1.10.0`, после миграции `0029`). Вручную удалять строки из `_sqlx_migrations` не нужно (мигратор запускается с `ignore_missing = true`).

## Обновление до `v1.15.1`

Миграция `0038_star_tip_amounts.sql` расширяет допустимые суммы чаевых до 10, 25, 50, 100 и 250 Stars. Существующие чеки сохраняются. После отката на v1.15.0 новые счета на 10 и 25 Stars больше не проходят предварительную проверку, поэтому плательщику потребуется запросить счет заново.

## Обновление до `v1.14.0`

- Аддитивные expand-миграции `0035_summary_remarks_and_tokens.sql` и `0036_inline_public_media.sql` (`lock_timeout = '5s'`). Откат бинарного образа на `v1.13.0` совместим (`ignore_missing = true`, удалять строки из `_sqlx_migrations` не нужно). Поскольку в `config.toml` включен `deny_unknown_fields`, перед откатом на `v1.13.0` уберите новые ключи `inline_publish_chat_ids` и `inline_feedback_enabled` из файла (переменные окружения `v1.13.0` проигнорирует сам). Существующие записи `media_pool` остаются `inline_public = FALSE`; чтобы они появились в общем inline-каталоге, опубликуйте их через `/gif pub` или `/sticker pub`.
- Возобновляемый фоновый бэкфилл достижений (`v1.14.0-mvp20-resumable`) запускается автоматически без ретро-уведомлений.
- Fail-closed список `inline_publish_chat_ids` (`TELEGRAM_INLINE_PUBLISH_CHAT_IDS`, пустая переменная среды сохраняет TOML, `none` сбрасывает список в пользу владельца). `BOT_OWNER_USER_ID` сохраняет право публикации и отзыва из лички; если оба параметра не заданы, публикация в общий inline-каталог закрыта для всех.
- Для отправки JPEG-карточек `/me` из Mini App нужен публичный HTTPS-адрес `WEBAPP_PUBLIC_URL` (если он не задан, отправка автоматически откатывается в `InlineQueryResultArticle`).
- Пользователям Grafana переимпортировать `deploy/monitoring/grafana-slovobot-product-dashboard.json` (выбрать датасорс `DS_ZABBIX`, обновлены панели 19, 20, 25 и 26). Пользователям Zabbix дополнительно добавить dependent items для `slovobot_inline_queries_total`, `slovobot_inline_chosen_total`, `slovobot_guest_queries_total` и `slovobot_bot_capabilities_info`. Чтобы `slovobot_inline_chosen_total` не оставался на нуле, включите `telegram.inline_feedback_enabled` (`TELEGRAM_INLINE_FEEDBACK_ENABLED=true`) и активируйте `/setinlinefeedback` в `@BotFather` (или через метод Bot API 10.5 `setMySettings`).

## Обновление до `v1.13.0`

- Добавлена аддитивная expand-миграция `0034_chat_achievements.sql` с `lock_timeout = '5s'`.
- Бэкфилл достижений запускается автоматически в фоне и не требует ручных действий.
- Мигратор `v1.12.2` запускается с `ignore_missing = true`, поэтому откат бинарного образа на `v1.12.2` поверх примененной `0034` совместим и удалять строки из `_sqlx_migrations` не нужно.
- При выключенном архиве текстов (`archive_texts = FALSE`) новые слова больше не попадают в статистику слов.
- Изменилось поведение `BOT_OWNER_USER_ID`. Переменная больше не подменяет владельца при создании новых паков и используется только для автовосстановления доступа к уже привязанным пакам, если их владелец стал недоступен.

## Обновление до `v1.11.0`

- Добавлены аддитивные миграции `0030_profanity_stats.sql` (учет мата и фоновый backfill архива) и `0031_llm_cost_and_quota.sql` (прайс моделей, дневные и месячные таблицы расходов в схеме `analytics`, персистентные квоты `public.ai_quota_usage`, ночные KPI).
- Если используете Grafana, переимпортируйте обновленные дашборды из `deploy/monitoring/` (`grafana-slovobot-performance-dashboard.json` и `grafana-slovobot-product-dashboard.json`). Права `SELECT` для роли `grafana_ro` выдаются миграцией `0031` автоматически.
- Если в `slovobot-pro` используется отдельный OpenAI-совместимый прокси-домен для Stage 1 саммари (например, Cloudflare Worker для Gemini) на сервере с fail-closed исходящим файрволом, добавьте этот домен в белый список исходящих подключений или задайте `SUMMARY_PROXY`.
- Новые опциональные переменные окружения в `compose.prod.yml`: `AI_DAILY_BUDGET_USD`, `SUMMARY_PROXY`, `TELEGRAM_RICH_MESSAGES`, `OTEL_EXPORTER_OTLP_HEADERS`, `OTEL_EXPORTER_OTLP_TRACES_HEADERS`. Все значения по умолчанию безопасны и не требуют правок `.env`.
- Для тихого перепрогона вечерних сводок в базу за конкретную дату без отправки сообщений в чаты используйте CLI-флаг внутри уже запущенного контейнера (неизвестные флаги завершаются с ошибкой и не поднимают второй инстанс бота):
  ```bash
  docker compose -f compose.prod.yml exec -T bot /usr/local/bin/slovobot-pro --regenerate-summaries=YYYY-MM-DD
  ```
  При необходимости ограничьте перепрогон одним чатом через `--chat-id=-100...`. Если ИИ-провайдер недоступен или сработал лимит бюджета, уже сохраненная сводка в `chat_daily_summaries` не перезаписывается.

## Обновление с `< v1.10.0` на `v1.10.0+` (несовместимые изменения)

- Удалены неиспользуемые форматы цитат `/q s` (Stories 9:16) и `/q p` (прозрачный PNG), а также кнопки сохранения в PNG/Story под цитатами.
- Миграция `0029_drop_png_quote_format.sql` переводит сохраненные настройки `png` и `image` в `webp` и `img` и сужает `CHECK`-ограничение в `quote_settings`. Откат на версии старше `v1.10.0` после применения `0029` не поддерживается без восстановления из бэкапа.
- Для стилей кнопок Telegram Bot API 10.5 появилась секция `[telegram.buttons]` в `config.toml` (`style_preset = "default" | "minimal" | "off"`).

## Обновление с PostgreSQL 17 на PostgreSQL 19

Начиная с PostgreSQL 18 официальный Docker-образ хранит данные в `PGDATA=/var/lib/postgresql/19/docker`, поэтому том монтируется в `/var/lib/postgresql`, а не в `/var/lib/postgresql/data`. Переход выполняется через логический дамп (`deploy/backup-postgres.sh`) и восстановление в чистый том PG 19.
