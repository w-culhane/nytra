//! The Settings page: the offline library (its size, sync progress and
//! controls) and the account. Also what's syncing, in words, for the toolbar's
//! sync indicator (see [`SyncPhase`]).
//!
//! The text is worked out by plain functions over the sync's state, so the
//! order in which messages win can be tested without a UI.

use std::time::Duration;

use dioxus::prelude::*;
use library::{DownloadSize, TrackDownload, Usage};

use crate::catalog::Catalog;
use crate::config;
use crate::favourites::Favourites;
use crate::icons::{Icon, Svg};
use crate::offline::{
    self, Background, DownloadActivity, Held, LibrarySync, MetadataStep, Server, SyncState,
    use_offline,
};
use crate::views::count;
use crate::{Form, Session, sign_out, use_client, use_player};

#[component]
pub fn Settings() -> Element {
    let client = use_client();
    let session = use_context::<Session>();
    let form = use_context::<Form>();
    let player = use_player();
    let waiting = (use_context::<Favourites>().waiting)();
    let login = client.login();
    rsx! {
        div { class: "settings-page",
            PlaybackSettings {}
            OfflineSettings {}
            QualitySettings {}
            StorageSettings {}
            section { class: "settings-section account-settings",
                header { h2 { "Account" } }
                div { class: "card",
                    dl {
                        div {
                            dt { "Server" }
                            dd { "{login.server}" }
                        }
                        div {
                            dt { "User" }
                            dd { "{login.username}" }
                        }
                    }
                    if waiting > 0 {
                        p { class: "favourites-waiting",
                            if waiting == 1 {
                                "1 change to your favourites is waiting to be sent to the server."
                            } else {
                                "{count(waiting)} changes to your favourites are waiting to be sent to the server."
                            }
                        }
                    }
                    div { class: "actions",
                        button { class: "danger",
                            onclick: move |_| {
                                spawn(sign_out(session, form, player.clone(), None));
                            },
                            "Sign out"
                        }
                    }
                }
            }
        }
    }
}

