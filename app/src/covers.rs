//! Async cover art loader, bounded in-memory image cache, and artwork wash
//! generator (ported from the cover backdrop gradient algorithm).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use image::RgbaImage;
use slint::{Color, Image, Rgba8Pixel, SharedPixelBuffer};

use crate::offline;
use crate::perf;
use crate::state::{Shared, dirty};

const MAX_CACHED_COVERS: usize = 256;
const SAMPLE_SIZE: u32 = 16;
const WASH_SIZE: u32 = 64;
const SATURATE: f32 = 2.4;

/// UI-thread cache of `slint::Image` handles (which hold GPU texture references
/// in FemtoVG). Caching the `Image` handle directly avoids both pixel buffer
/// copies and redundant OpenGL texture uploads on every UI sync.
struct UiImageCache {
    epoch: u64,
    images: HashMap<CoverKey, Image>,
    order: VecDeque<CoverKey>,
    washes: HashMap<(CoverKey, bool), (Image, Color)>,
}

impl UiImageCache {
    fn new() -> Self {
        Self {
            epoch: 0,
            images: HashMap::new(),
            order: VecDeque::new(),
            washes: HashMap::new(),
        }
    }

    fn sync_epoch(&mut self, epoch: u64) {
        if self.epoch != epoch {
            self.epoch = epoch;
            self.images.clear();
            self.order.clear();
            self.washes.clear();
        }
    }

    fn insert_image(&mut self, key: CoverKey, img: Image) {
        if !self.images.contains_key(&key) {
            if self.images.len() >= MAX_CACHED_COVERS
                && let Some(oldest) = self.order.pop_front()
            {
                self.images.remove(&oldest);
            }
            self.order.push_back(key.clone());
        }
        self.images.insert(key, img);
    }
}

thread_local! {
    static UI_IMAGE_CACHE: RefCell<UiImageCache> = RefCell::new(UiImageCache::new());
}

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
pub struct CoverKey {
    pub id: String,
    pub size: u32,
    pub album: Option<String>,
}

impl CoverKey {
    pub fn new(id: impl Into<String>, size: u32, album: Option<String>) -> Self {
        Self {
            id: id.into(),
            size,
            album,
        }
    }
}

/// Decoded RGBA pixel buffer + tiny 16×16 sample for lazy backdrop washes.
#[derive(Clone)]
struct DecodedCover {
    buffer: SharedPixelBuffer<Rgba8Pixel>,
    sample: Arc<RgbaImage>,
}

#[derive(Debug, Clone)]
pub struct WashResult {
    pub pixels: Arc<Vec<u8>>,
    pub halo: [u8; 3],
}

impl DecodedCover {
    fn to_image(&self) -> Image {
        perf::record_image_upload();
        Image::from_rgba8(self.buffer.clone())
    }

    fn wash_image(&self, dark: bool) -> (Image, Color) {
        perf::record_image_upload();
        let w = compute_wash_from_sample(&self.sample, dark);
        let buf =
            SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&w.pixels, WASH_SIZE, WASH_SIZE);
        let halo = Color::from_rgb_u8(w.halo[0], w.halo[1], w.halo[2]);
        (Image::from_rgba8(buf), halo)
    }
}

/// Thread-safe cover decoding cache shared across UI views.
pub struct CoverCache {
    entries: Mutex<LruEntries>,
    in_flight: Mutex<HashSet<CoverKey>>,
    epoch: AtomicU64,
}

struct LruEntries {
    map: HashMap<CoverKey, DecodedCover>,
    order: VecDeque<CoverKey>,
}

impl LruEntries {
    fn get(&mut self, key: &CoverKey) -> Option<DecodedCover> {
        let val = self.map.get(key)?.clone();
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key.clone());
        Some(val)
    }

    fn insert(&mut self, key: CoverKey, val: DecodedCover) {
        if self.map.contains_key(&key) {
            if let Some(pos) = self.order.iter().position(|k| k == &key) {
                self.order.remove(pos);
            }
        } else if self.map.len() >= MAX_CACHED_COVERS
            && let Some(oldest) = self.order.pop_front()
        {
            self.map.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.map.insert(key, val);
    }
}

