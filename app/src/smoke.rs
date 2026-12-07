//! Offscreen UI snapshots using Slint's software renderer (implemented in Phase 7).

use std::path::PathBuf;

pub fn dir() -> Option<PathBuf> {
    std::env::var_os("NYTRA_SMOKE").map(PathBuf::from)
}
