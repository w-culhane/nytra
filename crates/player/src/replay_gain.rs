//! ReplayGain loudness normalization.
//!
//! Computes a linear volume multiplier from a song's OpenSubsonic
//! [`subsonic::ReplayGain`] metadata and the user's [`ReplayGainConfig`],
//! keeping playback loudness consistent without touching the system mixer
//! volume.

use subsonic::Song;

use crate::Queue;

/// Minimum and maximum allowed pre-amplification in dB.
pub const MIN_PREAMP_DB: f32 = -12.0;
pub const MAX_PREAMP_DB: f32 = 12.0;

/// Safety bounds for the GStreamer `volume` element (`0.0..=10.0`, i.e. up to
/// +20 dB; floor at -60 dB so a malformed tag never mutes a track completely).
const MIN_LINEAR_GAIN: f64 = 0.001;
const MAX_LINEAR_GAIN: f64 = 10.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReplayGainMode {
    Off,
    /// Normalize each track to the same loudness.
    Track,
    /// Normalize by album so relative dynamics between tracks are preserved.
    Album,
    /// Album gain when the queue is a single unshuffled album; track gain when
    /// shuffled, mixed across albums, or a single track.
    #[default]
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReplayGainConfig {
    pub mode: ReplayGainMode,
    /// Pre-amplification in dB applied on top of ReplayGain tags.
    pub preamp_db: f32,
    /// Clamp gain so `linear_gain * peak <= 1.0` when peak metadata is present.
    pub prevent_clipping: bool,
}

impl Default for ReplayGainConfig {
    fn default() -> Self {
        Self {
            mode: ReplayGainMode::Auto,
            preamp_db: 0.0,
            prevent_clipping: true,
        }
    }
}

/// Whether `queue` should use album gain in [`ReplayGainMode::Auto`]:
/// true when unshuffled, containing more than one track, and every track
/// belongs to the same album.
pub(crate) fn queue_is_album(queue: &Queue) -> bool {
    if queue.shuffle() || queue.len() < 2 {
        return false;
    }
    let Some(album_id) = queue.entries()[0]
        .track
        .song
        .album_id
        .as_deref()
        .filter(|id| !id.is_empty())
    else {
        return false;
    };
    queue
        .entries()
        .iter()
        .skip(1)
        .all(|e| e.track.song.album_id.as_deref() == Some(album_id))
}

/// Computes the linear gain multiplier for `song` (1.0 = unity / unchanged).
pub(crate) fn linear_gain(song: &Song, config: ReplayGainConfig, use_album: bool) -> f64 {
    let want_album = match config.mode {
        ReplayGainMode::Off => return 1.0,
        ReplayGainMode::Album => true,
        ReplayGainMode::Track => false,
        ReplayGainMode::Auto => use_album,
    };
    let Some(rg) = song.replay_gain.as_ref() else {
        return 1.0;
    };

    let finite = |v: Option<f32>| v.filter(|x| x.is_finite());
    let (gain_db, peak) = if want_album {
        if let Some(g) = finite(rg.album_gain) {
            (g, finite(rg.album_peak).or_else(|| finite(rg.track_peak)))
        } else if let Some(g) = finite(rg.track_gain) {
            (g, finite(rg.track_peak))
        } else if let Some(g) = finite(rg.fallback_gain) {
            (g, None)
        } else {
            return 1.0;
        }
    } else if let Some(g) = finite(rg.track_gain) {
        (g, finite(rg.track_peak))
    } else if let Some(g) = finite(rg.album_gain) {
        (g, finite(rg.album_peak))
    } else if let Some(g) = finite(rg.fallback_gain) {
        (g, None)
    } else {
        return 1.0;
    };

    let preamp = if config.preamp_db.is_finite() {
        config.preamp_db.clamp(MIN_PREAMP_DB, MAX_PREAMP_DB)
    } else {
        0.0
    };
    let total_db = f64::from(gain_db) + f64::from(preamp);
    let mut linear = 10.0_f64.powf(total_db / 20.0);

    if config.prevent_clipping
        && let Some(peak) = peak
        && peak > 0.0
    {
        let max_linear = 1.0 / f64::from(peak);
        if linear > max_linear {
            linear = max_linear;
        }
    }

    if linear.is_finite() {
        linear.clamp(MIN_LINEAR_GAIN, MAX_LINEAR_GAIN)
    } else {
        1.0
    }
}

#[cfg(test)]
mod tests {
    use subsonic::ReplayGain;

    use super::*;
    use crate::Track;

    fn song_with(album_id: Option<&str>, rg: Option<ReplayGain>) -> Song {
        Song {
            id: "s1".into(),
            title: "Track".into(),
            album_id: album_id.map(str::to_owned),
            replay_gain: rg,
            ..Default::default()
        }
    }

    fn track(id: &str, album_id: Option<&str>) -> Track {
        Track {
            song: Song {
                id: id.into(),
                title: id.into(),
                album_id: album_id.map(str::to_owned),
                ..Default::default()
            },
            stream_url: format!("http://x/{id}"),
            file: None,
        }
    }

    fn assert_close(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-4, "expected {b}, got {a}");
    }

    #[test]
    fn off_always_returns_unity() {
        let song = song_with(
            Some("a1"),
            Some(ReplayGain {
                track_gain: Some(-8.0),
                album_gain: Some(-6.0),
                ..Default::default()
            }),
        );
        let cfg = ReplayGainConfig {
            mode: ReplayGainMode::Off,
            preamp_db: 4.0,
            prevent_clipping: true,
        };
        assert_close(linear_gain(&song, cfg, true), 1.0);
        assert_close(linear_gain(&song, cfg, false), 1.0);
    }

    #[test]
    fn selects_track_or_album_gain_with_fallbacks() {
        let both = song_with(
            Some("a1"),
            Some(ReplayGain {
                track_gain: Some(-6.0),
                album_gain: Some(-12.0),
                ..Default::default()
            }),
        );
        let cfg = |mode| ReplayGainConfig {
            mode,
            preamp_db: 0.0,
            prevent_clipping: false,
        };
        assert_close(
            linear_gain(&both, cfg(ReplayGainMode::Track), true),
            10f64.powf(-6.0 / 20.0),
        );
        assert_close(
            linear_gain(&both, cfg(ReplayGainMode::Album), false),
            10f64.powf(-12.0 / 20.0),
        );
        assert_close(
            linear_gain(&both, cfg(ReplayGainMode::Auto), true),
            10f64.powf(-12.0 / 20.0),
        );
        assert_close(
            linear_gain(&both, cfg(ReplayGainMode::Auto), false),
            10f64.powf(-6.0 / 20.0),
        );

        // Album mode falls back to track gain when album gain is absent.
        let track_only = song_with(
            Some("a1"),
            Some(ReplayGain {
                track_gain: Some(-6.0),
                ..Default::default()
            }),
        );
        assert_close(
            linear_gain(&track_only, cfg(ReplayGainMode::Album), true),
            10f64.powf(-6.0 / 20.0),
        );

        // Fallback gain used if both track and album gains are absent.
        let fallback_only = song_with(
            Some("a1"),
            Some(ReplayGain {
                fallback_gain: Some(-3.0),
                ..Default::default()
            }),
        );
        assert_close(
            linear_gain(&fallback_only, cfg(ReplayGainMode::Auto), false),
            10f64.powf(-3.0 / 20.0),
        );

        // Untagged song stays at unity.
        let untagged = song_with(Some("a1"), None);
        assert_close(
            linear_gain(&untagged, cfg(ReplayGainMode::Auto), false),
            1.0,
        );
    }

    #[test]
    fn preamp_and_clipping_prevention() {
        let song = song_with(
            Some("a1"),
            Some(ReplayGain {
                track_gain: Some(4.0),
                track_peak: Some(0.8),
                ..Default::default()
            }),
        );
        // +4 dB + +2 dB = +6 dB (~1.995x), which would exceed 1/0.8 = 1.25x.
        let clipped = ReplayGainConfig {
            mode: ReplayGainMode::Track,
            preamp_db: 2.0,
            prevent_clipping: true,
        };
        assert_close(linear_gain(&song, clipped, false), 1.25);

        let unclipped = ReplayGainConfig {
            prevent_clipping: false,
            ..clipped
        };
        assert_close(linear_gain(&song, unclipped, false), 10f64.powf(6.0 / 20.0));
    }

    #[test]
    fn handles_non_finite_and_extreme_values() {
        let nan_song = song_with(
            Some("a1"),
            Some(ReplayGain {
                track_gain: Some(f32::NAN),
                album_gain: Some(f32::INFINITY),
                ..Default::default()
            }),
        );
        assert_close(
            linear_gain(&nan_song, ReplayGainConfig::default(), false),
            1.0,
        );

        let huge_song = song_with(
            Some("a1"),
            Some(ReplayGain {
                track_gain: Some(100.0),
                ..Default::default()
            }),
        );
        assert_close(
            linear_gain(
                &huge_song,
                ReplayGainConfig {
                    mode: ReplayGainMode::Track,
                    preamp_db: 0.0,
                    prevent_clipping: false,
                },
                false,
            ),
            MAX_LINEAR_GAIN,
        );
    }

    #[test]
    fn queue_album_context_detection() {
        let mut q = Queue::new(1);
        assert!(!queue_is_album(&q));

        // Single track -> track mode.
        q.replace(vec![track("s1", Some("a1"))], 0);
        assert!(!queue_is_album(&q));

        // Multiple tracks from the same album, unshuffled -> album mode.
        q.replace(vec![track("s1", Some("a1")), track("s2", Some("a1"))], 0);
        assert!(queue_is_album(&q));

        // Shuffled -> track mode.
        q.set_shuffle(true);
        assert!(!queue_is_album(&q));
        q.set_shuffle(false);
        assert!(queue_is_album(&q));

        // Mixed albums -> track mode.
        q.replace(vec![track("s1", Some("a1")), track("s2", Some("a2"))], 0);
        assert!(!queue_is_album(&q));

        // Missing album id -> track mode.
        q.replace(vec![track("s1", None), track("s2", None)], 0);
        assert!(!queue_is_album(&q));
    }
}
