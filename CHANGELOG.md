# Что нового в slovobot-pro

Изменения разложены по версиям. Формат опирается на [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), номера версий следуют [SemVer](https://semver.org/spec/v2.0.0.html).

## [1.17.4] - 2027-01-02

### Для пользователей

- Ремарки Словобота теперь включены во всех ИИ-сводках по умолчанию, отдельный переключатель убран из /settings и Mini App.

### For users

- Slovobot remarks are now always enabled in AI summaries, and the separate toggle has been removed from /settings and the Mini App.

### Технические изменения

- В [#93](https://github.com/websanya/slovobot-pro/pull/93) добавлена аддитивная миграция `0042_remarks_always_enabled.sql` (`SET LOCAL lock_timeout = '5s'`), которая переводит дефолт `public.chats.daily_summary_remarks_enabled` в `TRUE` и выставляет `TRUE` всем существующим чатам. Колонка сохранена для безопасного отката на v1.17.0..v1.17.3 (`ignore_missing = true`).
- Планировщик (`src/bot/schedulers.rs`) и тихая регенерация всегда передают `remarks_enabled = true`.
- Переключатель ремарок убран из `src/bot/dm_settings.rs`, `webapp/app.js` и `PATCH`-эндпоинта `src/webapp/hub.rs`. Старый callback `daily_summary_remarks` безопасно обновляет панель без записи в БД, а GET-снапшот Mini App отдает `daily_summary_remarks_enabled: true` для совместимости с закешированными вкладками.

## [1.17.3] - 2027-01-02

### Для пользователей

- Вечерняя сводка теперь охватывает полные сутки с 21:55 прошлого дня до 21:55 текущего, поэтому поздние вечерние обсуждения больше не теряются.
- Ремарки Словобота отделены от текста темы новой строкой с отметкой «👀 Словобот · », а цитата дня идет без рамки, как отдельная короткая тема со ссылкой на автора.
- Статистика за сутки, топ авторов, репутация, игры дня, стикерпак и достижения свернуты в один раскрывающийся блок под сводкой.
- Подбор цитат избегает повтора уже пересказанных тем, а из текста пропадают служебные номера сообщений и пустые рубрики вроде «Прочее».

### For users

- Evening summaries now cover a full 24-hour rolling window from 21:55 the previous day to 21:55 today, so late-night threads are no longer dropped.
- Slovobot remarks sit on their own line prefixed with "👀 Словобот · ", and Quote of the Day renders without a blockquote box as a clean entry linked to the author.
- Daily stats, top authors, reputation, daily games, sticker pack updates, and achievements are collapsed into a single expandable block below the summary.
- Quote selection avoids duplicating text already covered in the topics, and internal transcript IDs and catch-all headings are filtered out.

### Технические изменения

- В [#92](https://github.com/websanya/slovobot-pro/pull/92) добавлена аддитивная expand-миграция `0041_summary_rolling_window.sql` (`SET LOCAL lock_timeout = '5s'`) с nullable-колонкой `public.chats.daily_summary_last_cutoff_at`. Откат бинарного образа к v1.17.2, v1.17.1 или v1.17.0 совместим (`ignore_missing = true`).
- `run_daily_summary_tick_for_chat` и `prepare_daily_summary` используют скользящее окно `[prev_cutoff, cutoff_21_55)` с ограничением догонки 48 часами. При первом запуске окно равно 24 часам. Тихий пропуск оставляет курсор на `cutoff_21_55`, транзиентный сбой откатывает и дату, и курсор к прошлым значениям. Прогресс в `/summary` (`stats_app.rs`) использует тот же курсор.
- `split_telegram_html` считает видимую длину UTF-16 через `estimate_telegram_utf16_len` вместо сырой длины HTML и держит блоки `<blockquote...>...</blockquote>` целыми. Если один блок больше лимита, он режется построчно с закрытием и повторным открытием того же тега.
- В `config.rs` добавлен режим `SUMMARY_EFFORT=auto` (тиры `low` при `<= 45` и `< 6 000` символов, `medium` при `<= 350` и `<= 40 000`, иначе `high`; лимиты вывода `4 096 / 12 288 / 20 480`). Порог `BUSY_MIN_TRANSCRIPT_CHARS` поднят до `60_000`, дефолт `busy_min_messages` до `500`. Преждевременный выбор `busy_model` убран из `schedulers.rs`, маршрутизация и бюджет по моделям выполняются после сборки транскрипта.
- В `src/features/ai_summary.rs` `daily_summary_instructions()` стал статичным префиксом (флаг ремарок уходит строкой `ПАРАМЕТРЫ ЗАПУСКА` после тега лога). В `prepare_transcript_v2_for_date` добавлены компактные ответы `>#id`, усечение неотвеченных пересылок до 180 символов, пропуск пустых реакционных медиа, разделители дней для окна через полночь и карта `[Заметные ветки]`.
- JSON-схема ставит массив `quotes` перед `topics` (с обратной совместимостью с `quote`). Постобработка вырезает утекшие `#id` (не трогая литеральные `PR #91`), нормализует тире с сохранением дефисов в словах и диапазонах, отбрасывает мусорные заголовки, снимает эхо префикса в ремарках и отбирает первую цитату без перекрытия с текстом тем.
- В `snapshot_origin_for` для `provider == "local"` теперь записывается `"template"` вместо `"llm"`.

## [1.17.2] - 2027-01-02

### Для пользователей

- Если сводки за сегодня еще нет, /summary больше не присылает старый текст сразу, а предлагает показать прошлый выпуск или скрыть вопрос.
- Бот подсказывает, когда ждать сегодняшнюю сводку. Если сообщений за день меньше пяти, он показывает, сколько уже набралось.
- Кнопки под вопросом работают только у того, кто вызвал /summary.
- В заголовке сводки теперь стоит дата, поэтому вчерашний выпуск не спутать с сегодняшним.

### For users

- If today's summary is not ready, /summary no longer posts the old text right away. It offers to show the previous one or hide the prompt.
- The bot tells you when to expect today's summary. If the chat has fewer than five messages today, it shows the current count.
- Only the person who sent /summary can use the buttons under the prompt.
- The summary title now includes its date, so yesterday's summary is easy to tell from today's.

### Технические изменения

- В [#91](https://github.com/websanya/slovobot-pro/pull/91) команда `/summary` сразу отдает сохраненную сводку, только если `summary_date` совпадает с локальной датой чата или запрос пришел без личного пользователя (например, от анонимного администратора через `sender_chat`). Часовой пояс берется из `daily_game_settings.timezone`, резервное значение `Europe/Moscow`.
- Если в `public.chat_daily_summaries` есть только прошлый выпуск и команду вызвал обычный пользователь, бот отправляет вопрос с кнопками `sum:show:{uid}:{YYYYMMDD}` и `sum:hide:{uid}`. Нажатие с чужим или нулевым `uid`, а также данные, которых нет в `reply_markup` сообщения, отклоняются.
- `sum:show` отправляет сводку со статичным заголовком без обратного отсчета и удаляет вопрос, поэтому снимки `sh:` для кнопки «Показать в чат» не устаревают.
- Заголовок в `build_daily_summary_html` содержит дату выпуска в формате `DD.MM.YYYY` и название чата.
- В `src/features/ai_summary.rs` добавлена функция `load_daily_summary_for_date`. `MIN_DAILY_SUMMARY_MESSAGES` и `count_report_messages` доступны внутри крейта как `pub(crate)`.
- Префикс `sum` зарегистрирован в `handlers/mod.rs` с собственной очисткой и `cb_feature = summary`. В `button_policy.rs` для `sum:show` задан стиль `Primary`, для `sum:hide` стиль `Neutral`.
- Новых миграций нет, набор `0001..0040` не изменился. Откат бинарного образа к v1.17.1 или v1.17.0 работает без ручных правок.

## [1.17.1] - 2027-01-01

### Для пользователей

- Пустой вызов @slovobot_pro_bot и запрос anek без темы теперь каждый раз начинают со случайного анекдота и листают весь запас без повторов.
- Свежие анекдоты теперь подгружаются в фоне, поэтому подборка обновляется и без команды /anek fresh.
- Подсказки для gif и sticker теперь различают пустой каталог и поиск, по которому ничего не нашлось.
- Владелец бота может добавить гифку или стикер в общий каталог прямо из лички, ответив на файл командой /gif pub или /sticker pub.
- Чтобы убрать файл из общего каталога, владелец отвечает на него командой /gif unpub или /sticker unpub.

### For users

- An empty @slovobot_pro_bot query and plain anek now start from a random joke each time and page through the whole stock without repeats.
- Fresh jokes now load in the background, so the selection updates even if nobody runs /anek fresh.
- Hints for gif and sticker now tell an empty catalog apart from a search with no matches.
- The bot owner can add a GIF or sticker to the shared catalog from a private chat by replying to it with /gif pub or /sticker pub.
- To remove a file from the shared catalog, the owner replies to it with /gif unpub or /sticker unpub.

### Технические изменения

- Исправлена inline-выдача анекдотов и добавлена публикация медиа владельцем из лички ([#90](https://github.com/websanya/slovobot-pro/pull/90), closes [#61](https://github.com/websanya/slovobot-pro/issues/61)).
- Причина повторов была в `search_inline_aneks`. При пустом публичном каталоге пустой запрос получал последние строки `anek_cache` без `next_offset`, а запас `fresh` пополнялся только через `/anek fresh`.
- `read_inline_aneks_seeded` убирает дубли по `content_hash`, сортирует анекдоты по хешу с seed и читает страницы по курсору `(sort_hash, id)`. Тексты загружаются только для выбранной страницы. Таймаут запроса в PostgreSQL равен 1500 мс, в Tokio 1600 мс.
- Курсор `(sort_hash, seed, last_id)` упакован в два существующих поля `encode_inline_offset` и помещается в 64 байта. Новые записи в `anek_cache` не вызывают повторов при листании.
- Пустой запрос и `anek` без темы получают случайный ненулевой seed и отвечают с `cache_time: 0` и `is_personal: true`. Для поиска по словам `ANEK_CACHE_TIME` снижен с 15 до 5 секунд. В гостевом режиме `anek` без темы тоже меняет анекдоты.
- `warm_fresh_anek_cache_if_stale` проверяет запас `fresh` при запуске и далее раз в 30 минут, обращаясь к источнику, если не осталось невыданных записей моложе 6 часов. Весь прогрев ограничен 30 секундами, параллельный запуск закрыт общим флагом `ANEK_PREFETCH_IN_FLIGHT`. Обработчик inline-запросов внешних HTTP-запросов не делает.
- Владелец из `BOT_OWNER_USER_ID` может отвечать в личке командами `/gif pub`, `/gif unpub`, `/sticker pub` и `/sticker unpub`. Новые записи получают `source_chat_id = 0`, существующие сохраняют исходный чат и не дублируются. ID владельца хранится в `inline_approved_by`.
- При публикации проверка авторства бота учитывает `from`, `via_bot` и пересылки с `MessageOrigin::User`, поэтому рендеры `/q` с указанным автором ботом без записи об отправке не публикуются. Для отзыва `/gif unpub` и `/sticker unpub` ответом на `via_bot` и пересылки используется `file_unique_id`.
- Новых миграций нет, набор `0001..0040` не изменился. Откат бинарного образа к v1.17.0 не требует ручных правок.

## [1.17.0] - 2026-12-31

### Для пользователей

- Ремарки Словобота в вечерней сводке стали спокойнее и ближе к делу, без роли кошки. Эмодзи лапки больше нет ни в подписи, ни в настройках.
- В стикерах-цитатах справа внизу теперь остается свободное место, поэтому время отправки в Telegram не закрывает короткую последнюю строку текста.
- Бот больше не пытается бесконечно удалять свои старые уведомления, если сообщение уже стерто, прав не хватает или бота исключили из чата.
- При сбоях основного ИИ-сервиса вечерние сводки быстрее переходят на резервный. После двух сбоев подряд остальные чаты сразу получают сводку через него.

### For users

- Slovobot remarks in the evening summary now use a calm, practical tone without the cat persona. The paw emoji is gone from the signature and the settings toggle.
- Quote stickers now keep free space in the bottom-right corner, so the Telegram timestamp no longer covers a short last line.
- The bot no longer retries forever to delete its old notices when the message is already gone, the bot lacks rights, or the bot was removed from the chat.
- When the main AI provider fails, evening summaries move to the fallback faster. After two failures in a row, the remaining chats go straight to it.

### Технические изменения

- [#89](https://github.com/websanya/slovobot-pro/pull/89) добавил идемпотентную expand-миграцию `0040_telemetry_notices_and_remarks.sql` (`SET LOCAL lock_timeout = '5s'`). В `public.bot_event_notice_deletions` появились `attempts SMALLINT NOT NULL DEFAULT 0`, `last_error_class TEXT` и частичный индекс `idx_bot_event_notice_deletions_due`. Для горячих запросов добавлены неуникальные индексы `idx_sticker_packs_chat_active`, `idx_sticker_pack_items_pack_added`, `idx_sticker_pack_items_pack_author` и `idx_sticker_pack_items_file_unique` (по колонке `sticker_file_unique_id`).
- Та же миграция добавила `created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()` в `public.rep_reaction_votes`, `origin` (`llm`, `fallback`, `template`, `regen`, по умолчанию `llm`) в `public.chat_daily_summaries` и `origin` (`scheduler`, `command`, `regen`, по умолчанию `scheduler`) в `analytics.ai_summary_runs`. Туда же вошли nullable-колонки `remarks_requested`, `remarks_accepted` и `remarks_dropped`.
- В `analytics.ai_summary_runs_v` четыре новые колонки стоят на позициях 22-25, все 21 колонка из `0035` сохранены, `SELECT` для `grafana_ro` выдан повторно. Расширение `pg_stat_statements` создается по возможности и не блокирует миграцию.
- Откат бинарного образа к `v1.16.0` безопасен (`ignore_missing = true`, у всех новых `NOT NULL` колонок есть значения по умолчанию).
- Промпт ремарок в `daily_summary_instructions(true)` переписан в спокойном инженерном тоне без роли кошки. Подпись стала `<i>Словобот. {escaped}</i>`, переключатель в `/settings` стал `"Ремарки Словобота: {}"`. Функция `classify_and_render_summary_with_stats` считает `remarks_accepted` и `remarks_dropped` для OTel-спана `ai.daily_summary` и `analytics.ai_summary_runs`.
- Ошибки ИИ-провайдеров разделены по HTTP-статусам (`http_400`, `http_401`, `http_402`, `http_403`, `http_404`, `http_429`, `http_5xx`, `http_4xx`). Постоянные 4xx не повторяются, кроме одного повтора с обновлением OAuth при `401` на нулевой попытке. Скрытые токены рассуждений Gemini вычисляются из `total_tokens` в `parse_compat_usage`.
- Переход на `busy_model` теперь требует и `message_count >= busy_min_messages`, и `transcript_chars >= 18_000` (`BUSY_MIN_TRANSCRIPT_CHARS`). Незаданный `busy_effort` теперь равен `medium` вместо наследования `SUMMARY_EFFORT`. `stage_timeout` при `timeout_secs >= 90` ограничивает обычный Stage 1 `90s`, усиленный Stage 1 `140s` и резервный Stage 2 `45s` (значения ниже `90s` остаются без изменений).
- `SummaryBatchBreaker` размыкается после `2` сбоев Stage 1 подряд (`http_401|402|403|404|429|5xx|timeout|network|oauth_relogin`) и отправляет остальные чаты пачки сразу в Stage 2. Успех Stage 1 и ошибки содержимого (`invalid_json`, `ungrounded`) сбрасывают счетчик.
- Плановые сводки и перегенерация идут с параллельностью `2` (`buffer_unordered(2)`). `save_daily_summary_with_origin` записывает источник сводки.
- `classify_delete_error` снимает уведомления с постоянными ошибками Telegram как `Terminal` и считает их в `cleanup_cancelled_total` вместо `telegram_api_errors_total`. Временные сбои повторяются с паузами `[60, 300, 900, 3600, 10800]` секунд, максимум 6 попыток, затем пишется `warn!`. `NEXT_NOTICE_DUE_UNIX` пропускает холостые обходы БД раз в 60 секунд и сверяется с базой каждые 300 секунд.
- Два запроса достижений с `sticker_pack_items JOIN sticker_packs` объединены в один проход с `COUNT(*) FILTER (...)`.
- Добавлена опциональная отправка ошибок в GlitchTip или Sentry без персональных данных (`src/observability/glitchtip.rs`). Адрес берется из `SENTRY_DSN`, затем из `GLITCHTIP_DSN`, окружение из `SENTRY_ENVIRONMENT`, затем из `DEPLOYMENT_ENVIRONMENT`, иначе `production`. Редиректы и прокси отключены, таймауты `2s/3s`, очередь до 32 событий, лимит `6/60s`, дедупликация по отпечатку на `1h`, теги с персональными данными запрещены, пути и секреты вычищаются. Очередь досылается при ручной перегенерации сводок и штатной остановке.
- Mini App отдает `Strict-Transport-Security: max-age=31536000` только на HTTPS-запросы (схема URI `https` или `X-Forwarded-Proto: https`).
- `WebpSticker` резервирует место справа внизу под плашку времени Telegram, если последняя строка короткая.
- `slovobot_in_flight_tasks` считает только `command_tasks.len()`, фоновые задачи вынесены в `slovobot_background_tasks`. Добавлены `slovobot_notice_deletions_pending`, `slovobot_handler_errors_all_total`, `slovobot_outbound_dropped_all_total`, `slovobot_handler_slow_all_total`, `slovobot_ai_primary_errors_total{class=...}` и `slovobot_command_duration_by_group_ms` на 8 групп.
- OTel отбрасывает быстрые (`<500ms`) корневые `webapp.request` со статусом `<400` для `healthz` и `static`. Вместо `outbound.chat_worker` на все время жизни воркера пишется `outbound.send` на каждую отправку. В allowlist добавлены `llm.attempt`, `ai.origin`, `ai.remarks_*` и коды HTTP-статусов.
- `refresh_bot_kpi_daily` считает `stars_gross` по невозвращенным платежам из `public.support_star_tips`. `record_feature_event_bg` покрывает `command`, `callback`, `inline`, `webapp` и `scheduler`.
- В `compose.prod.yml` включен `shared_preload_libraries=pg_stat_statements` (`track=top`, `max=5000`, `track_utility=off`) и передаются `SENTRY_DSN`, `GLITCHTIP_DSN` и `SENTRY_ENVIRONMENT`. При деплое контейнер `postgres` один раз пересоздается. `deploy.yml` ждет его готовности до 60 секунд, а `deploy/backup-postgres.sh` до 30 секунд ждет `pg_isready` перед `pg_dump`.
- Дашборды Grafana и документация в `deploy/monitoring/` приведены к реальным именам элементов Zabbix и новым колонкам из `0040`.

## [1.16.0] - 2026-12-30

### Для пользователей

- Новый компактный макет цитат по умолчанию (прежний сохранен для голосований до обновления). Шапка плотнее, с мини-плашкой роли и линией перед текстом при переносе на две строки.
- Флаг /q na скрывает аватар автора в одной цитате. Флаг avatar включает его обратно. Работают комбинации вида /q nrna и /q nrnam.
- Если цитата не проходит по читаемости, бот предлагает фон-фото, серию из 2–4 стикеров или отмену вместо тихого сжатия. В /qs админ может также выбрать один стикер.
- Серия из 2–4 стикеров голосуется одной общей панелью под последним стикером и сохраняется в один пак, без деления между томами.

### For users

- Quotes use a new compact layout by default (the previous layout stays for votes opened before the update). The header is tighter, adds a small role badge, and shows a divider line above the text when wrapped.
- The /q na flag hides the author avatar for a single quote. The avatar flag turns it back on. Combos like /q nrna and /q nrnam work.
- When a quote misses readability, the bot offers a backdrop photo, 2–4 stickers, or cancel instead of shrinking it silently. In /qs, admins can also force one sticker.
- A series of 2–4 stickers votes on one shared panel under the last sticker and saves into one pack without splitting across volumes.

### Технические изменения

- [#87](https://github.com/websanya/slovobot-pro/pull/87) закрыл [#86](https://github.com/websanya/slovobot-pro/issues/86). Двухфазный макет цитат (`Compact` по умолчанию, `Wide` и `Baseline` для совместимости), мини-бейдж роли `9.4 pt`, двухстрочный author-заголовок с `flex-wrap`, уточненный ритм строк шапки и волосяная линия-разделитель перед текстом при переносе шапки.
- Флаг `/q na` (алиасы `noavatar`, `no_avatar`; `avatar` включает обратно) отключает колонку аватара для одной цитаты. Компактные комбинации `nrna`, `nrnam` работают, если `nr` и `na` стоят строго префиксом. Без миграций БД и переключателя в `/qsettings`.
- Lossless `VP8L` в приоритете даже с фото внутри, жесткий лимит WebP `512 KiB`.
- Фиксированный набор из 11 шрифтов из `Dockerfile` подключен в CI и в `release.yml` через `FONT_DIR`.
- Переполнение цитат `WebpSticker` (порог читаемости `9.8 px` при ширине `208 px`) не приводит к тихому сжатию и подмене фото. Для `/q`, `/q N` и пачек пересылок в ЛС бот открывает интерактивный запрос с фоном-фото, серией из `2..=4` стикеров (разбиение по границам графем, безопасно для UTF-16) или отменой с учетом `delete_trigger_commands`. Для админского `/qs` добавлен выбор «серия, один стикер принудительно, фон-фото, отмена».
- Серия `2..=4` стикеров получает одну общую панель голосования под последним стикером. Сведение паков под `pack_locks` сверяется с живым `getStickerSet`, проверяет остаток свободных слотов до `120` и не делит серию между двумя паками. Откат частичного добавления удаляет строго по снимку `pre_unique_ids` (без позиционного удаления по устаревшим ответам API), при неполном откате claim в БД удерживается и приходит уведомление `/qd`.
- Открытые пред-релизные голосования цитат совместимы через `layout_v2 = false` (макет `Baseline`).
- Allowlist OTel span `quote.render` дополнен `quotly.preset`, `quotly.show_avatar` и `quotly.fits_budget` (порог `208 px` на `BackdropPhoto` исключен).
- Новые SQL-миграции отсутствуют, `0001..0039` без изменений. Чистый откат бинарного образа к `v1.15.2` работает.
- [#77](https://github.com/websanya/slovobot-pro/pull/77) обновил базовый Rust-образ `df62ac7` -> `d8efef4`.
- [#78](https://github.com/websanya/slovobot-pro/pull/78) обновил `tokio` `1.54.2` -> `1.55.0`.
- [#79](https://github.com/websanya/slovobot-pro/pull/79) обновил 5 GitHub Actions.

## [1.15.2] - 2026-12-29

### Для пользователей

- Словобот сообщает владельцу о новых чаевых в личке. В сообщении есть сумма и номер чека. Бот отмечает возврат, если уже успел его учесть. Данных плательщика в сообщении нет.

### For users

- Slovobot sends the bot owner a private message with the tip amount and receipt number. The message includes any refund already recorded by the bot and omits payer details.

### Changed

- Migration 0039 keeps pending alerts across restarts. Payments already recorded before the upgrade stay silent.
- Tips recovered from Telegram history use the same notification as live payments. A retry can repeat an alert if Telegram accepted the message but the bot could not save the confirmation.

## [1.15.1] - 2026-12-29

### Для пользователей

- В меню поддержки доступны суммы 10 и 25 Stars наряду с 50, 100 и 250 Stars. Звезды поступают на баланс бота.

### For users

- The support menu adds 10 and 25 Stars alongside 50, 100 and 250 Stars. Stars are credited to the bot balance.

### Технические изменения

- Миграция `0038_star_tip_amounts.sql` расширяет допустимые суммы без изменения существующих чеков.

## [1.15.0] - 2026-12-29

### Для пользователей

- В личке и под карточкой статистики Mini App можно поддержать Словобота звездами. Все функции бота остаются бесплатными.
- Условия оплаты и помощь с чеками доступны в личке даже после отключения новых платежей.

### For users

- Optional, one-time Telegram Stars tips are available in the private menu and from the Mini App stats card. All bot features remain free.
- Payment terms and receipt support remain available after new tips are disabled.

### Технические изменения

- [#82](https://github.com/websanya/slovobot-pro/pull/82) добавил добровольные чаевые 50, 100 и 250 Stars, выключенные по умолчанию. Для включения нужны `STARS_TIPS_ENABLED=true`, положительный `BOT_OWNER_USER_ID` и `STARS_SUPPORT_USERNAME` без `@`.
- Миграция `0037_star_tips.sql` хранит чеки отдельно от архива текстов. Команда `/forget_me` их не удаляет. Сверка истории Stars восстанавливает пропущенные оплаты и возвраты, а `/refund` доступен владельцу после отключения новых счетов.
- В Compose передаются настройки доверенных чатов inline-публикации и кеша проверки администраторов.

## [1.14.1] - 2026-12-27

### Для пользователей

- Починены команды /tag и /untag в обычных супергруппах при ответе на первое сообщение ветки, /tag поднят выше /taboo в подсказках.
- Команда /q с текстом без ответа теперь работает прямо в группе и рисует стикер-цитату от вашего имени с кнопкой удаления, а голые флаги вроде /q 3 показывают подсказку.
- В вечернем саммари ремарки получили короткую подпись «🐾 Словобот.» и стали избирательнее, без лишних повторов на вопросах без данных.

### Технические изменения

- В [#75](https://github.com/websanya/slovobot-pro/pull/75) (закрывает [#62](https://github.com/websanya/slovobot-pro/issues/62)) исправлена проверка `reply_to_message` вне форум-топиков в `handle_tag_command` и `handle_untag_command`, добавлен ретрай без `message_thread_id` в `send_user_only_html` и `open_tag_vote`, и фолбэк в `reply_user_only_or_ephemeral` при ошибке эфемерного ответа.
- В [#75](https://github.com/websanya/slovobot-pro/pull/75) команды `Tag` и `Untag` переставлены выше `Taboo` в `GROUP_COMMANDS`, добавлена функция `is_pure_quote_flags`, поддержка группового `/q <текст>` без реплая с кнопкой удаления и без кнопок Золотого фонда (`quote_ctx = None`).
- В [#75](https://github.com/websanya/slovobot-pro/pull/75) подпись ремарок заменена на `<i>🐾 Словобот. ...</i>`, уточнен промпт `daily_summary_instructions` (без жесткого лимита в коде) и поднят дефолт `SUMMARY_TIMEOUT_SECS` со `120` до `180` секунд в `src/config.rs`, примерах конфигов и документации.

## [1.14.0] - 2026-12-27

### Для пользователей

- Расширенный inline-режим для любых чатов (поиск опубликованных гифок, стикеров и анекдотов, быстрые цитаты и личные стикеры QuotLy через личку с ботом).
- Модерация общего inline-каталога через список доверенных чатов (по умолчанию публикация открыта только владельцу бота, владелец может отозвать медиа из лички).
- Настраиваемая отправка личной карточки статистики и достижений из Mini App (по умолчанию без названия чата, частых слов и ссылки на чат).
- Опциональные короткие ремарки Словобота к историям вечернего ИИ-саммари (включаются администратором отдельно для чата).
- Возобновляемый фоновый пересчет достижений после перезапусков и миграций групп без пропуска чатов.

### Технические изменения

- В [#69](https://github.com/websanya/slovobot-pro/pull/69) (часть [#62](https://github.com/websanya/slovobot-pro/issues/62)) вошли expand-миграция `0035_summary_remarks_and_tokens.sql`, флаг `chats.daily_summary_remarks_enabled`, двухфазный UTF-16 бюджет ремарок к историям вечернего саммари и учет `cached_tokens`, `reasoning_tokens`, `visible_output_tokens`, `billed_tokens_in`, `billed_tokens_out`, `attempts_count`, `shadow_cost_musd`, `cash_cost_musd` в `analytics.ai_summary_runs_v`.
- В [#70](https://github.com/websanya/slovobot-pro/pull/70) (часть [#61](https://github.com/websanya/slovobot-pro/issues/61)) вошли expand-миграция `0036_inline_public_media.sql`, явная публикация и отзыв `/gif pub|unpub` и `/sticker pub|unpub` с изоляцией Золотого фонда, выдача `CachedGif`, `CachedMpeg4Gif` и `CachedSticker`, HMAC-пагинация `next_offset`, лимитер на пользователя, сборка личных QuotLy-стикеров в ЛС, маршрут callback по `inline_message_id` и доставка `guest_message` и opt-in `chosen_inline_result` через webhook.
- В [#71](https://github.com/websanya/slovobot-pro/pull/71) (закрывает [#68](https://github.com/websanya/slovobot-pro/issues/68)) сделан возобновляемый бэкфилл достижений `v1.14.0-mvp20-resumable` с фенсингом прогресса через `pg_locks`, проверкой удаления чата, догоном по `chat_migrations` и подавлением ретро-уведомлений.
- В [#72](https://github.com/websanya/slovobot-pro/pull/72) (часть [#61](https://github.com/websanya/slovobot-pro/issues/61)) добавлены fail-closed список `telegram.inline_publish_chat_ids` (`TELEGRAM_INLINE_PUBLISH_CHAT_IDS`, сброс через `none`, наследование по `chat_migrations`), нативный `<dialog>` отправки карточки `/me` и достижений в Mini App через `savePreparedInlineMessage` и `Telegram.WebApp.shareMessage` (`8.0+`), JPEG-рендер от 0 до 4 плиток с LRU-кешем на 64 МиБ (`axum::body::Bytes`), откат в `InlineQueryResultArticle` и лимит 6 запросов в минуту на пользователя.
- В [#73](https://github.com/websanya/slovobot-pro/pull/73) обновлены продуктовый дашборд Grafana (`grafana-slovobot-product-dashboard.json`, панели 19, 20, 25, 26 и `DS_ZABBIX`), документация мониторинга, руководства пользователя и администратора, `README.md` и лендинг.

## [1.13.0] - 2026-12-26

### Для пользователей

- Появились 20 чатовых достижений, включая секретные. Сводка видна в /me, а в Mini App есть витрина и личное отключение объявлений о своих достижениях.
- О новых достижениях бот пишет в вечерней сводке (summary), отдельным постом для редких открытий (rare) или молчит (off).
- В Mini App есть настройки для админов, в ЛС /settings блок прав бота и пресеты автоочистки. В /qsettings добавлены предпросмотр, сброс и смена эмодзи, в /day_settings кнопки.
- Стикерпак группы создается в один клик из голосования и /qs с автосохранением цитаты, владельцем становится админ. Переименование работает ответом на сообщение.
- «Табу» на форумах привязан к топику, /words_dict принимает список слов. Для /forget_me есть два шага подтверждения, для возврата после /unreg нужно подтверждение.
- При выключенном архиве текстов новые слова не попадают в статистику слов.

### Технические изменения

- В [#66](https://github.com/websanya/slovobot-pro/pull/66) вошли expand-миграция `0034_chat_achievements.sql` (`lock_timeout = '5s'`, таблицы `chat_achievements`, `chat_achievement_mutes`, `user_chat_achievement_progress`, колонка `sticker_pack_items.author_user_id`, настройка `chats.achievement_delivery`), каталог из 20 достижений, двухпроходный фоновый бэкфилл, воркер `achievement_dirty`, вывод в `/me` и эндпоинты Mini App `GET /api/v1/chats/{chat_id}/achievements` и `POST /api/v1/chats/{chat_id}/privacy/achievement-mute`.
- В [#64](https://github.com/websanya/slovobot-pro/pull/64) вошли изоляция ошибок по чатам в `run_tag_votes_expiry_tick`, отказ от записи токенов слов при `archive_texts = FALSE`, фильтрация неявных ответов на корень топика форума в `is_reply`, проверка до 16 кандидатов в играх дня с повтором на транзиентных ошибках и `ScheduledRollOutcome`, проверки `require_module` и `resolve_chat_timezone` в Mini App, двухшаговое подтверждение `/forget_me`, диплинки `?start=cfg_<chat_id>_<section>` и уведомления об отключенных модулях с троттлингом 45 секунд.
- В [#67](https://github.com/websanya/slovobot-pro/pull/67) вошли `LaunchTab::Admin`, некэшируемая `verify_chat_admin_fresh` на всех изменяющих `/admin/*` эндпоинтах (с выполнением критичных записей, аудита и очистки архива внутри `tokio::spawn`) и `confirm_admin_fresh` на всех изменяющих коллбэках ЛС `/settings`, атомарный `quotes::patch_settings` (сброс сохраняет `active_pack_id` и `scale`), `resolve_new_pack_owners` без тихого фолбэка на `BOT_OWNER_USER_ID`, обработка `CantInitiateConversation`, переименование через `ForceReply` (фильтр `is_topic_message` и TTL 300 секунд), защита от гонки двойного сохранения цитаты и спама приглашениями, привязка `/taboo` к `is_topic_message` с откатом строки при ошибке отправки анонса, фильтрация анонимных админов и каналов из участников «Табу», пакетный `/words_dict` с `FOR NO KEY UPDATE`, защита возврата после `/unreg` (30 секунд для `dg:reg` и `409 opted_out_confirm_required` в `POST /games/reg`) и единая проверка одиночной эмодзи-графемы `is_single_emoji_grapheme`.
- В [#65](https://github.com/websanya/slovobot-pro/pull/65) в футере EN и RU лендингов зафиксирована атрибуция идеи Константину (`LuckyCoders, DevStorm`).

## [1.12.2] - 2026-12-25

### Для пользователей

- В цитатах /q рядом с именем теперь видны теги обычных участников. Плашки окрашены по ролям как в Telegram (владелец сиреневый, админ зеленый, участник серый).
- После смены тега через /tag, /untag или титул «токсик» цитаты /q сразу подтягивают новый тег. У вышедших из чата участников старый тег не рисуется.
- Переключатель плашек в /qsettings и /settings переименован в «Роль и тег».

### Технические изменения

- Добавлено чтение поля `tag` для обычных участников через `tg-raw` (`ChatMemberExt`) и сброс 10-минутного кэша `expire_member_badge` в `set_chat_member_tag_raw` после каждого изменения тега ботом ([#63](https://github.com/websanya/slovobot-pro/pull/63), @imorte).
- Вышедшие участники (`Left`, `Banned`, `Restricted { is_member: false }`) отфильтровываются через `member.is_present()` и не получают старый тег в новых цитатах `/q`.
- Добавлена expand-миграция `0033_quote_badge_roles.sql` (`tg_member_role` и `tg_badge_color` в `chat_members`, старые колонки `is_tg_admin` и `tg_admin_title` сохранены; в `v1.12.0` включен `set_ignore_missing(true)`). В `migrate_chat_id` при конфликте поля `(is_tg_admin, tg_admin_title, tg_member_role, tg_badge_color)` переносятся от строки с более свежим `admin_checked_at`.
- Палитра плашек вынесена в `[quotes.badges]` (`src/config.rs`, `config.example.toml`) с дефолтами для `owner`, `admin`, `member`, валидацией `#RRGGBB`/`#RRGGBBAA` и картой `colors` (при откате на `v1.12.0` уберите секцию `[quotes.badges]` из `config.toml`, так как в старой версии стоит `deny_unknown_fields`). `resolve_role_badge` читает сырой JSON `getChatMember` и сохраняет опциональные ключи цвета (`tag_color`, `tag_color_id`, `badge_color`) для будущих версий Telegram Bot API.
- В `QuoteBubbleInput` (`src/render/mod.rs`) строковый `role_badge` заменен на `QuoteRoleBadge` с цветами текста и фона; `src/render/painter/mod.rs` рисует отдельные цвета для `Owner`, `Admin` и `Member`. Переключатель «Роль автора» переименован в «Роль и тег» в `settings.rs`, `dm_settings.rs`, `docs/USER_GUIDE.md` и `docs/ADMIN_GUIDE.md`.

## [1.12.0] - 2026-12-24

### Для пользователей

- Команды /pidor и /human больше не записывают вас сами (прежние участники остаются в списке). Нажмите «Участвовать» или отправьте /reg. Выход через /unreg.
- В цитатах /q появились превью стикеров и GIF. Рядом с именем автора виден эмодзи-статус Telegram Premium, а при скрытой аватарке берется публичное фото, если оно доступно.
- В Mini App квиз сохраняет прогресс при смене вкладки. Команда /forget_me очищает сохраненные тексты в чате и Mini App без сброса результатов квиза.
- Запланированные сводки приходят даже при выключенной статистике. Итоги активности показываются за выбранный период.
- Несколько оценок репутации одного сообщения теперь приходят в одном уведомлении с цитатой.
- Кнопки «Удалить» и «Закрыть» и команда /del убирают ответ бота вместе с исходной командой (для чужой команды в группе боту нужно право удалять сообщения).

### Технические изменения

- Обновлены три зависимости группы `github-actions` ([#48](https://github.com/websanya/slovobot-pro/pull/48), @dependabot).
- Деплой проверяет образ для отката до остановки работающего бота и откатывается, если новый контейнер не запускается ([#49](https://github.com/websanya/slovobot-pro/pull/49), @imorte).
- При остановке бот завершает обработку уже принятых webhook-обновлений и сразу отклоняет новые доставки ([#50](https://github.com/websanya/slovobot-pro/pull/50), @imorte).
- Исправлена очистка через `/forget_me` в Mini App. Стертые сводки истекают без сброса результатов квиза ([#51](https://github.com/websanya/slovobot-pro/pull/51), @imorte).
- Mini App восстанавливает прогресс квиза при смене вкладки, переиспользует активные раунды и подсказки и сбрасывает неудачный запрос на старт ([#52](https://github.com/websanya/slovobot-pro/pull/52), @imorte).
- Фоновый пересчет мата возобновляется после повторного обновления ([#53](https://github.com/websanya/slovobot-pro/pull/53), @imorte).
- Запланированные сводки отправляются при отключенном модуле статистики, а итоги активности считаются за выбранный период ([#54](https://github.com/websanya/slovobot-pro/pull/54), @imorte).
- Пересчет данных выполняется на той же сессии PostgreSQL, которая держит advisory-блокировку. Перед записью выполняется fencing-проверка ([#55](https://github.com/websanya/slovobot-pro/pull/55), @imorte).
- Добавлена повторная отправка результатов неразосланных авторозыгрышей игр дня. При сбое доставки результатов частота фоновых повторов ограничена ([#56](https://github.com/websanya/slovobot-pro/pull/56), @imorte).
- Mini App публикует анекдоты из кэша и обновляет запас случайных анекдотов по тому же принципу, что и бот в Telegram ([#57](https://github.com/websanya/slovobot-pro/pull/57), @imorte).
- Обновлены восемь зависимостей группы `rust-dependencies` ([#58](https://github.com/websanya/slovobot-pro/pull/58), @dependabot).
- Несколько оценок репутации одного сообщения объединяются в одно уведомление с цитатой ([#59](https://github.com/websanya/slovobot-pro/pull/59), @kopenkinda).
- На английском и русском лендингах добавлен блок контрибьюторов GitHub ([#60](https://github.com/websanya/slovobot-pro/pull/60)).
- Если основная аватарка скрыта, бейджи игр дня и цитаты `/q` используют публичное фото из `getChat`, когда оно доступно. Цитаты также показывают активный эмодзи-статус Telegram Premium рядом с именем автора (с кэшированием `.repaint` и негативным кэшем).
- В `/q` добавлены превью статичных стикеров WebP, миниатюры анимированных `.tgs` и видеостикеров `.webm` (с Twemoji-фолбэком по эмодзи из `extract_sticker_meta_json`), а также миниатюры анимаций и настоящие `image/gif`.
- В `/pidor` и `/human` убрана автоматическая запись при вызове команды. Кнопка «Участвовать · N» показывается при раскрытии результата и в напоминаниях, личное приглашение при `BOT_NOT_ADMIN` заменяется публичной подсказкой, `dg:reg` записывает одним нажатием, а `/unreg` сохраняет отказ от участия.
- Кнопки ручного удаления и закрытия, как и `/del`, удаляют исходную команду пользователя, в том числе после превью-стикеров от `/q`, `/q i`, `/me`, `/qsettings`, `/gif` и `/sticker`. В `setMyCommands` команды `/q`, `/stat`, `/me`, `/pidor` и `/human` стоят выше подкоманд вроде `/qpack`.
- Миграция `0032_drop_user_word_stats.sql` удаляет устаревшую таблицу `user_word_stats` (в `v1.11.1` обращений к ней в `src/` уже не было, откат схемы безопасен) и добавляет индекс `idx_messages_chat_analytics_created`.
- `/q` подгружает медиа до трех сообщений параллельно и отправляет `sendChatAction` в фоне. Дисковый маркер `.none` хранит сведения об отсутствии аватара 6 часов, а TTL `user_chat_profiles` составляет 30 минут.
- `sync_chat_commands` запускается в фоне, на входящих командах используется `synchronous_commit = false`, а тяжелые команды вынесены в `spawn_heavy_command`. Расчет `/top` за период выполняется в `spawn_blocking`.
- `admin_status_cache` не дает доступ при ошибке проверки. TTL задается через `TELEGRAM_ADMIN_CACHE_TTL_SECS` и составляет 180 секунд по умолчанию, не более 3600 секунд.
- Общий лимит `ThrottleLimits::messages_per_min_channel_or_supergroup` поднят с 18 до 19 отправок в минуту. При раскрытии результата игр дня бот редактирует сообщение ожидания на месте.
- Добавлен опциональный автоматический вывод `TELEGRAM_WEBHOOK_SECRET` с помощью HMAC-SHA256 по RFC 2104 (буфер очереди webhook увеличен с 256 до 1024).
- Добавлены метрика `slovobot_command_e2e_duration_ms` и панель Grafana с `id=24`.
- `tg-raw` обновлен до `v0.4.0`. Обвязка Telegram, обработчики команд и сквозные тесты разнесены по `src/bot/telegram/`, `src/bot/handlers/commands/` и `tests/telegram_e2e/`.

## [1.11.1] - 2026-12-20
<!-- shadow -->

### Технические изменения

- Добавлен адаптивный выбор модели и `reasoning_effort` для Stage 1 AI-саммари по числу сообщений за день (`SUMMARY_BUSY_MODEL`, `SUMMARY_BUSY_MIN_MESSAGES`, `SUMMARY_BUSY_EFFORT`), увеличен лимит `max_tokens` для `medium`/`high` (`16384`/`24576`), подняты значения по умолчанию `SUMMARY_MAX_INPUT_CHARS=120000` и `SUMMARY_TIMEOUT_SECS=120`, а бюджетный предохранитель `AI_DAILY_BUDGET_USD` теперь проверяет фактически выбранную модель.
- Улучшена фактическая точность сводок: содержательные команды бота сохраняются в транскрипте как `[команда: /...]` (при этом не допускаются в «Цитату дня»), сниппет `reply_to` расширен с 80 до 180 символов, а в системную инструкцию добавлены правила против склейки соседних несвязанных реплик и подмены технических терминов.
- Исправлена маскировка ошибок чтения тела HTTP-ответа (`ReadLimitedError` в `src/http.rs` разделяет `response_too_large`, `timeout` и `network`, с сохранением ограничений `CHECK` в `analytics.ai_joke_runs` и корректной классификацией 2xx SSE в `run_openai_stage`), а в unit-тесте `llm_cost` зашитые даты заменены на относительные даты UTC.

## [1.11.0] - 2026-12-20

### Для пользователей

- Появился рейтинг матершинников /mat за день, неделю, месяц и все время, личный профиль (/mat me), вкладка «Самые чистые» и еженедельный квиз (/mat quiz).
- Вечернее саммари дня больше не обрезается посреди слова, остается в чате на час вместо 7 минут и подсказывает команду /summary для повторного просмотра.
- Исправлена команда /summary в группах, где у бота нет прав администратора (теперь сводка корректно выводится в чат вместо тихого пропуска).
- Добавлен гостевой режим Bot API 10.5 для запросов без вступления в группу, а в вечерней сводке появился хайлайт «Сапожник дня».

### Технические изменения

- Миграция `0030_profanity_stats.sql` (учет мата на горячем пути, `user_chat_daily_stats`, возобновляемый фоновый backfill архива, недельный авто-квиз и единый источник правды для `/words_top mat`) и обновление `tg-raw` до `v0.3.0` (`BotFullInfo`, `sendRichMessage` под `TELEGRAM_RICH_MESSAGES` с circuit-breaker, `answerGuestQuery`, `sendPollExt`).
- Миграция `0031_llm_cost_and_quota.sql` (`analytics.llm_price`, `analytics.llm_usage_daily`, `analytics.llm_usage_chat_monthly`, `analytics.bot_kpi_daily`, атомарные персистентные квоты `public.ai_quota_usage` вместо RAM-кэша, предохранитель `AI_DAILY_BUDGET_USD` только для `metered`-моделей) и обновленные дашборды Grafana (`performance` и `product`).
- Новые perf-метрики Prometheus (`slovobot_ai_request_duration_ms`, `slovobot_job_last_success_timestamp_seconds`, `slovobot_runtime_tick_lag_ms`, `slovobot_db_pool_max`, `slovobot_ai_oauth_expiry_timestamp_seconds`), поддержка заголовков `OTEL_EXPORTER_OTLP*_HEADERS`, опциональный `SUMMARY_PROXY`, явный `User-Agent` для Stage 1 и CLI-флаг `--regenerate-summaries=YYYY-MM-DD` для тихого перепрогона сводок в базу.
- Безопасный откат в `deploy.yml` (без удаления строк из `_sqlx_migrations`, проверка по `/readyz`), единый дайджест `postgres:19-alpine` во всех Compose и CI-файлах с проверкой в `make compose-check`, тест парсинга `config.example.toml`, новые E2E-тесты на `0030`/`0031`/Bot API 10.5 и [UPGRADING.md](UPGRADING.md).

## [1.10.0] - 2026-12-19

### Для пользователей

- Все кнопки бота переведены на новый стиль Telegram: главные действия и активные вкладки выделены цветом, опасные кнопки подсвечены красным, подтверждения зеленым.
- Убраны неиспользуемые форматы цитат для Stories (/q s) и прозрачный PNG (/q p), а под стикерами цитат осталась только кнопка «В пак» (и «Стиль» в ЛС).

### Технические изменения

- Вынесен общий переиспользуемый крейт `tg-raw` (`websanya/tg-raw@v0.1.0`) с модулями `buttons` (`ButtonStyle`, `ButtonRole`, `ButtonStylePreset`, `DisabledButton`, `ButtonTheme`, `strip_leading_emoji`) и адаптером `StyledBot` (`Throttle<StyledBot>`, перехват 8 методов с кнопками, 1-запросная отправка JSON для `file_id`-медиа, типизированная десериализация `teloxide::ApiError` и circuit-breaker с откатом при 400 по `icon_custom_emoji_id`).
- В `slovobot-pro` добавлены `src/bot/button_policy.rs` и параметризованная секция `[telegram.buttons]` в `config.toml` (`style_preset = "default" | "minimal" | "off"`, переопределение ролей и опциональная карта `icons`), убран двойной запрос `edit_message_reply_markup` в `src/bot/tag_votes.rs`.
- Добавлена миграция `migrations/0029_drop_png_quote_format.sql` (перевод `png`/`image` в `webp`/`img` и сужение `CHECK`), удалены `QuoteOutputFormat::{StoryPhoto, PngImage}`, `send_png_document` и лишние значения из allowlist `quotly.output_format` в `src/observability/otel.rs`.

## [1.9.11] - 2026-12-19
<!-- shadow -->

### Технические изменения

- Добавлен механизм тихих (shadow) релизов в `src/bot/releases.rs`: записи с маркером `<!-- shadow -->` не рассылаются отдельным постом в чаты, а в `/changelog` сворачиваются в компактный блок технических обновлений с `<blockquote expandable>` над двумя последними открытыми релизами.

## [1.9.9] - 2026-12-19

### Для пользователей

- Новая команда /summary показывает последнее вечернее саммари дня лично запросившему с кнопкой «Показать в чат», даже после автоочистки.
- Кнопка «🏅 Бейджи дня» теперь умеет дорисовывать стикер на лету, если розыгрыш уже прошел, а файл еще не сохранился или устарел.

### Технические изменения

- Добавлена миграция `migrations/0028_chat_daily_summaries.sql` (`public.chat_daily_summaries`, вне схемы `analytics` для изоляции роли `grafana_ro`), сохранение итогового HTML после отправки вечерней сводки в `src/bot/schedulers.rs`, команда `BotCommand::Summary` (`/summary`) с приватным выводом (`send_user_only_html` + «Показать в чат») в `src/bot/handlers/commands.rs`, перенос при `migrate_to_chat_id` и очистка при `/forget_me` в `src/db/archive.rs`.
- В `src/db/daily_games.rs` и `src/bot/handlers/daily_games.rs` добавлены `list_date_revealed_badges`, `update_roll_badge_file_id` и `resend_daily_badges_with_fallback`: при `badge_file_id IS NULL` или ошибке Telegram API бейдж перерендеривается на лету и кешируется без перезаписи `badge_message_id`.
- Телеметрия: добавлен `"gemini"` в allowlist `ai.provider` OTel (`src/observability/otel.rs`), добавлен структурный лог `event="ai_truncated"` при `finish_reason=length` и обновлен `deploy/monitoring/README.md`.

## [1.9.8] - 2026-12-19

### Для пользователей

- Вечернее ИИ-саммари дня переработано: теперь это живые абзацы со ссылками на обсуждения в чате и точной «Цитатой дня».
- Бот различает пересланные посты, ответы и топики форума, чтобы не путать, кто что сказал.
- Стикеры-бейджи «Пидора дня» и «Человека дня» живут до следующего розыгрыша, а кнопка «🏅 Бейджи дня» в /day_stats и сводке показывает их повторно.

### Технические изменения

- В `src/features/ai_summary.rs` реализован пайплайн v2: загрузка пересланных постов, адресатов реплаев (`LEFT JOIN messages rp` с фильтром `NOT rp.migrated_history`), топиков форума (`forum_topics`) и опросов/медиа; транскрипт `prepare_transcript_v2` с локальной нумерацией `#1..#N`, разведением тезок, дедупликацией по паре `(автор, текст)` и 6-корзиновым сжатием с подтягиванием родительских реплик; системный промпт в регистре `R4`, строгий JSON (`response_format: json_object`), валидация `evidence_ids` по реально попавшим в контекст `selected_ids`, проверка «Цитаты дня» по базе, кликабельные ссылки `t.me/c/...`, тюнинг под `gemini-4-helium` (без `temperature`, `max_tokens` 8192/12000, повтор при `finish_reason=length`).
- Добавлена миграция `migrations/0027_daily_badge_retention.sql` (`badge_message_id`, `badge_file_id`, `combo_badge_message_id`, `combo_badge_file_id` в `daily_game_rolls`), атомарная замена вчерашних стикеров при новом розыгрыше в `src/db/daily_games.rs` и `src/bot/handlers/daily_games.rs`, кнопка «🏅 Бейджи дня» (`dg:badges` / `dg:badges:<date>`) с 7-минутным антифлуд-кулдауном и автоочисткой повторных копий в `src/bot/schedulers.rs` и перенос `file_id` при миграции супергрупп в `src/db/archive.rs`.

## [1.9.6] - 2026-12-19

### Для пользователей

- Вечерние ИИ-саммари дня теперь умеют работать напрямую через Google Gemini (gemini-4-helium) и другие OpenAI-совместимые API.
- Команда /ia и резервная модель саммари по умолчанию переведены на флагманскую Z.AI GLM-5.3 (#46, @imorte).

### Технические изменения

- Добавлена поддержка OpenAI-совместимого основного провайдера для ежедневных саммари (`SUMMARY_BASE_URL` + `SUMMARY_API_KEY` с валидацией HTTPS/loopback, запретом креденшалов/query и обязательной парности, прямой HTTP-клиент `summary_direct_http()` с `.no_proxy()` и `redirect::Policy::none()`), сохранив OpenAI Codex OAuth и Z.AI Stage 2 fallback.
- Добавлена миграция `migrations/0026_gemini_summary_provider.sql` (расширение одиночного `CHECK` на `analytics.ai_summary_runs.provider` под `'gemini'` и `'custom'` через `NOT VALID` + `VALIDATE CONSTRAINT` с `lock_timeout = '5s'`) и метрика `AiProvider::Gemini` в `src/observability/metrics.rs`.
- Переключены шаблоны `.env.example`, `config.example.toml`, `README.md`, `docs/ADMIN_GUIDE.md` и дефолт `SUMMARY_FALLBACK_MODEL` на `glm-5.3` (#46, @imorte).

## [1.9.4] - 2026-12-18

### Для пользователей

- В личных сообщениях команда /ia теперь показывает нативный индикатор «Думает...» во время генерации анекдота.
- Улучшен перенос настроек, аналитики, активных раундов «Табу» и голосований за теги при обновлении группы до супергруппы.
- Антимат-фильтр теперь ловит подстановку цифры 6 вместо буквы «д» (например, «пиз6а»).

### Технические изменения

- В `crates/tg-raw` добавлены `SendMessageDraft`, `TgRaw::send_message_draft` (Bot API 10.5) и `RawTelegramError::is_unsupported_method` (строго HTTP 404 или явный `method not found` / `unknown method`); в `src/bot/handlers/commands.rs` подключен best-effort черновик-индикатор для `/ia` в ЛС с обновлением раз в 20 с (до 2 раз) и гарантированной остановкой до отправки ответа.
- В `src/db/archive.rs` (`migrate_chat_id`) доперенесены колонки `chats` из миграций `0022`/`0023` (`tag_votes_*`, `taboo_admin_only`, `daily_summary_*`), добавлена миграция `analytics.ai_summary_runs`, `analytics.ai_joke_runs` и агрегация `analytics.feature_events_daily`, устранены конфликты частичных уникальных индексов `tag_votes` и `taboo_rounds` чистым DML без DDL-блокировок, а устаревшие записи автоудаления очищаются.
- В `src/bot/schedulers.rs` добавлен `send_content_html_migrating` (однократный ретрай на новый `chat_id` без повторного вызова LLM и защита от дублей в рамках одного тика), в `src/bot/telegram.rs` и `src/bot/handlers/lifecycle.rs` добавлены автозапуск миграции при `MigrateToChatId` в очистке уведомлений и атомарный перенос `llm_daily_usage`.
- В `src/features/profanity.rs` добавлено визуальное отображение цифры `'6'` в `'д'` в `map_cyrillic_visual_alt` и таблице дизамбигуации.

## [1.9.3] - 2026-12-18

### Для пользователей

- Тихие ответы бота в группах теперь стабильно работают через прокси и не вываливаются в общий чат при сбоях.
- Кнопки голосований за теги (/tag, /untag) и «Показать в чат» получили нативные цвета Telegram, а ошибки команд видны только вызвавшему.
- После нажатия «Показать в чат» тихое сообщение обновляется без лишней кнопки, а устаревший снимок удаляется.
- Бот больше не пропускает сообщения с новыми элементами разметки Telegram (номерами карт, IMEI) и видео без указанного формата.

### Технические изменения

- Выделен независимый workspace-крейт `crates/tg-raw` (`0.1.0`) поверх `teloxide 0.17.0` и `reqwest 0.12`: общий HTTP/2-клиент с `TELEGRAM_PROXY`, `redirect::Policy::none()`, `RedactedToken`, `RawObserver`, `ButtonStyle` + `style_keyboard`, `EphemeralMessageParameters`, `editEphemeralMessageText`, `deleteEphemeralMessage`, `getChatMember` / `setChatMemberTag`.
- В `crates/tg-raw` добавлена защита входящих апдейтов (`sanitize_update_json`, `parse_update_tolerant`, `recover_update`), подключенная в `TolerantUpdateListener` (long-polling) и `telegram_webhook_handler` (webhook).
- В `src/bot/tag_votes.rs` убрано пересоздание HTTP-клиента на каждый вызов, создание опроса оставлено на `Throttle` с best-effort стилизацией, а при временных ошибках (`429`, `Network`, `5xx`) на экспирации голосование остается в `applying` (30-минутное окно повтора, ранний `break`).
- Обновлены `Dockerfile` (кэш и `touch` для `crates/tg-raw`) и `MetricsRawObserver` (фильтрация best-effort 400 `ApiError` от эфемерных и стилизованных правок).

## [1.9.2] - 2026-12-18

### Для пользователей

- Исправлены таймауты команды /ia в средах с IPv4-only Docker-сетью за счет поддержки прокси для LLM-запросов.

### Технические изменения

- В `src/config.rs` (`LlmConfig::proxy` / `LLM_PROXY`), `src/main.rs` (`llm_http`) и `compose.prod.yml` добавлена поддержка опционального HTTP/SOCKS-прокси для `/ia` и увеличен `connect_timeout` до 10 с.

## [1.9.1] - 2026-12-18

### Для пользователей

- В вечерние итоги дня (21:55) добавлено ИИ-саммари главных тем и шуток чата с защитой от спама и квотами.
- Улучшена команда /ia с поддержкой Z.AI GLM-5.3-Flash, проверкой полноты ответа и защитой от обрезанных шуток (#44, @imorte).

### Технические изменения

- Добавлена поддержка Z.AI GLM-5.3-Flash для `/ia` (#44, @imorte), а поверх доработаны обертка темы от prompt injection, разбор nullable `usage`, обобщенный хост-матчинг Z.AI/GLM и фиксированные `error_class`.
- Реализован модуль `src/features/ai_summary.rs` (`OpenAiOAuthStore` с атомарной ротацией `auth.json` `0600`, `force_refresh` после 401, флагом `needs_relogin`, SSE-клиентом Codex Responses с `gpt-6-luna`, опциональным `OPENAI_PROXY`, жестким бюджетом транскрипта, квотой `SUMMARY_DAILY_OPENAI_LIMIT`, обезвреживанием ссылок и опциональным Z.AI fallback).
- Добавлена миграция `migrations/0025_ai_summary_and_analytics.sql` со схемой `analytics` (`ai_summary_runs`, `ai_joke_runs`, `feature_events_daily`, read-only представления без доступа к `messages.text` и безопасная `analytics.slow_queries()`), скрипт `deploy/monitoring/setup-grafana-ro.sql` для роли `grafana_ro`, компактные метрики под Zabbix в `src/observability/metrics.rs` (включая `slovobot_ai_feature_runs_total`), Tempo-спан `ai.daily_summary` с атрибутами `ai.*` в `src/observability/otel.rs` и два новых дашборда Grafana (`grafana-slovobot-product-dashboard.json` и `grafana-slovobot-performance-dashboard.json`, без PromQL).
- В `compose.prod.yml` добавлена поддержка `POSTGRES_IMAGE`, `OPENAI_PROXY`, `OPENAI_OAUTH_FILE` и `SUMMARY_*`, а в `.github/workflows/security.yml` добавлен неблокирующий Trivy-скан стороннего образа PostgreSQL.

## [1.8.9] - 2026-12-17

### Для пользователей

- Оценить одно сообщение репутацией (текстом или реакцией) теперь можно только один раз: повторный «+» больше не накручивает баллы.
- В стандартный набор эмодзи репутации добавлены популярные позитивные и негативные реакции, они подхватываются автоматически для чатов на базовых настройках.
- Быстрые уведомления о репутации, /reg и /unreg больше не заспамливают чат: бот группирует их в одном сообщении и заменяет старые уведомления новыми.
- Исправлена автоочистка таблицы /nomat и других интерактивных панелей: нажатия на кнопки теперь продлевают таймер, а повторный вызов команды заменяет старую панель.

### Технические изменения

- В `src/db/rep.rs` (`apply_reputation_change`, `apply_reputation_change_inner`) и `src/bot/handlers/ingest.rs` добавлена единая дедупликация голосов по `(chat_id, rated_message_id, giver_id)` через `rep_reaction_votes` и новый `RepChangeOutcome::AlreadyVoted`.
- В `src/db/rep.rs` расширены `DEFAULT_POS_EMOJIS` (15 позитивных реакций) и `DEFAULT_NEG_EMOJIS` (10 негативных реакций).
- В `src/bot/telegram.rs`, `src/bot/outbound.rs` и `src/bot/handlers/daily_games.rs` добавлены `SlotPolicy` с `min_visible_secs`, `replace_slot_message`, `OutboundJob::AggregatedNotice` и `send_or_edit_aggregated_notice` (репутация, `/reg`, `/unreg`, `toxic`, `nomat_event`, `cooldown`, `hint`).
- В `src/bot/handlers/mod.rs`, `commands.rs` и `qtop.rs` клики по интерактивным панелям (`nm`, `st`, `tp`, `daystats`, `qtop`, `wt`) переведены на `refresh_interactive_panel_cleanup`, а повторные вызовы `/nomat`, `/stat`, `/top`, `/day_stats`, `/qtop` заменяют предыдущую панель в слоте `panel:<cmd>`.

## [1.8.7] - 2026-12-17

### Для пользователей

- Особая благодарность LuckyCoders (github.com/LuckyCoders): оригинальная идея Словобота и большинства механик принадлежит ему, ссылка есть на сайте и в боте.
- В репутации теперь учитываются реакции с кастомными (Premium) эмодзи: бот автоматически сопоставляет их с базовым эмодзи-алиасом из настроек чата.
- В команде /rating_commands emoji можно добавлять и удалять сразу несколько эмодзи через пробел, запятую или слитно, а не только через запятую.
- Исправлен вызов /del без ответа в супергруппах с топиками (форумах): раньше бот принимал корневое сообщение ветки за ответ чужому участнику.

### Технические изменения

- Указано авторство оригинальной идеи Словобота и большинства механик за [LuckyCoders](https://github.com/LuckyCoders) в `README.md`, `docs/USER_GUIDE.md`, `scripts/build-site.py` (лендинг EN/RU, футер, `llms.txt`, `.md`-зеркала), `src/message_defaults/private_help.html` и `webapp/app.js`.
- В `src/bot/handlers/ingest.rs` (`apply_reaction_reputation`, `resolve_custom_emoji_aliases`) добавлена поддержка `ReactionType::CustomEmoji` с батч-резолвом через `getCustomEmojiStickers` (чанки по 200) и 24-часовым кэшем `custom_emoji_aliases` в `AppState` (включая negative-кэш и пропуск запросов при пустых списках эмодзи).
- В `src/features/reputation.rs` и `src/db/rep.rs` добавлен разбор эмодзи по запятым, пробелам и графемным кластерам (`parse_emoji_items`, с отсевом не-эмодзи токенов) и унифицировано `\u{FE0F}`-независимое сравнение при матчинге, добавлении и удалении триггеров.
- В `src/bot/handlers/commands.rs` (`handle_delete_command`) отфильтрован неявный `reply_to_message` на корень форум-топика (`msg.is_topic_message && r.id == msg.thread_id`).

## [1.8.6] - 2026-12-17

### Для пользователей

- Под ответами бота в групповых чатах появилась кнопка «🗑 Удалить», которая сразу убирает ответ бота целиком (включая длинные ответы и пары стикер + панель цитаты) (#43).
- Добавлена команда /del: в ответ на сообщение бота удаляет именно его, а без ответа удаляет последний ответ бота, вызванный вами в этом чате (#43).
- Удалить ответ бота может только автор исходной команды или администратор чата; чужие сообщения и другие ответы бота не затрагиваются.

### Технические изменения

- В `AppState` (`src/bot/mod.rs`) добавлены кэши `command_authors`, `bot_message_owners`, `bot_reply_groups` и `last_user_bot_msg` без миграций БД.
- В `src/bot/telegram.rs` реализованы `append_delete_button`, `delete_button_markup`, `parse_delete_callback`, `extract_delete_owner`, `human_sender_user_id` (исключает `sender_chat` и служебные аккаунты `777000`/`1087968824`/`136817688`), `delete_bot_message_group` и `handle_delete_callback` с проверкой прав, верификацией парных `extra_msg_id`, обработкой `MessageCantBeDeleted` и удалением связанной команды-триггера при `delete_trigger_commands`.
- Подключено автоматическое добавление кнопки удаления в `send_content_html_chunks_inner` (`src/bot/telegram.rs`), `OutboundJob::HtmlWithMarkup` (`src/bot/outbound.rs`), `/qtop` (`src/bot/quote_handler/qtop.rs`) и `/q` (`src/bot/quote_handler/actions.rs`) с сохранением владельца при редактировании клавиатуры и исключением `/qsettings`, приветствий, эфемерных подсказок и лички.
- Добавлена команда `BotCommand::Delete` (`/del`, `FeatureModule::Core`) в `src/bot/commands.rs`, `src/bot/handlers/commands.rs`, `src/bot/modules.rs`, `site/modules.json` и `scripts/build-site.py` (46 команд).

## [1.8.5] - 2026-12-17

### Для пользователей

- Устранена редкая ошибка сохранения участников чата при нажатии кнопок до первого сообщения, а дашборд Grafana обновлен под новые метрики Mini App и Tempo.

### Технические изменения

- В `src/db/archive.rs` (`touch_chat_member`, `update_member_admin_info`) добавлен `INSERT INTO users ... ON CONFLICT DO NOTHING` перед вставкой в `chat_members` (убирает ошибки `chat_members_user_id_fkey`).
- В `deploy/monitoring/grafana-slovobot-dashboard.json` выставлен `timeFrom: "24h"` на всех Tempo-панелях (убирает `HTTP 400` на окнах `7d`/`14d`) и добавлены панели `Скорость по слоям бота (p95, Tempo 24ч)` и `Mini App (webapp.request): запросы по маршрутам`.

## [1.8.4] - 2026-12-17

### Для пользователей

- При назначении участника токсиком (командой или случайно) бот теперь автоматически ставит ему тег «токсик», а после снятия статуса возвращает прежний актуальный тег (#42).
- Ответы /qtop и отправленные по кнопкам «Топ-3 / Топ-5» стикеры теперь тоже попадают под 7-минутное автоудаление, если с ними не взаимодействовали.
- Списки команд в / синхронизируются для активных групп сразу при старте бота, а Mini App получил резервное чтение initData из URL в веб-клиентах.
- Исправлены ошибки в топе репутации Mini App, в inline-поиске гифок и в справке /help по репутации.

### Технические изменения

- Миграция `0024` (`migrations/0024_toxic_member_tag.sql`): добавлены `tag_user_id` и `previous_tag` в `toxic_state` (с переносом в `migrate_chat_id`), реализованы `take_toxic_tag_restore`, `save_toxic_tag_backup` (`src/db/toxic.rs`) и `sync_toxic_member_tags` (`src/bot/tag_votes.rs`), подключенные ко всем переходам короны в `commands.rs` и `ingest.rs` (#42).
- Исправлены 3 продакшн-бага из логов Loki/PostgreSQL: `rb.updated_at` -> `u.updated_at` (`src/webapp/stats.rs`), `media_type` -> `pool_kind` (`src/bot/inline.rs`), экранирование `&lt;тег&gt;` (`src/bot/modules.rs`).
- Подключено автоудаление в `src/bot/quote_handler/qtop.rs`, добавлена фоновая синхронизация `/` при старте (`src/main.rs`), фолбэк `tgWebAppData` в `webapp/app.js` и hot-path фильтр `cancel_message_cleanup` в `src/bot/handlers/ingest.rs`.
- Расширена телеметрия Tempo и Prometheus (`src/observability/otel.rs`, `metrics.rs`, `src/webapp/middleware.rs`, `inline.rs`, `telegram.rs`, `schedulers.rs`): спаны `webapp.request`, `tg.inline_query`, `outbound.chat_worker`, `scheduler.*`, `message_reaction` и метрики `slovobot_webapp_*`, `slovobot_cleanup_*`, `bot_daily_summary_sent_total`, `slovobot_inline_queries_total`.

## [1.8.3] - 2026-12-17

### Для пользователей

- Уведомления о смене настроек из Mini App теперь группируются за 15 секунд в одно сообщение и показывают конкретные измененные пункты вместо повторяющихся заглушек.
- В подсказках команд при вводе / теперь доступны все 45 команд бота (включая ранее скрытые) с обновленными и точными описаниями.

### Технические изменения

- В `src/bot/dm_settings.rs` `PendingAudits::record` получил честный ресет 15-секундного таймера дебаунса и замену дублей по префиксу настройки; `record_audit_change` стал `pub(crate)` и используется из `PATCH /api/v1/admin/settings` в `src/webapp/hub.rs` с детализацией всех 17 полей настроек.
- В `src/bot/modules.rs` расширены `GROUP_COMMANDS`, `ADMIN_COMMANDS` и `PRIVATE_COMMANDS` до 100% покрытия `BotCommand::ALL` (с проверкой инварианта в unit-тесте) и актуализированы описания.

## [1.8.2] - 2026-12-17

### Для пользователей

- Mini App (/app) теперь открывается в чате даже при отключенной викторине «Угадай цитату», поэтому статистика, приватность и настройки администратора всегда доступны.

### Технические изменения

- Из `verify_chat_access` (`src/webapp/middleware.rs`) убрана жесткая блокировка всего Mini App по `module_miniapp`; добавлен `require_quiz_module`, который ограничивает только игровые эндпоинты викторины в `src/webapp/quiz.rs`.

## [1.8.1] - 2026-12-17

### Для пользователей

- Все сообщения бота в группах без взаимодействия удаляются через 7 минут, а команда через 20 секунд; реакция, ответ или кнопка отменяют удаление.
- Появилось ежедневное саммари чата в 21:55 по времени группы (сообщения, активные участники, частые слова и события дня); настраивается в /settings.
- Кнопки под стикером цитаты /q выносятся отдельной панелью сразу под стикером и одинаково работают на телефонах, в вебе и в нативном Telegram для macOS.
- Личные ответы на команды вроде /app и /settings видны только вызвавшему участнику (Bot API 10.2), а под ними появилась одноразовая кнопка «Поделиться в чат».
- Каталог команд при вводе / и меню /help покрывают все функции бота с быстрым запуском по кнопкам, а команда /app перенесена в базовый набор.
- Mini App (/app) расширен до 5 вкладок («Сегодня», «Статистика», «Игры», «Цитаты», «Еще») с приватностью, админкой и новым маскотом черной кошки.

### Технические изменения

- Миграция `0023` (`migrations/0023_cleanup_and_daily_summary.sql`): добавлены поля `trigger_message_id`, `group_root_id`, `trigger_delay_secs`, `cancelled` в `bot_event_notice_deletions` и `daily_summary_enabled`, `daily_summary_last_sent_date` в `chats`.
- Универсальная DB-очередь автоудаления (`CONTENT_AUTO_CLEANUP_SECS = 420`, `TRIGGER_CLEANUP_DELAY_SECS = 20`) в `src/bot/telegram.rs` (включая `EventNotice::Toxic` и `EventNotice::NoFuck`) и всех обработчиках (`outbound.rs`, `schedulers.rs`, `releases.rs`, `daily_games.rs`, `tag_votes.rs`, `taboo.rs`, `packs.rs`, `actions.rs`, `render.rs`) с отменой через рекурсивный CTE и tombstone `cancelled` по реакциям (включая `actor_chat` анонимных админов), ответам и кнопкам контента.
- Добавлены `run_daily_summary_tick` и `build_daily_summary_html` (`src/bot/schedulers.rs`, локальный расчет по PostgreSQL без внешних LLM) с переключателем в `src/bot/dm_settings.rs`.
- Реализованы `send_user_only_html` (`ephemeral_message_parameters` Bot API 10.2 с безопасным фолбэком) и `ShareSnapshot` (`sh:<id>`, одноразовый TTL 15 мин) в `src/bot/telegram.rs`, обновлены `setMyCommands` (20/27, с LLM 21/28) и `render_help_page` (`hrun:*`) в `src/bot/modules.rs`.
- Расширен API Mini App (`src/webapp/hub.rs`, `mod.rs`, `auth.rs`: `/today`, `/reputation`, `/games`, `/games/reg`, `/games/nomat`, `/publish` с общим `CommandCooldowns`, `/quotes`, `/privacy`, `/privacy/quiz-opt-out`, `/privacy/forget-me` с очисткой `quote_sticker_contexts`, `/admin/settings` GET/PATCH) и переписан фронтенд `webapp/` (SafeArea, превью перед публикацией, новые WebP-ассеты маскота).
- Обновлены лендинг (`scripts/build-site.py`, `site/` EN/RU, `favicon.svg`, `og-image.png`, `og-image-ru.png`, `privacy-policy`), `README.md` и документация (`docs/USER_GUIDE.md`, `docs/ADMIN_GUIDE.md`, `docs/ROADMAP.md`).

## [1.7.3] - 2026-12-15

### Для пользователей

- В /nomat блок «Сейчас держатся» теперь сортируется по убыванию текущей длительности серии.

### Технические изменения

- В `render_nomat_board` (`src/bot/handlers/commands.rs`) активные участники сортируются по `Reverse(current)` вместо порядка общего рейтинга рекордов.

## [1.7.2] - 2026-12-15

### Для пользователей

- В /pidor и /human добавлено пенальти: победитель одного титула дня получает шанс на второй титул в 3 раза ниже, но «Комбо дня» остается возможным.
- Исправлена отправка стикера «Комбо дня» при одновременном запуске /pidor и /human: комбо-стикер теперь приходит сразу после поздравления.

### Технические изменения

- `PrepareRollOutcome::Candidates` возвращает `opposite_winner_id` (победителя противоположной игры за текущую дату чата без фильтра `revealed`), а выбор победителя в ручном и авто-розыгрыше использует взвешенное перемешивание без возвращения `weighted_shuffle_candidates` (`1` против `3`).
- В `deliver_roll_announcement` при `newly_completed_combo && !record.is_combo` параллельно запускается рендер комбо-бейджа (`is_combo: true`), текст поздравления отправляется после основного стикера, а следом отправляется комбо-стикер.

## [1.7.0] - 2026-12-15

### Для пользователей

- Голосование за теги участников (/tag и /untag): ответьте на сообщение с подписью до 16 символов без эмодзи, чат голосует «За / Против», админ может отменить или снять тег.
- Рейтинги по категориям слов (/words_top): сленг, мат, токсик и топ чата с просмотром списка слов; админы дополняют словари через /words_dict.
- Игра на время «Табу» (/taboo): продержитесь без выбранных слов (slang, toxic, mat, top или свой список через запятую); серия /nomat не затрагивается.
- Inline-режим (@slovobot_pro_bot): из строки ввода любого чата можно отправить гифку, анекдот (anek) или мгновенную цитату (q текст).
- В Mini App (/app -> «Статистика») появились рейтинги категорий и поиск по Золотому фонду цитат чата с отправкой стикера в чат.

### Технические изменения

- Миграция `0022` (`migrations/0022_v1_7_tags_and_taboo.sql`): настройки голосований за теги и `/taboo` в `chats`, таблицы `tag_votes`, `tag_vote_ballots`, `chat_word_dictionaries`, `word_category_stats`, `taboo_rounds`, `taboo_participants`, `taboo_events` и перенос при `migrate_chat_id`.
- Реализованы `src/bot/tag_votes.rs` (raw Bot API `getChatMember` + `setChatMemberTag` с проверкой `can_manage_tags` и защитой от перезаписи существующего тега), `src/features/word_categories.rs`, `src/bot/taboo.rs`, `src/bot/inline.rs` и планировщики истечения в `src/bot/schedulers.rs`.
- Добавлен опциональный режим Telegram Webhook (`TELEGRAM_WEBHOOK_URL` + `TELEGRAM_WEBHOOK_SECRET`, маршрут `POST /telegram/webhook` с constant-time проверкой заголовка `X-Telegram-Bot-Api-Secret-Token` и fail-closed `403`, по умолчанию остается long polling).
- В Mini App добавлены эндпоинты `/api/v1/stats/categories`, `/api/v1/quotes/search` и `/api/v1/quotes/share` (`savePreparedInlineMessage` с проверкой принадлежности стикера текущему чату).
- Зафиксирован боевой замер таблицы `messages` (`5 067` строк / `2.9 МБ`) и порог партиционирования (`> 2 млн` строк или `> 2 ГБ`) в `docs/LOADTEST_REPORT.md`.

## [1.6.0] - 2026-12-14

### Для пользователей

- Появился Telegram Mini App (/app): игра «Угадай цитату» и вкладка «Статистика / Wrapped» открываются прямо поверх чата.
- В «Угадай цитату» есть общий раунд дня (5 цитат, очки за скорость, серии, подсказка 50/50) и бесконечный режим Пати с фильтрами «Золотой фонд», «Свежак» и «Археология».
- Карточки вопросов рендерятся как стикеры QuotLy без имени автора, чтобы текст нельзя было скопировать в поиск; результатом можно поделиться в чат одной кнопкой.
- Вкладка «Статистика / Wrapped» показывает сводку чата по периодам, топ участников, частые слова, тепловую карту активности по часам и личную PNG-карточку.
- Появился личный отказ /quiz_off, фильтр мата для админов и 7-й независимый модуль Mini App в /settings; «Золотой фонд» из стикерпаков работает даже без архива текстов.

### Технические изменения

- Миграция `0020` (`migrations/0020_v1_6_miniapp.sql`): 7-й модуль чата `module_miniapp` (включен у существующих чатов, выключен у новых), `quiz_profanity_filter`, `quiz_last_summary_date`, таблицы `quote_game_opt_out`, `quote_game_daily_rounds`, `quote_game_sessions`, `quote_game_daily_scores` и компактный partial-индекс `idx_messages_quiz_candidates`.
- Новый Cargo feature `miniapp` и встроенный `axum 0.8` сервер (`src/webapp/{auth,middleware,quiz,stats,mod}.rs`, включается через `WEBAPP_ENABLED=true`): проверка `initData` по спецификации Bot API 8.0+ (RFC 2104 HMAC-SHA256 на `sha2 0.11` в постоянном времени), подписанные `startapp`-токены, fail-closed проверка `getChatMember` (кэш 90 сек), rate limit, CSP `frame-ancestors`, лимит тела `64 KiB` и вшитый zero-`innerHTML` SPA (`webapp/`).
- Добавлен тихий вечерний планировщик итогов «Цитаты дня» (`run_daily_quiz_summary_tick` в `src/bot/schedulers.rs`, 21:00 по времени чата при `>= 3` игроках) и интеграция с `migrate_chat_id` и `/forget_me`.

## [1.5.1] - 2026-12-14

### Для пользователей

- Исправлено случайное автоудаление стикера /q после нажатия кнопки «В пак»: теперь удаляется только короткое подтверждение, а сама цитата остается в чате.

### Технические изменения

- Добавлен помощник `send_ephemeral_html_keep_parent` в `src/bot/telegram.rs` и переведены все 5 ответов в `src/bot/quote_handler/actions.rs`, чтобы ответы на стикер бота не попадали под парное удаление команд-триггеров (`delete_trigger_commands`).
- Добавлен регрессионный E2E-тест в `tests/telegram_e2e.rs` и поправлено упоминание `/changelog` в `README.md`.

## [1.5.0] - 2026-12-14

### Для пользователей

- Новые группы стартуют с тремя модулями (статистика, цитаты и репутация), а игры дня, челленджи и анекдоты с гифками админы включают в один клик.
- Настройки чата переехали в приватную панель в личке с ботом (/settings) с краткой сводкой изменений в группу; часть старых групповых команд пока тоже работает.
- Цитаты /q стали компактнее, отвечают на исходное сообщение, убирают команду /q и получили кнопки Story, PNG и «В пак» (5 голосов или 1 клик админа).
- У /stat и /top появились вкладки периодов и «Топ участников», у /me кнопка PNG-карточки, а в репутации заработали +3/-3, реакции 👍/👎 и подсказка про ноль.
- Команды сведены к одному имени (/nomat, /pardon, /gif, /sticker, /day_stats, /help, /settings), а старые алиасы мягко подсказывают новое название.
- В играх дня интрига идет в одном сообщении с кнопками входа в /day_stats; заработали воскресный дайджест (20:00) и авторозыгрыш (12:00), отключить можно в /settings.

### Технические изменения

- Добавлены 6 Cargo feature-флагов (`stats`, `reputation`, `quotes`, `daily`, `challenges`, `fun` + внутренний `renderer`) с CI-проверкой минимальных сборок (`--no-default-features` и независимые срезы).
- Миграция `0019` (`migrations/0019_v1_5_modular_settings.sql`): флаги `module_*` на `chats` (существующие чаты сохраняют все 6 включенными, новые стартуют с 3 базовыми), `delete_trigger_commands`, `home_thread_id`, поля планировщиков (`daily_autodraw_*`, `weekly_digest_*`), `welcome_message_id` и таблицы `quote_sticker_contexts` + `quote_pack_votes`.
- Реализована DM-панель настроек `src/bot/dm_settings.rs` (`?start=cfg_<chat_id>`, живая fail-closed проверка `is_chat_admin` на каждый callback, живое превью стиля цитат, 15-секундная агрегация аудит-уведомлений с уважением `home_thread_id`, DM `/forget_me` с выбором чата), синхронизация `BotCommandScope::Chat` и парное удаление команд-триггеров.
- Реализованы фоновые планировщики `src/bot/schedulers.rs` (авторозыгрыш и воскресный дайджест с защитой от дублей и пропуском тихих чатов), PNG-карточка `/me` (`src/render/painter/stat_card.rs`) и 5 агрегатных метрик Prometheus без PII (`bot_group_joins_total`, `bot_dm_settings_opens_total`, `bot_digest_sent_total`, `bot_autodraw_sent_total`, `bot_quote_pack_votes_total`).
- Обновлен лендинг v3 (`scripts/build-site.py`, `site/`): цитаты на первом экране, единый список из 38 каноничных команд, прозрачное описание общего пула гифок и актуальная политика приватности.

## [1.4.4] - 2026-12-14

### Для пользователей

- /top, /stat, /rating, /changelog и /nofuck_challenge показывают ответ целиком.
- /anek и /ia сворачивают анекдоты длиннее 800 символов или 15 строк.
- При включенной автоочистке меню /commands, /service, /qsettings и /qpack остаются в чате минимум 2 минуты после открытия или последнего нажатия.
- Автоочистка удаляет ошибки команд, уведомления о голосовании за гифки и стикеры и промежуточные сообщения розыгрыша дня.

### Технические изменения

- Уведомления о кулдауне сохраняют собственный срок удаления при `/cleanup off`.
- Подтверждения создания и импорта стикерпаков снимаются с автоочистки после успешного завершения.
- Команда `/about` перепроверяет реальный статус администратора бота в чате и синхронизирует `chats.bot_is_admin`, а также убран лишний отступ в тексте приветствия.
- Полировка лендинга и CI: корректный редирект `?lang=` на подстраницах `/privacy-policy/`, динамический подсчет команд из `site/modules.json`, точные размеры lightbox для стикеров, `Bandit` добавлен прямо в `site-checks.yml`.
- Теговые релизы вынесены в отдельный `release.yml` с чистой сборкой без кэша (`docker-build.yml` переиспользуемый), закрыт алерт `zizmor/cache-poisoning` (#14).

## [1.4.2] - 2026-12-14

### Для пользователей

- Пул гифок для /gfi и /gif теперь общий на весь сервер (с дедупликацией одинаковых гифок в выдаче), а пул стикеров /sfi и /sif остался отдельным для каждого чата.

### Для разработчиков

- В `StorageConfig` добавлено поле `gif_pool_scope` (env `GIF_POOL_SCOPE`, по умолчанию `"global"`), независимое от `media_pool_scope` (env `MEDIA_POOL_SCOPE`, по умолчанию `"chat"` для стикеров `/sfi`/`/sif`), с валидацией `"global" | "chat"` и дедупликацией по `file_unique_id` в глобальном `media_pool::fetch_gifs`.

## [1.4.1] - 2026-12-14

### Для пользователей

- При добавлении в группу бот шлет короткое приветствие с кнопками модулей и ссылкой на сайт; вызвать его снова можно командой /about.
- /commands и /help стали интерактивным меню по шести модулям без простыней текста, а меню подсказок сокращено до главных команд.
- Служебные настройки в /service разбиты на три компактных раздела с кнопками вместо длинного списка.
- Шумные ответы бота (репутация, подсказки, простаивающие меню) теперь удаляются сами; админ меняет таймер командой /cleanup (по умолчанию 45 с).

### Для разработчиков

- Добавлен единый реестр модулей `src/bot/modules.rs` (6 отключаемых модулей + ядро `Core`) с исчерпывающим `match` по `BotCommand::ALL`, экспортом `site/modules.json`, интерактивной навигацией `h1:` (fail-closed проверки чата, владельца и прав админа, debounce 600 мс, продление таймера очистки на каждый клик) и сокращенными скоупами `setMyCommands` (7 / 10 / 5+1 команд).
- Добавлена миграция `migrations/0018_chat_auto_cleanup.sql` (`chats.auto_cleanup_secs`), настройка `telegram.auto_cleanup_secs` (дефолт 45 с), команда `/cleanup` и устойчивое к перезапускам отложенное удаление шумных ответов через `bot_event_notice_deletions`.
- Добавлена команда `/about` (`/welcome`, `/о_боте`) для повторного показа актуальной карточки приветствия с версией `CARGO_PKG_VERSION`, при сохранении обратной совместимости переопределений `[messages]`.
- Добавлен статический EN/RU лендинг и политика конфиденциальности (`site/`, `scripts/build-site.py`), синхронизированный с `site/modules.json`, а также reusable workflow `site-checks.yml`, GitHub Pages (`pages.yml`) и расширенный SecOps-контур (`CodeQL` для JS/Python, `Semgrep` для JS/Python/HTML + исправленный фильтр SARIF, `Bandit`, `Ruff`, `vnu` для HTML/CSS, `lychee`, `zizmor`).

## [1.4.0] - 2026-12-14

### Для пользователей

- Появились две ежедневные игры с общей регистрацией: «Пидор дня» (/pidor) и «Человек дня» (/human), с классическим саспенсом, пингом победителя и фирменным стикером с его аватаркой.
- Вступайте в пул участников через /reg и выходите в любой момент через /unreg (в режиме регистрации первый запуск /pidor или /human сам добавит вас в игру).
- Игры разыгрываются независимо раз в сутки: бот отмечает дубли и серии подряд, а если оба титула за день достались одному человеку, поздравляет с «Комбо дня».
- Смотрите статистику чата в /pidor_stats и /human_stats с кнопками переключения: Месяц, Год, Все время и Рекорды.
- Админы могут настроить режим пула (регистрация или активные участники), часовой пояс, стикер-бейдж и включение каждой игры через /day_settings.
- Вывод /me и /service больше не сворачивается в блок цитаты и показывается сразу целиком.

### Для разработчиков

- Минимальная версия БД: PostgreSQL 18+ (в `register_participant`/`unregister_participant` используется `RETURNING OLD.*`; штатный стек проекта работает на PostgreSQL 19).
- Миграция `0017` (`migrations/0017_daily_games.sql`, аддитивная `IF NOT EXISTS`): добавлены таблицы `daily_game_settings`, `daily_game_participants` (с частичным индексом `idx_daily_game_participants_chat_reg`) и `daily_game_rolls` (ключ `(chat_id, game_kind, roll_date)`, флаг `revealed` и `reveal_lease_until` для защиты от спойлеров и двойного анонса при восстановлении после рестарта), перенос в `migrate_chat_id` с ранним захватом daily advisory lock до `chats`, сохранением `opted_out` и пересчетом серий/комбо.
- Реализован домен и БД-слой ежедневных игр (`src/features/daily_games.rs`, `src/db/daily_games.rs`): двухфазный розыгрыш без сетевого I/O внутри транзакции (индексная выборка кандидатов по чату, fail-closed проверка членства `getChatMember` с требованием >= 2 подтвержденных живых участников в бюджете 5с, атомарный `commit_daily_roll` под `pg_advisory_xact_lock` с перепроверкой eligibility, `SAVEPOINT` для часового пояса и монотонностью дат), подтвержденная доставка reveal перед выставлением `revealed = TRUE` и отправкой стикера, атомарные PG18+/19 UPSERT-ы в `/reg`/`/unreg`, пинг строго по стабильной ссылке `tg://user?id=`.
- Добавлен рендерер 512x512 WebP вырубного стикера-бейджа победителя (`src/render/painter/daily_badge.rs`, `QuoteRenderer::render_daily_badge`, встроенные прозрачные поп-арт шаблоны `assets/daily_badges/{pidor,human,combo}.webp` с живым аватаром под маской, поддержкой Twemoji в никах, счетчиком побед и плашками `ДУБЛЬ`/`ХЕТ-ТРИК`), запускаемый параллельно во время пауз саспенса через `AbortOnDrop` и общий семафор рендера.
- Добавлены хендлеры, ключи кулдаунов (`pidor`, `human`, `reg`, `unreg`, `pidor_stats`, `human_stats`, `day_settings`) и fail-closed callback-и (`src/bot/handlers/daily_games.rs`, `daystats:<chat_id>:<kind>:<period>` с проверкой `reply_markup` и 1с debounce), юнит-, рендер-, PG19-интеграционные и E2E-тесты.

## [1.3.0] - 2026-12-13

### Для пользователей

- В активных чатах бот быстрее обрабатывает команды и не тормозит соседние группы; при сильной перегрузке часть фоновых уведомлений может пропускаться.
- Админы могут отменить ошибочный сброс в вызове «Без мата» командой /nofuck_pardon в течение 48 часов (ответом или по нику), и серия вернется с рекордом.
- Появились команды /privacy (режим только статистики, очистка при выходе бота или ручная очистка) и /forget_me (удаляет ваши тексты, сохраняя статистику и готовые стикеры).
- Телефоны из контактов и координаты геолокаций очищены и больше не сохраняются в архиве бота, а живые цитаты через /q продолжают их рисовать.
- Для /ia добавлен дневной лимит 50 запросов на чат (ошибки и паузы не тратят квоту).
- В цитатах через /q корректно отображаются математические и технические символы.

### Для разработчиков

- Вынесена асинхронная ограниченная очередь отправки `OutboundSender` (`src/bot/outbound.rs`, per-chat cap `32`, global cap `2048`, приоритет `Interactive > Background`, per-item TTL, `TaskTracker` с чистым `drain()` на `SIGTERM`): синхронные обработчики команд и уведомлений больше не блокируют `teloxide::Dispatcher` на ожидании `Throttle<Bot>` (`#36`).
- Перенос `OwnedSemaphorePermit` внутрь `spawn_blocking` в `QuoteRenderer::render`, переключение `panic = "unwind"` в `[profile.release]` с `AssertUnwindSafe(...).catch_unwind()` в `spawn_heavy_command`, ранний контроль размеров и байтового бюджета декодирования изображений (`IMAGE_DECODE_SLOTS` настраивается через env, метрика `slovobot_image_decode_wait_ms`, `#37`).
- Миграция `0016` (аддитивная, `IF NOT EXISTS`, совместимая с `set_ignore_missing(true)`): добавлены поля `last_broken_*` для `/nofuck_pardon` (48-часовое окно амнистии), индекс `idx_word_stats_user_word` (index-only scan для ЛС `/me` и `/top` с отказом от записи `user_word_stats` на горячем пути), staging-таблицы и `backfill_progress` для memory-bounded SQL-chunked пересчета архива, флаги приватности `chats.archive_texts` / `chats.delete_archive_on_leave`, маркер `messages.text_redacted` (защищает статистику от разрушительного пересчета и двойного подсчета при правках) и одноразовая очистка исторических `contact`/`location` PII из `messages.special_payload`.
- В `src/db/stats.rs` добавлен bounded retry на транзиентные коды PostgreSQL (`40P01`, `40001`, `23505`), настраиваемый `storage.synchronous_commit` (по умолчанию `true`), глобальный короткоживущий кэш рангов `get_all_chat_activity_ranks`, удален дублирующий `record_message_analytics`.
- Вынесены доменные сервисы (`src/bot/services.rs`: `ChatSettingsService`, `AnalyticsService`, `QuoteService`, `ReputationService`), разорвана циклическая зависимость `config -> bot`, включен `#[serde(deny_unknown_fields)]` и fail-fast парсинг env в `src/config.rs`, зафиксирована версия `twemoji@15.1.0`, добавлен `daily_chat_limit` для `/ia` и фоновая автоочистка текстов по `MESSAGE_TEXT_RETENTION_DAYS`.
- Словарь и правила `src/features/profanity.rs` вынесены в `src/features/profanity_rules.toml`, окно `FragmentRun` переведено с `O(k^2)` на инкрементальный суффиксный проход `O(k)`, добавлены корпус русских лемм, `proptest` (мат, UTF-16 entities, HTML-чанкинг) и детерминированный golden-тест рендера + шрифт `NotoSansMath-Regular.ttf` в `Dockerfile`.
- Обновлены `compose.prod.yml` (read-only `./config:/etc/slovobot:ro`, `stop_grace_period: 50s`, новые env), `.github/workflows/deploy.yml` (проверка `/readyz` с детекцией `409 Conflict` и автовосстановлением, сохранение и откат `compose.prod.yml.prev` + чистка новых записей `_sqlx_migrations` при откате на старый бинарник), `deploy/backup-postgres.sh` (потоковое шифрование `pg_dump | gzip | age` через `BACKUP_AGE_RECIPIENT` без незашифрованного файла на диске) и `bench/loadgen` (раздельный RPS, `hot_plus_normal`, `quote_media_burst`, Heaps'-law словарь, warm-up/repeats, peak RSS, SLO pass/fail).

## [1.2.1] - 2026-12-13

### Для пользователей

- Бот больше не обнуляет серию в вызове «Без мата» за обычные слова вроде «Себастьян», «подебатировать», «себорея» и «Хулио».
- Убрали упоминания через @ в сообщениях «Без мата» и /toxic, чтобы бот не дергал участников лишними пингами.
- Команда /changelog и рассылка обновлений теперь написаны простым языком и без обрывов текста.
- Длинные списки команд в /help и /service в группах сворачиваются, чтобы не занимать весь экран.
- Сброс пауз через /cooldown reset сразу снимает старые таймеры, а в конце анекдотов вместо лишней точки появилась аккуратная стрелка на оригинал.

### Для разработчиков

- В `src/features/profanity.rs` добавлена функция `detect_profanity` с возвратом `rule_id` и логированием сработавшего правила, закрыты подтвержденные ложные срабатывания (включая латинские и hex/git-хеши) и пропуски (`въебать`, `манда`), удален личный ник из `SAFE_STEMS`.
- В `src/bot/handlers/` и `src/db/archive.rs` удалены `format_user_label`, `user_mention` и `UserRow::mention_label`: все уведомления «Без мата», `/toxic` и `/me` переведены на безопасные отображаемые имена без `@`-упоминаний.
- В `src/bot/releases.rs` добавлен разбор раздела `### Для пользователей` для `/changelog` и авто-рассылок, исправлен разбор Markdown-ссылок в `push_inline`, убрана обрезка на 120 символах до разбора разметки, добавлена фильтрация версий `<= CARGO_PKG_VERSION` и CI-тесты.
- В `CommandCooldowns` добавлена немедленная очистка кешей таймеров (`clear_chat`, `clear_command`, `clear_user`) при `/cooldown reset` и `invalidate_chat_caches`.
- Групповые `/help` и `/service` переведены на `send_html_with_collapse_title`; ссылка источника в `format_anekdot_html` заменена с точки на `↗`; лимит `ThrottleLimits::messages_per_min_channel_or_supergroup` поднят с заниженного дефолта `teloxide` (`10`) до `18`.

## [1.2.0] - 2026-12-13

### Для пользователей

- Админы теперь могут ограничивать частоту команд в чате через /cooldown, чтобы бот не спамил по запросу.
- Можно задать отдельную паузу для любой команды (например, /cooldown anek 30) или для конкретного участника.
- Если вызвать команду слишком рано, бот коротко подскажет, сколько осталось ждать, и сам удалит подсказку через пару секунд.
- Ошибочный вызов (например, /q без ответа на сообщение) не тратит паузу и не мешает остальным.

### Добавлено

- Настраиваемые кулдауны команд (`/cooldown`, алиасы `/cd`, `/кулдаун`) с личным лимитом на участника и общим лимитом на чат (миграция `0015`). По умолчанию кулдауны выключены (`0`), администраторы включают их для своей группы или глобально через раздел `[cooldowns]` в `config.toml`.
- Поддержка лимитов на отдельные команды (пары `/gif` и `/gfi`, `/sfi` и `/sif`, `/help` и `/commands` делят общий слот) и персональных лимитов для участников текущего чата через `@ник` или ответом на сообщение.
- Опциональные `TELEGRAM_API_URL` (`telegram.api_url`) и `ANEKDOT_BASE_URL` (`storage.anekdot_base_url`) для запуска бота против локального Bot API или тестовой заглушки.
- Изолированный нагрузочный стенд [compose.loadtest.yml](compose.loadtest.yml), автономный генератор нагрузки `bench/loadgen`, безопасный read-only скрипт снимка PostgreSQL [deploy/db-size-snapshot.sql](deploy/db-size-snapshot.sql) и отчет с прогнозом диска [docs/LOADTEST_REPORT.md](docs/LOADTEST_REPORT.md).

### Изменено

- Кулдаун команды списывается только после проверки ее условий. Ошибочный `/q` без ответа, отключенный `/gif`, ненастроенный `/ia` или отказ по правам не расходуют паузу и не блокируют чат.
- Уведомление о кулдауне приходит отдельным сообщением без реплая и без `@`-упоминания, автоматически удаляется через `notice_delete_secs` (по умолчанию 5 секунд), а повторные попытки в том же окне бот молча игнорирует.
- Ключи в `[cooldowns.commands]` нормализуются по алиасам и проверяются при старте бота.

## [1.1.1] - 2026-12-13

### Для пользователей

- В уведомлениях о репутации больше нет лишних упоминаний через @.
- Пауза между оценками репутации сократилась с 2 минут до 15 секунд за один балл.
- Команда /top теперь показывает компактный список из 20 частых слов, а правки сообщений сразу обновляют статистику.
- Длинные ответы бота аккуратно сворачиваются в раскрываемую цитату, чтобы не засорять чат.
- Стикеры цитат в стиле «Стекло» стали ровнее и лучше читаются на светлых темах.

### Изменено

- В уведомлениях об изменении репутации больше нет `@`-упоминаний ни для отправителя, ни для получателя. Команда `/rating_mute` убрана.
- Базовая пауза между оценками репутации снижена с 2 минут до 15 секунд и растет линейно по числу очков (15 секунд за 1 очко, 45 секунд за 3, 2 минуты 30 секунд за 10). В подсказке о паузе выводятся точные минуты и секунды.
- `/top` показывает 20 частых слов вместо 100 в группах и в личном чате.
- Автоматическое сворачивание длинных ответов в раскрываемую цитату срабатывает с 250 символов или 6 строк. Пороги можно изменить или отключить нулем через `collapse_max_chars` и `collapse_max_lines` в разделе `[telegram]`.
- Обновлена геометрия цитат в стиле `glass`. Появился сглаженный хвостик пузыря и более плотная матовая подложка без светлого ореола на светлых темах, а внутренние акцентные полосы повторяют радиус пузыря.

### Исправлено

- Статистика слов `/me` и `/top` учитывает только обычные сообщения участников в группах. Пересылки и личная переписка с ботом больше не попадают в подсчет, а правки групповых сообщений обновляют частоты слов без двойного учета. При запуске бот один раз пересчитывает таблицы слов по архиву (миграция `0014`).
- Токенизатор слов больше не захватывает ссылки и упоминания в скобках или кавычках.
- Детектор «Без мата» распознает диакритику (включая `ä`, `á` и комбинируемые акценты), латинский и кириллический литспик с цифрами `0`–`9` и маскировку через `3.14`/`3,14` без ложных срабатываний на обычных словах.
- Отказ оценки по реакции больше не отправляется ответом на чужое сообщение, а метрика `rep_changes_total` считает только примененные изменения репутации.
- Очистка служебных уведомлений, рассылка релизов при миграции супергруппы и импорт стикерпаков больше не блокируют рендер цитат и не зацикливаются на постоянных ошибках Telegram.

## [1.1.0] - 2026-12-12

### Добавлено

- Длинные ответы команд сворачиваются в раскрываемую цитату, если в них больше 10 строк или 600 символов: анекдоты, топы, рейтинги, статистика, таблица «Без мата» и ченджлог. Остальные ответы бот показывает целиком.
- Админы могут включить в чате хардкор-режим «Без мата» командой `/nofuck_hardcore`. В нем серию прерывает и мат, дописанный правкой после старта, даже если само сообщение отправлено раньше. По умолчанию режим выключен.
- Настройка `cooldown_per_target` в разделе `[reputation]` считает паузу отдельно для каждого получателя: после оценки одного участника можно сразу оценить другого. По умолчанию выключена.
- Настройка `gif_approval_score` в разделе `[storage]` задает минимальную сумму голосов, с которой GIF переходит из `/gfi` в `/gif`. По умолчанию хватает +1.
- Настройка `gif_batch_cleanup_secs` в разделе `[telegram]` через заданное число секунд удаляет из серии `/gif` или `/gfi` гифки без ответов и реакций. Для этого бот должен быть администратором. По умолчанию выключена.
- Предложить идею, сообщить об ошибке или задать вопрос можно через формы в GitHub Issues.

### Изменено

- Репутацию меняют `+`, `-`, настроенные слова и эмодзи, реакции и оценки `N/10` от `-10/10` до `10/10`. Голое число вроде `5` больше не считается оценкой, а `1/10` и `-1/10` работают как `+` и `-`.
- Репутация получателя не опускается ниже нуля: оценка, после которой баланс стал бы отрицательным, не засчитывается.
- Уведомление об оценке приходит отдельным сообщением, без ответа на голос и без упоминания того, кто оценил. В нем начало оцененного сообщения (до 200 символов и 4 строк) и, где Telegram это позволяет, ссылка «к сообщению».
- В посте о релизе теперь весь список изменений версии, а не первые пять пунктов.

### Исправлено

- Картинка, отправленная файлом, больше не дублируется в цитате карточкой документа, даже если у нее есть миниатюра Telegram.
- Серию «Без мата» больше не прерывают пересылки и сообщения, отправленные до ее начала. Правка такого старого сообщения засчитывается только в хардкор-режиме.
- GIF и стикеры, скрытые минусами, больше не возвращаются на голосование после одного плюса: статус считается по сумме голосов. Статусы, сохраненные с этой ошибкой, бот исправляет при запуске.

## [1.0.7] - 2026-12-11

- Картинка-файл в цитате больше не дублируется: когда изображение отрисовано как медиа, карточка документа скрыта; если показывается миниатюра-превью, карточка с именем файла остается.

## [1.0.6] - 2026-12-11

- Тексты справки и ответы о рассылке можно переопределить в разделе `[messages]` файла конфигурации.

- Оценки `+1` и `-1` не тратят репутацию отправителя. Бот списывает очки только за оценки от двух очков в любую сторону.

## [1.0.5] - 2026-12-11

- `--version` и `--healthcheck` работают, даже если в соседних аргументах попались байты вне UTF-8.
- Тест ограничения длины названия пака больше не выводит само название при падении.

## [1.0.4] - 2026-12-11

- `/changelog_post` переключает рассылку в группе. После команды бот пишет, включена она или выключена.
- `/changelog_status` показывает состояние рассылки. Обе команды есть в `/service`.
- Повторная доставка той же команды Telegram больше не переключает рассылку второй раз.
- В посте о релизе теперь есть номер версии, короткий список изменений и ссылки на релиз и весь ченджлог.

## [1.0.3] - 2026-12-11

### Добавлено

- `/changelog` показывает два последних релиза. Служебные команды и настройки собраны в `/service`.
- Админы могут подписать группу на посты о релизах. Бот публикует их после обновления.
- В цитатах появились превью JPEG, PNG и WebP, отправленных файлом, обложки аудио и миниатюры документов.

### Изменено

- В каждой теме бот заменяет предыдущий отчет о репутации, токсике, голосовании за медиа или вызове «Без мата».
- В цитате из нескольких сообщений все баблы теперь шириной с самый широкий.
- Пассивно корона токсика меняется только после списания репутации. Ответ «Токсик» по-прежнему передает ее вручную.

### Исправлено

- Настроенные эмодзи учитываются и в реакциях Telegram, если бот администратор группы.
- `3/10` и `-3/10` меняют репутацию на три очка. Столько же списывается у отправителя, а пауза до следующей оценки растет втрое. То же правило действует для остальных многоочковых оценок.
- Ограничены размер загрузок, память на декодирование и превью, а также число одновременных рендеров. Если превью недоступно, в цитате остается карточка файла.

## [1.0.2] - 2026-12-10

- Переписал русские ответы и подсказки для репутации, цитат, стикерпаков и голосования за медиа.
- Если анекдот от нейросети недоступен, бот предлагает `/anek`. При временном сбое пишет, что произошло.
- Привел числа, длительности и шансы смены токсика к русскому формату.

## [1.0.1] - 2026-12-10

- Если один триггер настроен и на плюс, и на минус, бот выбирает `+1` или `-1` с равной вероятностью.

## [1.0.0] - 2026-12-10

### Добавлено

- `/anek` и `/анек` принимают выпуск дня, недели, месяца, года, архив или тему. Миграция `0007` оставляет прежние анекдоты в случайной выдаче. У каждой категории своя очередь, а поиск по теме пропускает истории и другие форматы.
- «Без мата» распознает транслит, подмену букв, маски и мат, разбитый на части. Фрагменты внутри исключенных Telegram-сущностей не склеиваются с соседним текстом.
- `/livez` показывает, жив ли процесс. `/readyz` проверяет готовность бота и PostgreSQL и отвечает `503` при остановке.
- Prometheus показывает время обработки команд, записи сообщений и рендера цитат, ошибки Telegram, включая `429`, размеры кешей и результаты запросов к внешним сервисам. `anek_searches` показывает число кешированных поисков.
- Бот может отправлять трейсы по OTLP/HTTP JSON через Alloy в Tempo. По идентификатору трейса в JSON-логе запрос можно найти в Loki.

### Изменено

- Убрал `/hot` и `/rule`. В репутации по умолчанию остались `+` и `-`. Свои триггеры админы добавляют через `/rating_commands`.
- Упростил настройки цитат и управление стикерпаками. В личке бот собирает пересылки в одну цитату до шести секунд.
- Разнес обработку обновлений, команды цитат и рендер по модулям. В крейте запрещен `unsafe`.

### Исправлено

- Поправил род и склонения в ответах на голосование за гифки и стикеры, в `/me` и `/qpack link`.
- Метрика RSS читает записи Linux auxiliary vector порциями фиксированного размера, пока ищет размер страницы памяти.

## [0.3.0] - 2026-12-10

- По `my_chat_member` бот отслеживает, состоит ли в чате и есть ли у него права админа. При удалении сбрасывает кеши чата, при возвращении загружает активные серии «Без мата». Миграция `0005` добавляет время правки сообщения и состояние бота в группе.
- После `edited_message` команда `/q` берет исправленный текст и форматирование. «Без мата» проверяет правку, счетчики сообщений учитывают исходное сообщение один раз.
- Если Twemoji временно недоступен, бот пробует загрузить эмодзи при следующем запросе.
- При деплое резервное копирование PostgreSQL получает отдельный stdin. Скрипт бэкапа больше не забирает остаток SSH-команд.
- Описал совместимость версии 1.0 и проверку восстановления PostgreSQL. Обновил инструкции и дорожную карту.

## [0.2.1] - 2026-12-09

- Продакшен-образ переехал с `distroless/cc-debian13:nonroot` на `distroless/static-debian13:nonroot`. Статическая сборка с musl и `mimalloc` для `amd64` и `arm64` убрала `libc6` с `CVE-2026-136270`. Размер образа снизился с 87,5 до примерно 40 МБ.
- `TELEGRAM_PROXY` применяется только к Bot API. Twemoji, `anekdot.ru` и запросы к LLM идут напрямую или через общие `HTTPS_PROXY` и `NO_PROXY`.

## [0.2.0] - 2026-12-09

### Цитаты и стикеры

- Добавил стили `glass` и `classic`, фоны `aurora`, `mesh` и `doodle`. Выделенную часть сообщения можно показать в рамке, обычным текстом или скрыть (`framed`, `plain`, `off`). Сохраняются UTF-16-сущности и кастомные эмодзи.
- В цитатах появились карточки опросов, голосовых, аудио, видеокружков, контактов, геолокаций, документов, розыгрышей, историй и сервисных событий. Альбомы из 2–10 элементов собираются в сетку с отметкой `+N` для остальных. В форумах отображается тема. Эти изменения использует миграция `0004`.
- `/q t` оставляет текст, `/q s` собирает картинку `1080×1920` для Stories. `/qtop` считает, сколько раз отправили стикер или пак за выбранный период. `/qpack link` привязывает пак бота, восстанавливая привязку при недоступном владельце, а `/qpack import` копирует до 120 статических стикеров из внешнего пака за одно действие.
- Админы могут через `/qs` сохранить статический стикер, фото, JPEG или PNG, отправленный файлом, либо цитату и задать до 20 эмодзи. У лимита Telegram в 120 стикеров бот предлагает удалить лишнее через `/qd` или явно завести новый пак.
- Пак можно выбрать или переименовать через `/qpack`, стикер переместить через `/qpos`. Бот сверяет число стикеров с `getStickerSet` и публикует команды пака в меню админов. Миграция `0003` сохраняет паки, историю и настройки при переходе из группы в супергруппу. Поддержаны анонимные админы и паки с недоступным владельцем.
- Починил поиск одного ответа через `/q r`, границы общей темы в `/q N`, сбор пересылок в личке и параллельное создание паков из `/qs`.

### База, рендер и сеть

- Пул медиа по умолчанию отдельный для каждого чата (`MEDIA_POOL_SCOPE=chat`). Миграция `0002` добавляет уникальный ключ по чату и файлу.
- Запись сообщения и аналитики идет одной транзакцией с `synchronous_commit=off`, повтор Telegram не увеличивает счетчики. В PostgreSQL 19 настроены `io_method=worker`, `wal_compression=zstd`, `fillfactor` и лимит 512 МБ. Контейнер работает с файловой системой только для чтения и `tmpfs` для временных файлов и сокетов.
- `/hot` собирает ветку ответов рекурсивным запросом. Анекдоты используют LRU и пакетную запись через `UNNEST`, случайная выборка медиа опирается на индекс `rand_key`.
- Рендер цитат использует пул `(FontSystem, SwashCache)` без общей блокировки, SIMD-обрезку и масштабирование через `fast_image_resize`, таблицы для альфа-канала и разные настройки WebP для фото и текста. Аватары и эмодзи кешируются уже уменьшенными, кеш в памяти ограничен 24 МиБ. Данные для баблов загружаются пачками.
- Бот ограничивает исходящие запросы в Telegram через `Throttle`, разбивает длинный HTML по UTF-16 и показывает `ChatAction` для тяжелых команд. На остановку отведено 30 секунд. Бот успевает обработать пересылки в личке и раз в сутки чистит старые записи `bot_sent_media` и дисковый кеш.
- Перешел на `mimalloc`, настроил HTTP/2 и пулы соединений в `reqwest`. Добавил кеши метаданных чатов и пользователей, серий «Без мата», триггеров, токсиков и рейтингов активности. Сократил аллокации при разборе текста и анекдотов.
- `/rule` работает только в личке. `TELEGRAM_PROXY` применяется только к Bot API. TLS перевел с `ring` на `aws-lc-rs` с поддержкой `X25519MLKEM768`, обновил `toml` до `1.2`, `sha2` до `0.11`.

### Безопасность и выпуск

- Админские команды закрываются при ошибке проверки прав. Кнопки `/qsettings` проверяют исходный чат. `/qs` работает в группах, запасная проверка `BOT_OWNER_USER_ID` ограничена админами чата и владельцем бота. Сырые ошибки внешних сервисов из публичных ответов убрал.
- Ограничил размер потоковых загрузок, число задач декодирования, размеры холста и области обрезки аватаров и медиа.
- Скрываю секреты из `Debug` для Telegram, PostgreSQL и LLM. Отключил редиректы для LLM, ужесточил проверку loopback для метрик и здоровья, обработку симлинков в `/rule`, лимиты запросов «Без мата» и скрипт бэкапа.
- Продакшен-образ переехал с `debian:trixie-slim` на `distroless/cc-debian13:nonroot`. `cargo-auditable` записывает зависимости в ELF, BuildKit кеширует `/build/target`. В образе 10 шрифтов (4,1 МБ), каталог задает `FONT_DIR`.
- GitHub Actions закреплены по SHA, базовые образы по digest. Образы собираются на нативных `amd64` и `arm64`. Добавил `actionlint`, ShellCheck, Hadolint, Trivy для конфигурации и образов, BetterLeaks, `cargo-audit`, `cargo-deny`, OSV-Scanner, CodeQL и Semgrep. На каждую архитектуру выпускается CycloneDX SBOM. Деплой запускается вручную по релизу, сканирование повторяется ежедневно.
- Добавил лицензию, `SECURITY.md`, ченджлог, справку для пользователей и админов, дорожную карту и редактируемые схемы draw.io.

## [0.1.0] - 2026-12-06

- Первый Словобот на Rust и PostgreSQL 17. В одном боте статистика, репутация, токсик, «Без мата», анекдоты, пул медиа и нативный рендер цитат QuotLy.