/// ReplayGain loudness normalization controls.
#[component]
fn PlaybackSettings() -> Element {
    let player = use_player();
    let mut playback = use_signal(config::playback);
    let mut saved = use_signal(|| None::<(u64, Result<(), String>)>);
    use_effect(move || {
        if let Some((n, Ok(()))) = *saved.read() {
            spawn(async move {
                tokio::time::sleep(SAVED_FOR).await;
                if saved.peek().as_ref().is_some_and(|(m, _)| *m == n) {
                    saved.set(None);
                }
            });
        }
    });
    let current = playback();
    let read_only = config::is_read_only();
    let active = current.replay_gain != config::ReplayGainMode::Off;
    let status = match saved() {
        Some((_, Ok(()))) => "Saved".to_owned(),
        Some((_, Err(e))) => format!("Not saved: {e}"),
        None => String::new(),
    };
    // Heard at once but not saved: for each step of a slider drag.
    let preview = {
        let player = player.clone();
        move |next: config::PlaybackConfig| {
            playback.set(next);
            player.send(player::Command::SetReplayGain(next.replay_gain_config()));
        }
    };
    let apply = {
        let mut preview = preview.clone();
        move |next: config::PlaybackConfig| {
            preview(next);
            let result = config::set_playback(next);
            let n = saved.peek().as_ref().map_or(0, |(n, _)| n + 1);
            saved.set(Some((n, result.map_err(|e| e.to_string()))));
        }
    };
    let preamp_label = if current.replay_gain_preamp_db > 0.0 {
        format!("+{:.1} dB", current.replay_gain_preamp_db)
    } else {
        format!("{:.1} dB", current.replay_gain_preamp_db)
    };
    let preamp_pct = ((current.replay_gain_preamp_db.clamp(-6.0, 6.0) + 6.0) / 12.0) * 100.0;
    rsx! {
        section { class: "settings-section playback-settings",
            header {
                h2 {
                    "ReplayGain"
                    if read_only {
                        Locked {}
                    }
                }
                span { class: "muted", title: "{status}", "{status}" }
            }
            div { class: "choice-cards four", role: "radiogroup", aria_label: "ReplayGain mode",
                for mode in config::REPLAY_GAIN_MODES {
                    button {
                        key: "{replay_gain_title(mode)}",
                        class: "choice-card",
                        class: if mode == current.replay_gain { "selected" },
                        role: "radio",
                        aria_checked: "{mode == current.replay_gain}",
                        disabled: read_only,
                        onclick: {
                            let mut apply = apply.clone();
                            move |_| {
                                if read_only || mode == playback().replay_gain {
                                    return;
                                }
                                apply(config::PlaybackConfig {
                                    replay_gain: mode,
                                    ..playback()
                                });
                            }
                        },
                        span { class: "choice-title",
                            {replay_gain_title(mode)}
                            if mode == current.replay_gain {
                                span { class: "check", aria_hidden: "true", "✓" }
                            }
                        }
                        span { class: "muted", {replay_gain_note(mode)} }
                    }
                }
            }
            if active {
                div { class: "card",
                    div { class: "preamp-row",
                        div {
                            strong { "Pre-amp" }
                            span { class: "muted", "Adjust loudness on top of ReplayGain tags." }
                        }
                        div { class: "preamp-control",
                            input {
                                class: "slider",
                                r#type: "range",
                                min: "-6",
                                max: "6",
                                step: "0.5",
                                value: "{current.replay_gain_preamp_db.clamp(-6.0, 6.0)}",
                                style: "--fill: {preamp_pct:.1}%",
                                disabled: read_only,
                                aria_label: "ReplayGain pre-amp",
                                oninput: {
                                    let mut preview = preview.clone();
                                    move |e| {
                                        if read_only {
                                            return;
                                        }
                                        if let Ok(db) = e.value().parse::<f32>() {
                                            preview(config::PlaybackConfig {
                                                replay_gain_preamp_db: db,
                                                ..playback()
                                            });
                                        }
                                    }
                                },
                                // Saved once, when the drag ends.
                                onchange: {
                                    let mut apply = apply.clone();
                                    move |e| {
                                        if read_only {
                                            return;
                                        }
                                        if let Ok(db) = e.value().parse::<f32>() {
                                            apply(config::PlaybackConfig {
                                                replay_gain_preamp_db: db,
                                                ..playback()
                                            });
                                        }
                                    }
                                },
                            }
                            span { class: "preamp-value", "{preamp_label}" }
                            if current.replay_gain_preamp_db != 0.0 && !read_only {
                                button {
                                    class: "preamp-reset",
                                    onclick: {
                                        let mut apply = apply.clone();
                                        move |_| {
                                            apply(config::PlaybackConfig {
                                                replay_gain_preamp_db: 0.0,
                                                ..playback()
                                            });
                                        }
                                    },
                                    "Reset"
                                }
                            }
                        }
                    }
                    label { class: "auto-sync",
                        input {
                            r#type: "checkbox",
                            checked: current.replay_gain_prevent_clipping,
                            disabled: read_only,
                            onchange: {
                                let mut apply = apply.clone();
                                move |e| {
                                    if read_only {
                                        return;
                                    }
                                    apply(config::PlaybackConfig {
                                        replay_gain_prevent_clipping: e.checked(),
                                        ..playback()
                                    });
                                }
                            },
                        }
                        div {
                            strong { "Prevent clipping" }
                            span { class: "muted", "Reduce gain when a song's peak would clip." }
                        }
                    }
                }
            }
        }
    }
}

fn replay_gain_title(mode: config::ReplayGainMode) -> &'static str {
    match mode {
        config::ReplayGainMode::Auto => "Auto",
        config::ReplayGainMode::Album => "Album",
        config::ReplayGainMode::Track => "Track",
        config::ReplayGainMode::Off => "Off",
    }
}

