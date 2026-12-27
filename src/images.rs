//! GPU texture cache.
//!
//! Decoding happens on a blocking thread pool; the UI thread only ever uploads
//! ready RGBA buffers. Textures are LRU-evicted under a fixed budget so a long
//! reading session cannot balloon VRAM.
//!
//! The cache is also the single source of truth for *what is happening* while
//! an image is not ready yet: pending entries carry real download progress and
//! failures keep their reason so the reader can show a spinner or a useful
//! retry overlay instead of an endless blank page.

use std::collections::HashMap;

/// Memory budget for decoded textures. Pages can be tens of megabytes each, so
/// the budget is in bytes rather than "number of entries"; the current page and
/// its prefetches are always kept because they are touched every frame.
const BYTE_BUDGET: usize = 384 * 1024 * 1024;
/// Current page + two next prefetches + one previous prefetch. Keeping the
/// floor at four lets the byte budget actually evict older pages (a floor of
/// eight could hold >600 MB of GPU textures).
const MIN_ENTRIES: usize = 4;
/// GPUs (and egui's wgpu backend) refuse textures with a side longer than
/// 8192 px; uploading a taller webtoon strip used to panic the whole app.
/// Every decoded image is therefore bounded on BOTH axes, even when its width
/// is already below `max_width`.
const MAX_TEXTURE_SIDE: u32 = 8192;

pub struct CachedTexture {
    pub tex: egui::TextureHandle,
    pub last_used: u64,
    bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadStage {
    Downloading,
    Decoding,
}

/// Live progress for an image request. `total == None` means the server did
/// not send a Content-Length, so callers should show an indeterminate spinner.
#[derive(Clone, Debug)]
pub struct LoadInfo {
    pub loaded: u64,
    pub total: Option<u64>,
    pub stage: LoadStage,
}

impl LoadInfo {
    /// Download progress mapped to 0..=90 % of the overall "image ready" bar,
    /// reserving the last stretch for decode/upload. `Decoding` is 96 %.
    pub fn fraction(&self) -> Option<f32> {
        match self.stage {
            LoadStage::Downloading => self
                .total
                .filter(|t| *t > 0)
                .map(|t| (self.loaded as f32 / t as f32).clamp(0.0, 1.0) * 0.90),
            LoadStage::Decoding => Some(0.96),
        }
    }
}

#[derive(Clone, Debug)]
pub enum ImageStatus {
    Loading(LoadInfo),
    Failed(String),
}

#[derive(Default)]
pub struct ImageCache {
    map: HashMap<String, CachedTexture>,
    pending: HashMap<String, LoadInfo>,
    failed: HashMap<String, String>,
    frame: u64,
    bytes: usize,
}

impl ImageCache {
    pub fn begin_frame(&mut self) {
        self.frame += 1;
    }

    pub fn get(&mut self, key: &str) -> Option<&egui::TextureHandle> {
        let frame = self.frame;
        if let Some(entry) = self.map.get_mut(key) {
            entry.last_used = frame;
            return Some(&entry.tex);
        }
        None
    }

    /// True when a request for this key is already in flight.
    pub fn claim(&mut self, key: &str) -> bool {
        if self.map.contains_key(key) || self.pending.contains_key(key) || self.failed.contains_key(key) {
            return false;
        }
        self.pending.insert(
            key.to_string(),
            LoadInfo {
                loaded: 0,
                total: None,
                stage: LoadStage::Downloading,
            },
        );
        true
    }

    #[allow(dead_code)]
    pub fn fail(&mut self, key: &str) {
        self.fail_with(key, "image could not be loaded");
    }

    pub fn fail_with(&mut self, key: &str, reason: impl Into<String>) {
        self.pending.remove(key);
        let reason = reason.into();
        let reason = if reason.trim().is_empty() {
            "image could not be loaded".to_string()
        } else {
            reason
        };
        self.failed.insert(key.to_string(), reason);
    }

    /// Record streamed byte progress from a worker thread's message.
    pub fn set_progress(&mut self, key: &str, loaded: u64, total: Option<u64>) {
        if let Some(info) = self.pending.get_mut(key) {
            info.loaded = loaded;
            info.total = total.filter(|t| *t > 0);
            info.stage = LoadStage::Downloading;
        }
    }

    /// Bytes are complete; decoding/uploading is now the remaining step.
    pub fn set_decoding(&mut self, key: &str, loaded: u64, total: Option<u64>) {
        if let Some(info) = self.pending.get_mut(key) {
            info.loaded = loaded;
            info.total = total.filter(|t| *t > 0).or(Some(loaded.max(1)));
            info.stage = LoadStage::Decoding;
        }
    }

    pub fn status(&self, key: &str) -> Option<ImageStatus> {
        if let Some(info) = self.pending.get(key) {
            Some(ImageStatus::Loading(info.clone()))
        } else {
            self.failed
                .get(key)
                .map(|reason| ImageStatus::Failed(reason.clone()))
        }
    }

