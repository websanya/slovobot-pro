# Руководство администратора slovobot-pro

Документ покрывает две зоны ответственности: управление ботом внутри Telegram-чатов и эксплуатацию сервиса на сервере (конфигурация, защищенный CD, бэкапы и мониторинг).

![Права администратора и контур деплоя](diagrams/04-admin-deploy-and-security.png)

## Часть 1. Администрирование в Telegram

### Подключение бота к группе

Перед добавлением бота в группу откройте `@BotFather`, выполните `/setprivacy`, выберите бота и переведите режим в `Disable`. Без этого Telegram не передает боту обычные сообщения участников, из-за чего остановятся статистика `/stat`, `/me`, `/top`, сбор тредов `/🔥`, склейка цитат `/q N`, пул гифок и проверка `/nofuck_challenge`.

Альтернативный вариант без смены Group Privacy заключается в том, чтобы выдать боту права администратора в группе. Для базовой работы достаточно обычного статуса без лишних разрешений, но для чтения ролей и стабильной отправки сообщений в закрытые темы права админа упрощают жизнь.

В супергруппах с темами Forum дополнительная настройка не нужна: бот сохраняет `message_thread_id` и автоматически переходит на общий поток, если Telegram отвергает устаревший идентификатор темы General.

### Модель проверки прав

Все привилегированные команды в группах работают по принципу fail-closed:
- при ошибке запроса `getChatMember` в Telegram API бот всегда отказывает в действии;
- сообщения от имени связанного канала (`msg.from` отсутствует) отклоняются;
- анонимный администратор группы проходит проверку только тогда, когда `sender_chat.id` точно совпадает с текущим `chat_id`;
- нажатия на inline-кнопки `/qsettings` и `/qpack` проверяют совпадение `chat_id` и заново подтверждают статус владельца или администратора через `getChatMember`. Пересланная из другого чата клавиатура не сработает.

### Команды администратора группы

#### Уведомления о репутации (`/rating_switch`)

Переключает публикацию сообщений бота о каждом начислении или снятии репутации в чате. При выключенных уведомлениях сам подсчет баллов, списание и прогрессивный кулдаун продолжают работать в фоне, а актуальную таблицу всегда видно через `/rating`.

#### Настройка триггеров репутации (`/rating_commands`)

Без аргументов команда доступна всем и просто выводит списки слов и эмодзи. Изменение и сброс разрешены только администраторам. При первом редактировании бот копирует базовые списки в персональную конфигурацию чата и далее работает с ней.

Доступные формы команды (знак `+` или `-` и действие `set`/`add`/`remove` можно менять местами, несколько значений разделяются запятой):

```text
/rating_commands + add кайф, годно, красава
/rating_commands - add душнила
/rating_commands + set +, база, спасибо
/rating_commands - remove баян
/rating_commands emoji + add 🏆, 🎯
/rating_commands emoji + set 👍, 🔥, ❤️
/rating_commands emoji - remove 🤮
/rating_commands reset +
/rating_commands reset -
/rating_commands reset
```

Команда `reset` без знака полностью возвращает чат к системным спискам по умолчанию.

#### Отключение гифок (`/gif_off`)

Работает как переключатель (вкл/выкл) для команд `/gif` и `/gfi` в текущем чате. На индексацию новых стикеров и команды `/sfi` и `/sif` этот флаг не влияет.

#### Управление стикерпаками чата (`/qs`, `/qd`, `/qpos`, `/qpack`)