fn replay_gain_note(mode: config::ReplayGainMode) -> &'static str {
    match mode {
        config::ReplayGainMode::Auto => "Album for albums, track for mixes",
        config::ReplayGainMode::Album => "Keep dynamics within each album",
        config::ReplayGainMode::Track => "Same loudness for every song",
        config::ReplayGainMode::Off => "Original volume",
    }
}

/// The offline library's size, sync progress, and controls.
#[component]
fn OfflineSettings() -> Element {
    let client = use_client();
    let offline = use_offline();
    let sync = use_context::<LibrarySync>();
    let server = use_context::<Server>();
    let catalog = use_context::<Signal<Catalog>>();
    use_hook({
        let offline = offline.clone();
        // While a sync runs, it keeps the figures current itself.
        move || (!sync.state.peek().running()).then(|| spawn(sync.refresh_usage(offline)))
    });
    let mut auto = use_signal(|| config::offline().auto_sync);
    let mut auto_saved = use_signal(|| Ok::<(), String>(()));
    if offline.store().is_none() {
        let why = offline.problem().unwrap_or("it isn't available.");
        return rsx! {
            section { class: "settings-section offline-settings",
                header { h2 { "Offline library" } }
                div { class: "card problem",
                    p { class: "offline-problem", "The offline library couldn't be opened." }
                    p { class: "offline-why", "{why}" }
                    p { class: "muted",
                        "Songs still play from the server, but nothing can be downloaded. Nytra tries again the next time it starts."
                    }
                }
            }
        };
    }
    let state = (sync.state)();
    let usage = (sync.usage)();
    let skipped = (sync.skipped)();
    let refreshing = (server.refreshing)();
    let phase = SyncPhase::of(&state, refreshing, (sync.metadata)());
    // Only a file sync reports transfer details.
    let activity = match state {
        SyncState::Downloading { .. } => (sync.download_activity)(),
        _ => DownloadActivity::default(),
    };
    let album_seconds = match &*catalog.read() {
        Catalog::Ready(albums) => Some(albums.iter().map(|a| u64::from(a.duration)).sum()),
        _ => None,
    };
    let synced = library_size(usage.as_ref(), album_seconds, config::offline().kbps);
    let local = local_bytes(&state, usage.as_ref());
    let pct = fill_percent(local, synced);
    let local_label = downloaded_label(local);
    let total_label = library_label(synced, config::offline().kbps);
    let status = status_line(phase.as_ref(), skipped.as_ref(), usage.as_ref(), &activity);
    let transfer = transfer_line(&state, usage.as_ref(), &activity, now());
    let read_only = config::is_read_only();
    let mut auto_note = auto_sync_note(
        auto(),
        usage.as_ref().map(|u| local_songs(&state, u) > 0),
        (sync.held)().as_ref(),
    );
    if let Err(e) = auto_saved() {
        auto_note = format!("Not saved: {e}. {auto_note}");
    }
    // The per-track rows only while files download, with free slots faded.
    let downloading = matches!(state, SyncState::Downloading { .. });
    let slots = activity
        .tracks
        .into_iter()
        .chain(std::iter::repeat(None))
        .take(if downloading {
            offline::SYNC_PARALLEL
        } else {
            0
        })
        .map(|track| (track.is_none(), track))
        .enumerate();
    rsx! {
        section { class: "settings-section offline-settings",
            // When it last synced, or how the transfer goes, at the heading's end.
            header {
                h2 { "Offline library" }
                span { class: "sync-transfer muted", title: "{transfer}", "{transfer}" }
            }
            div { class: "card",
            // A storage meter: what's downloaded and the whole library's size
            // label the bar's two ends, in one size.
            div { class: "offline-meter",
                div { class: "offline-meter-labels",
                    span { class: "offline-local", title: "{local_label}", "{local_label}" }
                    span { class: "offline-total muted", title: "{total_label}", "{total_label}" }
                }
                div { class: "progress", role: "progressbar", aria_label: "Offline storage",
                    aria_valuemin: "0", aria_valuemax: "100", aria_valuenow: "{pct:.0}",
                    div { class: "bar", style: "width: {pct}%" }
                }
            }
            div { class: "sync-details",
                p { class: "sync-status muted", title: "{status}", "{status}" }
                if downloading {
                    div { class: "sync-tracks",
                        for (slot, (free, track)) in slots {
                            div { key: "{slot}", class: "sync-track",
                                class: if free { "free" },
                                SyncTrackProgress { track }
                            }
                        }
                    }
                }
            }
            div { class: "actions",
                button { class: "primary sync-now",
                    disabled: state.running() || refreshing,
                    onclick: move |_| {
                        consume_context::<Background>().spawn(offline::run_sync(client.clone(), offline.clone(), sync, server, catalog, offline::SyncTrigger::Manual));
                    },
                    "Sync"
                }
                if state.running() || refreshing {
                    button { class: "stop-sync", onclick: move |_| sync.stop(), "Stop" }
                }
            }
            label { class: "auto-sync",
                input { r#type: "checkbox",
                    checked: auto(),
                    disabled: read_only,
                    onchange: move |e| {
                        let on = e.checked();
                        auto.set(on);
                        let result = config::set_offline(config::OfflineConfig {
                            auto_sync: on,
                            ..config::offline()
                        });
                        auto_saved.set(result.map_err(|e| e.to_string()));
                    },
                }
                div {
                    strong {
                        "Keep in sync automatically"
                        if read_only {
                            Locked {}
                        }
                    }
                    span { class: "muted", title: "{auto_note}", "{auto_note}" }
                }
            }
            }
        }
    }
}

