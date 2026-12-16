//! The Settings page's formatting and sync status logic, shared by Settings
//! and the toolbar's sync indicator.

use std::time::Duration;

use library::{DownloadSize, TrackDownload, Usage};

use crate::config::KBPS_CHOICES;
use crate::offline::{self, DownloadActivity, Held, MetadataStep, SyncState};
use crate::views::count;

/// Under the automatic sync switch: what it does, or why it's waiting.
/// `started`: whether anything is downloaded (unknown until measured).
pub(crate) fn auto_sync_note(on: bool, started: Option<bool>, held: Option<&Held>) -> String {
    if !on {
        "Off: new music downloads only when you press Sync".to_owned()
    } else if started == Some(false) {
        "Starts after your first Sync, and stops if you remove the downloads".to_owned()
    } else {
        match held {
            Some(Held::Metered) => {
                "Waiting: the connection is metered. Sync still downloads".to_owned()
            }
            Some(Held::Space { needed, free }) => format!(
                "Waiting for room: needs ~{}, {} free",
                fmt_bytes(*needed),
                fmt_bytes(*free)
            ),
            None => format!(
                "Downloads new music every {} hours and when the server is back, while Nytra is open",
                offline::AUTO_SYNC_EVERY.as_secs() / 3600
            ),
        }
    }
}

/// "1 song", "4,919 songs".
pub(crate) fn songs_count(n: usize) -> String {
    match n {
        1 => "1 song".into(),
        n => format!("{} songs", count(n)),
    }
}

/// The bitrates to choose from: those offered, and `current` if
/// `config.toml` asks for another.
pub(crate) fn quality_choices(current: u32) -> Vec<u32> {
    let mut choices = KBPS_CHOICES.to_vec();
    if !choices.contains(&current) {
        choices.push(current);
    }
    choices
}

pub(crate) fn quality_name(kbps: u32) -> &'static str {
    match kbps {
        0..=96 => "Small",
        97..=128 => "Balanced",
        129..=160 => "High",
        _ => "Highest",
    }
}

/// The downloaded songs kept at another quality than `kbps`.
pub(crate) fn outdated(usage: Option<&Usage>, kbps: u32) -> usize {
    usage
        .and_then(|u| u.qualities.iter().find(|q| q.kbps == kbps))
        .map_or(0, |q| q.outdated)
}

/// The whole library's size with every song at `kbps`: measured once every
/// song is known, else estimated from the albums' total length.
pub(crate) fn size_at(usage: Option<&Usage>, album_seconds: Option<u64>, kbps: u32) -> Option<u64> {
    usage
        .filter(|u| u.metadata_synced)
        .and_then(|u| u.qualities.iter().find(|q| q.kbps == kbps))
        .map(|q| q.bytes)
        .or_else(|| album_seconds.map(|s| s * u64::from(kbps) * 125))
}

// ---- What's syncing --------------------------------------------------------

/// What's under way, shared by Settings and the toolbar's sync indicator so
/// they never disagree. A file sync's downloads win over a Refresh running
/// alongside, and its failure over a Refresh started after it.
#[derive(Debug, Clone, PartialEq)]
pub enum SyncPhase {
    Downloading {
        done: usize,
        total: usize,
    },
    Failed(String),
    Preparing,
    /// A metadata sync: Refresh's, or the file sync's first step.
    Metadata(MetadataStep),
}

impl SyncPhase {
    /// `None` when nothing is syncing and the last sync didn't fail.
    pub fn of(state: &SyncState, refreshing: bool, metadata: MetadataStep) -> Option<Self> {
        match state {
            SyncState::Downloading { done, total, .. } => Some(Self::Downloading {
                done: *done,
                total: *total,
            }),
            SyncState::Failed(why) => Some(Self::Failed(why.clone())),
            SyncState::Preparing => Some(Self::Preparing),
            _ if refreshing || *state == SyncState::Listing => Some(Self::Metadata(metadata)),
            _ => None,
        }
    }