Все операции со стикерпаками группы доступны только администраторам (в меню команд Telegram они показываются в области `AllChatAdministrators`):
- `/qs [эмодзи]` ответом на статический стикер, фото, `JPEG`/`PNG` документ или обычное сообщение добавляет стикер в активный стикерпак группы (до 20 эмодзи). При создании пака владельцем в Telegram становится администратор, вызвавший команду.
- При достижении лимита `120/120` (проверяется по фактическому ответу `getStickerSet`, чтобы счетчик не расходился после ручных правок через `@Stickers`) бот не открывает новый том автоматически. Он присылает предупреждение с подсказкой почистить пак через `/qd` и кнопкой явного создания следующего пака (`#2`, `#3` и так далее).
- `/qd` ответом на стикер из любого пака текущей группы (включая старые неактивные тома) удаляет стикер через `deleteStickerFromSet` и синхронизирует счетчик. Если удален последний стикер, Telegram удаляет пустой пак, и бот помечает его удаленным.
- `/qpos <номер>` ответом на стикер из пака чата перемещает его на позицию `1..120` через `setStickerPositionInSet`.
- `/qpack` (или `/qpack list`) выводит список всех стикерпаков чата с номерами `#1..#N`, счетчиками `N/120`, ссылками и кнопками быстрого переключения.
- `/qpack rename [#N] <новое название>` меняет отображаемое название стикерпака через `setStickerSetTitle` (`1..64` символа; короткая URL-ссылка `*_by_<bot>` в Telegram неизменяема). Без `#N` команда переименовывает пак из стикера, на который вы ответили, либо текущий активный пак.
- `/qpack use <номер>` переключает активный стикерпак для `/qs` (например, чтобы вернуться в `#1` после чистки `/qd`).
- `/qpack new [название]` ответом на первый стикер, фото или сообщение создает новый том (Telegram запрещает создавать пустые стикерпаки без хотя бы одного стикера).

Все паки и настройки чата привязаны к неизменяемому `chat_id`, поэтому переименование группы не ломает привязку. При апгрейде обычной группы в супергруппу бот перехватывает системные события `migrate_to_chat_id` и `migrate_from_chat_id` и атомарно переносит стикерпаки, настройки, аналитику, рейтинг, пул медиа и участников на новый `chat_id` в одной транзакции PostgreSQL.

Если аккаунт владельца существующего пака удален или заблокировал бота, Telegram перестает принимать `addStickerToSet` для этого пака (API смены владельца в Telegram нет). При этом `/qd`, `/qpos` и `/qpack rename` продолжают работать, а бот предлагает кнопкой открыть следующий том уже от имени текущего администратора.

#### Настройки цитат группы (`/qsettings`)

Открывает меню с восемью кнопками, задающими поведение `/q` и `/qs` по умолчанию для всего чата:
- формат выдачи (`Стикер WebP` или `Картинка PNG`);
- масштаб рендера (`1x`, `2x`, `3x`);
- включение плашки ответа (`/q r`);
- включение вложенного медиа (`/q m`);
- умная обрезка медиа (`/q c`);
- отображение бейджа роли администратора/владельца (роль берется из `custom_title` или дефолтного «админ»/«владелец» и кэшируется на 10 минут);
- эмодзи по умолчанию для новых стикеров `/qs` (цикл по `💜`, `💬`, `🔥`, `😂`, `⭐`, `🗿`);
- сброс настроек к значениям по умолчанию.

#### Резервный владелец стикерпаков (`BOT_OWNER_USER_ID`)

Если задать переменную `BOT_OWNER_USER_ID`, бот использует этот ID как запасного владельца при создании нового стикерпака командой `/qs` или `/qpack new`, когда у вызывающего администратора не открыт ЛС с ботом или команда отправлена от имени анонимного администратора (`1087968824`).

---

## Часть 2. Развертывание и эксплуатация сервера

![Архитектура сервисов и сетей](diagrams/01-architecture.png)

### Конфигурация: `config.toml` и переменные окружения

Бот загружает настройки в таком порядке: сначала файл из `CONFIG_PATH`, если переменная не задана, то локальный `config.toml` (при наличии), иначе встроенные значения по умолчанию. Затем переменные окружения перекрывают поля конфига. Шаблоны лежат в [config.example.toml](../config.example.toml) и [.env.example](../.env.example).

