use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use image::{Rgba, RgbaImage};

use slovobot_pro::render::painter::author_color_rgb;
use slovobot_pro::render::{
    PollOptionCard, QuoteBackdrop, QuoteBubbleInput, QuoteBubbleStyle, QuoteEntity,
    QuoteEntityKind, QuoteLayoutPreset, QuoteMediaKind, QuoteOutputFormat, QuoteRenderJob,
    QuoteReplyPreview, QuoteRoleBadge, QuoteSpecialCard, QuoteStatusEmoji, QuotedFragment,
    render_sync,
};

fn synthetic_avatar() -> Arc<RgbaImage> {
    let mut img = RgbaImage::new(128, 128);
    for y in 0..128 {
        for x in 0..128 {
            let r = (40 + (x * 180 / 128)) as u8;
            let g = (90 + (y * 120 / 128)) as u8;
            let b = 210u8;
            img.put_pixel(x, y, Rgba([r, g, b, 255]));
        }
    }
    Arc::new(img)
}

fn synthetic_photo() -> Arc<RgbaImage> {
    let mut img = RgbaImage::from_pixel(400, 600, Rgba([28, 34, 52, 255]));
    // High-contrast focal banner in the middle-upper band
    for y in 180..320 {
        for x in 40..360 {
            let stripe = if ((x / 12) + (y / 12)) % 2 == 0 {
                Rgba([245, 168, 72, 255])
            } else {
                Rgba([54, 140, 224, 255])
            };
            img.put_pixel(x, y, stripe);
        }
    }
    Arc::new(img)
}

fn synthetic_emoji_rgba(color: [u8; 4]) -> Arc<RgbaImage> {
    let mut img = RgbaImage::new(72, 72);
    let cx = 36.0f32;
    let cy = 36.0f32;
    for y in 0..72 {
        for x in 0..72 {
            let dx = x as f32 - cx;
            let dy = y as f32 - cy;
            if dx * dx + dy * dy <= 30.0 * 30.0 {
                img.put_pixel(x, y, Rgba(color));
            } else {
                img.put_pixel(x, y, Rgba([0, 0, 0, 0]));
            }
        }
    }
    Arc::new(img)
}