    /// Allow a failed page to be requested again.
    pub fn clear_failed(&mut self, key: &str) {
        self.failed.remove(key);
    }

    /// Forget all cached failures (e.g. after switching proxy/network so a
    /// transient old-client error does not stick for the rest of the session).
    pub fn clear_all_failed(&mut self) {
        self.failed.clear();
    }

    #[allow(dead_code)]
    pub fn is_pending(&self, key: &str) -> bool {
        self.pending.contains_key(key)
    }

    /// True while any image is being downloaded/decoded; the app uses this to
    /// animate its spinners without repainting at 60 fps when everything is idle.
    pub fn any_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn insert(&mut self, key: String, image: egui::ColorImage, ctx: &egui::Context) {
        self.pending.remove(&key);
        self.failed.remove(&key);
        let bytes = image.width() * image.height() * 4;
        let tex = ctx.load_texture(
            format!("kalak-{key}"),
            image,
            egui::TextureOptions::LINEAR,
        );
        if let Some(old) = self.map.remove(&key) {
            self.bytes = self.bytes.saturating_sub(old.bytes);
        }
        self.bytes = self.bytes.saturating_add(bytes);
        self.map.insert(
            key,
            CachedTexture {
                tex,
                last_used: self.frame,
                bytes,
            },
        );
        self.evict();
    }

    fn evict(&mut self) {
        while self.bytes > BYTE_BUDGET && self.map.len() > MIN_ENTRIES {
            let Some(oldest) = self
                .map
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(entry) = self.map.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub(entry.bytes);
            }
        }
    }
}

/// Decode any supported image into RGBA8, downscaling when it exceeds
/// `max_width` or the GPU's maximum texture side (keeps VRAM, upload time and
/// texture limits predictable).
pub fn decode(bytes: &[u8], max_width: u32) -> Result<egui::ColorImage, String> {
    let img = image::load_from_memory(bytes).map_err(|e| e.to_string())?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return Err("empty image".to_string());
    }
    let bound_w = if max_width > 0 {
        max_width.min(MAX_TEXTURE_SIDE)
    } else {
        MAX_TEXTURE_SIDE
    };
    let bound_h = MAX_TEXTURE_SIDE;
    let img = if w > bound_w || h > bound_h {
        // Fit entirely inside the bounds. A small safety margin (floor) and
        // thumbnail's aspect-preserving fit guarantee neither side can exceed
        // the GPU limit after rounding.
        let scale = (bound_w as f64 / w as f64).min(bound_h as f64 / h as f64);
        let nw = ((w as f64 * scale).floor() as u32).clamp(1, bound_w);
        let nh = ((h as f64 * scale).floor() as u32).clamp(1, bound_h);
        img.thumbnail(nw, nh)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    Ok(egui::ColorImage::from_rgba_unmultiplied(
        [w as usize, h as usize],
        rgba.as_raw(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_bytes(w: u32, h: u32) -> Vec<u8> {
        let mut img = image::RgbaImage::new(w, h);
        // A little non-uniform content so the encoder really produces an image.
        img.put_pixel(0, 0, image::Rgba([255, 0, 0, 255]));
        img.put_pixel(w - 1, h - 1, image::Rgba([0, 0, 255, 255]));
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn tall_webtoon_pages_are_bounded_by_the_gpu_texture_limit() {
        // Reproduces the real ManhuaPlus page that panicked the reader:
        // 1200x10238 exceeds egui/wgpu's 8192 px maximum texture side.
        let bytes = png_bytes(300, 10238);
        let img = decode(&bytes, 2400).expect("tall page must decode");
        assert!(img.width() >= 1 && img.height() >= 1);
        assert!(
            img.height() as u32 <= MAX_TEXTURE_SIDE,
            "height {} exceeded texture limit",
            img.height()
        );
        assert!(img.width() as u32 <= MAX_TEXTURE_SIDE);
        // Aspect ratio is preserved closely (vertical strip stays vertical).
        let ratio_in = 300.0 / 10238.0;
        let ratio_out = img.width() as f32 / img.height() as f32;
        assert!((ratio_in - ratio_out as f64).abs() < 0.002, "{ratio_in} vs {ratio_out}");
    }

    #[test]
    fn narrow_tall_sources_are_still_downscaled_and_small_images_are_not_upscaled() {
        let tall = png_bytes(300, 12000);
        let img = decode(&tall, 2400).unwrap();
        assert!(img.width() <= 300);
        assert!(img.height() as u32 <= MAX_TEXTURE_SIDE);

        let small = png_bytes(32, 48);
        let img = decode(&small, 320).unwrap();
        assert_eq!((img.width(), img.height()), (32, 48));
    }
}
