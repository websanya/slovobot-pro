#!/usr/bin/env python3
"""Build editable draw.io diagrams for slovobot-pro documentation.

Supports --build-only and --export-only via drawio_kit.run_build_cli so manual
edits made in Draw.io Desktop are preserved on re-export.
"""

from __future__ import annotations

import os
import sys
from pathlib import Path

for candidate in (
    os.environ.get("DRAWIO_SKILL_SCRIPTS"),
    Path.home() / ".agents/skills/drawio-diagrams/scripts",
    Path.home() / ".claude/skills/drawio-diagrams/scripts",
    Path.home() / ".codex/skills/drawio-diagrams/scripts",
    Path.home() / ".cursor/skills/drawio-diagrams/scripts",
    Path.home() / ".gemini/config/skills/drawio-diagrams/scripts",
    Path.home() / ".gemini/antigravity/skills/drawio-diagrams/scripts",
):
    if candidate and (Path(candidate) / "drawio_kit.py").is_file():
        sys.path.insert(0, str(candidate))
        break

from drawio_kit import DiagramBook, DiagramPage, run_build_cli


def build_page_architecture(presets_file: Path | None) -> DiagramPage:
    """System architecture and incoming message pipeline with zero edge crossings."""
    p = DiagramPage(
        "architecture",
        preset="pastel-technical",
        width=1320,
        height=850,
        presets_override=presets_file,
    )
    p.header(
        "Архитектура slovobot-pro и маршрут сообщения",
        "Distroless Debian 13 (Rust, 87,5 МБ, UID 10001), изолированный PostgreSQL 19 и внешние API",
        eyebrow="SLOVOBOT-PRO: ОБЗОР СИСТЕМЫ",
    )

    # Zones
    p.zone(30, 115, 240, 515, "Telegram", role="zone")
    p.zone(340, 115, 600, 515, "Контейнер bot (Distroless 13, read_only, UID 10001)", role="zone")
    p.zone(985, 115, 305, 295, "Сеть internal (без интернета)", role="zone")
    p.zone(985, 430, 305, 200, "Внешние API (сеть egress)", role="zone")

    # Left: Telegram
    tg_group = p.card(
        50,
        158,
        200,
        118,
        "Группы и форумы",
        ["Сообщения, ответы, медиа", "Команды /stat, /q, /rating", "Поддержка тем Forum"],
        role="purple",
        title_size=15,
        body_size=12,
        padding=12,
    )
    tg_dm = p.card(
        50,
        296,
        200,
        118,
        "Личный чат (ЛС)",
        ["Пересылка 1..10 сообщений", "Сводка /me, /top, /rule", "Настройки /qsettings"],
        role="purple",
        title_size=15,
        body_size=12,
        padding=12,
    )
    tg_api = p.box(
        50,
        454,
        200,
        122,
        ["Telegram Bot API", "TLS 1.3 (aws-lc-rs), HTTP/2", "Опц. HTTP/SOCKS5 прокси", "Throttle<Bot> (teloxide 0.17)"],
        role="purple",
        font_size=12,
        padding=10,
    )

    # Center-left inside bot
    dispatcher = p.box(
        360,
        160,
        215,
        92,
        ["Dispatcher и парсер", "Разбор ASCII, кириллицы", "(/анек, /иа) и эмодзи (/🔥)"],
        role="blue",
        font_size=13,
        bold=True,
        padding=10,
    )
    ingest = p.box(
        360,
        280,
        215,
        104,
        ["Архив и аналитика", "1-RTT multi-CTE (идемпотентно)", "Кэш moka + активный nofuck,", "TaskTracker для тяжелых задач"],
        role="blue",
        font_size=12,
        padding=10,
    )
    obs = p.box(
        360,
        476,
        215,
        124,
        ["Observability и shutdown", "127.0.0.1:9095, mimalloc", "/healthz и /metrics", "SIGTERM drain + flush ЛС (30с)"],
        role="slate",
        font_size=12,
        padding=10,
    )

    # Center-right inside bot: ordered to eliminate all right-corridor edge crossings
    mod_stats = p.box(
        625,
        160,
        295,
        86,
        ["Аналитика и треды", "/stat, /me, /top, /🔥 (24ч)", "Фильтрация корня Forum-тем"],
        role="blue",
        font_size=13,
        padding=10,
    )
    mod_social = p.box(
        625,
        262,
        295,
        86,
        ["Репутация и токсик", "Ответы +/-, -10..10, слова,", "эмодзи, корона, заражение"],
        role="blue",
        font_size=13,
        padding=10,
    )
    mod_quote = p.box(
        625,
        364,
        295,
        120,
        ["Нативный рендер QuotLy", "Пул FontSystem + SwashCache", "tiny-skia + SIMD resize + webp", "10 TTF (4,1 МБ), Semaphore"],
        role="blue",
        font_size=12,
        padding=10,
    )
    mod_fun = p.box(
        625,
        502,
        295,
        98,
        ["Анекдоты и пул медиа", "/anek, /ia (LLM), /rule,", "/gif, /gfi, /sfi, /sif"],
        role="blue",
        font_size=13,
        padding=10,
    )

    # Right column: storage & external (ordered to match modules cleanly with 0 crossings)
    pg = p.box(
        1005,
        160,
        265,
        126,
        ["PostgreSQL 19 (read_only)", "io_method=worker, zstd WAL,", "бессрочный архив, рейтинг,", "токсик, пул медиа, кэш"],
        role="teal",
        shape="cylinder",
        font_size=13,
        padding=10,
    )
    cache_vol = p.box(
        1005,
        306,
        265,
        86,
        ["Кэш (RAM <= 24 МБ + том)", "Аватары (24ч), Twemoji,", "Custom Emoji, GC раз в 24ч"],
        role="teal",
        font_size=13,
        padding=10,
    )
    ext_web = p.box(
        1005,
        468,
        265,
        64,
        ["Twemoji CDN и anekdot.ru", "Потоковый лимит чтения"],
        role="amber",
        font_size=13,
        padding=8,
    )
    ext_llm = p.box(
        1005,
        548,
        265,
        64,
        ["OpenAI-совместимый LLM", "/ia (редиректы отключены)"],
        role="amber",
        font_size=13,
        padding=8,
    )

    # Edges: Telegram column
    p.edge(
        tg_group,
        tg_api,
        kind="purple",
        exit_port=(0.0, 0.5),
        entry_port=(0.0, 0.35),
        points=[(38, 217), (38, 497)],
    )
    p.edge(tg_dm, tg_api, kind="purple", exit_port=(0.5, 1.0), entry_port=(0.5, 0.0))

    # Wide corridor x=270..340 (center x=305) for Telegram <-> Dispatcher
    p.edge(
        tg_api,
        dispatcher,
        kind="purple",
        start="block",
        end="block",
        exit_port=(1.0, 0.45),
        entry_port=(0.0, 0.5),
        points=[(305, 509), (305, 206)],
    )
    p.edge_label(["Апдейты", "и ответы"], 305, 360, side="center", color="#6D28D9", font_size=11, italic=False)

    # Bot internal flow
    p.edge(dispatcher, ingest, kind="blue", exit_port=(0.5, 1.0), entry_port=(0.5, 0.0))

    # Non-crossing fan-out from ingest to 4 modules (corridors x=592, 606)
    p.edge(ingest, mod_stats, kind="blue", exit_port=(1.0, 0.2), entry_port=(0.0, 0.5), points=[(592, 301), (592, 203)])
    p.edge(ingest, mod_social, kind="blue", exit_port=(1.0, 0.4), entry_port=(0.0, 0.5), points=[(606, 322), (606, 305)])
    p.edge(ingest, mod_quote, kind="blue", exit_port=(1.0, 0.65), entry_port=(0.0, 0.5), points=[(606, 348), (606, 424)])
    p.edge(ingest, mod_fun, kind="blue", exit_port=(1.0, 0.85), entry_port=(0.0, 0.5), points=[(592, 368), (592, 551)])

    # Non-crossing storage & external edges (monotonic top-to-bottom order!)
    p.edge(mod_stats, pg, kind="teal", start="block", end="block", exit_port=(1.0, 0.5), entry_port=(0.0, 0.34))
    p.edge(
        mod_social,
        pg,
        kind="teal",
        start="block",
        end="block",
        exit_port=(1.0, 0.4),
        entry_port=(0.0, 0.72),
        points=[(962, 296), (962, 251)],
    )
    p.edge(
        mod_quote,
        cache_vol,
        kind="teal",
        start="block",
        end="block",
        exit_port=(1.0, 0.28),
        entry_port=(0.0, 0.5),
        points=[(962, 398), (962, 349)],
    )
    p.edge(
        mod_quote,
        ext_web,
        kind="amber",
        dashed=True,
        exit_port=(1.0, 0.78),
        entry_port=(0.0, 0.3),
        points=[(962, 458), (962, 487)],
    )
    p.edge(
        mod_fun,
        ext_web,
        kind="amber",
        dashed=True,
        exit_port=(1.0, 0.25),
        entry_port=(0.0, 0.72),
        points=[(962, 527), (962, 514)],
    )
    p.edge(mod_fun, ext_llm, kind="amber", dashed=True, exit_port=(1.0, 0.8), entry_port=(0.0, 0.5))

    # Healthcheck probe obs -> pg along outer bottom/right perimeter (zero crossings)
    p.edge(
        obs,
        pg,
        kind="dash",
        exit_port=(0.5, 1.0),
        entry_port=(1.0, 0.5),
        points=[(467, 650), (1304, 650), (1304, 223)],
    )
    p.edge_label(["SELECT 1 для /healthz"], 860, 650, side="above", color="#475569", font_size=12, italic=False)

    # Legend
    p.legend(
        30,
        676,
        1260,
        [
            ("purple", "Двусторонний обмен с Telegram Bot API (long polling, ответы, стикеры, PNG)"),
            ("blue", "Внутренний конвейер обработки сообщений и доменные модули Rust"),
            ("teal", "Чтение и запись в PostgreSQL 19 и дисковый кэш (только внутренняя сеть)"),
            ("amber", "Исходящие вызовы к внешним сервисам (Twemoji CDN, anekdot.ru, LLM /ia)"),
        ],
        title="Обозначения потоков",
    )
    return p