#[test]
fn renders_rich_multi_message_quote_png_and_webp() {
    let mut twemoji = HashMap::new();
    twemoji.insert("😊".to_owned(), synthetic_emoji_rgba([255, 208, 64, 255]));
    twemoji.insert("🔥".to_owned(), synthetic_emoji_rgba([255, 110, 48, 255]));

    let mut custom_emojis = HashMap::new();
    custom_emojis.insert(
        "5368324170671202286".to_owned(),
        synthetic_emoji_rgba([160, 120, 255, 255]),
    );

    // "Проверка цитаты: жирный, курсив, код и 😊🔥"
    let text1 = "Проверка цитаты: жирный, курсив, код и 😊🔥";
    let bold_off = "Проверка цитаты: ".encode_utf16().count();
    let bold_len = "жирный".encode_utf16().count();
    let italic_off = "Проверка цитаты: жирный, ".encode_utf16().count();
    let italic_len = "курсив".encode_utf16().count();
    let code_off = "Проверка цитаты: жирный, курсив, ".encode_utf16().count();
    let code_len = "код".encode_utf16().count();

    let job = QuoteRenderJob {
        messages: vec![
            QuoteBubbleInput {
                sender_id: 1001,
                sender_name: "Вебсаня".to_owned(),
                role_badge: Some(QuoteRoleBadge::owner("владелец")),
                topic_name: Some("Разработка".to_owned()),
                avatar_rgba: Some(synthetic_avatar()),
                emoji_status: None,
                text: text1.to_owned(),
                entities: vec![
                    QuoteEntity {
                        offset_utf16: bold_off,
                        length_utf16: bold_len,
                        kind: QuoteEntityKind::Bold,
                    },
                    QuoteEntity {
                        offset_utf16: italic_off,
                        length_utf16: italic_len,
                        kind: QuoteEntityKind::Italic,
                    },
                    QuoteEntity {
                        offset_utf16: code_off,
                        length_utf16: code_len,
                        kind: QuoteEntityKind::Code,
                    },
                ],
                quoted_fragment: None,
                reply: None,
                media_rgba: None,
                album_media: vec![],
                special: None,
                custom_emojis: custom_emojis.clone(),
                media_kind: QuoteMediaKind::Photo,
            },
            QuoteBubbleInput {
                sender_id: 1001,
                sender_name: "Вебсаня".to_owned(),
                role_badge: Some(QuoteRoleBadge::owner("владелец")),
                topic_name: None,
                avatar_rgba: Some(synthetic_avatar()),
                emoji_status: None,
                text: "Второе сообщение подряд склеивается в одну группу!".to_owned(),
                entities: vec![],
                quoted_fragment: None,
                reply: None,
                media_rgba: None,
                album_media: vec![],
                special: None,
                custom_emojis: HashMap::new(),
                media_kind: QuoteMediaKind::Photo,
            },
            QuoteBubbleInput {
                sender_id: 2002,
                sender_name: "Кирилл Тестов".to_owned(),
                role_badge: Some(QuoteRoleBadge::admin("админ")),
                topic_name: None,
                avatar_rgba: None, // tests deterministic gradient initials fallback
                emoji_status: None,
                text: "А это ответ с медиа и умной обрезкой 🔥".to_owned(),
                entities: vec![],
                quoted_fragment: None,
                reply: Some(QuoteReplyPreview {
                    author_id: 1001,
                    author_name: "Вебсаня".to_owned(),
                    snippet: "Проверка цитаты: жирный, курсив, код и 😊🔥".to_owned(),
                }),
                media_rgba: Some(synthetic_photo()),
                album_media: vec![],
                special: None,
                custom_emojis: HashMap::new(),
                media_kind: QuoteMediaKind::Photo,
            },
        ],
        scale: 2.0,
        style: QuoteBubbleStyle::Glass,
        output_format: QuoteOutputFormat::BackdropPhoto {
            backdrop: QuoteBackdrop::Aurora,
        },
        show_role_badge: true,
        show_topic_badge: true,
        smart_crop: true,
        show_avatar: true,
        layout_preset: QuoteLayoutPreset::default(),
        twemoji_map: twemoji.clone(),
    };

    let png = render_sync(&job).expect("PNG quote render succeeds");
    assert!(png.bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(png.width >= 300 && png.height >= 200);

    // Verify rendered pixels aren't blank
    let decoded = image::load_from_memory(&png.bytes).unwrap().to_rgba8();
    let opaque_pixels = decoded.pixels().filter(|p| p.0[3] > 200).count();
    assert!(
        opaque_pixels > 10_000,
        "expected rich non-empty bubble render"
    );

    // Optionally persist visual proof PNG when QUOTE_SAMPLE_DIR is passed
    if let Ok(dir) = std::env::var("QUOTE_SAMPLE_DIR") {
        let out_dir = PathBuf::from(dir);
        let _ = std::fs::create_dir_all(&out_dir);
        let _ = std::fs::write(out_dir.join("sample_multi_quote.png"), &png.bytes);
    }

    // Now test strict 512px WebP stickerpack output
    let webp_job = QuoteRenderJob {
        output_format: QuoteOutputFormat::WebpSticker {
            exact_512_edge: true,
        },
        ..job
    };
    let webp = render_sync(&webp_job).expect("WebP sticker render succeeds");
    assert!(webp.bytes.starts_with(b"RIFF"));
    assert_eq!(webp.width.max(webp.height), 512);
    assert!(webp.bytes.len() <= 512 * 1024);

    if let Ok(dir) = std::env::var("QUOTE_SAMPLE_DIR") {
        let out_dir = PathBuf::from(dir);
        let _ = std::fs::write(out_dir.join("sample_multi_quote.webp"), &webp.bytes);
    }
}

fn synthetic_tile(r: u8, g: u8, b: u8) -> Arc<RgbaImage> {
    let mut img = RgbaImage::new(320, 240);
    for y in 0..240 {
        for x in 0..320 {
            let dr = ((x * 55) / 320) as u8;
            let dg = ((y * 55) / 240) as u8;
            img.put_pixel(
                x,
                y,
                Rgba([r.saturating_add(dr), g.saturating_add(dg), b, 255]),
            );
        }
    }
    Arc::new(img)
}

#[test]
fn renders_glass_partial_quote_backdrops_and_9x16_story() {
    let mut twemoji = HashMap::new();
    twemoji.insert("🔥".to_owned(), synthetic_emoji_rgba([255, 110, 48, 255]));

    let frag_text = "Главное правило продакшна: никогда не верь кешу без проверки 🔥";
    let bold_len = "Главное правило продакшна:".encode_utf16().count();

    let base_bubble = QuoteBubbleInput {
        sender_id: 3003,
        sender_name: "Александр".to_owned(),
        role_badge: Some(QuoteRoleBadge::admin("архитектор")),
        topic_name: Some("Инциденты".to_owned()),
        avatar_rgba: Some(synthetic_avatar()),
        emoji_status: None,
        text: String::new(),
        entities: vec![],
        quoted_fragment: Some(QuotedFragment {
            text: frag_text.to_owned(),
            entities: vec![QuoteEntity {
                offset_utf16: 0,
                length_utf16: bold_len,
                kind: QuoteEntityKind::Bold,
            }],
        }),
        reply: None,
        media_rgba: None,
        album_media: vec![],
        special: None,
        custom_emojis: HashMap::new(),
        media_kind: QuoteMediaKind::Photo,
    };

    // 1. Glass bubble on Aurora backdrop photo (/q i)
    let aurora_job = QuoteRenderJob {
        messages: vec![base_bubble.clone()],
        scale: 2.0,
        style: QuoteBubbleStyle::Glass,
        output_format: QuoteOutputFormat::BackdropPhoto {
            backdrop: QuoteBackdrop::Aurora,
        },
        show_role_badge: true,
        show_topic_badge: true,
        smart_crop: false,
        show_avatar: true,
        layout_preset: QuoteLayoutPreset::default(),
        twemoji_map: twemoji.clone(),
    };
    let aurora_png = render_sync(&aurora_job).expect("aurora backdrop photo renders");
    assert!(aurora_png.bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(aurora_png.width >= 350 && aurora_png.height >= 200);

    // 2. Classic bubble on Mesh & Doodle backdrops
    for (name, backdrop) in [
        ("mesh", QuoteBackdrop::Mesh),
        ("doodle", QuoteBackdrop::Doodle),
    ] {
        let j = QuoteRenderJob {
            style: QuoteBubbleStyle::Classic,
            output_format: QuoteOutputFormat::BackdropPhoto { backdrop },
            ..aurora_job.clone()
        };
        let out = render_sync(&j).expect("backdrop renders");
        assert!(out.bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "{name} PNG");
    }

    if let Ok(dir) = std::env::var("QUOTE_SAMPLE_DIR") {
        let out_dir = PathBuf::from(dir);
        let _ = std::fs::create_dir_all(&out_dir);
        let _ = std::fs::write(
            out_dir.join("sample_glass_partial_aurora.png"),
            &aurora_png.bytes,
        );
    }
}

#[test]
fn renders_all_special_cards_service_pill_and_album_collage() {
    let mut twemoji = HashMap::new();
    twemoji.insert("📌".to_owned(), synthetic_emoji_rgba([240, 88, 96, 255]));
    twemoji.insert("🎉".to_owned(), synthetic_emoji_rgba([255, 200, 72, 255]));

    let bubbles = vec![
        QuoteBubbleInput {
            sender_id: 0,
            sender_name: String::new(),
            role_badge: None,
            topic_name: None,
            avatar_rgba: None,
            emoji_status: None,
            text: String::new(),
            entities: vec![],
            quoted_fragment: None,
            reply: None,
            media_rgba: None,
            album_media: vec![],
            special: Some(QuoteSpecialCard::Service {
                text: "📌 Вебсаня закрепил сообщение".to_owned(),
            }),
            custom_emojis: HashMap::new(),
            media_kind: QuoteMediaKind::Photo,
        },
        QuoteBubbleInput {
            sender_id: 1001,
            sender_name: "Вебсаня".to_owned(),
            role_badge: Some(QuoteRoleBadge::owner("владелец")),
            topic_name: Some("Релизы".to_owned()),
            avatar_rgba: Some(synthetic_avatar()),
            emoji_status: None,
            text: String::new(),
            entities: vec![],
            quoted_fragment: None,
            reply: None,
            media_rgba: None,
            album_media: vec![],
            special: Some(QuoteSpecialCard::Poll {
                question: "Какой стиль цитат оставляем по умолчанию?".to_owned(),
                is_quiz: false,
                is_closed: false,
                total_voters: 42,
                options: vec![
                    PollOptionCard {
                        text: "Glass с градиентом".to_owned(),
                        voter_count: 34,
                    },
                    PollOptionCard {
                        text: "Classic".to_owned(),
                        voter_count: 8,
                    },
                ],
            }),
            custom_emojis: HashMap::new(),
            media_kind: QuoteMediaKind::Photo,
        },
        QuoteBubbleInput {
            sender_id: 2002,
            sender_name: "Кирилл".to_owned(),
            role_badge: None,
            topic_name: None,
            avatar_rgba: None,
            emoji_status: None,
            text: String::new(),
            entities: vec![],
            quoted_fragment: None,
            reply: None,
            media_rgba: None,
            album_media: vec![],
            special: Some(QuoteSpecialCard::Voice {
                duration_secs: 47,
                seed: 987_654_321,
            }),
            custom_emojis: HashMap::new(),
            media_kind: QuoteMediaKind::Photo,
        },
        QuoteBubbleInput {
            sender_id: 2002,
            sender_name: "Кирилл".to_owned(),
            role_badge: None,
            topic_name: None,
            avatar_rgba: None,
            emoji_status: None,
            text: String::new(),
            entities: vec![],
            quoted_fragment: None,
            reply: None,
            media_rgba: None,
            album_media: vec![],
            special: Some(QuoteSpecialCard::Audio {
                title: "Midnight Rust".to_owned(),
                performer: Some("Compiler FM".to_owned()),
                duration_secs: 214,
                thumbnail_file_id: None,
            }),
            custom_emojis: HashMap::new(),
            media_kind: QuoteMediaKind::Photo,
        },
        QuoteBubbleInput {
            sender_id: 3003,
            sender_name: "Мария".to_owned(),
            role_badge: None,
            topic_name: None,
            avatar_rgba: None,
            emoji_status: None,
            text: String::new(),
            entities: vec![],
            quoted_fragment: None,
            reply: None,
            media_rgba: Some(synthetic_photo()),
            album_media: vec![],
            special: Some(QuoteSpecialCard::VideoNote { duration_secs: 18 }),
            custom_emojis: HashMap::new(),
            media_kind: QuoteMediaKind::Photo,
        },
        QuoteBubbleInput {
            sender_id: 4004,
            sender_name: "Денис".to_owned(),
            role_badge: None,
            topic_name: None,
            avatar_rgba: None,
            emoji_status: None,
            text: String::new(),
            entities: vec![],
            quoted_fragment: None,
            reply: None,
            media_rgba: None,
            album_media: vec![],
            special: Some(QuoteSpecialCard::Location {
                latitude: 55.7558,
                longitude: 37.6173,
                title: Some("Красная площадь".to_owned()),
                address: Some("Москва, Россия".to_owned()),
            }),
            custom_emojis: HashMap::new(),
            media_kind: QuoteMediaKind::Photo,
        },
        QuoteBubbleInput {
            sender_id: 4004,
            sender_name: "Денис".to_owned(),
            role_badge: None,
            topic_name: None,
            avatar_rgba: None,
            emoji_status: None,
            text: String::new(),
            entities: vec![],
            quoted_fragment: None,
            reply: None,
            media_rgba: None,
            album_media: vec![],
            special: Some(QuoteSpecialCard::Document {
                file_name: "architecture-v2.pdf".to_owned(),
                size_bytes: 2_450_000,
                mime: Some("application/pdf".to_owned()),
                thumbnail_file_id: None,
            }),
            custom_emojis: HashMap::new(),
            media_kind: QuoteMediaKind::Photo,
        },
        QuoteBubbleInput {
            sender_id: 5005,
            sender_name: "Олег".to_owned(),
            role_badge: None,
            topic_name: None,
            avatar_rgba: None,
            emoji_status: None,
            text: "Фотографии с митапа (альбом из 5 фото)".to_owned(),
            entities: vec![],
            quoted_fragment: None,
            reply: None,
            media_rgba: None,
            album_media: vec![
                synthetic_tile(180, 65, 85),
                synthetic_tile(55, 130, 195),
                synthetic_tile(60, 165, 115),
                synthetic_tile(185, 135, 55),
                synthetic_tile(135, 80, 195),
            ],
            special: None,
            custom_emojis: HashMap::new(),
            media_kind: QuoteMediaKind::Photo,
        },
    ];

    let job = QuoteRenderJob {
        messages: bubbles,
        scale: 2.0,
        style: QuoteBubbleStyle::Glass,
        output_format: QuoteOutputFormat::BackdropPhoto {
            backdrop: QuoteBackdrop::Mesh,
        },
        show_role_badge: true,
        show_topic_badge: true,
        smart_crop: false,
        show_avatar: true,
        layout_preset: QuoteLayoutPreset::default(),
        twemoji_map: twemoji,
    };

    let out = render_sync(&job).expect("rich special cards + album collage renders");
    assert!(out.bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(out.width >= 400 && out.height >= 1200);

    if let Ok(dir) = std::env::var("QUOTE_SAMPLE_DIR") {
        let out_dir = PathBuf::from(dir);
        let _ = std::fs::create_dir_all(&out_dir);
        let _ = std::fs::write(out_dir.join("sample_special_cards_album.png"), &out.bytes);
    }
}

#[test]
fn golden_snapshot_determinism_and_unicode_math_symbols() {
    use sha2::{Digest, Sha256};

    let job = QuoteRenderJob {
        messages: vec![QuoteBubbleInput {
            sender_id: 7777,
            sender_name: "Математик ∑".to_owned(),
            role_badge: Some(QuoteRoleBadge::member("профессор")),
            topic_name: Some("Формулы".to_owned()),
            avatar_rgba: Some(synthetic_avatar()),
            emoji_status: None,
            text: "Инвариант: ∀x ∈ ℝ, x² ≥ 0 ⇒ ∑ᵢ aᵢ ≈ ∞ ✓ ★".to_owned(),
            entities: vec![],
            quoted_fragment: Some(QuotedFragment {
                text: "∀x ∈ ℝ: x² ≥ 0".to_owned(),
                entities: vec![],
            }),
            reply: None,
            media_rgba: None,
            album_media: vec![],
            special: None,
            custom_emojis: HashMap::new(),
            media_kind: QuoteMediaKind::Photo,
        }],
        scale: 2.0,
        style: QuoteBubbleStyle::Glass,
        output_format: QuoteOutputFormat::WebpSticker {
            exact_512_edge: false,
        },
        show_role_badge: true,
        show_topic_badge: true,
        smart_crop: false,
        show_avatar: true,
        layout_preset: QuoteLayoutPreset::default(),
        twemoji_map: HashMap::new(),
    };

    let run1 = render_sync(&job).expect("first deterministic render succeeds");
    let run2 = render_sync(&job).expect("second deterministic render succeeds");
    assert_eq!(run1.width, run2.width);
    assert_eq!(run1.height, run2.height);
    assert_eq!(
        Sha256::digest(&run1.bytes).as_slice(),
        Sha256::digest(&run2.bytes).as_slice(),
        "quote renderer must be byte-deterministic for identical inputs"
    );

    let decoded = image::load_from_memory(&run1.bytes).unwrap().to_rgba8();
    let opaque_ratio = decoded.pixels().filter(|p| p.0[3] > 200).count() as f64
        / (run1.width * run1.height) as f64;
    assert!(
        (0.20..=0.95).contains(&opaque_ratio),
        "unexpected opaque ratio {opaque_ratio:.3} for Glass bubble snapshot"
    );
}

#[test]
fn renders_daily_game_badge_stickers_deterministically() {
    use sha2::{Digest, Sha256};
    use slovobot_pro::features::daily_games::DailyGameKind;
    use slovobot_pro::render::{DailyBadgeInput, render_daily_badge_sync};

    let pidor_input = DailyBadgeInput {
        game_kind: DailyGameKind::Pidor,
        winner_user_id: 1001,
        winner_name: "Вебсаня".to_owned(),
        avatar_rgba: Some(synthetic_avatar()),
        date_label: "14.12.2026".to_owned(),
        total_wins: 7,
        streak_len: 2,
        is_combo: false,
        twemoji_map: HashMap::new(),
    };
    let webp1 = render_daily_badge_sync(&pidor_input).expect("pidor badge renders");
    let webp2 = render_daily_badge_sync(&pidor_input).expect("pidor badge repeats cleanly");
    assert_eq!(&webp1[0..4], b"RIFF");
    assert_eq!(&webp1[8..12], b"WEBP");
    assert!(webp1.len() <= 510 * 1024);
    assert_eq!(
        Sha256::digest(&webp1).as_slice(),
        Sha256::digest(&webp2).as_slice(),
        "daily badge render must be byte-deterministic"
    );
    let pidor_img = image::load_from_memory(&webp1).unwrap().to_rgba8();
    assert_eq!(pidor_img.dimensions(), (512, 512));
    assert_eq!(
        pidor_img.get_pixel(0, 0).0[3],
        0,
        "die-cut sticker must have transparent corners"
    );

    let human_input = DailyBadgeInput {
        game_kind: DailyGameKind::Human,
        winner_user_id: 2002,
        winner_name: "Очень Длинное Имя Участника Чата Для Проверки Обрезки".to_owned(),
        avatar_rgba: None,
        date_label: "14.12.2026".to_owned(),
        total_wins: 1,
        streak_len: 1,
        is_combo: false,
        twemoji_map: HashMap::new(),
    };
    let human_webp = render_daily_badge_sync(&human_input).expect("human badge renders");
    assert_eq!(&human_webp[0..4], b"RIFF");
    assert_eq!(&human_webp[8..12], b"WEBP");
    let human_img = image::load_from_memory(&human_webp).unwrap().to_rgba8();
    assert_eq!(human_img.dimensions(), (512, 512));
    assert_eq!(human_img.get_pixel(0, 0).0[3], 0);

    let combo_input = DailyBadgeInput {
        game_kind: DailyGameKind::Pidor,
        winner_user_id: 3003,
        winner_name: "Александр".to_owned(),
        avatar_rgba: Some(synthetic_avatar()),
        date_label: "14.12.2026".to_owned(),
        total_wins: 12,
        streak_len: 3,
        is_combo: true,
        twemoji_map: HashMap::new(),
    };
    let combo_webp = render_daily_badge_sync(&combo_input).expect("combo badge renders");
    assert_eq!(&combo_webp[0..4], b"RIFF");
    assert_eq!(&combo_webp[8..12], b"WEBP");
    let combo_img = image::load_from_memory(&combo_webp).unwrap().to_rgba8();
    assert_eq!(combo_img.dimensions(), (512, 512));
    assert_eq!(combo_img.get_pixel(0, 0).0[3], 0);
}

#[test]
fn renders_personal_stat_card_png_deterministically() {
    use sha2::{Digest, Sha256};
    use slovobot_pro::render::{StatCardInput, render_stat_card_sync};

    let input = StatCardInput {
        user_id: 1001,
        display_name: "Вебсаня".to_owned(),
        subtitle: "Закрытый чат разработчиков".to_owned(),
        avatar_rgba: Some(synthetic_avatar()),
        metrics: vec![
            ("Сообщений в чате".to_owned(), "1 234 (28%)".to_owned()),
            ("Словарный запас".to_owned(), "842 слова".to_owned()),
            ("Любимый формат".to_owned(), "Стикеры".to_owned()),
            ("Главное слово".to_owned(), "Релиз (56)".to_owned()),
        ],
        pills_caption: None,
        top_words: vec![
            "Релиз".to_owned(),
            "Бот".to_owned(),
            "Стикер".to_owned(),
            "Тест".to_owned(),
        ],
    };
    let png1 = render_stat_card_sync(&input).expect("stat card renders");
    let png2 = render_stat_card_sync(&input).expect("stat card repeats");
    assert!(png1.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert_eq!(Sha256::digest(&png1), Sha256::digest(&png2));
    let decoded = image::load_from_memory(&png1).unwrap().to_rgba8();
    assert_eq!(decoded.dimensions(), (900, 520));
}

fn yellow_count(img: &RgbaImage) -> usize {
    img.pixels()
        .filter(|p| {
            let [r, g, b, a] = p.0;
            r > 220 && g > 180 && b < 100 && a > 200
        })
        .count()
}

fn author_accent_count(img: &RgbaImage, accent: (u8, u8, u8)) -> usize {
    let (ar, ag, ab) = accent;
    img.pixels()
        .filter(|p| {
            let [r, g, b, a] = p.0;
            a > 200
                && i16::from(r).abs_diff(i16::from(ar))
                    + i16::from(g).abs_diff(i16::from(ag))
                    + i16::from(b).abs_diff(i16::from(ab))
                    <= 45
        })
        .count()
}

fn short_quote_job(emoji_status: Option<QuoteStatusEmoji>) -> QuoteRenderJob {
    QuoteRenderJob {
        messages: vec![QuoteBubbleInput {
            sender_id: 1001,
            sender_name: "Я".to_owned(),
            role_badge: None,
            topic_name: None,
            avatar_rgba: Some(synthetic_avatar()),
            emoji_status,
            text: "Ок".to_owned(),
            entities: vec![],
            quoted_fragment: None,
            reply: None,
            media_rgba: None,
            album_media: vec![],
            special: None,
            custom_emojis: HashMap::new(),
            media_kind: QuoteMediaKind::Photo,
        }],
        scale: 2.0,
        style: QuoteBubbleStyle::Glass,
        output_format: QuoteOutputFormat::WebpSticker {
            exact_512_edge: false,
        },
        show_role_badge: true,
        show_topic_badge: true,
        smart_crop: false,
        show_avatar: true,
        layout_preset: QuoteLayoutPreset::default(),
        twemoji_map: HashMap::new(),
    }
}

#[test]
fn renders_sticker_transparency_without_crop_and_gif_badge_overlay() {
    fn stripe_height(img: &RgbaImage) -> u32 {
        let mut min_y = u32::MAX;
        let mut max_y = 0u32;
        for (_x, y, px) in img.enumerate_pixels() {
            let [r, g, b, a] = px.0;
            if a > 200 && r > 220 && (60..150).contains(&g) && b < 110 {
                if y < min_y {
                    min_y = y;
                }
                if y > max_y {
                    max_y = y;
                }
            }
        }
        if min_y == u32::MAX {
            0
        } else {
            max_y - min_y + 1
        }
    }

    let bubble = |media: Arc<RgbaImage>, kind: QuoteMediaKind| QuoteBubbleInput {
        sender_id: 4004,
        sender_name: "Стикер".to_owned(),
        role_badge: None,
        topic_name: None,
        avatar_rgba: Some(synthetic_avatar()),
        emoji_status: None,
        text: String::new(),
        entities: vec![],
        quoted_fragment: None,
        reply: None,
        media_rgba: Some(media),
        album_media: vec![],
        special: None,
        custom_emojis: HashMap::new(),
        media_kind: kind,
    };

    let job_for = |media: Arc<RgbaImage>, kind: QuoteMediaKind| QuoteRenderJob {
        messages: vec![bubble(media, kind)],
        scale: 2.0,
        style: QuoteBubbleStyle::Glass,
        output_format: QuoteOutputFormat::BackdropPhoto {
            backdrop: QuoteBackdrop::Aurora,
        },
        show_role_badge: true,
        show_topic_badge: true,
        smart_crop: true,
        show_avatar: true,
        layout_preset: QuoteLayoutPreset::default(),
        twemoji_map: HashMap::new(),
    };

    let mut tall = RgbaImage::new(200, 400);
    for y in 0..400u32 {
        for x in 0..200u32 {
            let px = if (150..250).contains(&y) && (60..140).contains(&x) {
                Rgba([255, 90, 40, 255])
            } else {
                Rgba([0, 0, 0, 0])
            };
            tall.put_pixel(x, y, px);
        }
    }
    let tall = Arc::new(tall);

    let sticker_out =
        render_sync(&job_for(tall.clone(), QuoteMediaKind::Sticker)).expect("tall sticker renders");
    let photo_out = render_sync(&job_for(tall, QuoteMediaKind::Photo)).expect("tall photo renders");
    let sticker_img = image::load_from_memory(&sticker_out.bytes)
        .unwrap()
        .to_rgba8();
    let sticker_h = stripe_height(&sticker_img);
    assert!(sticker_h > 0, "полоса должна остаться в стикер-рендере");
    assert!(
        sticker_out.height > photo_out.height,
        "высокий стикер должен давать более высокий рендер, чем умно обрезанное фото: {} против {}",
        sticker_out.height,
        photo_out.height
    );

    let circle = synthetic_emoji_rgba([255, 110, 48, 255]);
    let circle_out =
        render_sync(&job_for(circle, QuoteMediaKind::Sticker)).expect("circle sticker renders");
    let circle_img = image::load_from_memory(&circle_out.bytes)
        .unwrap()
        .to_rgba8();
    let orange = circle_img
        .pixels()
        .filter(|p| {
            let [r, g, b, a] = p.0;
            a > 200 && r > 220 && (60..170).contains(&g) && b < 120
        })
        .count();
    let circle_area = (std::f32::consts::PI * 30.0f32 * 30.0) as usize;
    assert!(
        orange > circle_area * 2,
        "круглый стикер должен апскейлиться: {orange} оранжевых пикселей против площади круга {circle_area}"
    );

    // Ярко-циановый квадрат 300x300 (между 256 и 384 при scale 2.0):
    // размер медиа одинаков для Sticker и Photo, а скругление есть только у фото,
    // поэтому у стикера строго больше циановых пикселей по углам.
    let cyan = Arc::new(RgbaImage::from_pixel(300, 300, Rgba([40, 220, 220, 255])));
    let mut job_sticker_sq = job_for(cyan.clone(), QuoteMediaKind::Sticker);
    job_sticker_sq.smart_crop = false;
    let mut job_photo_sq = job_for(cyan, QuoteMediaKind::Photo);
    job_photo_sq.smart_crop = false;
    let cyan_sticker_out = render_sync(&job_sticker_sq).expect("cyan sticker renders");
    let cyan_photo_out = render_sync(&job_photo_sq).expect("cyan photo renders");
    let cyan_sticker_img = image::load_from_memory(&cyan_sticker_out.bytes)
        .unwrap()
        .to_rgba8();
    let cyan_photo_img = image::load_from_memory(&cyan_photo_out.bytes)
        .unwrap()
        .to_rgba8();
    assert_eq!(cyan_sticker_img.dimensions(), cyan_photo_img.dimensions());

    let bright_cyan = |img: &RgbaImage| {
        img.pixels()
            .filter(|p| {
                let [r, g, b, a] = p.0;
                a > 200 && (20..90).contains(&r) && g > 180 && b > 180
            })
            .count()
    };
    let sticker_cyan = bright_cyan(&cyan_sticker_img);
    let photo_cyan = bright_cyan(&cyan_photo_img);
    assert!(
        sticker_cyan > photo_cyan,
        "стикер не должен обрезаться скруглением: {sticker_cyan} циановых пикселей против {photo_cyan} у фото"
    );

    // Крошечный GIF 24x16: бейдж «GIF» не влезает, рендер обязан совпадать
    // с рендером фото пиксель в пиксель.
    let tiny = || Arc::new(RgbaImage::from_pixel(24, 16, Rgba([220, 230, 255, 255])));
    let tiny_gif_out =
        render_sync(&job_for(tiny(), QuoteMediaKind::Gif)).expect("tiny gif renders");
    let tiny_photo_out =
        render_sync(&job_for(tiny(), QuoteMediaKind::Photo)).expect("tiny photo renders");
    let tiny_gif_img = image::load_from_memory(&tiny_gif_out.bytes)
        .unwrap()
        .to_rgba8();
    let tiny_photo_img = image::load_from_memory(&tiny_photo_out.bytes)
        .unwrap()
        .to_rgba8();
    assert_eq!(
        tiny_gif_img.dimensions(),
        tiny_photo_img.dimensions(),
        "крошечный GIF и фото должны давать одинаковый размер холста"
    );
    let mut tiny_diffs = 0usize;
    for (x, y, pa) in tiny_gif_img.enumerate_pixels() {
        if pa.0 != tiny_photo_img.get_pixel(x, y).0 {
            tiny_diffs += 1;
        }
    }
    assert_eq!(
        tiny_diffs, 0,
        "крошечный GIF 24x16 не должен рисовать бейдж: расхождений с фото {tiny_diffs} px"
    );

    let solid = || Arc::new(RgbaImage::from_pixel(240, 180, Rgba([220, 230, 255, 255])));
    let photo_solid =
        render_sync(&job_for(solid(), QuoteMediaKind::Photo)).expect("solid photo renders");
    let gif_solid = render_sync(&job_for(solid(), QuoteMediaKind::Gif)).expect("solid gif renders");
    let photo_img = image::load_from_memory(&photo_solid.bytes)
        .unwrap()
        .to_rgba8();
    let gif_img = image::load_from_memory(&gif_solid.bytes)
        .unwrap()
        .to_rgba8();
    assert_eq!(photo_img.dimensions(), gif_img.dimensions());

    let (w, h) = photo_img.dimensions();
    let mut diffs = 0usize;
    let mut dark = 0usize;
    let mut white = 0usize;
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (u32::MAX, u32::MAX, 0u32, 0u32);
    for (x, y, pa) in photo_img.enumerate_pixels() {
        let pb = gif_img.get_pixel(x, y);
        if pa.0 != pb.0 {
            diffs += 1;
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
            assert!(
                x > w / 4 && x < (w * 2) / 3 && y > h / 4 && y < (h * 2) / 3,
                "изменения бейджа «GIF» вне левого верхнего угла медиа: пиксель ({x}, {y}) при {w}x{h}"
            );
            let [r, g, b, a] = pb.0;
            if a > 200 && r < 90 && g < 90 && b < 90 {
                dark += 1;
            }
            if a > 200 && r > 230 && g > 230 && b > 230 {
                white += 1;
            }
        }
    }
    assert!(
        diffs > 100,
        "бейдж «GIF» должен рисовать пиксели: {diffs} px"
    );
    assert!(
        max_x - min_x <= 130 && max_y - min_y <= 50,
        "бейдж «GIF» должен быть компактной капсулой: {}x{}",
        max_x - min_x + 1,
        max_y - min_y + 1
    );
    assert!(dark > 0, "у бейджа «GIF» должна быть темная капсула");
    assert!(white > 0, "у бейджа «GIF» должны быть белые глифы");
}

#[test]
fn renders_premium_emoji_status_next_to_author_name() {
    let plain = render_sync(&short_quote_job(None)).expect("plain quote renders");
    let with_status = render_sync(&short_quote_job(Some(QuoteStatusEmoji {
        image: synthetic_emoji_rgba([255, 220, 40, 255]),
        needs_repainting: false,
    })))
    .expect("quote with emoji status renders");

    let plain_img = image::load_from_memory(&plain.bytes).unwrap().to_rgba8();
    let status_img = image::load_from_memory(&with_status.bytes)
        .unwrap()
        .to_rgba8();

    let width_grew = with_status.width > plain.width;
    let yellow_grew = yellow_count(&status_img) as i64 - yellow_count(&plain_img) as i64 >= 200;
    assert!(
        width_grew || yellow_grew,
        "emoji status must widen the bubble or add yellow pixels (width {width_grew})"
    );

    // Длинный ник + бейдж роли + статус: валидный WebP без паники.
    let mut long_job = short_quote_job(Some(QuoteStatusEmoji {
        image: synthetic_emoji_rgba([255, 220, 40, 255]),
        needs_repainting: false,
    }));
    long_job.messages[0].sender_name = "Очень Длинный Никнейм Участника Чата".to_owned();
    long_job.messages[0].role_badge = Some(QuoteRoleBadge::owner("владелец"));
    let mut long_plain_job = short_quote_job(None);
    long_plain_job.messages[0].sender_name = "Очень Длинный Никнейм Участника Чата".to_owned();
    long_plain_job.messages[0].role_badge = Some(QuoteRoleBadge::owner("владелец"));
    let long_plain = render_sync(&long_plain_job).expect("long nickname without status renders");
    let long_plain_img = image::load_from_memory(&long_plain.bytes)
        .unwrap()
        .to_rgba8();

    let long = render_sync(&long_job).expect("long nickname with status renders");
    assert_eq!(&long.bytes[0..4], b"RIFF");
    assert_eq!(&long.bytes[8..12], b"WEBP");
    let long_img = image::load_from_memory(&long.bytes).unwrap().to_rgba8();
    let long_yellow_delta = yellow_count(&long_img) as i64 - yellow_count(&long_plain_img) as i64;
    assert!(
        long_yellow_delta >= 80,
        "long nickname with role badge must keep visible status emoji pixels (delta {long_yellow_delta}, plain {}, with {})",
        yellow_count(&long_plain_img),
        yellow_count(&long_img)
    );
}

#[test]
fn repaints_adaptive_emoji_status_to_author_accent_color() {
    let accent = author_color_rgb(1001);

    let plain = render_sync(&short_quote_job(None)).expect("plain quote renders");
    let plain_img = image::load_from_memory(&plain.bytes).unwrap().to_rgba8();
    let base_accent = author_accent_count(&plain_img, accent);

    // Черная альфа-маска с needs_repainting: красим в цвет автора.
    let mut mask = RgbaImage::new(72, 72);
    for y in 0..72u32 {
        for x in 0..72u32 {
            let dx = x as f32 - 36.0;
            let dy = y as f32 - 36.0;
            mask.put_pixel(
                x,
                y,
                if dx * dx + dy * dy <= 30.0 * 30.0 {
                    Rgba([0, 0, 0, 255])
                } else {
                    Rgba([0, 0, 0, 0])
                },
            );
        }
    }
    let repainted = render_sync(&short_quote_job(Some(QuoteStatusEmoji {
        image: Arc::new(mask),
        needs_repainting: true,
    })))
    .expect("repainted status renders");
    let repainted_img = image::load_from_memory(&repainted.bytes)
        .unwrap()
        .to_rgba8();
    let accent_count = author_accent_count(&repainted_img, accent);
    assert!(
        accent_count as i64 - base_accent as i64 >= 200,
        "repainted mask must add author-accent pixels (base {base_accent}, got {accent_count})"
    );

    // Полностью непрозрачный квадрат (защита от JPEG-превью): перекрас не включается.
    let opaque = render_sync(&short_quote_job(Some(QuoteStatusEmoji {
        image: Arc::new(RgbaImage::from_pixel(72, 72, Rgba([20, 180, 90, 255]))),
        needs_repainting: true,
    })))
    .expect("opaque status renders");
    let opaque_img = image::load_from_memory(&opaque.bytes).unwrap().to_rgba8();
    let opaque_accent = author_accent_count(&opaque_img, accent);
    assert!(
        opaque_accent as i64 <= base_accent as i64 + 10,
        "opaque square must not trigger repaint (base {base_accent}, got {opaque_accent})"
    );
}

#[test]
fn renders_distinct_colors_for_owner_admin_member_and_custom_badge_config() {
    let mut base = short_quote_job(None);
    base.output_format = QuoteOutputFormat::BackdropPhoto {
        backdrop: QuoteBackdrop::Aurora,
    };

    let render_with = |badge: QuoteRoleBadge| {
        let mut job = base.clone();
        job.messages[0].role_badge = Some(badge);
        let out = render_sync(&job).expect("badge quote renders");
        image::load_from_memory(&out.bytes).unwrap().to_rgba8()
    };

    let owner_img = render_with(QuoteRoleBadge::owner("тег"));
    let admin_img = render_with(QuoteRoleBadge::admin("тег"));
    let member_img = render_with(QuoteRoleBadge::member("тег"));

    assert_ne!(
        owner_img.as_raw(),
        admin_img.as_raw(),
        "owner and admin badges must render distinct colors"
    );
    assert_ne!(
        admin_img.as_raw(),
        member_img.as_raw(),
        "admin and member badges must render distinct colors"
    );
    assert_ne!(
        owner_img.as_raw(),
        member_img.as_raw(),
        "owner and member badges must render distinct colors"
    );

    let mut cfg = slovobot_pro::config::QuoteBadgesConfig::default();
    cfg.colors.insert(
        "amber".to_owned(),
        slovobot_pro::config::BadgeColorConfig {
            text: "#FFB74DF5".to_owned(),
            bg: "#FF980040".to_owned(),
        },
    );
    cfg.validate().expect("badge config validates");
    let (text_rgba, bg_rgba) = cfg.resolve_colors("member", Some("AMBER"));
    let custom_img = render_with(QuoteRoleBadge {
        text: "тег".to_owned(),
        role: slovobot_pro::render::QuoteBadgeRole::Member,
        text_rgba,
        bg_rgba,
    });
    assert_ne!(
        custom_img.as_raw(),
        member_img.as_raw(),
        "custom color override must change rendered pixels"
    );
}

#[test]
fn renders_adaptive_stat_card_png_and_jpeg_variants() {
    use slovobot_pro::render::{StatCardInput, render_stat_card_jpeg_sync, render_stat_card_sync};

    for count in 0usize..=4usize {
        let input = StatCardInput {
            user_id: 1001,
            display_name: "Вебсаня".to_owned(),
            subtitle: "Личная карточка участника".to_owned(),
            avatar_rgba: None,
            metrics: (0..count)
                .map(|i| {
                    (
                        format!("Метрика {}", i + 1),
                        format!("Значение {}", (i + 1) * 10),
                    )
                })
                .collect(),
            pills_caption: if count == 1 {
                Some("Достижения:".to_owned())
            } else {
                None
            },
            top_words: vec!["Тест".to_owned(), "Релиз".to_owned()],
        };
        let png = render_stat_card_sync(&input)
            .unwrap_or_else(|e| panic!("count={count}: PNG render failed: {e}"));
        assert!(
            png.starts_with(b"\x89PNG\r\n\x1a\n"),
            "count={count}: stat card must render as PNG"
        );
        if count == 1 || count == 4 {
            let (jpeg, width, height) = render_stat_card_jpeg_sync(&input)
                .unwrap_or_else(|e| panic!("count={count}: JPEG render failed: {e}"));
            assert!(
                jpeg.starts_with(&[0xFF, 0xD8]),
                "count={count}: JPEG must start with the SOI marker"
            );
            assert_eq!((width, height), (900, 520));
            let img = image::load_from_memory(&jpeg)
                .unwrap_or_else(|e| panic!("count={count}: JPEG decode failed: {e}"));
            assert_eq!(
                (img.width(), img.height()),
                (900, 520),
                "count={count}: adaptive JPEG dimensions"
            );
        }
    }

    // count == 0 с пустыми top_words все равно рендерится без паники.
    let empty = StatCardInput {
        user_id: 1001,
        display_name: "Вебсаня".to_owned(),
        subtitle: "Личная карточка участника".to_owned(),
        avatar_rgba: None,
        metrics: Vec::new(),
        pills_caption: None,
        top_words: Vec::new(),
    };
    let empty_png = render_stat_card_sync(&empty).expect("empty stat card renders");
    assert!(empty_png.starts_with(b"\x89PNG\r\n\x1a\n"));
}

mod layout_bench {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Instant;

    use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache, fontdb};
    use fast_image_resize::images::{Image, ImageRef};
    use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
    use image::{Rgba, RgbaImage};
    use tiny_skia::{Color, Paint, Pixmap, Rect, Transform};

    use slovobot_pro::render::{
        LayoutRect, QuoteBubbleInput, QuoteBubbleStyle, QuoteEntity, QuoteEntityKind,
        QuoteLayoutInspection, QuoteLayoutPreset, QuoteMediaKind, QuoteOutputFormat,
        QuoteRenderJob, QuoteReplyPreview, QuoteRoleBadge, QuoteStatusEmoji, QuotedFragment,
        RenderedQuote, render_with_inspection,
    };

    const DARK: [u8; 3] = [0x0F, 0x12, 0x1A];
    const LIGHT: [u8; 3] = [0xF2, 0xF3, 0xF7];

    #[derive(Clone, Copy)]
    struct Variant {
        name: &'static str,
        preset: QuoteLayoutPreset,
        avatar: bool,
    }

    const VARIANTS: [Variant; 4] = [
        Variant {
            name: "Baseline",
            preset: QuoteLayoutPreset::Baseline,
            avatar: true,
        },
        Variant {
            name: "Compact",
            preset: QuoteLayoutPreset::Compact,
            avatar: true,
        },
        Variant {
            name: "Wide",
            preset: QuoteLayoutPreset::Wide,
            avatar: true,
        },
        Variant {
            name: "Compact /q na",
            preset: QuoteLayoutPreset::Compact,
            avatar: false,
        },
    ];

    struct Case {
        name: &'static str,
        messages: Vec<QuoteBubbleInput>,
        twemoji: HashMap<String, Arc<RgbaImage>>,
    }

    struct Shot {
        rendered: RenderedQuote,
        info: QuoteLayoutInspection,
    }

    fn msg(sender_id: i64, name: &str, text: &str) -> QuoteBubbleInput {
        let avatar: Arc<RgbaImage> = super::synthetic_avatar();
        QuoteBubbleInput {
            sender_id,
            sender_name: name.to_owned(),
            role_badge: None,
            topic_name: None,
            avatar_rgba: Some(avatar),
            emoji_status: None,
            text: text.to_owned(),
            entities: Vec::new(),
            quoted_fragment: None,
            reply: None,
            media_rgba: None,
            media_kind: QuoteMediaKind::Photo,
            album_media: Vec::new(),
            special: None,
            custom_emojis: HashMap::new(),
        }
    }

    /// Entity over the first occurrence of `needle`, with exact UTF-16 offsets.
    fn ent(text: &str, needle: &str, kind: QuoteEntityKind) -> QuoteEntity {
        let start = text.find(needle).expect("entity needle must exist in text");
        QuoteEntity {
            offset_utf16: text[..start].encode_utf16().count(),
            length_utf16: needle.encode_utf16().count(),
            kind,
        }
    }

    fn emoji_image(rgba: [u8; 4]) -> Arc<RgbaImage> {
        super::synthetic_emoji_rgba(rgba)
    }

    /// Registers the emoji under the raw string and under dashed hex keys.
    fn add_emoji(map: &mut HashMap<String, Arc<RgbaImage>>, emoji: &str, rgba: [u8; 4]) {
        let image = emoji_image(rgba);
        let hex = |skip_vs: bool| {
            emoji
                .chars()
                .filter(|c| !(skip_vs && *c == '\u{fe0f}'))
                .map(|c| format!("{:x}", u32::from(c)))
                .collect::<Vec<_>>()
                .join("-")
        };
        for key in [emoji.to_owned(), hex(false), hex(true)] {
            map.insert(key, Arc::clone(&image));
        }
    }

    fn transparent_circle() -> Arc<RgbaImage> {
        Arc::new(RgbaImage::from_fn(384, 384, |x, y| {
            let dx = x as f32 - 191.5;
            let dy = y as f32 - 191.5;
            if dx * dx + dy * dy <= 180.0 * 180.0 {
                Rgba([0x6C, 0x8C, 0xFF, 0xFF])
            } else {
                Rgba([0, 0, 0, 0])
            }
        }))
    }

    fn case(name: &'static str, messages: Vec<QuoteBubbleInput>) -> Case {
        Case {
            name,
            messages,
            twemoji: HashMap::new(),
        }
    }

    fn build_cases() -> Vec<Case> {
        let mut cases = Vec::with_capacity(15);

        cases.push(case("short_ok", vec![msg(1, "Анна Тестова", "Ок")]));

        let mut long_name = msg(2, "Александр Оченьдлинныйникнейм Констант", "Ок");
        long_name.role_badge = Some(QuoteRoleBadge::owner("владелец"));
        long_name.emoji_status = Some(QuoteStatusEmoji {
            image: emoji_image([0xFF, 0xD2, 0x2E, 0xFF]),
            needs_repainting: false,
        });
        cases.push(case("short_long_name", vec![long_name]));

        cases.push(case(
            "phrase_medium",
            vec![msg(
                3,
                "Борис Макетов",
                "Сегодня релизим новую верстку цитат, чтобы текст читался с телефона!",
            )],
        ));

        cases.push(case(
            "multiline_para",
            vec![msg(
                4,
                "Вера Строкина",
                "Первый абзац: проверяем переносы строк.\n\
                 Второй абзац: отступы должны быть ровными.\n\
                 Третий абзац: ничего не обрезается.",
            )],
        ));

        cases.push(case(
            "long_url_token",
            vec![msg(
                5,
                "Глеб Ссылкин",
                "Смотри https://example.com/very/long/path/with_query=1234567890&token=abcdef1234567890 \
                 и параметр super_long_rust_configuration_parameter_name_v2",
            )],
        ));

        let code_text =
            "Вызови render_sync(&job) из Rust и проверь output:\nlet n = 512;\nassert!(n <= 512);";
        let mut code = msg(6, "Дина Кодова", code_text);
        code.entities = vec![
            ent(code_text, "render_sync(&job)", QuoteEntityKind::Code),
            ent(
                code_text,
                "let n = 512;\nassert!(n <= 512);",
                QuoteEntityKind::Pre,
            ),
        ];
        cases.push(case("mixed_cyr_lat_code", vec![code]));

        let emoji_text = "Команда в сборе 🚀🔥 семья 👨‍👩‍👧‍👦 разработчица 👩‍💻 и свой значок ⭐";
        let mut emoji = msg(7, "Егор Эмодзин", emoji_text);
        emoji.entities = vec![ent(
            emoji_text,
            "⭐",
            QuoteEntityKind::CustomEmoji("bench-star".to_owned()),
        )];
        emoji.custom_emojis.insert(
            "bench-star".to_owned(),
            emoji_image([0x8E, 0x6B, 0xFF, 0xFF]),
        );
        let mut emoji_case = case("emoji_zwj_custom", vec![emoji]);
        add_emoji(&mut emoji_case.twemoji, "🚀", [0x4D, 0xA3, 0xFF, 0xFF]);
        add_emoji(&mut emoji_case.twemoji, "🔥", [0xFF, 0x7A, 0x2E, 0xFF]);
        add_emoji(&mut emoji_case.twemoji, "👨‍👩‍👧‍👦", [0x44, 0xC4, 0x7C, 0xFF]);
        add_emoji(&mut emoji_case.twemoji, "👩‍💻", [0xE0, 0x5C, 0xB0, 0xFF]);
        add_emoji(&mut emoji_case.twemoji, "⭐", [0xFF, 0xD2, 0x2E, 0xFF]);
        cases.push(emoji_case);

        let rich_text =
            "Жирный, курсив, подчеркнутый, зачеркнутый и спойлер.\nЦитата: «простота важнее».";
        let mut rich = msg(8, "Жанна Стилева", rich_text);
        rich.entities = vec![
            ent(rich_text, "Жирный", QuoteEntityKind::Bold),
            ent(rich_text, "курсив", QuoteEntityKind::Italic),
            ent(rich_text, "подчеркнутый", QuoteEntityKind::Underline),
            ent(rich_text, "зачеркнутый", QuoteEntityKind::Strikethrough),
            ent(rich_text, "спойлер", QuoteEntityKind::Spoiler),
            ent(
                rich_text,
                "Цитата: «простота важнее».",
                QuoteEntityKind::Blockquote,
            ),
        ];
        cases.push(case("rich_entities", vec![rich]));

        let mut reply = msg(9, "Захар Ответов", "Согласен, так и сделаем до пятницы.");
        reply.reply = Some(QuoteReplyPreview {
            author_id: 3,
            author_name: "Борис Макетов".to_owned(),
            snippet: "Сегодня релизим новую верстку цитат".to_owned(),
        });
        reply.quoted_fragment = Some(QuotedFragment {
            text: "новую верстку цитат".to_owned(),
            entities: Vec::new(),
        });
        cases.push(case("reply_and_partial", vec![reply]));

        let mut photo = msg(
            10,
            "Инна Фотова",
            "Скрин с нового стенда, смотри какой контраст",
        );
        photo.media_rgba = Some(super::synthetic_photo());
        cases.push(case("single_photo_caption", vec![photo]));

        let mut album = msg(11, "Кирилл Альбомов", "Подборка фото с митапа");
        album.album_media = vec![
            super::synthetic_tile(220, 80, 80),
            super::synthetic_tile(80, 180, 110),
            super::synthetic_tile(80, 120, 220),
            super::synthetic_tile(220, 170, 60),
            super::synthetic_tile(150, 90, 200),
        ];
        cases.push(case("album_5_caption", vec![album]));

        cases.push(case(
            "same_author_3",
            vec![
                msg(12, "Лена Серийная", "Собрала сборку."),
                msg(12, "Лена Серийная", "Тесты зеленые, можно смотреть."),
                msg(12, "Лена Серийная", "Если что, откатим одной командой."),
            ],
        ));

        cases.push(case(
            "multi_author_dialog",
            vec![
                msg(
                    13,
                    "Максим Первый",
                    "Кто проверит верстку на маленьком экране?",
                ),
                msg(14, "Нина Вторая", "Я возьму, у меня старый телефон."),
                msg(15, "Олег Третий", "Отлично, тогда я посмотрю светлую тему."),
            ],
        ));

        let mut sticker = msg(16, "Павел Стикеров", "");
        sticker.media_rgba = Some(transparent_circle());
        sticker.media_kind = QuoteMediaKind::Sticker;
        cases.push(case("single_sticker", vec![sticker]));

        let long_text = "Мы долго обсуждали, как должна выглядеть цитата на телефоне. \
                         Текст обязан оставаться читаемым даже в маленьком превью. \
                         Но если сообщений слишком много, никакая верстка уже не спасет, \
                         и рендерер должен честно сообщить об этом вызывающему коду.";
        let authors = [
            (17, "Роман Долгий"),
            (18, "Света Подробная"),
            (19, "Тимур Обстоятельный"),
        ];
        cases.push(case(
            "overflow_9_long",
            (0..9)
                .map(|i| {
                    let (id, name) = authors[i % authors.len()];
                    msg(id, name, long_text)
                })
                .collect(),
        ));

        assert_eq!(cases.len(), 15);
        cases
    }

    fn render(case: &Case, variant: Variant, style: QuoteBubbleStyle) -> Shot {
        let job = QuoteRenderJob {
            messages: case.messages.clone(),
            scale: 2.0,
            style,
            output_format: QuoteOutputFormat::WebpSticker {
                exact_512_edge: true,
            },
            show_role_badge: true,
            show_topic_badge: true,
            smart_crop: true,
            show_avatar: variant.avatar,
            layout_preset: variant.preset,
            twemoji_map: case.twemoji.clone(),
        };
        let (rendered, info) = render_with_inspection(&job)
            .unwrap_or_else(|err| panic!("{} / {}: {err:?}", case.name, variant.name));
        Shot { rendered, info }
    }

    fn inside(inner: LayoutRect, outer: LayoutRect, tol: f32) -> bool {
        inner.x >= outer.x - tol
            && inner.y >= outer.y - tol
            && inner.x + inner.w <= outer.x + outer.w + tol
            && inner.y + inner.h <= outer.y + outer.h + tol
    }

    fn span_overlap(a: f32, a_len: f32, b: f32, b_len: f32) -> f32 {
        (a + a_len).min(b + b_len) - a.max(b)
    }

    fn assert_shot(shot: &Shot, variant: Variant, ctx: &str) {
        let Shot { rendered, info } = shot;
        let bytes = &rendered.bytes;
        assert!(bytes.len() >= 12, "{ctx}: truncated output");
        assert_eq!(&bytes[0..4], b"RIFF", "{ctx}: no RIFF header");
        assert_eq!(&bytes[8..12], b"WEBP", "{ctx}: no WEBP header");
        let (w, h) = (rendered.width, rendered.height);
        assert_eq!(w.max(h), 512, "{ctx}: max edge is not 512 ({w}x{h})");
        assert!(w <= 512 && h <= 512, "{ctx}: oversized {w}x{h}");
        assert!(bytes.len() <= 512 * 1024, "{ctx}: {} bytes", bytes.len());

        let canvas = LayoutRect {
            x: 0.0,
            y: 0.0,
            w: info.canvas_w as f32,
            h: info.canvas_h as f32,
        };
        assert!(!info.bubbles.is_empty(), "{ctx}: no bubbles inspected");
        for (i, b) in info.bubbles.iter().enumerate() {
            let ctx = format!("{ctx} bubble #{i}");
            assert!(
                b.min_contrast_on_light >= 4.5 && b.min_contrast_on_dark >= 4.5,
                "{ctx}: WCAG L {:.2} / D {:.2}",
                b.min_contrast_on_light,
                b.min_contrast_on_dark
            );
            assert!(
                inside(b.bubble_rect, canvas, 2.0),
                "{ctx}: bubble outside canvas"
            );

            if !variant.avatar {
                assert!(
                    b.avatar_rect.is_none(),
                    "{ctx}: avatar present in no-avatar mode"
                );
            }
            if let Some(a) = b.avatar_rect {
                let r = b.bubble_rect;
                assert!(
                    span_overlap(a.x, a.w, r.x, r.w) <= 0.5
                        || span_overlap(a.y, a.h, r.y, r.h) <= 0.5,
                    "{ctx}: avatar overlaps bubble"
                );
            }
            if let Some(badge) = b.badge_rect {
                assert!(
                    !b.header_line_rects.is_empty(),
                    "{ctx}: badge present without header_line_rects"
                );
                for (li, line) in b.header_line_rects.iter().enumerate() {
                    assert!(
                        span_overlap(line.x, line.w, badge.x, badge.w) <= 0.5
                            || span_overlap(line.y, line.h, badge.y, badge.h) <= 0.5,
                        "{ctx}: header line #{li} overlaps badge in 2D: {line:?} vs {badge:?}"
                    );
                }
            }

            let inner = [
                ("header", b.header_rect),
                ("badge", b.badge_rect),
                ("topic", b.topic_rect),
                ("reply", b.reply_rect),
                ("media", b.media_rect),
                ("partial_quote", b.partial_quote_rect),
                ("body", b.body_rect),
            ];
            let present: Vec<(&str, LayoutRect)> = inner
                .iter()
                .filter_map(|(name, rect)| rect.map(|r| (*name, r)))
                .filter(|(_, r)| r.w > 0.0 && r.h > 0.0)
                .collect();
            for (j, (name, rect)) in present.iter().enumerate() {
                assert!(
                    inside(*rect, b.bubble_rect, 2.0),
                    "{ctx}: {name} outside bubble: {rect:?} vs {:?}",
                    b.bubble_rect
                );
                for (other_name, other) in present.iter().skip(j + 1) {
                    // Header and badge are checked line by line in 2D above.
                    if *name == "header" && *other_name == "badge" {
                        continue;
                    }
                    assert!(
                        span_overlap(rect.y, rect.h, other.y, other.h) <= 1.5,
                        "{ctx}: {name} overlaps {other_name} vertically"
                    );
                }
            }
        }
    }

    fn header_msg(
        sender_id: i64,
        name: &str,
        text: &str,
        badge: QuoteRoleBadge,
        with_status: bool,
    ) -> QuoteBubbleInput {
        let mut message = msg(sender_id, name, text);
        message.role_badge = Some(badge);
        message.emoji_status = with_status.then(|| QuoteStatusEmoji {
            image: emoji_image([0xFF, 0xD2, 0x2E, 0xFF]),
            needs_repainting: false,
        });
        message
    }

    fn showcase_cases() -> Vec<Case> {
        vec![
            case(
                "hdr_1_inline",
                vec![header_msg(
                    21,
                    "Борис Макетов",
                    "Проверил, все четко работает!",
                    QuoteRoleBadge::admin("админ"),
                    false,
                )],
            ),
            case(
                "hdr_2_long_custom_tag",
                vec![header_msg(
                    22,
                    "Александр Констант",
                    "Ок",
                    QuoteRoleBadge::admin("старший архитектор чата"),
                    true,
                )],
            ),
            case(
                "hdr_3_two_line_inline_badge",
                vec![header_msg(
                    23,
                    "Александр Оченьдлинныйникнейм Констант",
                    "Ок",
                    QuoteRoleBadge::owner("владелец"),
                    true,
                )],
            ),
            case(
                "hdr_4_two_line_plus_subrow",
                vec![header_msg(
                    24,
                    "Константин Христофорович Вебсанян",
                    "Давайте оставим этот вариант по умолчанию.",
                    QuoteRoleBadge::member("главный хранитель золотого фонда"),
                    true,
                )],
            ),
        ]
    }

    struct Labels {
        fonts: FontSystem,
        cache: SwashCache,
    }

    impl Labels {
        fn new() -> Self {
            let mut db = fontdb::Database::new();
            if let Ok(dir) = std::env::var("FONT_DIR") {
                for entry in std::fs::read_dir(PathBuf::from(dir))
                    .into_iter()
                    .flatten()
                    .flatten()
                {
                    let path = entry.path();
                    let is_font = path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                        e.eq_ignore_ascii_case("ttf") || e.eq_ignore_ascii_case("otf")
                    });
                    if is_font {
                        db.load_font_file(&path).expect("load font from FONT_DIR");
                    }
                }
            }
            let fonts = if db.faces().next().is_some() {
                db.set_sans_serif_family("Noto Sans");
                FontSystem::new_with_locale_and_db("ru-RU".to_owned(), db)
            } else {
                FontSystem::new()
            };
            Self {
                fonts,
                cache: SwashCache::new(),
            }
        }

        fn draw(&mut self, pm: &mut Pixmap, text: &str, x: i64, y: i64, w: f32, rgb: [u8; 3]) {
            let mut buffer = Buffer::new(&mut self.fonts, Metrics::new(12.0, 16.0));
            buffer.set_size(Some(w), Some(18.0));
            let attrs = Attrs::new().family(Family::SansSerif);
            buffer.set_text(text, &attrs, Shaping::Advanced, None);
            buffer.shape_until_scroll(&mut self.fonts, false);
            let color = cosmic_text::Color::rgb(rgb[0], rgb[1], rgb[2]);
            buffer.draw(
                &mut self.fonts,
                &mut self.cache,
                color,
                |gx, gy, gw, gh, c| {
                    for dy in 0..gh {
                        for dx in 0..gw {
                            blend(
                                pm,
                                x + i64::from(gx) + i64::from(dx),
                                y + i64::from(gy) + i64::from(dy),
                                [c.r(), c.g(), c.b(), c.a()],
                            );
                        }
                    }
                },
            );
        }
    }

    /// Straight-alpha source over an opaque pixmap.
    fn blend(pm: &mut Pixmap, x: i64, y: i64, src: [u8; 4]) {
        let (w, h) = (i64::from(pm.width()), i64::from(pm.height()));
        if x < 0 || y < 0 || x >= w || y >= h || src[3] == 0 {
            return;
        }
        let idx = ((y * w + x) * 4) as usize;
        let alpha = u32::from(src[3]);
        let data = pm.data_mut();
        for c in 0..3 {
            let mixed = u32::from(src[c]) * alpha + u32::from(data[idx + c]) * (255 - alpha);
            data[idx + c] = ((mixed + 127) / 255) as u8;
        }
    }

    fn sheet(width: u32, height: u32, bg: [u8; 3]) -> Pixmap {
        let mut pm = Pixmap::new(width, height).expect("contact sheet pixmap");
        pm.fill(Color::from_rgba8(bg[0], bg[1], bg[2], 255));
        pm
    }

    fn save_sheet(pm: &Pixmap, path: PathBuf) {
        RgbaImage::from_raw(pm.width(), pm.height(), pm.data().to_vec())
            .expect("sheet buffer size")
            .save(&path)
            .unwrap_or_else(|err| panic!("save {}: {err}", path.display()));
    }

    /// Decodes the real WebP, downscales it to `edge` and places it centered in `cell_w`.
    fn place(pm: &mut Pixmap, shot: &Shot, x: i64, y: i64, cell_w: u32, edge: u32, bg: [u8; 3]) {
        let decoded = image::load_from_memory(&shot.rendered.bytes)
            .expect("decode rendered WebP")
            .to_rgba8();
        let factor = edge as f32 / decoded.width().max(decoded.height()) as f32;
        let nw = ((decoded.width() as f32 * factor).round() as u32).max(1);
        let nh = ((decoded.height() as f32 * factor).round() as u32).max(1);
        let src = ImageRef::new(
            decoded.width(),
            decoded.height(),
            decoded.as_raw(),
            PixelType::U8x4,
        )
        .expect("resize source");
        let mut dst = Image::new(nw, nh, PixelType::U8x4);
        let opts = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3));
        Resizer::new()
            .resize(&src, &mut dst, Some(&opts))
            .expect("resize sticker");

        let left = x + i64::from(cell_w.saturating_sub(nw) / 2);
        let tone = if bg == DARK { 255 } else { 0 };
        let mut paint = Paint::default();
        paint.set_color_rgba8(tone, tone, tone, 38);
        let (fx, fy) = ((left - 1) as f32, (y - 1) as f32);
        let (fw, fh) = ((nw + 2) as f32, (nh + 2) as f32);
        for rect in [
            Rect::from_xywh(fx, fy, fw, 1.0),
            Rect::from_xywh(fx, fy + fh - 1.0, fw, 1.0),
            Rect::from_xywh(fx, fy + 1.0, 1.0, fh - 2.0),
            Rect::from_xywh(fx + fw - 1.0, fy + 1.0, 1.0, fh - 2.0),
        ]
        .into_iter()
        .flatten()
        {
            pm.fill_rect(rect, &paint, Transform::identity(), None);
        }

        for (i, px) in dst.buffer().as_chunks::<4>().0.iter().enumerate() {
            let i = i as u32;
            blend(pm, left + i64::from(i % nw), y + i64::from(i / nw), *px);
        }
    }

    fn effective_px(info: &QuoteLayoutInspection, edge: u32) -> f32 {
        edge as f32 * info.rendered_body_font_px / info.sticker_w.max(info.sticker_h).max(1) as f32
    }

    fn verdict_color(px: f32, bg: [u8; 3]) -> [u8; 3] {
        let dark = bg == DARK;
        if px < 9.8 {
            if dark {
                [0xFF, 0x7A, 0x6E]
            } else {
                [0xC0, 0x2B, 0x20]
            }
        } else if px >= 11.5 {
            if dark {
                [0x5E, 0xEA, 0xC0]
            } else {
                [0x00, 0x73, 0x66]
            }
        } else if dark {
            [0xF2, 0xC9, 0x6B]
        } else {
            [0x8A, 0x5A, 0x00]
        }
    }

    fn text_color(bg: [u8; 3]) -> [u8; 3] {
        if bg == DARK {
            [0xE6, 0xE9, 0xF2]
        } else {
            [0x1B, 0x1F, 0x2A]
        }
    }

    fn format_name(info: &QuoteLayoutInspection) -> &'static str {
        if info.is_lossless_webp { "VP8L" } else { "VP8" }
    }

    fn compare_sheet(
        labels: &mut Labels,
        cases: &[Case],
        shots: &[Vec<Shot>],
        rows: &[usize],
        bg: [u8; 3],
        path: PathBuf,
    ) {
        const CELL_W: u32 = 310;
        const ROW_H: u32 = 264;
        const TOP: u32 = 30;
        let mut pm = sheet(
            CELL_W * VARIANTS.len() as u32,
            TOP + ROW_H * rows.len() as u32,
            bg,
        );
        for (col, variant) in VARIANTS.iter().enumerate() {
            let x = i64::from(CELL_W) * col as i64 + 10;
            labels.draw(&mut pm, variant.name, x, 8, 290.0, text_color(bg));
        }
        for (row, &idx) in rows.iter().enumerate() {
            let y = i64::from(TOP + ROW_H * row as u32);
            let title = format!("{}. {}", idx + 1, cases[idx].name);
            labels.draw(&mut pm, &title, 10, y + 4, 600.0, text_color(bg));
            for (col, shot) in shots[idx].iter().enumerate() {
                let x = i64::from(CELL_W) * col as i64;
                place(&mut pm, shot, x, y + 26, CELL_W, 208, bg);
                let info = &shot.info;
                let px = info.effective_body_px_208;
                let caption = format!(
                    "{}x{} | {:.1} px @208 | {} стр. | {} {:.1} КиБ",
                    shot.rendered.width,
                    shot.rendered.height,
                    px,
                    info.total_body_lines,
                    format_name(info),
                    info.encoded_bytes_len as f32 / 1024.0
                );
                labels.draw(
                    &mut pm,
                    &caption,
                    x + 8,
                    y + 240,
                    300.0,
                    verdict_color(px, bg),
                );
            }
        }
        save_sheet(&pm, path);
    }

    fn scales_sheet(labels: &mut Labels, cases: &[Case], shots: &[Vec<Shot>], path: PathBuf) {
        const SIZES: [u32; 4] = [160, 208, 240, 96];
        const ROWS: [usize; 4] = [0, 2, 9, 12];
        const ROW_H: u32 = 324;
        let cell_w = |edge: u32| edge.max(150) + 16;
        let width: u32 = SIZES.iter().map(|&s| cell_w(s) * 2 + 20).sum();
        let mut pm = sheet(width, ROW_H * ROWS.len() as u32, DARK);
        for (row, &idx) in ROWS.iter().enumerate() {
            let y = i64::from(ROW_H * row as u32);
            labels.draw(&mut pm, cases[idx].name, 10, y + 6, 400.0, text_color(DARK));
            let mut x = 0i64;
            for edge in SIZES {
                for v in [0usize, 1] {
                    let shot = &shots[idx][v];
                    let w = cell_w(edge);
                    let head = format!("{} @{edge}", VARIANTS[v].name);
                    labels.draw(
                        &mut pm,
                        &head,
                        x + 8,
                        y + 26,
                        w as f32 - 8.0,
                        text_color(DARK),
                    );
                    place(&mut pm, shot, x, y + 48, w, edge, DARK);
                    let px = effective_px(&shot.info, edge);
                    let caption = format!("{px:.1} px");
                    labels.draw(
                        &mut pm,
                        &caption,
                        x + 8,
                        y + 54 + i64::from(edge),
                        w as f32 - 8.0,
                        verdict_color(px, DARK),
                    );
                    x += i64::from(w);
                }
                x += 20;
            }
        }
        save_sheet(&pm, path);
    }

    fn headers_showcase_sheet(
        labels: &mut Labels,
        cases: &[Case],
        shots: &[Vec<Shot>],
        path: PathBuf,
    ) {
        const CELL_W: u32 = 330;
        const ROW_H: u32 = 264;
        const TOP: u32 = 30;
        const LIGHT_ROWS: [usize; 2] = [1, 2];
        let width = CELL_W * VARIANTS.len() as u32;
        let dark_h = TOP + ROW_H * cases.len() as u32;
        let light_h = TOP + ROW_H * LIGHT_ROWS.len() as u32;
        let mut pm = sheet(width, dark_h + light_h, DARK);

        let mut paint = Paint::default();
        paint.set_color_rgba8(LIGHT[0], LIGHT[1], LIGHT[2], 255);
        let band = Rect::from_xywh(0.0, dark_h as f32, width as f32, light_h as f32)
            .expect("light band rect");
        pm.fill_rect(band, &paint, Transform::identity(), None);

        let dark_rows: Vec<usize> = (0..cases.len()).collect();
        for (top, rows, bg) in [
            (0u32, dark_rows.as_slice(), DARK),
            (dark_h, LIGHT_ROWS.as_slice(), LIGHT),
        ] {
            for (col, variant) in VARIANTS.iter().enumerate() {
                let x = i64::from(CELL_W) * col as i64 + 10;
                let y = i64::from(top) + 8;
                labels.draw(&mut pm, variant.name, x, y, 310.0, text_color(bg));
            }
            for (row, &idx) in rows.iter().enumerate() {
                let y = i64::from(top + TOP + ROW_H * row as u32);
                labels.draw(&mut pm, cases[idx].name, 10, y + 4, 600.0, text_color(bg));
                for (col, shot) in shots[idx].iter().enumerate() {
                    let x = i64::from(CELL_W) * col as i64;
                    place(&mut pm, shot, x, y + 26, CELL_W, 208, bg);
                    let info = &shot.info;
                    let px = info.effective_body_px_208;
                    let caption = format!(
                        "{}x{} | {:.1} px @208 | {} стр.hdr | {} {:.1} КиБ",
                        shot.rendered.width,
                        shot.rendered.height,
                        px,
                        info.bubbles[0].header_line_rects.len(),
                        format_name(info),
                        info.encoded_bytes_len as f32 / 1024.0
                    );
                    let color = verdict_color(px, bg);
                    labels.draw(&mut pm, &caption, x + 6, y + 240, 320.0, color);
                }
            }
        }
        save_sheet(&pm, path);
    }

    fn metrics_markdown(cases: &[Case], shots: &[Vec<Shot>], totals: &[f64; 4]) -> String {
        let mut out = String::from(
            "| case | variant | WxH | @160 | @208 | @240 | lines | fmt | KiB | fit | WCAG L/D |\n\
             |---|---|---|---|---|---|---|---|---|---|---|\n",
        );
        for (case, row) in cases.iter().zip(shots) {
            for (variant, shot) in VARIANTS.iter().zip(row) {
                let info = &shot.info;
                let light = info
                    .bubbles
                    .iter()
                    .map(|b| b.min_contrast_on_light)
                    .fold(f32::INFINITY, f32::min);
                let dark = info
                    .bubbles
                    .iter()
                    .map(|b| b.min_contrast_on_dark)
                    .fold(f32::INFINITY, f32::min);
                out.push_str(&format!(
                    "| {} | {} | {}x{} | {:.1} | {:.1} | {:.1} | {} | {} | {:.1} | {} | {:.2}/{:.2} |\n",
                    case.name,
                    variant.name,
                    shot.rendered.width,
                    shot.rendered.height,
                    info.effective_body_px_160,
                    info.effective_body_px_208,
                    info.effective_body_px_240,
                    info.total_body_lines,
                    format_name(info),
                    info.encoded_bytes_len as f32 / 1024.0,
                    if info.fits_readability_budget { "yes" } else { "no" },
                    light,
                    dark,
                ));
            }
        }
        out.push_str("\n| variant | total ms (cases 1..=14) |\n|---|---|\n");
        for (variant, ms) in VARIANTS.iter().zip(totals) {
            out.push_str(&format!("| {} | {ms:.1} |\n", variant.name));
        }
        out
    }

    #[test]
    fn layout_bench_readability_geometry_contrast_and_contact_sheets() {
        let cases = build_cases();
        // Warm-up so that one-time font loading does not skew the Baseline timing.
        let _ = render(&cases[0], VARIANTS[0], QuoteBubbleStyle::Glass);

        let mut totals = [0.0f64; 4];
        let mut shots: Vec<Vec<Shot>> = Vec::with_capacity(cases.len());
        for (idx, case) in cases.iter().enumerate() {
            let mut row = Vec::with_capacity(VARIANTS.len());
            for (v, &variant) in VARIANTS.iter().enumerate() {
                let started = Instant::now();
                let shot = render(case, variant, QuoteBubbleStyle::Glass);
                if idx < 14 {
                    totals[v] += started.elapsed().as_secs_f64() * 1000.0;
                    assert_shot(&shot, variant, &format!("{} / {}", case.name, variant.name));
                } else if variant.preset == QuoteLayoutPreset::Compact {
                    assert!(
                        !shot.info.fits_readability_budget,
                        "{} / {}: overflow case reported as readable ({:.2} px)",
                        case.name, variant.name, shot.info.effective_body_px_208
                    );
                }
                row.push(shot);
            }
            shots.push(row);
        }

        for idx in [0usize, 2, 8, 12] {
            for &variant in &VARIANTS {
                let shot = render(&cases[idx], variant, QuoteBubbleStyle::Classic);
                let ctx = format!("{} / {} / Classic", cases[idx].name, variant.name);
                assert_shot(&shot, variant, &ctx);
            }
        }

        let phrase = &shots[2];
        assert!(
            phrase[0].info.effective_body_px_208 < 9.5,
            "Baseline phrase_medium: {:.2} px",
            phrase[0].info.effective_body_px_208
        );
        for v in 1..VARIANTS.len() {
            assert!(
                phrase[v].info.effective_body_px_208 >= 11.5,
                "{} phrase_medium: {:.2} px",
                VARIANTS[v].name,
                phrase[v].info.effective_body_px_208
            );
        }
        for idx in [0usize, 2, 9] {
            for v in [1usize, 3] {
                assert!(
                    shots[idx][v].info.is_lossless_webp,
                    "{} / {}: expected lossless WebP",
                    cases[idx].name, VARIANTS[v].name
                );
            }
        }

        assert_eq!(cases[1].name, "short_long_name");
        for v in [1usize, 2] {
            assert_eq!(
                shots[1][v].info.bubbles[0].header_line_rects.len(),
                2,
                "{} / {}: expected a two-line header",
                cases[1].name,
                VARIANTS[v].name
            );
        }

        let spam = case(
            "header_spam_nickname",
            vec![header_msg(
                20,
                "ОченьдлинныйспамникнеймКоторыйНеВлезетВДвеСтрокиНиПриКакомРазумномМасштабеИОбязанУсекаться",
                "Ок",
                QuoteRoleBadge::owner("владелец"),
                true,
            )],
        );
        let spam_shot = render(&spam, VARIANTS[1], QuoteBubbleStyle::Glass);
        assert_shot(&spam_shot, VARIANTS[1], "header_spam_nickname / Compact");
        let spam_lines = spam_shot.info.bubbles[0].header_line_rects.len();
        assert!(
            (1..=2).contains(&spam_lines),
            "header_spam_nickname / Compact: {spam_lines} header lines"
        );

        let showcase = showcase_cases();
        let showcase_shots: Vec<Vec<Shot>> = showcase
            .iter()
            .map(|case| {
                VARIANTS
                    .iter()
                    .map(|&variant| {
                        let shot = render(case, variant, QuoteBubbleStyle::Glass);
                        let ctx = format!("{} / {}", case.name, variant.name);
                        assert_shot(&shot, variant, &ctx);
                        shot
                    })
                    .collect()
            })
            .collect();

        println!(
            "layout_bench ms (cases 1..=14): Baseline {:.1}, Compact {:.1}, Wide {:.1}, Compact /q na {:.1}",
            totals[0], totals[1], totals[2], totals[3]
        );

        let Ok(dir) = std::env::var("QUOTE_CONTACT_SHEET_DIR") else {
            return;
        };
        let dir = PathBuf::from(dir);
        std::fs::create_dir_all(&dir).expect("create contact sheet dir");
        let mut labels = Labels::new();
        let pages: [(&str, &[usize], [u8; 3]); 4] = [
            ("compare_dark_p1.png", &[0, 1, 2, 3, 4], DARK),
            ("compare_dark_p2.png", &[5, 6, 7, 8, 9], DARK),
            ("compare_dark_p3.png", &[10, 11, 12, 13, 14], DARK),
            ("compare_light_p1.png", &[0, 1, 2, 8, 9], LIGHT),
        ];
        for (file, rows, bg) in pages {
            compare_sheet(&mut labels, &cases, &shots, rows, bg, dir.join(file));
        }
        scales_sheet(&mut labels, &cases, &shots, dir.join("scales_dark.png"));
        headers_showcase_sheet(
            &mut labels,
            &showcase,
            &showcase_shots,
            dir.join("headers_wrap_showcase.png"),
        );
        std::fs::write(
            dir.join("metrics_summary.md"),
            metrics_markdown(&cases, &shots, &totals),
        )
        .expect("write metrics_summary.md");
    }
}