| Переменная окружения | Секция `config.toml` | По умолчанию | Назначение и ограничения |
| :--- | :--- | :--- | :--- |
| `TELOXIDE_TOKEN` (или `SLOVOBOT_TELEGRAM_TOKEN`) | `telegram.token` | пусто (обязательно) | Токен бота от `@BotFather` |
| `TELEGRAM_PROXY` | `telegram.proxy_url` | не задан | Прокси `http://`, `https://`, `socks5://` или `socks5h://` для Telegram, HTTP и LLM |
| `BOT_OWNER_USER_ID` | `telegram.owner_user_id` | не задан | Резервный владелец паков `/qs` (только для админов чата и владельца) |
| `DATABASE_URL` | `database.url` | пусто (обязательно) | Строка подключения к PostgreSQL 19 (в пароле лучше избегать `@ : / ? # %`) |
| `DB_MAX_CONNECTIONS` | `database.max_connections` | `16` | Размер пула соединений `sqlx` (`acquire_timeout_secs = 5`) |
| `LOG_FORMAT` | `observability.log_format` | `json` | Формат логов в `stdout`: `json` (для Loki/Grafana) или `pretty` |
| `RUST_LOG` | фильтр tracing | `info,slovobot_pro=info` | Уровень логирования по крейтам |
| `METRICS_BIND` | `observability.metrics_bind` | `127.0.0.1:9095` | Адрес HTTP-сервера `/healthz` и `/metrics`; пустая строка отключает сервер |
| `CACHE_DIR` | `storage.cache_dir` | `/var/lib/slovobot/cache` | Дисковый кэш сырых аватаров (TTL 24ч), Twemoji и Custom Emoji (RAM <= 24 МБ; суточная автоочистка файлов > 30д и `bot_sent_media` > 14д) |
| `FONT_DIR` | переменная среды | `/usr/share/fonts/slovobot` | Каталог с 10 отобранными статическими TTF-шрифтами (4,1 МБ) в Distroless-образе |
| `RULE_AUDIO_DIR` | `storage.rule_audio_dir` | не задан | Каталог с `.mp3`/`.ogg`/`.m4a` для `/rule` (симлинки и подкаталоги отклоняются); без него команда выключена |
| `TWEMOJI_BASE_URL` | `storage.twemoji_base_url` | `jsDelivr jdecked/twemoji` | Источник PNG 72x72 для эмодзи в цитатах (для офлайн-тестов: `TWEMOJI_OFFLINE=1`) |
| `MEDIA_POOL_SCOPE` | `storage.media_pool_scope` | `chat` | Изоляция пула медиа: `chat` (отдельно на группу) или `global` (общий пул) |
| `LLM_BASE_URL` | `llm.base_url` | `https://api.openai.com/v1` | OpenAI-совместимый endpoint (`/chat/completions`); HTTP-редиректы отключены |
| `LLM_API_KEY` | `llm.api_key` | пусто | Bearer-ключ для `/ia` (для loopback-хостов `127.0.0.1`/`localhost`/`::1` ключ не обязателен) |
| `LLM_MODEL` | `llm.model` | `gpt-4o-mini` | Имя модели (`timeout_secs = 25`, `user_cooldown_secs = 30`) |

Дополнительные игровые и рендер-параметры настраиваются через `config.toml` (валидируются при старте):
- `[reputation]`: `max_delta = 10` (`1..=100`), `negative_self_cost_multiplier = 1.0`, `allow_negative_self_balance = true`, `base_cooldown_secs = 120`, `cooldown_exponent = 1.6`.
- `[toxic]`: вероятности в базисных пунктах (`10000 = 100%`): `backfire_bps = 1500` (15%), `contagion_bps = 1000` (10%), `knockoff_bps = 100` (1%), `nomination_cooldown_secs = 60`.
- `[quotes]`: `max_messages = 10` (`1..=20`), `dm_forward_debounce_ms = 650`, `default_scale = 2.0` (`1.0..=4.0`), `max_render_workers = 2`.
- `[analytics]`: `min_word_len = 4`.