/// The bitrate of downloaded songs, as cards side by side, each
/// with the size the whole library would be at it.
#[component]
fn QualitySettings() -> Element {
    let offline = use_offline();
    let sync = use_context::<LibrarySync>();
    let catalog = use_context::<Signal<Catalog>>();
    let mut kbps = use_signal(|| config::offline().kbps);
    // How the last choice saved, numbered so that "Saved" clears itself.
    let mut saved = use_signal(|| None::<(u64, Result<(), String>)>);
    use_effect(move || {
        if let Some((n, Ok(()))) = *saved.read() {
            spawn(async move {
                tokio::time::sleep(SAVED_FOR).await;
                if saved.peek().as_ref().is_some_and(|(m, _)| *m == n) {
                    saved.set(None);
                }
            });
        }
    });
    if offline.store().is_none() {
        return rsx! {};
    }
    let usage = (sync.usage)();
    let album_seconds = match &*catalog.read() {
        Catalog::Ready(albums) => Some(albums.iter().map(|a| u64::from(a.duration)).sum()),
        _ => None,
    };
    let current = kbps();
    let read_only = config::is_read_only();
    let whole = library_size(usage.as_ref(), album_seconds, current);
    let status = match saved() {
        Some((_, Ok(()))) => "Saved".to_owned(),
        Some((_, Err(e))) => format!("Not saved: {e}"),
        None => String::new(),
    };
    rsx! {
        section { class: "settings-section quality-settings",
            header {
                h2 {
                    "Download quality"
                    if read_only {
                        Locked {}
                    }
                }
                span { class: "muted", title: "{status}", "{status}" }
            }
            div { class: "choice-cards", role: "radiogroup", aria_label: "Download quality",
                for choice in config::KBPS_CHOICES {
                    button {
                        key: "{choice}",
                        class: "choice-card",
                        class: if choice == current { "selected" },
                        role: "radio",
                        "data-kbps": "{choice}",
                        aria_checked: "{choice == current}",
                        disabled: read_only,
                        onclick: {
                            let offline = offline.clone();
                            move |_| {
                                if read_only || choice == kbps() {
                                    return;
                                }
                                kbps.set(choice);
                                let result = config::set_offline(config::OfflineConfig { kbps: choice, ..config::offline() });
                                let n = saved.peek().as_ref().map_or(0, |(n, _)| n + 1);
                                saved.set(Some((n, result.map_err(|e| e.to_string()))));
                                // The size left to download depends on the bitrate.
                                if !sync.state.peek().running() {
                                    spawn(sync.refresh_usage(offline.clone()));
                                }
                            }
                        },
                        span { class: "choice-title",
                            "{choice} kbps"
                            if choice == current {
                                span { class: "check", aria_hidden: "true", "✓" }
                            }
                        }
                        span { class: "choice-size",
                            {size_at(whole, current, choice).map_or("—".into(), |b| format!("~{}", fmt_bytes(b)))}
                        }
                        span { class: "muted", {quality_note(choice)} }
                    }
                }
            }
            p { class: "muted",
                "Applies to songs downloaded from now on. Songs already downloaded stay as they are."
            }
        }
    }
}