    /// In a few words, e.g. "Downloading 120 of 5,784…".
    pub fn detail(&self) -> String {
        match self {
            Self::Downloading { done, total } => {
                format!("Downloading {} of {}…", count(*done), count(*total))
            }
            Self::Failed(why) => format!("Sync stopped: {why}"),
            Self::Preparing => "Preparing downloads…".into(),
            Self::Metadata(MetadataStep::Starting) => "Refreshing metadata…".into(),
            Self::Metadata(MetadataStep::Songs { done, total }) => format!(
                "Refreshing metadata… {} of {} songs",
                count(*done),
                count(*total)
            ),
            Self::Metadata(MetadataStep::Saving) => "Saving metadata…".into(),
        }
    }

    /// The toolbar indicator's shorter label, e.g. "Syncing 120 / 5,784".
    pub fn label(&self) -> String {
        match self {
            Self::Downloading { done, total } => {
                format!("Syncing {} / {}", count(*done), count(*total))
            }
            Self::Failed(_) => "Sync stopped".into(),
            Self::Preparing => "Preparing downloads…".into(),
            Self::Metadata(MetadataStep::Starting) => "Refreshing…".into(),
            Self::Metadata(MetadataStep::Songs { done, total }) => {
                format!("Refreshing {} / {}", count(*done), count(*total))
            }
            Self::Metadata(MetadataStep::Saving) => "Saving metadata…".into(),
        }
    }

    /// How far along, 0 to 1; `None` when under way by an unknown amount.
    pub fn progress(&self) -> Option<f64> {
        match self {
            Self::Downloading { done, total } => {
                (*total > 0).then(|| (*done as f64 / *total as f64).min(1.0))
            }
            Self::Metadata(step) => step.fraction(),
            Self::Failed(_) | Self::Preparing => None,
        }
    }
}

/// Settings' first line: what's syncing, or else how the library stands.
pub(crate) fn status_line(
    phase: Option<&SyncPhase>,
    skipped: Option<&(usize, String)>,
    usage: Option<&Usage>,
    activity: &DownloadActivity,
) -> String {
    match phase {
        Some(SyncPhase::Downloading { done, total }) => {
            let remaining = total - done;
            if remaining == 0 && activity.covers_remaining > 0 {
                match activity.covers_remaining {
                    1 => "Downloading cover art · 1 cover left".into(),
                    n => format!("Downloading cover art · {} covers left", count(n)),
                }
            } else {
                format!(
                    "{} songs downloaded · {} skipped · {} remaining",
                    count(done - activity.skipped),
                    count(activity.skipped),
                    count(remaining)
                )
            }
        }
        Some(phase) => phase.detail(),
        None => {
            if let Some((n, why)) = skipped {
                return match n {
                    1 => format!("1 song skipped: {why}"),
                    _ => format!("{} songs skipped, e.g. {why}", count(*n)),
                };
            }
            match usage.filter(|u| u.metadata_synced) {
                // Not up to date until every album's cover is saved too: a
                // sync that couldn't save some tries them again next time.
                Some(u) if u.songs > 0 && u.offline == u.songs => match u.covers_missing {
                    0 => "Up to date".into(),
                    1 => "All songs downloaded · 1 cover missing".into(),
                    n => format!("All songs downloaded · {} covers missing", count(n)),
                },
                Some(u) => format!(
                    "{} of {} songs downloaded",
                    count(u.offline),
                    count(u.songs)
                ),
                None => String::new(),
            }
        }
    }
}

/// Settings' second line: the transfer during a file sync, else when the
/// files were last synced.
pub(crate) fn transfer_line(
    state: &SyncState,
    usage: Option<&Usage>,
    activity: &DownloadActivity,
    now: i64,
) -> String {
    let SyncState::Downloading { done, total, .. } = state else {
        return match usage {
            Some(Usage {
                last_file_sync: Some(at),
                ..
            }) => format!("Last synced {}", ago_from(now, *at)),
            Some(_) => "Not synced yet".into(),
            None => String::new(),
        };
    };
    let finished = done == total && activity.covers_remaining == 0;
    let mut line = if activity.reconnecting {
        "Connection lost · waiting for the server…".into()
    } else if finished {
        "Finishing sync…".into()
    } else if activity.waiting {
        "Waiting for data…".into()
    } else if activity.bytes_per_second > 0 {
        format!("{}/s", fmt_bytes(activity.bytes_per_second))
    } else {
        "Measuring transfer speed…".into()
    };
    if let Some(eta) = activity.eta {
        line.push_str(" · ");
        line.push_str(&fmt_eta(eta));
    }
    line
}