def build_page_social(presets_file: Path | None) -> DiagramPage:
    p = DiagramPage(
        "reputation-and-toxic",
        preset="pastel-technical",
        width=1320,
        height=870,
        presets_override=presets_file,
    )
    p.header(
        "Игровые механики: репутация, токсик и «Без мата»",
        "Дефолтные параметры config.toml: прогрессивный кулдаун, самосписание и вероятности в bps",
        eyebrow="SLOVOBOT-PRO: МЕХАНИКИ ГРУППЫ",
    )

    # Left half: Reputation
    p.zone(30, 115, 600, 560, "Репутация (ответ на чужое сообщение)", role="zone")

    rep_in = p.box(
        60,
        155,
        540,
        74,
        ["Ответ участника в группе (не боту, не себе)", "Триггер: + / -, число -10..10, слово или эмодзи (/rating_commands)"],
        role="purple",
        font_size=13,
        padding=10,
    )
    rep_cd = p.box(
        60,
        255,
        540,
        76,
        ["Проверка кулдауна (транзакция FOR UPDATE)", "Формула: 120 * |delta|^1.6 сек", "+/-1: 2 мин | +/-3: 11,6 мин | +/-5: 26,3 мин | +/-10: 79,6 мин"],
        role="blue",
        font_size=13,
        padding=10,
    )
    rep_pos = p.card(
        60,
        365,
        255,
        138,
        "Повышение (delta > 0)",
        ["Цель получает +delta", "Свой баланс не тратится", "Пишется запись в rep_ledger"],
        role="teal",
        title_size=15,
        body_size=13,
        padding=12,
    )
    rep_neg = p.card(
        345,
        365,
        255,
        138,
        "Понижение (delta < 0)",
        ["Цель теряет |delta|", "У инициатора списывается |delta|", "Баланс может уйти в минус"],
        role="amber",
        title_size=15,
        body_size=13,
        padding=12,
    )
    rep_notify = p.box(
        60,
        535,
        540,
        112,
        [
            "Уведомление в чат и таблица /rating",
            "Отключается админом через /rating_switch (баллы все равно копятся)",
            "Личное отключение @упоминания: /rating_mute",
            "Блокировка строк в порядке min/max user_id (защита от deadlock)",
        ],
        role="slate",
        font_size=13,
        padding=10,
    )

    # Exact center-aligned vertical ports (zero micro-jags)
    # rep_pos cx = 187.5 -> (187.5 - 60) / 540 = 0.2361
    # rep_neg cx = 472.5 -> (472.5 - 60) / 540 = 0.7639
    p.edge(rep_in, rep_cd, kind="purple", exit_port=(0.5, 1.0), entry_port=(0.5, 0.0))
    p.edge(rep_cd, rep_pos, kind="teal", exit_port=(0.236, 1.0), entry_port=(0.5, 0.0))
    p.edge(rep_cd, rep_neg, kind="amber", exit_port=(0.764, 1.0), entry_port=(0.5, 0.0))
    p.edge(rep_pos, rep_notify, kind="flow", exit_port=(0.5, 1.0), entry_port=(0.236, 0.0))
    p.edge(rep_neg, rep_notify, kind="flow", exit_port=(0.5, 1.0), entry_port=(0.764, 0.0))

    # Right half top: Toxic
    p.zone(660, 115, 630, 355, "Токсик (/toxic и ответ «Токсик»)", role="zone")

    tox_nom = p.box(
        685,
        155,
        280,
        82,
        ["Ручная номинация", "Ответ «Токсик» или /toxic", "Кулдаун 60с; сам токсик не может"],
        role="purple",
        font_size=13,
        padding=10,
    )
    tox_pass = p.box(
        985,
        155,
        280,
        82,
        ["Пассивные броски", "Любой обычный ответ", "текущему токсику чата"],
        role="purple",
        font_size=13,
        padding=10,
    )

    tox_ok = p.box(
        685,
        270,
        132,
        82,
        ["85% успех", "Назначить или", "перехватить"],
        role="blue",
        font_size=12,
        padding=8,
    )
    tox_back = p.box(
        833,
        270,
        132,
        82,
        ["15% осечка", "Сам стал", "токсиком"],
        role="amber",
        font_size=12,
        padding=8,
    )
    tox_knock = p.box(
        985,
        270,
        132,
        82,
        ["1% сбить", "Корона снята,", "токсика нет"],
        role="teal",
        font_size=12,
        padding=8,
    )
    tox_inf = p.box(
        1133,
        270,
        132,
        82,
        ["10% заражение", "Ответивший", "забрал корону"],
        role="amber",
        font_size=12,
        padding=8,
    )

    tox_db = p.box(
        685,
        378,
        580,
        72,
        ["Журнал toxic_state, toxic_events и toxic_user_stats", "Считается время удержания, перехваты, осечки, заражения и сбросы короны"],
        role="slate",
        font_size=13,
        padding=10,
    )

    # Exact center-aligned vertical ports for toxic cards
    # tox_ok cx=751 -> (751-685)/280=0.236, tox_back cx=899 -> (899-685)/280=0.764
    # tox_db width=580 from 685: 751->0.114, 899->0.369, 1051->0.631, 1199->0.886
    p.edge(tox_nom, tox_ok, kind="blue", exit_port=(0.236, 1.0), entry_port=(0.5, 0.0))
    p.edge(tox_nom, tox_back, kind="amber", exit_port=(0.764, 1.0), entry_port=(0.5, 0.0))
    p.edge(tox_pass, tox_knock, kind="teal", exit_port=(0.236, 1.0), entry_port=(0.5, 0.0))
    p.edge(tox_pass, tox_inf, kind="amber", exit_port=(0.764, 1.0), entry_port=(0.5, 0.0))

    p.edge(tox_ok, tox_db, kind="flow", exit_port=(0.5, 1.0), entry_port=(0.114, 0.0))
    p.edge(tox_back, tox_db, kind="flow", exit_port=(0.5, 1.0), entry_port=(0.369, 0.0))
    p.edge(tox_knock, tox_db, kind="flow", exit_port=(0.5, 1.0), entry_port=(0.631, 0.0))
    p.edge(tox_inf, tox_db, kind="flow", exit_port=(0.5, 1.0), entry_port=(0.886, 0.0))

    # Right half bottom: Nofuck challenge
    p.zone(660, 490, 630, 185, "Вызов «Без мата» (/nofuck_challenge)", role="zone")

    nf_start = p.box(
        685,
        530,
        165,
        120,
        ["Старт серии", "/nofuck_challenge", "Повторный вызов:", "текущий статус", "и топ-15 чата"],
        role="purple",
        font_size=12,
        padding=8,
    )
    nf_check = p.box(
        885,
        530,
        190,
        120,
        ["Детектор мата", "Пропуск /команд, URL,", "@упоминаний, code/pre", "Омоглифы, х.у.й, б л я", "Белый список основ"],
        role="blue",
        font_size=12,
        padding=8,
    )
    nf_alert = p.box(
        1110,
        530,
        155,
        120,
        ["Нарушение", "Сброс серии,", "запись рекорда,", "алерт строго", "в группу (0 ЛС)"],
        role="amber",
        font_size=12,
        padding=8,
    )

    p.edge(nf_start, nf_check, kind="blue", exit_port=(1.0, 0.5), entry_port=(0.0, 0.5))
    p.edge(nf_check, nf_alert, kind="amber", exit_port=(1.0, 0.5), entry_port=(0.0, 0.5))

    p.legend(
        30,
        700,
        1260,
        [
            ("purple", "Входящее действие участника (ответ в группе или команда)"),
            ("blue", "Стандартный путь обработки и проверки правил"),
            ("teal", "Позитивный исход (начисление репутации или снятие короны токсика)"),
            ("amber", "Штрафной или рисковый исход (самосписание, осечка 15%, заражение 10%, срыв серии)"),
        ],
        title="Семантика веток",
    )
    return p