#[test]
fn webp_sticker_reserves_bottom_right_timestamp_clearance_when_needed() {
    use slovobot_pro::render::painter::paint_quote_with_inspection;

    let bubble = |text: &str| QuoteBubbleInput {
        text: text.to_owned(),
        entities: Default::default(),
        sender_id: 7,
        sender_name: "Тест".to_owned(),
        avatar_rgba: None,
        reply: None,
        album_media: Default::default(),
        media_rgba: None,
        media_kind: QuoteMediaKind::Photo,
        special: None,
        quoted_fragment: None,
        topic_name: None,
        role_badge: None,
        emoji_status: None,
        custom_emojis: Default::default(),
    };
    let job = |text: &str, format: QuoteOutputFormat| QuoteRenderJob {
        messages: vec![bubble(text)],
        output_format: format,
        layout_preset: QuoteLayoutPreset::Compact,
        show_avatar: false,
        show_topic_badge: false,
        show_role_badge: false,
        scale: 1.0,
        smart_crop: true,
        style: QuoteBubbleStyle::Glass,
        twemoji_map: Default::default(),
    };
    let bottom_clearance = |info: &slovobot_pro::render::QuoteLayoutInspection| {
        let b = &info.bubbles[0];
        let body = b.body_rect.as_ref().expect("body rect");
        b.bubble_rect.y + b.bubble_rect.h - (body.y + body.h)
    };

    let long_text =
        "Первая строка\nВторая строка\nТретья строка\nЧетвертая строка\nФинальная строка";
    let short_text = "Первая строка\nВторая строка\nТретья строка\nЧетвертая строка\nок";

    let (_img, info) = paint_quote_with_inspection(&job(
        long_text,
        QuoteOutputFormat::WebpSticker {
            exact_512_edge: false,
        },
    ))
    .expect("render");
    assert!(info.bubbles[0].body_lines >= 2, "ожидались несколько строк");
    let s = info.raster_scale;
    let clearance = bottom_clearance(&info);
    let ref_dim = (info.canvas_w as f32).max(info.canvas_h as f32);
    let expected_min = (6.0 * s) + (ref_dim * 0.075) - 2.0;
    assert!(
        clearance >= expected_min,
        "мало запаса снизу: {clearance:.1} < {expected_min:.1} при scale {s} и ref_dim {ref_dim}"
    );

    let (_img2, info2) = paint_quote_with_inspection(&job(
        short_text,
        QuoteOutputFormat::WebpSticker {
            exact_512_edge: false,
        },
    ))
    .expect("render");
    let s2 = info2.raster_scale;
    let clearance2 = bottom_clearance(&info2);
    assert!(
        clearance2 <= (6.0 + 2.0) * s2,
        "лишний запас снизу: {clearance2} при scale {s2}"
    );

    let (_img3, info3) = paint_quote_with_inspection(&job(
        long_text,
        QuoteOutputFormat::BackdropPhoto {
            backdrop: QuoteBackdrop::default(),
        },
    ))
    .expect("render");
    let s3 = info3.raster_scale;
    let clearance3 = bottom_clearance(&info3);
    assert!(
        (clearance3 - 6.0 * s3).abs() <= 2.0 * s3,
        "backdrop поменял отступ: {clearance3} при scale {s3}"
    );
}