/// What's on disk, and freeing it: the downloads (asking first) and the
/// cover cache.
#[component]
fn StorageSettings() -> Element {
    let offline = use_offline();
    let sync = use_context::<LibrarySync>();
    let server = use_context::<Server>();
    let mut confirming = use_signal(|| false);
    let mut cache_bytes = use_signal(|| None::<u64>);
    let mut problem = use_signal(String::new);
    let measure_cache = {
        let offline = offline.clone();
        move || {
            let store = offline.0.clone();
            spawn(async move {
                let Some(store) = store else { return };
                if let Ok(bytes) =
                    tokio::task::spawn_blocking(move || store.cover_cache_bytes()).await
                {
                    cache_bytes.set(Some(bytes));
                }
            });
        }
    };
    use_hook({
        let measure = measure_cache.clone();
        move || measure()
    });
    if offline.store().is_none() {
        return rsx! {};
    }
    let state = (sync.state)();
    // Removing files while a sync or Refresh writes them would only race it.
    let busy = state.running() || (server.refreshing)();
    let usage = (sync.usage)();
    let downloaded = usage.as_ref().map(|u| {
        (
            local_songs(&state, u),
            local_bytes(&state, Some(u)).unwrap_or(0),
        )
    });
    let has_downloads = downloaded.is_some_and(|(songs, bytes)| songs > 0 || bytes > 0);
    let downloads = match downloaded {
        Some((songs, bytes)) => format!("{} · {}", fmt_bytes(bytes), songs_count(songs)),
        None => "…".into(),
    };
    let cache = cache_bytes().map_or("…".into(), fmt_bytes);
    let remove = {
        let offline = offline.clone();
        move |_| {
            confirming.set(false);
            let offline = offline.clone();
            let Some(store) = offline.0.clone() else {
                return;
            };
            spawn(async move {
                match tokio::task::spawn_blocking(move || store.remove_downloads()).await {
                    Ok(Ok(())) => problem.set(String::new()),
                    Ok(Err(e)) => problem.set(format!("Couldn't remove every download: {e}")),
                    Err(e) => problem.set(format!("Couldn't remove the downloads: {e}")),
                }
                sync.refresh_usage(offline).await;
            });
        }
    };
    let clear_cache = {
        let offline = offline.clone();
        let measure = measure_cache.clone();
        move |_| {
            let Some(store) = offline.0.clone() else {
                return;
            };
            let measure = measure.clone();
            spawn(async move {
                if let Ok(Err(e)) =
                    tokio::task::spawn_blocking(move || store.trim_cover_cache(0)).await
                {
                    problem.set(format!("Couldn't clear the cover cache: {e}"));
                }
                measure();
            });
        }
    };
    rsx! {
        section { class: "settings-section storage-settings",
            header {
                h2 { "Storage" }
                span { class: "muted error", title: "{problem}", "{problem}" }
            }
            div { class: "card",
                div { class: "storage-row downloads",
                    if confirming() {
                        div {
                            strong { "Remove {downloads}?" }
                            span { class: "muted",
                                "Albums stay in the library and play from the server. Sync downloads them again."
                            }
                        }
                        div { class: "actions",
                            button { class: "cancel-remove",
                                onmounted: |e| async move { _ = e.set_focus(true).await; },
                                onclick: move |_| {
                                    confirming.set(false);
                                    _ = dioxus::document::eval(
                                        "window.__keys?.focus('.storage-settings .remove-downloads', false);",
                                    );
                                },
                                "Cancel"
                            }
                            button { class: "danger confirm-remove", disabled: busy, onclick: remove, "Remove" }
                        }
                    } else {
                        div {
                            strong { "Downloads" }
                            span { class: "muted", "{downloads}" }
                        }
                        button { class: "remove-downloads",
                            disabled: busy || !has_downloads,
                            title: if busy { "Not while syncing" },
                            onclick: move |_| confirming.set(true),
                            "Remove downloads"
                        }
                    }
                }
                div { class: "storage-row cover-cache",
                    div {
                        strong { "Cover cache" }
                        span { class: "muted",
                            "{cache} · covers of albums not downloaded, fetched again when shown"
                        }
                    }
                    button { class: "clear-cover-cache",
                        disabled: busy || cache_bytes() == Some(0),
                        onclick: clear_cache,
                        "Clear"
                    }
                }
            }
        }
    }
}