def build_page_quotes_media(presets_file: Path | None) -> DiagramPage:
    p = DiagramPage(
        "quotes-and-media",
        preset="pastel-technical",
        width=1320,
        height=870,
        presets_override=presets_file,
    )
    p.header(
        "Конвейер цитат QuotLy и курируемый пул медиа",
        "Рендер стикеров на Rust (tiny-skia + cosmic-text + webp) и голосование за GIF и стикеры",
        eyebrow="SLOVOBOT-PRO: ЦИТАТЫ И МЕДИА",
    )

    # Top zone: QuotLy pipeline
    p.zone(30, 115, 1260, 315, "Конвейер цитат (/q, ЛС, /qtop, /qs, /qd, /qpos, /qpack, /qsettings)", role="zone")

    q_grp = p.box(
        55,
        158,
        225,
        108,
        ["Группа: ответ /q", "Флаги: N / -N, r, m, t, c,", "p (PNG), i (фон), s (9:16),", "частичная цитата в рамке"],
        role="purple",
        font_size=12,
        padding=10,
    )
    q_dm = p.box(
        55,
        286,
        225,
        118,
        ["ЛС: пересылка 1..10", "Окно склейки 650 мс", "(сброс на 3с или 10 шт.)", "Авто-медиа и альбомы"],
        role="purple",
        font_size=12,
        padding=10,
    )
    q_hyd = p.box(
        330,
        180,
        255,
        196,
        [
            "Параллельная сборка баблов",
            "Архив PG 19 + темы Forum",
            "Альбомы (media_group_id)",
            "Спецкарточки (опрос, voice...)",
            "Роль админа, RAM <= 24 МБ",
            "Twemoji и Custom Emoji",
            "Лимиты: 10 МБ / 4096x4096",
        ],
        role="blue",
        font_size=12,
        padding=10,
    )
    q_paint = p.box(
        635,
        180,
        275,
        196,
        [
            "Нативный рендер Rust",
            "Стиль Glass / Classic + фоны",
            "Пул FontSystem + SwashCache",
            "tiny-skia + 10 TTF (4,1 МБ)",
            "Коллажи, спецкарточки, рамка",
            "fast_image_resize + Sobel SAT",
            "WebP, PNG, Фото i, Stories s",
        ],
        role="blue",
        font_size=12,
        padding=10,
    )
    q_out_msg = p.box(
        960,
        158,
        305,
        108,
        ["Выдача в чат / ЛС и /qtop", "Стикер WebP, PNG (/q p),", "фото на фоне (/q i), 9:16 (/q s)", "/qtop: топ стикеров по usage"],
        role="teal",
        font_size=12,
        padding=10,
    )
    q_out_pack = p.box(
        960,
        286,
        305,
        118,
        ["Стикерпаки (/qs, /qd, /qpos, /qpack)", "Строгий 512px, только админы", "120/120: /qd или кнопка #2/#3", "link, import (до 120), rename, use"],
        role="teal",
        font_size=12,
        padding=10,
    )

    p.edge(q_grp, q_hyd, kind="purple", exit_port=(1.0, 0.5), entry_port=(0.0, 0.28), points=[(305, 210), (305, 235)])
    p.edge(q_dm, q_hyd, kind="purple", exit_port=(1.0, 0.5), entry_port=(0.0, 0.72), points=[(305, 345), (305, 321)])
    p.edge(q_hyd, q_paint, kind="blue", exit_port=(1.0, 0.5), entry_port=(0.0, 0.5))
    p.edge(q_paint, q_out_msg, kind="teal", exit_port=(1.0, 0.28), entry_port=(0.0, 0.5), points=[(935, 235), (935, 208)])
    p.edge(q_paint, q_out_pack, kind="teal", exit_port=(1.0, 0.72), entry_port=(0.0, 0.5), points=[(935, 321), (935, 345)])

    # Bottom zone: Media pool
    p.zone(30, 455, 1260, 225, "Курируемый пул гифок и стикеров (MEDIA_POOL_SCOPE=chat по умолчанию)", role="zone")

    m_in = p.box(
        55,
        502,
        245,
        152,
        ["Автоиндексация в группе", "Каждая GIF и стикер", "UNIQUE (chat_id, file_unique)", "Начальный статус:", "unreviewed (score = 0)"],
        role="purple",
        font_size=13,
        padding=10,
    )
    m_serve = p.box(
        355,
        502,
        290,
        152,
        [
            "Выдача пакетом 1..12 шт.",
            "/gfi [N]: непросмотренные GIF",
            "/gif [N]: только одобренные GIF",
            "/sfi [N]: неоцененные стикеры",
            "/sif [N]: частые + высокий score",
            "Выборка по rand_key / rank_score",
        ],
        role="blue",
        font_size=13,
        padding=10,
    )
    m_vote = p.box(
        700,
        502,
        235,
        152,
        ["Голосование в чате", "Ответ + / 👍 или - / 👎", "на медиа от бота", "1 голос на участника", "(можно переголосовать)"],
        role="purple",
        font_size=13,
        padding=10,
    )
    m_app = p.box(
        990,
        498,
        275,
        70,
        ["score >= 1: approved", "Попадает в /gif и топ /sif"],
        role="teal",
        font_size=13,
        padding=8,
    )
    m_ban = p.box(
        990,
        584,
        275,
        74,
        ["голос - и score <= -1: banned", "Скрыт из выдачи; /gif_off (админ)"],
        role="amber",
        font_size=13,
        padding=8,
    )

    p.edge(m_in, m_serve, kind="blue", exit_port=(1.0, 0.5), entry_port=(0.0, 0.5))
    p.edge(m_serve, m_vote, kind="purple", exit_port=(1.0, 0.5), entry_port=(0.0, 0.5))
    # Straight horizontal arrows aligned to m_app (cy=533) and m_ban (cy=621)
    p.edge(m_vote, m_app, kind="teal", exit_port=(1.0, 0.204), entry_port=(0.0, 0.5))
    p.edge(m_vote, m_ban, kind="amber", exit_port=(1.0, 0.783), entry_port=(0.0, 0.5))

    p.legend(
        30,
        700,
        1260,
        [
            ("purple", "Точки входа пользователя (команды, пересылка в ЛС, голосование ответом)"),
            ("blue", "Внутренняя подготовка данных, рендеринг и выборка из пула"),
            ("teal", "Успешный выход (стикер/PNG, стикерпак, одобренное медиа)"),
            ("amber", "Скрытие медиа из пула и админский рубильник /gif_off"),
        ],
        title="Обозначения",
    )
    return p