impl Default for CoverCache {
    fn default() -> Self {
        Self::new()
    }
}

impl CoverCache {
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(LruEntries {
                map: HashMap::new(),
                order: VecDeque::new(),
            }),
            in_flight: Mutex::new(HashSet::new()),
            epoch: AtomicU64::new(1),
        }
    }

    pub fn clear(&self) {
        let mut entries = self.entries.lock().unwrap();
        entries.map.clear();
        entries.order.clear();
        self.in_flight.lock().unwrap().clear();
        self.epoch.fetch_add(1, Ordering::Release);
    }

    /// Returns a cached Slint `Image` if already decoded (reusing the same
    /// GPU texture handle); otherwise queues async loading & decoding and
    /// temporarily falls back to any already-decoded size for `id`.
    pub fn get_or_load(
        self: &Arc<Self>,
        shared: &Arc<Shared>,
        id: Option<&str>,
        size: u32,
        album: Option<&str>,
    ) -> Option<Image> {
        let id = id.filter(|s| !s.is_empty())?;
        let key = CoverKey::new(id, size, album.map(str::to_owned));
        let epoch = self.epoch.load(Ordering::Acquire);

        // Fast path: UI-thread Slint Image handle cache (O(1), zero copy, zero GPU upload).
        let cached = UI_IMAGE_CACHE.with(|cell| {
            let mut ui = cell.borrow_mut();
            ui.sync_epoch(epoch);
            ui.images.get(&key).cloned()
        });
        if let Some(img) = cached {
            perf::record_cache_hit();
            return Some(img);
        }

        // Check decoded pixel cache; if missing, look for any already-decoded size as placeholder.
        let (exact_decoded, fallback_key_decoded) = {
            let mut entries = self.entries.lock().unwrap();
            if let Some(decoded) = entries.get(&key) {
                (Some(decoded), None)
            } else {
                let fb = entries
                    .order
                    .iter()
                    .rev()
                    .find(|k| k.id == id)
                    .cloned()
                    .and_then(|fk| entries.get(&fk).map(|d| (fk, d)));
                (None, fb)
            }
        };

        if let Some(decoded) = exact_decoded {
            perf::record_cache_hit();
            let img = decoded.to_image();
            UI_IMAGE_CACHE.with(|cell| {
                let mut ui = cell.borrow_mut();
                ui.sync_epoch(epoch);
                ui.insert_image(key, img.clone());
            });
            return Some(img);
        }

        perf::record_cache_miss();
        self.spawn_load(shared, key);

        if let Some((fb_key, fb_decoded)) = fallback_key_decoded {
            let img = UI_IMAGE_CACHE.with(|cell| {
                let mut ui = cell.borrow_mut();
                ui.sync_epoch(epoch);
                if let Some(existing) = ui.images.get(&fb_key) {
                    return existing.clone();
                }
                let built = fb_decoded.to_image();
                ui.insert_image(fb_key, built.clone());
                built
            });
            return Some(img);
        }

        None
    }

    /// Returns the backdrop wash image and halo color for `id` if available,
    /// falling back to any already-decoded size for `id`, or queues a load.
    pub fn wash_or_load(
        self: &Arc<Self>,
        shared: &Arc<Shared>,
        id: Option<&str>,
        preferred_size: u32,
        album: Option<&str>,
        dark: bool,
    ) -> Option<(Image, Color)> {
        let id = id.filter(|s| !s.is_empty())?;
        let exact = CoverKey::new(id, preferred_size, album.map(str::to_owned));
        let epoch = self.epoch.load(Ordering::Acquire);

        let cached_wash = UI_IMAGE_CACHE.with(|cell| {
            let mut ui = cell.borrow_mut();
            ui.sync_epoch(epoch);
            ui.washes.get(&(exact.clone(), dark)).cloned()
        });
        if let Some(hit) = cached_wash {
            perf::record_cache_hit();
            return Some(hit);
        }

        let found = {
            let mut entries = self.entries.lock().unwrap();
            if let Some(decoded) = entries.get(&exact) {
                Some((exact.clone(), decoded))
            } else {
                entries
                    .order
                    .iter()
                    .rev()
                    .find(|k| k.id == id)
                    .cloned()
                    .and_then(|fk| entries.get(&fk).map(|d| (fk, d)))
            }
        };

        if let Some((found_key, decoded)) = found {
            let result = UI_IMAGE_CACHE.with(|cell| {
                let mut ui = cell.borrow_mut();
                ui.sync_epoch(epoch);
                if let Some(existing) = ui.washes.get(&(found_key.clone(), dark)) {
                    return existing.clone();
                }
                let built = decoded.wash_image(dark);
                if ui.washes.len() >= 64 {
                    ui.washes.clear();
                }
                ui.washes.insert((found_key, dark), built.clone());
                ui.washes.insert((exact, dark), built.clone());
                built
            });
            return Some(result);
        }

        self.spawn_load(shared, exact);
        None
    }

    fn spawn_load(self: &Arc<Self>, shared: &Arc<Shared>, key: CoverKey) {
        {
            let mut in_flight = self.in_flight.lock().unwrap();
            if !in_flight.insert(key.clone()) {
                return;
            }
        }
        let cache = Arc::clone(self);
        let shared = Arc::clone(shared);
        let session_gen = shared.generation();
        crate::runtime::spawn(async move {
            let result = Self::load_one(&cache, &shared, &key).await;
            cache.in_flight.lock().unwrap().remove(&key);
            if let Some(decoded) = result
                && shared.generation() == session_gen
            {
                cache.entries.lock().unwrap().insert(key, decoded);
                shared.notify(dirty::COVERS);
            }
        });
    }

    async fn load_one(
        cache: &Arc<Self>,
        shared: &Arc<Shared>,
        key: &CoverKey,
    ) -> Option<DecodedCover> {
        let client = shared.client()?;
        let offline = shared.offline();
        let unreachable = shared.unreachable();
        let on_upgraded = {
            let cache = Arc::clone(cache);
            let shared = Arc::clone(shared);
            let key = key.clone();
            Arc::new(move || {
                cache.entries.lock().unwrap().map.remove(&key);
                cache.epoch.fetch_add(1, Ordering::Release);
                shared.notify(dirty::COVERS);
            }) as Arc<dyn Fn() + Send + Sync>
        };
        let bytes = offline::load_cover_bytes(
            &client,
            &offline,
            unreachable,
            &key.id,
            key.size,
            key.album.as_deref(),
            Some(on_upgraded),
        )
        .await?;
        tokio::task::spawn_blocking(move || decode_cover(&bytes))
            .await
            .ok()
            .flatten()
    }
}