/// How long "Saved" stays after choosing a download quality.
const SAVED_FOR: Duration = Duration::from_secs(3);

/// Beside a setting's name when `config.toml` is read-only, so it can't be
/// changed here; the tooltip says why.
#[component]
fn Locked() -> Element {
    let why = "Set in config.toml, which is read-only";
    rsx! {
        span { class: "locked", role: "img", aria_label: why, title: why,
            Svg { icon: Icon::Lock }
        }
    }
}

/// Under the automatic sync switch: what it does, or why it's waiting.
/// `started`: whether anything is downloaded (unknown until measured).
fn auto_sync_note(on: bool, started: Option<bool>, held: Option<&Held>) -> String {
    if !on {
        "Off: new music downloads only when you press Sync.".to_owned()
    } else if started == Some(false) {
        "Starts after your first Sync, and stops if you remove the downloads.".to_owned()
    } else {
        match held {
            Some(Held::Metered) => {
                "Waiting: the connection is metered. Sync still downloads.".to_owned()
            }
            Some(Held::Space { needed, free }) => format!(
                "Waiting for room: needs ~{}, {} free.",
                fmt_bytes(*needed),
                fmt_bytes(*free)
            ),
            None => format!(
                "Downloads new music every {} hours and when the server is back, while Nytra is open.",
                offline::AUTO_SYNC_EVERY.as_secs() / 3600
            ),
        }
    }
}

/// "1 song", "4,919 songs".
fn songs_count(n: usize) -> String {
    match n {
        1 => "1 song".into(),
        n => format!("{} songs", count(n)),
    }
}

/// What sets a bitrate apart, under its size.
fn quality_note(kbps: u32) -> &'static str {
    match kbps {
        0..=96 => "Smallest",
        97..=128 => "Default",
        _ => "Closest to the original",
    }
}

/// The whole library's size at `kbps`, from its size at `current`. Songs
/// kept as they are don't scale, so it's rough, but the current choice
/// matches the size shown above it.
fn size_at(whole: Option<u64>, current: u32, kbps: u32) -> Option<u64> {
    whole.map(|w| w * u64::from(kbps) / u64::from(current.max(1)))
}