def build_page_admin_deploy(presets_file: Path | None) -> DiagramPage:
    p = DiagramPage(
        "admin-deploy-and-security",
        preset="pastel-technical",
        width=1320,
        height=875,
        presets_override=presets_file,
    )
    p.header(
        "Права администратора и защищенный релизный деплой",
        "Fail-closed проверка прав в Telegram, multi-arch CI со сканерами и ручной CD на VPS",
        eyebrow="SLOVOBOT-PRO: АДМИНИСТРИРОВАНИЕ И OPS",
    )

    # Top zone: Telegram Permissions (100px gap between guard and admin for clean label)
    p.zone(30, 115, 1260, 235, "Модель прав в группе (fail-closed проверка getChatMember)", role="zone")

    perm_user = p.card(
        50,
        158,
        345,
        168,
        "Участник чата",
        [
            "Аналитика: /stat, /me, /top, /🔥",
            "Репутация, /rating, /rating_mute, /toxic",
            "Вызов /nofuck_challenge, /anek, /ia, /rule",
            "Цитаты /q, /qtop (топ стикеров), пул медиа",
        ],
        role="purple",
        title_size=15,
        body_size=12,
        padding=12,
    )
    perm_guard = p.box(
        430,
        166,
        330,
        152,
        [
            "Проверка прав (fail-closed)",
            "1. Ошибка getChatMember -> отказ",
            "2. Связанный канал (from=None) -> отказ",
            "3. Анонимный админ: sender_chat == chat",
            "4. /qsettings и /qpack: scope == chat_id",
        ],
        role="amber",
        font_size=12,
        padding=10,
    )
    perm_admin = p.card(
        865,
        158,
        405,
        168,
        "Администратор / владелец чата",
        [
            "/rating_switch и /rating_commands (настройка)",
            "/gif_off: отключение выдачи гифок в чате",
            "/qs, /qd, /qpos, /qpack (link/import/rename/use)",
            "/qsettings; резервный BOT_OWNER_USER_ID",
        ],
        role="blue",
        title_size=15,
        body_size=12,
        padding=12,
    )

    p.edge(perm_user, perm_guard, kind="amber", exit_port=(1.0, 0.5), entry_port=(0.0, 0.5))
    p.edge(perm_guard, perm_admin, kind="blue", exit_port=(1.0, 0.5), entry_port=(0.0, 0.5))
    p.edge_label(["Owner / Admin"], 812, 236, side="above", color="#1D4ED8", font_size=11, italic=False)

    # Bottom zone: CI/CD & Production VPS
    p.zone(30, 375, 1260, 310, "Конвейер CI/CD и защищенный контур на VPS (compose.prod.yml)", role="zone")

    ci_step = p.box(
        55,
        420,
        245,
        142,
        [
            "GitHub CI и Security",
            "fmt, clippy, тесты PG 19",
            "BetterLeaks, cargo-audit/deny",
            "OSV, CodeQL, Semgrep OSS",
            "Distroless 13 + cargo-auditable",
            "Trivy gate + CycloneDX SBOM",
        ],
        role="blue",
        font_size=12,
        padding=8,
    )
    ghcr = p.box(
        345,
        420,
        220,
        142,
        [
            "GHCR и GitHub Release",
            "Multi-arch OCI-индекс",
            "Тег vX.Y.Z + @sha256:...",
            "OCI provenance + SBOM",
            "SHA256SUMS.txt в релизе",
        ],
        role="teal",
        font_size=12,
        padding=8,
    )
    cd_gate = p.box(
        610,
        420,
        245,
        142,
        [
            "Ручной Deploy Release",
            "workflow_dispatch (tag v*)",
            "Environment: production",
            "Проверка digest + Trivy",
            "SSH с pinned known_hosts",
            "Нет компиляции на VPS",
        ],
        role="amber",
        font_size=12,
        padding=8,
    )
    vps_box = p.box(
        900,
        420,
        365,
        240,
        [
            "Production VPS (Docker Compose)",
            "1. Pre-deploy дамп: backup-postgres.sh",
            "2. docker compose pull @sha256:...",
            "3. stop bot (без Telegram 409 Conflict)",
            "4. up -d bot (Distroless, UID 10001,",
            "   read_only, cap_drop: ALL)",
            "5. Проверка 127.0.0.1:9095/healthz",
            "   (автооткат на .last_good_image при сбое)",
            "6. PG 19 read_only + internal/egress",
        ],
        role="teal",
        font_size=12,
        align="left",
        padding=10,
    )

    ops_note = p.box(
        55,
        586,
        800,
        74,
        [
            "Настройка бота перед запуском: в @BotFather отключить Group Privacy (/setprivacy -> Disable)",
            "или выдать права админа. Секреты на VPS хранить только в .env (chmod 600), не в git.",
        ],
        role="slate",
        font_size=12,
        padding=10,
    )

    p.edge(ci_step, ghcr, kind="teal", exit_port=(1.0, 0.5), entry_port=(0.0, 0.5))
    p.edge(ghcr, cd_gate, kind="amber", exit_port=(1.0, 0.5), entry_port=(0.0, 0.5))
    p.edge(cd_gate, vps_box, kind="teal", exit_port=(1.0, 0.5), entry_port=(0.0, 0.3))
    p.edge(ops_note, vps_box, kind="dash", exit_port=(1.0, 0.5), entry_port=(0.0, 0.85))

    p.legend(
        30,
        705,
        1260,
        [
            ("purple", "Действия обычных участников группы"),
            ("amber", "Точки контроля доступа (админ-проверки, ручное подтверждение релиза, секреты)"),
            ("blue", "Автоматическая проверка кода, сканеры и привилегированные команды админов"),
            ("teal", "Проверенные артефакты (digest GHCR) и изолированный продакшн-контур на VPS"),
        ],
        title="Обозначения безопасности и доставки",
    )
    return p


def build(presets_file: Path | None) -> DiagramBook:
    book = DiagramBook()
    book.add_page(build_page_architecture(presets_file))
    book.add_page(build_page_social(presets_file))
    book.add_page(build_page_quotes_media(presets_file))
    book.add_page(build_page_admin_deploy(presets_file))
    return book


if __name__ == "__main__":
    raise SystemExit(
        run_build_cli(
            Path(__file__).parent / "slovobot-pro.drawio",
            build,
            formats=("png", "svg"),
            scale=2.0,
            border=15,
            embed_diagram=True,
            check_no_yo=True,
            strict_warnings=True,
        )
    )
