//! Settings view synchronization (ReplayGain, offline sync, quality lock, storage, account).

use std::sync::Arc;

use slint::{ModelRc, SharedString, VecModel};

use crate::catalog::Catalog;
use crate::config::{self, KBPS_CHOICES, REPLAY_GAIN_MODES};
use crate::offline;
use crate::settings::{self, SyncPhase};
use crate::state::Shared;
use crate::{ActiveDownloadData, MainWindow};

pub fn format_preamp_db(db: f32) -> String {
    if db.abs() < 0.05 {
        "+0.0 dB".to_owned()
    } else {
        format!("{db:+.1} dB")
    }
}

pub fn sync_settings_view(
    app: &MainWindow,
    shared: &Arc<Shared>,
    confirm_remove_downloads: bool,
    cover_cache_bytes: Option<u64>,
) {
    let read_only = config::is_read_only();
    let playback = config::playback();
    let offline_cfg = config::offline();

    app.set_settings_config_read_only(read_only);

    let rg_idx = REPLAY_GAIN_MODES
        .iter()
        .position(|&m| m == playback.replay_gain)
        .unwrap_or(0) as i32;
    app.set_settings_replay_gain_index(rg_idx);
    app.set_settings_preamp_db(playback.replay_gain_preamp_db);
    app.set_settings_preamp_label(format_preamp_db(playback.replay_gain_preamp_db).into());
    app.set_settings_prevent_clipping(playback.replay_gain_prevent_clipping);

    let sync_state = shared.sync_state();
    let activity = shared.download_activity();
    let step = shared.metadata_step();
    let usage = shared.usage();
    let skipped = shared.skipped();
    let held = shared.held();
    let refreshing = shared.refreshing();
    let offline_handle = shared.offline();

    let phase = SyncPhase::of(&sync_state, refreshing, step);
    let now = settings::now();

    app.set_settings_has_offline_store(offline_handle.store().is_some());
    app.set_settings_offline_problem(offline_handle.problem().unwrap_or("").into());
    app.set_settings_sync_running(sync_state.running());
    app.set_settings_metadata_refreshing(refreshing);
    app.set_settings_can_sync(!sync_state.running() && !refreshing && shared.client().is_some());
    app.set_settings_sync_status_line(
        settings::status_line(phase.as_ref(), skipped.as_ref(), usage.as_ref(), &activity).into(),
    );
    app.set_settings_sync_transfer_line(
        settings::transfer_line(&sync_state, usage.as_ref(), &activity, now).into(),
    );

    let started = usage
        .as_ref()
        .map(|u| u.offline > 0 || !shared.saved().is_empty());
    app.set_settings_auto_sync(offline_cfg.auto_sync);
    app.set_settings_auto_sync_note(
        settings::auto_sync_note(offline_cfg.auto_sync, started, held.as_ref()).into(),
    );

    let dl_rows: Vec<ActiveDownloadData> = activity
        .tracks
        .iter()
        .flatten()
        .map(|t| ActiveDownloadData {
            title: t.title.clone().into(),
            detail: settings::track_detail(t).into(),
            progress: t.percent().map(|p| (p / 100.0) as f32).unwrap_or(0.0),
        })
        .collect();
    app.set_settings_active_downloads(crate::rows::sync(
        app.get_settings_active_downloads(),
        dl_rows,
    ));

    // Quality bitrates & estimated sizes
    let kbps_idx = KBPS_CHOICES
        .iter()
        .position(|&k| k == offline_cfg.kbps)
        .unwrap_or(1) as i32;
    app.set_settings_kbps_index(kbps_idx);

    let album_seconds = match shared.catalog() {
        Catalog::Ready(albums) => {
            let secs: u64 = albums.iter().map(|a| u64::from(a.duration)).sum();
            (secs > 0).then_some(secs)
        }
        _ => None,
    };
    let whole_size = settings::library_size(usage.as_ref(), album_seconds, offline_cfg.kbps);
    let size_labels: Vec<SharedString> = KBPS_CHOICES
        .iter()
        .map(|&k| {
            settings::size_at(whole_size, offline_cfg.kbps, k)
                .map(|b| SharedString::from(format!("~{}", settings::fmt_bytes(b))))
                .unwrap_or_default()
        })
        .collect();
    app.set_settings_kbps_sizes(ModelRc::new(VecModel::from(size_labels)));

    // Storage
    let local = settings::local_bytes(&sync_state, usage.as_ref());
    app.set_settings_downloaded_label(settings::downloaded_label(local).into());
    app.set_settings_library_label(settings::library_label(whole_size, offline_cfg.kbps).into());
    app.set_settings_storage_fill_ratio((settings::fill_percent(local, whole_size) / 100.0) as f32);
    app.set_settings_has_downloads(
        usage.as_ref().is_some_and(|u| u.offline > 0) || !shared.saved().is_empty(),
    );
    app.set_settings_confirm_remove_downloads(confirm_remove_downloads);

    let free_label = offline_handle
        .store()
        .and_then(|s| offline::free_space(s.media_dir()))
        .map(|b| format!("{} free on disk", settings::fmt_bytes(b)))
        .unwrap_or_default();
    app.set_settings_disk_free_label(free_label.into());

    let cover_label = cover_cache_bytes
        .map(|b| format!("Cover cache: {}", settings::fmt_bytes(b)))
        .unwrap_or_default();
    app.set_settings_cover_cache_label(cover_label.into());

    // Account
    if let Some(client) = shared.client() {
        app.set_settings_server_url(client.login().server.clone().into());
        app.set_settings_username(client.login().username.clone().into());
    } else {
        app.set_settings_server_url(SharedString::new());
        app.set_settings_username(SharedString::new());
    }
    app.set_settings_favourites_waiting(shared.favourites_waiting() as i32);
}