/// "About 1 h 5 min left".
pub(crate) fn fmt_eta(eta: Duration) -> String {
    let minutes = eta.as_secs().div_ceil(60);
    match minutes {
        _ if eta.as_secs() < 60 => "Less than a minute left".into(),
        1..60 => format!("About {minutes} min left"),
        n if n % 60 == 0 => format!("About {} h left", n / 60),
        _ => format!("About {} h {} min left", minutes / 60, minutes % 60),
    }
}

/// Under Downloads: how much is on disk, out of what the whole library will
/// take while some is missing, and the room left.
pub(crate) fn storage_label(local: Option<u64>, whole: Option<u64>, free: Option<u64>) -> String {
    let used = match (local, whole) {
        (None, _) => Some("…".into()),
        (Some(0), _) => None,
        (Some(local), Some(whole)) if local < whole => Some(format!(
            "{} of about {}",
            fmt_bytes(local),
            fmt_bytes(whole)
        )),
        (Some(local), _) => Some(fmt_bytes(local)),
    };
    let free = free.map(|b| format!("{} free on disk", fmt_bytes(b)));
    match (used, free) {
        (Some(used), Some(free)) => format!("{used} · {free}"),
        (Some(one), None) | (None, Some(one)) => one,
        (None, None) => "Nothing downloaded yet".into(),
    }
}

/// On disk: during downloads from the bytes the sync reports (no disk walk).
pub(crate) fn local_bytes(state: &SyncState, usage: Option<&Usage>) -> Option<u64> {
    match state {
        SyncState::Downloading { bytes, .. } => Some(*bytes),
        _ => usage.map(|u| u.bytes),
    }
}

/// The songs on disk, following a download as it goes.
#[cfg(test)]
pub(crate) fn local_songs(state: &SyncState, usage: &Usage) -> usize {
    match state {
        SyncState::Downloading { songs, .. } => *songs,
        _ => usage.offline,
    }
}

/// How full the storage bar is: empty until both sizes are known, so it
/// doesn't pop in, and never past full.
pub(crate) fn fill_percent(local: Option<u64>, synced: Option<u64>) -> f64 {
    match (local, synced) {
        (Some(local), Some(synced)) if synced > 0 => {
            (local as f64 / synced as f64 * 100.0).min(100.0)
        }
        _ => 0.0,
    }
}

/// A track's download, e.g. "42% · 3.1 MB" ("~42%" when its size is a guess).
pub(crate) fn track_detail(track: &TrackDownload) -> String {
    let received = fmt_bytes(track.received_bytes);
    match (track.percent(), track.size) {
        (Some(pct), Some(DownloadSize::Estimated(_))) => {
            format!("~{:.0}% · {received}", pct.floor())
        }
        (Some(pct), _) => format!("{:.0}% · {received}", pct.floor()),
        _ if track.received_bytes == 0 => "Waiting…".into(),
        _ => received,
    }
}

// ---- Formatting ------------------------------------------------------------

/// 1234567 → "1.2 MB" (decimal units, as file managers show them).
pub(crate) fn fmt_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut unit = 0;
    while v >= 1000.0 && unit < UNITS.len() - 1 {
        v /= 1000.0;
        unit += 1;
    }
    match unit {
        0 => format!("{n} bytes"),
        _ if v < 10.0 => format!("{v:.1} {}", UNITS[unit]),
        _ => format!("{v:.0} {}", UNITS[unit]),
    }
}

/// Now, in Unix seconds.
pub(crate) fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// How long before `now` Unix time `at` was, e.g. "5 min ago".
pub(crate) fn ago_from(now: i64, at: i64) -> String {
    let secs = (now - at).max(0);
    match secs {
        0..60 => "just now".to_owned(),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86400 => format!("{} h ago", secs / 3600),
        86400..172800 => "yesterday".to_owned(),
        _ => format!("{} days ago", secs / 86400),
    }
}

#[cfg(test)]
mod tests;