### Первичная подготовка VPS

На целевом сервере не нужны компилятор Rust и исходники: [compose.prod.yml](../compose.prod.yml) тянет готовый multi-arch Distroless-образ (`gcr.io/distroless/cc-debian13:nonroot`, 87,5 МБ, `linux/amd64` или `linux/arm64`, `cargo-auditable` SBOM внутри ELF) из GHCR по неизменяемому `@sha256` дайджесту. Контейнер `postgres:19-alpine` работает в режиме `read_only: true` с `tmpfs` на `/tmp` и `/var/run/postgresql` и преднастроен под `512m` cgroup (`io_method=worker`, `wal_compression=zstd`, `shared_buffers=128MB`, `max_connections=32`).

1. Создайте каталог деплоя (по умолчанию `/opt/slovobot-pro`) и файл `.env` с правами `chmod 600 .env`, скопировав поля из [.env.example](../.env.example).
2. Задайте надежный `POSTGRES_PASSWORD` (только URL-безопасные ASCII-символы) и рабочий `TELOXIDE_TOKEN`.
3. Настройте отдельного системного пользователя с правом запуска `docker` и ограниченным SSH-ключом деплоя.

Важная деталь PostgreSQL 19: начиная с PG 18 официальный Docker-образ использует `PGDATA=/var/lib/postgresql/19/docker`, поэтому в Compose монтируется `pgdata:/var/lib/postgresql`, а не `/var/lib/postgresql/data`. Если сервер ранее работал на PostgreSQL 17, сначала снимите логический дамп через `deploy/backup-postgres.sh`, поднимите чистый том для PG 19 и восстановите базу из дампа.

### Настройка ручного релизного CD в GitHub

Деплой выполняется вручную через workflow [deploy.yml](../.github/workflows/deploy.yml) только по уже опубликованному SemVer-релизу `vX.Y.Z`.

В настройках GitHub-репозитория выполните три шага:
1. Создайте Environment с именем `production`, включите Required reviewers (добавьте себя) и ограничьте деплой только тегами `v*`.
2. В секретах Environment `production` добавьте обязательные `VPS_HOST`, `VPS_USER`, `VPS_SSH_KEY`, `VPS_KNOWN_HOSTS` (получить через `ssh-keyscan -H <host>`) и при необходимости `VPS_PORT` (по умолчанию `22`) и `GHCR_READ_TOKEN` (PAT с правом `read:packages`, пока репозиторий приватный).
3. Если каталог на сервере отличается от `/opt/slovobot-pro`, задайте переменную Environment `VPS_DEPLOY_DIR` (формат строго `/path/to/dir`).

Порядок выкладки нового релиза:
1. Обновите [CHANGELOG.md](../CHANGELOG.md) и запушьте тег `git tag v0.1.0 && git push origin v0.1.0`.
2. Дождитесь зеленого прогона `CI`: он соберет `amd64` и `arm64`, сольет multi-arch OCI-индекс в GHCR, приложит SBOM обеих архитектур, `IMAGE_DIGEST.txt` и `SHA256SUMS.txt` к GitHub Release.
3. Откройте Actions -> `Deploy Release` -> `Run workflow`, введите `v0.1.0` и подтвердите деплой в Environment `production`.

Перед переключением `deploy.yml` заново сканирует точный digest через Trivy, делает дамп БД на VPS, останавливает старый контейнер `bot` (чтобы избежать `409 Conflict` от Telegram при двух одновременно работающих поллерах), запускает новый образ и проверяет `http://127.0.0.1:9095/healthz`. Если проба не отвечает за 45 секунд, скрипт автоматически откатывает контейнер на прошлый дайджест из `.last_good_image`.

