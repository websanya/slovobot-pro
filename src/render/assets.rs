use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use image::{ImageReader, Limits, RgbaImage};
use moka::future::Cache;
use tracing::debug;
use unicode_segmentation::UnicodeSegmentation;

use crate::features::text::is_emoji_grapheme;

const MAX_TWEMOJI_BYTES: usize = 1024 * 1024;
const MAX_DECODE_DIM: u32 = 4096;
const MAX_DECODE_ALLOC_BYTES: u64 = 64 * 1024 * 1024;
const AVATAR_DISK_TTL: Duration = Duration::from_secs(24 * 3600);

/// Decode an untrusted image buffer with strict dimension and allocation limits
/// to prevent PNG/WebP decompression bombs from OOM-killing the container.
pub fn decode_rgba_bounded(bytes: &[u8]) -> Option<RgbaImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_DIM);
    limits.max_image_height = Some(MAX_DECODE_DIM);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);
    reader.decode().ok().map(|d| d.to_rgba8())
}

/// Offload bounded image decoding to Tokio's blocking pool so async workers are never stalled.
pub async fn decode_rgba_bounded_async(bytes: Vec<u8>) -> Option<RgbaImage> {
    tokio::task::spawn_blocking(move || decode_rgba_bounded(&bytes))
        .await
        .ok()
        .flatten()
}

/// Read an HTTP response body up to `max_bytes`, aborting early if exceeded (gzip/payload bomb defense).
pub async fn read_response_bytes_limited(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    if let Some(len) = resp.content_length()
        && len > max_bytes as u64
    {
        return None;
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.ok()? {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return None;
        }
        buf.extend_from_slice(&chunk);
    }
    Some(buf)
}

#[derive(Clone)]
pub struct AssetCache {
    cache_dir: PathBuf,
    twemoji_base_url: String,
    http: reqwest::Client,
    ram_images: Cache<String, Option<Arc<RgbaImage>>>,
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

    /// Remove stale cached PNGs older than `max_age` across disk cache subdirectories
    /// so the mounted cache volume cannot grow without bound over months of uptime.
    pub async fn prune_stale_disk_files(&self, max_age: Duration) -> usize {
        let now = SystemTime::now();
        let mut removed = 0usize;
        for subdir in ["avatars", "cemoji", "twemoji"] {
            let dir = self.cache_dir.join(subdir);
            let Ok(mut entries) = tokio::fs::read_dir(&dir).await else {
                continue;
            };
            while let Ok(Some(entry)) = entries.next_entry().await {
                let Ok(ft) = entry.file_type().await else {
                    continue;
                };
                if !ft.is_file() {
                    continue;
                }
                let Ok(meta) = entry.metadata().await else {
                    continue;
                };
                let Ok(mtime) = meta.modified() else {
                    continue;
                };
                if now.duration_since(mtime).is_ok_and(|age| age > max_age)
                    && tokio::fs::remove_file(entry.path()).await.is_ok()
                {
                    removed += 1;
                }
            }
        }
        if removed > 0 {
            debug!(removed, "pruned stale cached asset files from disk");
        }
        removed
    }

    /// Collect and prefetch Twemoji PNGs for all emoji graphemes appearing in a slice of texts.
    pub async fn prefetch_twemojis_for_texts<'a>(
        &self,
        texts: impl IntoIterator<Item = &'a str>,
    ) -> HashMap<String, Arc<RgbaImage>> {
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

    pub async fn get_twemoji(&self, grapheme: &str) -> Option<Arc<RgbaImage>> {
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
        if let Some(img) = load_image_from_disk(&path, None).await {
            self.ram_images
                .insert(cache_key, Some(Arc::clone(&img)))
                .await;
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
            Ok(resp) if resp.status().is_success() => {
                match read_response_bytes_limited(resp, MAX_TWEMOJI_BYTES).await {
                    Some(bytes) => match decode_rgba_bounded_async(bytes.clone()).await {
                        Some(rgba) => {
                            let _ = tokio::fs::create_dir_all(self.cache_dir.join("twemoji")).await;
                            let _ = tokio::fs::write(&path, &bytes).await;
                            Some(Arc::new(rgba))
                        }
                        None => {
                            debug!(hex = %hex_key, "failed decoding twemoji png");
                            None
                        }
                    },
                    None => None,
                }
            }
            _ => None,
        };

        self.ram_images.insert(cache_key, fetched.clone()).await;
        fetched
    }

    pub async fn get_cached_disk_image(&self, subdir: &str, id: &str) -> Option<Arc<RgbaImage>> {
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
        let max_age = if subdir == "avatars" {
            Some(AVATAR_DISK_TTL)
        } else {
            None
        };
        let loaded = load_image_from_disk(&path, max_age).await;
        if let Some(ref img) = loaded {
            self.ram_images.insert(key, Some(Arc::clone(img))).await;
        }
        loaded
    }

    pub async fn put_cached_disk_image(
        &self,
        subdir: &str,
        id: &str,
        img: RgbaImage,
    ) -> Arc<RgbaImage> {
        let img = Arc::new(img);
        let safe_id: String = id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        if safe_id.is_empty() {
            return img;
        }
        let dir = self.cache_dir.join(subdir);
        let _ = tokio::fs::create_dir_all(&dir).await;
        let path = dir.join(format!("{safe_id}.png"));
        if let Ok(png_bytes) = crate::render::encode::encode_png(&img) {
            let _ = tokio::fs::write(&path, png_bytes).await;
        }
        let key = format!("{subdir}:{safe_id}");
        self.ram_images.insert(key, Some(Arc::clone(&img))).await;
        img
    }
}

async fn load_image_from_disk(path: &Path, max_age: Option<Duration>) -> Option<Arc<RgbaImage>> {
    if let Some(limit) = max_age {
        let meta = tokio::fs::metadata(path).await.ok()?;
        let mtime = meta.modified().ok()?;
        if SystemTime::now()
            .duration_since(mtime)
            .ok()
            .is_some_and(|age| age > limit)
        {
            return None;
        }
    }
    let bytes = tokio::fs::read(path).await.ok()?;
    decode_rgba_bounded_async(bytes).await.map(Arc::new)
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

    #[tokio::test]
    async fn prunes_only_stale_regular_files() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "test_asset_prune_{}_{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
        let cache = AssetCache::new(
            dir.clone(),
            "https://example.invalid".to_owned(),
            reqwest::Client::new(),
        );
        cache.ensure_dirs().unwrap();
        let file = dir.join("avatars").join("123.png");
        tokio::fs::write(&file, b"stub").await.unwrap();

        // Fresh file survives a 1-hour threshold
        assert_eq!(
            cache
                .prune_stale_disk_files(Duration::from_secs(3600))
                .await,
            0
        );
        assert!(file.exists());

        // Zero-age threshold removes the file
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(cache.prune_stale_disk_files(Duration::ZERO).await, 1);
        assert!(!file.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