fn decode_cover(bytes: &[u8]) -> Option<DecodedCover> {
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (width, height) = img.dimensions();
    let sample = image::imageops::resize(
        &img,
        SAMPLE_SIZE,
        SAMPLE_SIZE,
        image::imageops::FilterType::Triangle,
    );
    let raw = img.into_raw();
    let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&raw, width, height);
    Some(DecodedCover {
        buffer,
        sample: Arc::new(sample),
    })
}

fn saturate_rgb([r, g, b]: [f32; 3], s: f32) -> [f32; 3] {
    [
        (0.213 + 0.787 * s) * r + (0.715 - 0.715 * s) * g + (0.072 - 0.072 * s) * b,
        (0.213 - 0.213 * s) * r + (0.715 + 0.285 * s) * g + (0.072 - 0.072 * s) * b,
        (0.213 - 0.213 * s) * r + (0.715 - 0.715 * s) * g + (0.072 + 0.928 * s) * b,
    ]
}

fn region_average(sample: &RgbaImage, x0: u32, y0: u32, x1: u32, y1: u32) -> [f32; 3] {
    let (mut r, mut g, mut b, mut n) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    for y in y0..y1 {
        for x in x0..x1 {
            let p = sample.get_pixel(x, y).0;
            let [pr, pg, pb] = [f32::from(p[0]), f32::from(p[1]), f32::from(p[2])];
            let chroma = pr.max(pg).max(pb) - pr.min(pg).min(pb);
            let weight = 8.0 + chroma * chroma / 64.0;
            r += pr * weight;
            g += pg * weight;
            b += pb * weight;
            n += weight;
        }
    }
    if n == 0.0 {
        [0.0, 0.0, 0.0]
    } else {
        [r / n, g / n, b / n]
    }
}