#[component]
fn SyncTrackProgress(track: Option<TrackDownload>) -> Element {
    let Some(track) = track else {
        // A free slot: an empty bar with placeholders, the same size as a busy one.
        return rsx! {
            span { class: "sync-track-title muted", "Idle" }
            div { class: "progress sync-track-progress", aria_hidden: "true",
                div { class: "bar", style: "width: 0%" }
            }
            span { class: "sync-track-bytes muted", aria_hidden: "true", "—" }
        };
    };
    let title = track.title.as_str();
    let pct = track.percent();
    let detail = track_detail(&track);
    let fill = pct.map(|pct| format!("width: {pct}%"));
    rsx! {
        span { class: "sync-track-title", title, "{title}" }
        div {
            class: "progress sync-track-progress",
            class: if pct.is_none() { "indeterminate" },
            role: "progressbar", aria_label: title, aria_valuetext: "{detail}",
            aria_valuemin: "0", aria_valuemax: "100",
            aria_valuenow: pct.map(|n| format!("{:.0}", n.floor())),
            div { class: "bar", style: fill }
        }
        span { class: "sync-track-bytes muted", title: "{detail}", "{detail}" }
    }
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
fn status_line(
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
                Some(u) if u.songs > 0 && u.offline == u.songs => "Up to date".into(),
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
fn transfer_line(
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
fn fmt_eta(eta: Duration) -> String {
    let minutes = eta.as_secs().div_ceil(60);
    match minutes {
        _ if eta.as_secs() < 60 => "Less than a minute left".into(),
        1..60 => format!("About {minutes} min left"),
        n if n % 60 == 0 => format!("About {} h left", n / 60),
        _ => format!("About {} h {} min left", minutes / 60, minutes % 60),
    }
}

/// The whole library's size once synced: what's here plus what's left once
/// every song is known (after a metadata sync), else estimated from the
/// albums' total length at `kbps`.
fn library_size(usage: Option<&Usage>, album_seconds: Option<u64>, kbps: u32) -> Option<u64> {
    match usage {
        Some(u) if u.metadata_synced => Some(u.bytes + u.remaining),
        _ => album_seconds.map(|s| s * u64::from(kbps) * 125),
    }
}

/// The meter's left end: how much is on disk.
fn downloaded_label(local: Option<u64>) -> String {
    match local {
        None => "…".into(),
        Some(0) => "Nothing downloaded yet".into(),
        Some(bytes) => format!("{} downloaded", fmt_bytes(bytes)),
    }
}

/// The meter's right end: the whole library's (estimated) size, and at
/// which download quality, as the quality cards show it.
fn library_label(synced: Option<u64>, kbps: u32) -> String {
    synced.map_or_else(String::new, |bytes| {
        format!("About {} at {kbps} kbps", fmt_bytes(bytes))
    })
}

/// On disk: during downloads from the bytes the sync reports (no disk walk).
fn local_bytes(state: &SyncState, usage: Option<&Usage>) -> Option<u64> {
    match state {
        SyncState::Downloading { bytes, .. } => Some(*bytes),
        _ => usage.map(|u| u.bytes),
    }
}

/// The songs on disk, following a download as it goes.
fn local_songs(state: &SyncState, usage: &Usage) -> usize {
    match state {
        SyncState::Downloading { songs, .. } => *songs,
        _ => usage.offline,
    }
}

/// How full the storage bar is: empty until both sizes are known, so it
/// doesn't pop in, and never past full.
fn fill_percent(local: Option<u64>, synced: Option<u64>) -> f64 {
    match (local, synced) {
        (Some(local), Some(synced)) if synced > 0 => {
            (local as f64 / synced as f64 * 100.0).min(100.0)
        }
        _ => 0.0,
    }
}

/// A track's download, e.g. "42% · 3.1 MB" ("~42%" when its size is a guess).
fn track_detail(track: &TrackDownload) -> String {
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
fn fmt_bytes(n: u64) -> String {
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
fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// How long before `now` Unix time `at` was, e.g. "5 min ago".
fn ago_from(now: i64, at: i64) -> String {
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