### Бэкапы PostgreSQL 19

Скрипт [deploy/backup-postgres.sh](../deploy/backup-postgres.sh) берет `POSTGRES_USER` и `POSTGRES_DB` прямо из запущенного контейнера `postgres`, делает `pg_dump --format=plain --no-owner --no-privileges | gzip -9`, проверяет целостность архива через `gzip -t`, выставляет права `chmod 600` и удаляет дампы старше `RETENTION_DAYS` (по умолчанию 7 дней).

Пример запуска по cron раз в сутки:

```bash
COMPOSE_FILE=/opt/slovobot-pro/compose.prod.yml \
BACKUP_DIR=/var/backups/slovobot \
RETENTION_DAYS=14 \
/opt/slovobot-pro/deploy/backup-postgres.sh
```

Восстановление из архива:

```bash
gunzip -c /var/backups/slovobot/slovobot-YYYYMMDDTHHMMSSZ.sql.gz \
  | docker compose -f compose.prod.yml exec -T postgres \
    sh -c 'exec psql -U "$POSTGRES_USER" -d "$POSTGRES_DB"'
```

### Мониторинг, healthcheck и graceful shutdown

Внутренний HTTP-сервер слушает `127.0.0.1:9095` на хосте (наружу порт не публикуется) и отдает два маршрута:
- `GET /healthz`: выполняет `SELECT 1` в PostgreSQL с таймаутом 2 секунды, возвращает `200 OK` (`{"status":"ok"}`) или `503 Service Unavailable`. Эту же точку дергает встроенный Docker `HEALTHCHECK` (`slovobot-pro --healthcheck`), поэтому `curl` в runtime-образе не нужен.
- `GET /metrics`: экспортирует 13 метрик в формате Prometheus: `slovobot_updates_total`, `slovobot_commands_total`, `slovobot_messages_archived_total`, `slovobot_rep_changes_total`, `slovobot_toxic_events_total`, `slovobot_nofuck_violations_total`, `slovobot_quotes_rendered_total`, `slovobot_quotes_failed_total`, `slovobot_quote_render_duration_ms_sum`, `slovobot_llm_requests_total`, `slovobot_llm_errors_total`, `slovobot_db_pool_connections`, `slovobot_db_pool_idle`.

При остановке контейнера (`docker compose stop bot`) процесс перехватывает `SIGTERM` и `SIGINT`, останавливает прием новых апдейтов через `Dispatcher::shutdown_token()`, сбрасывает накопленные батчи пересылок ЛС (до 10 секунд), дожидается завершения фоновых задач `TaskTracker` (до 20 секунд), мягко дренирует HTTP-сервер (до 3 секунд) и закрывает пул PostgreSQL. В Compose задан `stop_grace_period: 30s`.

### Диагностика типовых сбоев

- Бот отвечает только на команды, но не видит обычные сообщения и не строит `/stat` и `/top`: не отключен Group Privacy в `@BotFather` (`/setprivacy -> Disable`) и бот не назначен админом группы.
- Ошибка `409 Conflict: terminated by other getUpdates request`: запущено два экземпляра бота с одним `TELOXIDE_TOKEN` (например локально и на VPS одновременно).
- Контейнер `postgres` падает при старте на существующем томе после обновления с PG 17: смонтирован старый путь `/var/lib/postgresql/data` вместо `/var/lib/postgresql` либо в томе лежат бинарные файлы формата PG 17 (нужен перенос через `pg_dump`).
- Команда `/ia` отвечает, что ИИ-анекдоты не настроены: не задан `LLM_API_KEY` (для удаленного URL ключ обязателен; без ключа принимается только локальный loopback вроде Ollama на `127.0.0.1`).
- Команда `/qs` просит нажать `/start` в ЛС: Telegram запрещает боту создавать стикерпак от имени пользователя, с которым у бота еще не было личного диалога.
