//! Lightweight opt-in UI profiling (`NYTRA_PROFILE=1`).
//!
//! When `NYTRA_PROFILE` is unset (or `"0"`), every [`Scope`] is a single
//! `OnceLock` atomic load and adds negligible overhead. When enabled, scopes
//! slower than `NYTRA_PROFILE_MS` (default `1.0` ms) log their elapsed time
//! and counters via `tracing::info!`, and periodic summaries can be printed.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

static ENABLED: OnceLock<bool> = OnceLock::new();
static THRESHOLD_US: OnceLock<u64> = OnceLock::new();

static IMAGE_UPLOADS: AtomicU64 = AtomicU64::new(0);
static CACHE_HITS: AtomicU64 = AtomicU64::new(0);
static CACHE_MISSES: AtomicU64 = AtomicU64::new(0);

pub fn enabled() -> bool {
    *ENABLED.get_or_init(|| {
        std::env::var("NYTRA_PROFILE")
            .ok()
            .is_some_and(|v| !v.is_empty() && v != "0" && v != "false")
    })
}

fn threshold_us() -> u64 {
    *THRESHOLD_US.get_or_init(|| {
        std::env::var("NYTRA_PROFILE_MS")
            .ok()
            .and_then(|v| v.parse::<f64>().ok())
            .map(|ms| (ms.max(0.0) * 1000.0) as u64)
            .unwrap_or(1000)
    })
}

pub fn record_image_upload() {
    if enabled() {
        IMAGE_UPLOADS.fetch_add(1, Ordering::Relaxed);
    }
}

pub fn record_cache_hit() {
    if enabled() {
        CACHE_HITS.fetch_add(1, Ordering::Relaxed);
    }
}

pub fn record_cache_miss() {
    if enabled() {
        CACHE_MISSES.fetch_add(1, Ordering::Relaxed);
    }
}

pub struct Scope {
    name: &'static str,
    detail: Option<String>,
    start: Option<Instant>,
    uploads_start: u64,
    hits_start: u64,
    misses_start: u64,
}

impl Scope {
    #[inline]
    pub fn start(name: &'static str) -> Self {
        if !enabled() {
            return Self {
                name,
                detail: None,
                start: None,
                uploads_start: 0,
                hits_start: 0,
                misses_start: 0,
            };
        }
        Self {
            name,
            detail: None,
            start: Some(Instant::now()),
            uploads_start: IMAGE_UPLOADS.load(Ordering::Relaxed),
            hits_start: CACHE_HITS.load(Ordering::Relaxed),
            misses_start: CACHE_MISSES.load(Ordering::Relaxed),
        }
    }

    #[inline]
    pub fn start_with(name: &'static str, detail: impl FnOnce() -> String) -> Self {
        if !enabled() {
            return Self {
                name,
                detail: None,
                start: None,
                uploads_start: 0,
                hits_start: 0,
                misses_start: 0,
            };
        }
        Self {
            name,
            detail: Some(detail()),
            start: Some(Instant::now()),
            uploads_start: IMAGE_UPLOADS.load(Ordering::Relaxed),
            hits_start: CACHE_HITS.load(Ordering::Relaxed),
            misses_start: CACHE_MISSES.load(Ordering::Relaxed),
        }
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        let Some(start) = self.start else {
            return;
        };
        let elapsed_us = start.elapsed().as_micros() as u64;
        if elapsed_us < threshold_us() {
            return;
        }
        let uploads = IMAGE_UPLOADS
            .load(Ordering::Relaxed)
            .saturating_sub(self.uploads_start);
        let hits = CACHE_HITS
            .load(Ordering::Relaxed)
            .saturating_sub(self.hits_start);
        let misses = CACHE_MISSES
            .load(Ordering::Relaxed)
            .saturating_sub(self.misses_start);
        let ms = elapsed_us as f64 / 1000.0;
        if let Some(detail) = &self.detail {
            tracing::info!(
                target: "nytra::perf",
                scope = self.name,
                detail = %detail,
                ms = format_args!("{ms:.2}"),
                img_uploads = uploads,
                cover_hits = hits,
                cover_misses = misses,
                "perf"
            );
        } else {
            tracing::info!(
                target: "nytra::perf",
                scope = self.name,
                ms = format_args!("{ms:.2}"),
                img_uploads = uploads,
                cover_hits = hits,
                cover_misses = misses,
                "perf"
            );
        }
    }
}
