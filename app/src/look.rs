//! Desktop look: the light/dark preference and accent color the system reports
//! (via the XDG desktop portal on Linux), applied live.
//!
//! `NYTRA_LOOK=light|dark` and `NYTRA_ACCENT=#rrggbb` override the system, e.g. to
//! capture both themes in smoke runs.

use std::time::Duration;

use futures_util::StreamExt;
use mundy::{ColorScheme, Interest, Preferences};

/// How long startup waits for the desktop before falling back to defaults.
const TIMEOUT: Duration = Duration::from_millis(200);
/// The accent used when the desktop states none.
const DEFAULT_ACCENT: [u8; 3] = [0x58, 0x65, 0xf2];
/// WCAG's minimum for large text and controls: white text on the accent while it
/// stays legible, otherwise black.
const MIN_CONTRAST: f64 = 3.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    pub dark: bool,
    pub accent: [u8; 3],
}

impl Default for Look {
    fn default() -> Self {
        Self {
            dark: true,
            accent: DEFAULT_ACCENT,
        }
    }
}

impl Look {
    /// Reads the current look, blocking briefly so the first frame already matches.
    pub fn detect() -> Self {
        let system = Preferences::once_blocking(interest(), TIMEOUT)
            .map(Self::from)
            .unwrap_or_default();
        system.with_overrides()
    }

    /// Calls `apply` whenever the user changes their desktop look.
    pub async fn watch(mut apply: impl FnMut(Look)) {
        if overridden() {
            return;
        }
        let mut stream = Preferences::stream(interest());
        while let Some(prefs) = stream.next().await {
            apply(Self::from(prefs));
        }
    }

    /// Native window/webview background, painted before the page (no flash on resize).
    /// Must match `Theme.bg` in theme.slint for each theme.
    pub fn background(self) -> (u8, u8, u8, u8) {
        if self.dark {
            (0x12, 0x13, 0x17, 0xff)
        } else {
            (0xff, 0xff, 0xff, 0xff)
        }
    }

    /// Foreground color for text/icons on the accent (`#ffffff` or `#000000`).
    pub fn on_accent(self) -> [u8; 3] {
        if contrast_with_white(self.accent) >= MIN_CONTRAST {
            [0xff, 0xff, 0xff]
        } else {
            [0x00, 0x00, 0x00]
        }
    }

    fn with_overrides(mut self) -> Self {
        match std::env::var("NYTRA_LOOK").as_deref() {
            Ok("light") => self.dark = false,
            Ok("dark") => self.dark = true,
            _ => {}
        }
        if let Some(rgb) = std::env::var("NYTRA_ACCENT")
            .ok()
            .and_then(|s| parse_hex(&s))
        {
            self.accent = rgb;
        }
        self
    }
}

impl From<Preferences> for Look {
    fn from(p: Preferences) -> Self {
        Self {
            // No stated preference → our default, dark.
            dark: !matches!(p.color_scheme, ColorScheme::Light),
            accent: p.accent_color.0.map_or(DEFAULT_ACCENT, |c| {
                let ch = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
                [ch(c.red), ch(c.green), ch(c.blue)]
            }),
        }
    }
}

fn interest() -> Interest {
    Interest::ColorScheme | Interest::AccentColor
}

fn overridden() -> bool {
    std::env::var_os("NYTRA_LOOK").is_some() || std::env::var_os("NYTRA_ACCENT").is_some()
}

fn parse_hex(s: &str) -> Option<[u8; 3]> {
    let s = s.strip_prefix('#').unwrap_or(s);
    if s.len() != 6 {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&s[i..i + 2], 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

/// WCAG contrast ratio between `rgb` and white.
fn contrast_with_white(rgb: [u8; 3]) -> f64 {
    let lin = |c: u8| {
        let c = f64::from(c) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let l = 0.2126 * lin(rgb[0]) + 0.7152 * lin(rgb[1]) + 0.0722 * lin(rgb[2]);
    1.05 / (l + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accent_text_follows_contrast() {
        // Every stock GNOME accent (red, blue, and yellow at exactly 3:1) takes
        // white text; a pale custom accent needs black.
        let on = |accent| Look { dark: true, accent }.on_accent();
        assert_eq!(on([0xe6, 0x2d, 0x42]), [0xff, 0xff, 0xff]);
        assert_eq!(on([0x35, 0x84, 0xe4]), [0xff, 0xff, 0xff]);
        assert_eq!(on([0xc8, 0x88, 0x00]), [0xff, 0xff, 0xff]);
        assert_eq!(on([0xf6, 0xd3, 0x2d]), [0x00, 0x00, 0x00]);
    }

    #[test]
    fn parses_hex() {
        assert_eq!(parse_hex("#e62d42"), Some([0xe6, 0x2d, 0x42]));
        assert_eq!(parse_hex("nope"), None);
    }
}
