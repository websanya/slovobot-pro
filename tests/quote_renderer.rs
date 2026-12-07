use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use image::{Rgba, RgbaImage};

use slovobot_pro::render::{
    QuoteBubbleInput, QuoteEntity, QuoteEntityKind, QuoteOutputFormat, QuoteRenderJob,
    QuoteReplyPreview, render_sync,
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
                role_badge: Some("владелец".to_owned()),
                avatar_rgba: Some(synthetic_avatar()),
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
                reply: None,
                media_rgba: None,
                custom_emojis: custom_emojis.clone(),
            },
            QuoteBubbleInput {
                sender_id: 1001,
                sender_name: "Вебсаня".to_owned(),
                role_badge: Some("владелец".to_owned()),
                avatar_rgba: Some(synthetic_avatar()),
                text: "Второе сообщение подряд — склеивается в одну группу!".to_owned(),
                entities: vec![],
                reply: None,
                media_rgba: None,
                custom_emojis: HashMap::new(),
            },
            QuoteBubbleInput {
                sender_id: 2002,
                sender_name: "Кирилл Тестов".to_owned(),
                role_badge: Some("админ".to_owned()),
                avatar_rgba: None, // tests deterministic gradient initials fallback
                text: "А это ответ с медиа и умной обрезкой 🔥".to_owned(),
                entities: vec![],
                reply: Some(QuoteReplyPreview {
                    author_id: 1001,
                    author_name: "Вебсаня".to_owned(),
                    snippet: "Проверка цитаты: жирный, курсив, код и 😊🔥".to_owned(),
                }),
                media_rgba: Some(synthetic_photo()),
                custom_emojis: HashMap::new(),
            },
        ],
        scale: 2.0,
        output_format: QuoteOutputFormat::PngImage,
        show_role_badge: true,
        smart_crop: true,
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