fn mix_rgb(under: [f32; 3], over: [f32; 3], alpha: f32) -> [f32; 3] {
    [
        under[0] + (over[0] - under[0]) * alpha,
        under[1] + (over[1] - under[1]) * alpha,
        under[2] + (over[2] - under[2]) * alpha,
    ]
}

fn luminance(rgb: [f32; 3]) -> f32 {
    let lin = |c: f32| {
        let v = (c / 255.0).clamp(0.0, 1.0);
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(rgb[0]) + 0.7152 * lin(rgb[1]) + 0.0722 * lin(rgb[2])
}

/// Computes the 64x64 soft gradient wash image (5 radial lobes + base tint,
/// WCAG-bounded contrast against text & muted foregrounds) and halo glow color.
#[cfg(test)]
pub fn compute_wash(img: &RgbaImage, dark: bool) -> WashResult {
    let sample = image::imageops::resize(
        img,
        SAMPLE_SIZE,
        SAMPLE_SIZE,
        image::imageops::FilterType::Triangle,
    );
    compute_wash_from_sample(&sample, dark)
}

fn compute_wash_from_sample(sample: &RgbaImage, dark: bool) -> WashResult {
    let (bright, alpha) = if dark { (0.6, 0.7) } else { (1.1, 0.4) };
    let tone = |c: [f32; 3]| -> [f32; 3] {
        let s = saturate_rgb(c, SATURATE);
        [
            (s[0] * bright).clamp(0.0, 255.0),
            (s[1] * bright).clamp(0.0, 255.0),
            (s[2] * bright).clamp(0.0, 255.0),
        ]
    };

    let h = SAMPLE_SIZE / 2;
    let q = SAMPLE_SIZE / 4;
    let raw_base = region_average(sample, 0, 0, SAMPLE_SIZE, SAMPLE_SIZE);
    let base = tone(raw_base);

    let sat = saturate_rgb(raw_base, 1.8).map(|v| v.clamp(0.0, 255.0));
    let peak = sat[0].max(sat[1]).max(sat[2]);
    let halo = if dark {
        if peak < 12.0 {
            [155, 160, 170]
        } else {
            let scale = (175.0 / peak).max(1.0);
            sat.map(|v| (v * scale).clamp(0.0, 255.0).round() as u8)
        }
    } else if peak > 220.0 {
        [140, 145, 155]
    } else {
        sat.map(|v| v.round() as u8)
    };

    let glows: [([f32; 2], f32, [f32; 3]); 5] = [
        ([0.0, 0.0], 0.70, tone(region_average(sample, 0, 0, h, h))),
        (
            [1.0, 0.0],
            0.70,
            tone(region_average(sample, h, 0, SAMPLE_SIZE, h)),
        ),
        (
            [0.0, 1.0],
            0.70,
            tone(region_average(sample, 0, h, h, SAMPLE_SIZE)),
        ),
        (
            [1.0, 1.0],
            0.70,
            tone(region_average(sample, h, h, SAMPLE_SIZE, SAMPLE_SIZE)),
        ),
        (
            [0.5, 0.5],
            0.60,
            tone(region_average(
                sample,
                q,
                q,
                SAMPLE_SIZE - q,
                SAMPLE_SIZE - q,
            )),
        ),
    ];

    // WCAG safety veil against `Theme.bg`, `text` and `muted` (theme.slint).
    let (bg, text, muted) = if dark {
        (
            [0x12 as f32, 0x13 as f32, 0x17 as f32],
            [0xec as f32, 0xec as f32, 0xee as f32],
            [0x9d as f32, 0x9e as f32, 0xa6 as f32],
        )
    } else {
        (
            [255.0, 255.0, 255.0],
            [0x17 as f32, 0x18 as f32, 0x1c as f32],
            [0x5c as f32, 0x5d as f32, 0x66 as f32],
        )
    };
    let mut bound = mix_rgb(bg, base, alpha);
    for (_, _, glow) in glows.iter().rev() {
        let mixed = mix_rgb(bound, *glow, alpha);
        for i in 0..3 {
            bound[i] = if dark {
                mixed[i].max(bound[i])
            } else {
                mixed[i].min(bound[i])
            };
        }
    }
    let contrast = |ink: [f32; 3], surface: [f32; 3]| -> f32 {
        let a = luminance(ink) + 0.05;
        let b = luminance(surface) + 0.05;
        if dark { a / b } else { b / a }
    };
    let pad = |c: [f32; 3]| -> [f32; 3] {
        c.map(|v| {
            if dark {
                (v + 2.0).min(255.0)
            } else {
                (v - 2.0).max(0.0)
            }
        })
    };
    let mut safe_fade = 0.0f32;
    for fade in 0..=100 {
        let f = fade as f32 / 100.0;
        let surface = pad(mix_rgb(bound, bg, f));
        if contrast(text, surface) >= 4.5 && contrast(muted, surface) >= 4.5 {
            safe_fade = f;
            break;
        }
    }

    let mut pixels = vec![0u8; (WASH_SIZE * WASH_SIZE * 4) as usize];
    for py in 0..WASH_SIZE {
        let ny = py as f32 / (WASH_SIZE - 1) as f32;
        for px in 0..WASH_SIZE {
            let nx = px as f32 / (WASH_SIZE - 1) as f32;
            let mut rgb = mix_rgb(bg, base, alpha);
            // Layer bottom-to-top (center lobe is last in CSS stack -> drawn first here).
            for (at, radius, glow) in glows.iter().rev() {
                let dx = nx - at[0];
                let dy = ny - at[1];
                let dist = (dx * dx + dy * dy).sqrt() / radius;
                if dist < 1.0 {
                    // Smooth radial falloff.
                    let t = 1.0 - dist;
                    let a = alpha * t * t * (3.0 - 2.0 * t);
                    rgb = mix_rgb(rgb, *glow, a);
                }
            }
            rgb = mix_rgb(rgb, bg, safe_fade);
            let idx = ((py * WASH_SIZE + px) * 4) as usize;
            pixels[idx] = rgb[0].clamp(0.0, 255.0).round() as u8;
            pixels[idx + 1] = rgb[1].clamp(0.0, 255.0).round() as u8;
            pixels[idx + 2] = rgb[2].clamp(0.0, 255.0).round() as u8;
            pixels[idx + 3] = 255;
        }
    }

    WashResult {
        pixels: Arc::new(pixels),
        halo,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wash_maintains_contrast_on_bright_cover() {
        let bright = RgbaImage::from_pixel(32, 32, image::Rgba([255, 240, 200, 255]));
        let wash = compute_wash(&bright, true);
        assert_eq!(wash.pixels.len(), (WASH_SIZE * WASH_SIZE * 4) as usize);
        // Dark mode wash must stay dark enough for readable light text.
        assert!(wash.pixels[0] < 130);
    }
}
