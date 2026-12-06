use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use image::RgbaImage;
use moka::future::Cache;
use tracing::debug;
use unicode_segmentation::UnicodeSegmentation;

use crate::features::text::is_emoji_grapheme;

#[derive(Clone)]
pub struct AssetCache {
    cache_dir: PathBuf,
    twemoji_base_url: String,
    http: reqwest::Client,
    ram_images: Cache<String, Option<RgbaImage>>,
    offline_twemoji: bool,
}

impl AssetCache {
    pub fn new(cache_dir: PathBuf, twemoji_base_url: String, http: reqwest::Client) -> Self {
        let offline_twemoji = std::env::var("TWEMOJI_OFFLINE")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let ram_images = Cache::builder()
            .max_capacity(1024)
            .time_to_live(Duration::from_secs(3600))
            .build();
        Self {
            cache_dir,
            twemoji_base_url: twemoji_base_url.trim_end_matches('/').to_owned(),
            http,
            ram_images,
            offline_twemoji,
        }
    }

    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(self.cache_dir.join("twemoji"))?;
        std::fs::create_dir_all(self.cache_dir.join("avatars"))?;
        std::fs::create_dir_all(self.cache_dir.join("cemoji"))?;
        Ok(())
    }

    /// Collect and prefetch Twemoji PNGs for all emoji graphemes appearing in a slice of texts.
    pub async fn prefetch_twemojis_for_texts<'a>(
        &self,
        texts: impl IntoIterator<Item = &'a str>,
    ) -> HashMap<String, RgbaImage> {
        let mut keys = HashSet::new();
        for text in texts {
            for g in text.graphemes(true) {
                if is_emoji_grapheme(g) {
                    keys.insert(g.to_owned());
                }
            }
        }
        let mut out = HashMap::new();
        for g in keys {
            if let Some(img) = self.get_twemoji(&g).await {
                out.insert(g, img);
            }
        }
        out
    }

    pub async fn get_twemoji(&self, grapheme: &str) -> Option<RgbaImage> {
        let hex_key = grapheme_to_twemoji_hex(grapheme);
        if hex_key.is_empty() {
            return None;
        }
        let cache_key = format!("twemoji:{hex_key}");
        if let Some(cached) = self.ram_images.get(&cache_key).await {
            return cached;
        }

        let path = self
            .cache_dir
            .join("twemoji")
            .join(format!("{hex_key}.png"));
        if let Some(img) = load_image_from_disk(&path).await {
            self.ram_images.insert(cache_key, Some(img.clone())).await;
            return Some(img);
        }

        if self.offline_twemoji {
            self.ram_images.insert(cache_key, None).await;
            return None;
        }

        let url = format!("{}/{hex_key}.png", self.twemoji_base_url);
        let fetched = match self
            .http
            .get(&url)
            .timeout(Duration::from_secs(5))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => match resp.bytes().await {
                Ok(bytes) => match image::load_from_memory(&bytes) {
                    Ok(dyn_img) => {
                        let _ = tokio::fs::create_dir_all(self.cache_dir.join("twemoji")).await;
                        let _ = tokio::fs::write(&path, &bytes).await;
                        Some(dyn_img.to_rgba8())
                    }
                    Err(err) => {
                        debug!(hex = %hex_key, error = %err, "failed decoding twemoji png");
                        None
                    }
                },
                Err(_) => None,
            },
            _ => None,
        };

        self.ram_images.insert(cache_key, fetched.clone()).await;
        fetched
    }

    pub async fn get_cached_disk_image(&self, subdir: &str, id: &str) -> Option<RgbaImage> {
        let safe_id: String = id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        if safe_id.is_empty() {
            return None;
        }
        let key = format!("{subdir}:{safe_id}");
        if let Some(cached) = self.ram_images.get(&key).await {
            return cached;
        }
        let path = self.cache_dir.join(subdir).join(format!("{safe_id}.png"));
        let loaded = load_image_from_disk(&path).await;
        if loaded.is_some() {
            self.ram_images.insert(key, loaded.clone()).await;
        }
        loaded
    }

    pub async fn put_cached_disk_image(
        &self,
        subdir: &str,
        id: &str,
        img: RgbaImage,
    ) -> Option<RgbaImage> {
        let safe_id: String = id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        if safe_id.is_empty() {
            return Some(img);
        }
        let dir = self.cache_dir.join(subdir);
        let _ = tokio::fs::create_dir_all(&dir).await;
        let path = dir.join(format!("{safe_id}.png"));
        if let Ok(png_bytes) = crate::render::encode::encode_png(&img) {
            let _ = tokio::fs::write(&path, png_bytes).await;
        }
        let key = format!("{subdir}:{safe_id}");
        self.ram_images.insert(key, Some(img.clone())).await;
        Some(img)
    }
}

async fn load_image_from_disk(path: &Path) -> Option<RgbaImage> {
    let bytes = tokio::fs::read(path).await.ok()?;
    image::load_from_memory(&bytes).ok().map(|d| d.to_rgba8())
}

/// Convert a Unicode emoji grapheme cluster to Twemoji filename codepoint sequence.
/// Twemoji drops U+FE0F (variation selector 16) unless U+200D (ZWJ) is present.
pub fn grapheme_to_twemoji_hex(grapheme: &str) -> String {
    let has_zwj = grapheme.chars().any(|c| c == '\u{200D}');
    let parts: Vec<String> = grapheme
        .chars()
        .filter(|&c| has_zwj || c != '\u{FE0F}')
        .map(|c| format!("{:x}", c as u32))
        .collect();
    parts.join("-")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_emojis_to_twemoji_codepoint_keys() {
        assert_eq!(grapheme_to_twemoji_hex("😊"), "1f60a");
        assert_eq!(grapheme_to_twemoji_hex("❤️"), "2764");
        assert_eq!(grapheme_to_twemoji_hex("👍🏽"), "1f44d-1f3fd");
        assert_eq!(grapheme_to_twemoji_hex("🔥"), "1f525");
    }
}