#[test]
fn webp_sticker_timestamp_clearance_accounts_for_ios_padding_deficit() {
    use slovobot_pro::render::painter::paint_quote_with_inspection;

    let job = QuoteRenderJob {
        messages: vec![QuoteBubbleInput {
            sender_id: 7,
            sender_name: "Sanya".to_string(),
            text: "Привет, брат, стикер!".to_string(),
            entities: Default::default(),
            custom_emojis: Default::default(),
            media_rgba: None,
            media_kind: QuoteMediaKind::Photo,
            album_media: Default::default(),
            reply: None,
            quoted_fragment: None,
            special: None,
            topic_name: None,
            role_badge: None,
            emoji_status: None,
            avatar_rgba: None,
        }],
        output_format: QuoteOutputFormat::WebpSticker {
            exact_512_edge: false,
        },
        layout_preset: QuoteLayoutPreset::Compact,
        style: QuoteBubbleStyle::Glass,
        show_avatar: false,
        show_role_badge: false,
        show_topic_badge: false,
        smart_crop: false,
        scale: 1.0,
        twemoji_map: Default::default(),
    };
    let (_img, insp) = paint_quote_with_inspection(&job).expect("рендер стикера");
    let w = insp.canvas_w as f32;
    let h = insp.canvas_h as f32;
    let last = insp
        .bubbles
        .iter()
        .rev()
        .find(|b| !b.is_service)
        .expect("пузырь с телом");
    let body = last.body_rect.expect("body rect");
    let content_bottom = body.y + body.h;

    let min_h = (w * 3.0 / 8.0).max(h);
    let ios_below = (min_h - h) * 2.0 / 3.0;
    let clearance = ios_below + (h - content_bottom);

    let eff_h = h.max(w * 3.0 / 8.0);
    let ref_dim = w.max(eff_h);
    let ts_clear_h = ref_dim * 0.075;
    let deficit = (w * 3.0 / 8.0 - h).max(0.0);

    assert!(
        clearance >= ts_clear_h - 1.5,
        "запас снизу {clearance:.1}px меньше ts_clear_h {ts_clear_h:.1}px при дефиците {deficit:.1}px"
    );
}
