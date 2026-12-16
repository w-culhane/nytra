use std::time::Duration;

use library::{AtQuality, DownloadSize, TrackDownload, Usage};

use super::*;

fn usage(songs: usize, offline: usize) -> Usage {
    Usage {
        songs,
        offline,
        bytes: 2_000_000_000,
        remaining: 6_000_000_000,
        last_file_sync: Some(1_000),
        metadata_synced: true,
        covers_missing: 0,
        qualities: Vec::new(),
    }
}

fn downloading(done: usize, total: usize) -> SyncState {
    SyncState::Downloading {
        done,
        total,
        bytes: 1,
        songs: done,
    }
}

#[test]
fn says_how_long_ago() {
    assert_eq!(ago_from(1000, 1000), "just now");
    assert_eq!(ago_from(1000, 2000), "just now");
    assert_eq!(ago_from(10_000, 10_000 - 59), "just now");
    assert_eq!(ago_from(10_000, 10_000 - 125), "2 min ago");
    assert_eq!(ago_from(100_000, 100_000 - 7300), "2 h ago");
    assert_eq!(ago_from(200_000, 200_000 - 90_000), "yesterday");
    assert_eq!(ago_from(1_000_000, 1_000_000 - 3 * 86_400), "3 days ago");
}

#[test]
fn formats_sizes() {
    assert_eq!(fmt_bytes(999), "999 bytes");
    assert_eq!(fmt_bytes(1_234_567), "1.2 MB");
    assert_eq!(fmt_bytes(24_467_888_000), "24 GB");
    assert_eq!(fmt_bytes(512_000_000), "512 MB");
}

#[test]
fn labels_the_storage_used() {
    const GB: u64 = 1_000_000_000;
    let free = Some(600 * GB);
    assert_eq!(storage_label(None, None, None), "…");
    assert_eq!(
        storage_label(Some(0), Some(25 * GB), free),
        "600 GB free on disk"
    );
    assert_eq!(storage_label(Some(0), None, None), "Nothing downloaded yet");
    assert_eq!(
        storage_label(Some(15 * GB), Some(25 * GB), free),
        "15 GB of about 25 GB · 600 GB free on disk"
    );
    // All of it is here, or the whole size is unknown.
    assert_eq!(storage_label(Some(25 * GB), Some(25 * GB), None), "25 GB");
    assert_eq!(
        storage_label(Some(15 * GB), None, free),
        "15 GB · 600 GB free on disk"
    );
}

#[test]
fn formats_time_left() {
    let eta = |s| fmt_eta(Duration::from_secs(s));
    assert_eq!(eta(59), "Less than a minute left");
    assert_eq!(eta(60), "About 1 min left");
    assert_eq!(eta(61), "About 2 min left");
    assert_eq!(eta(3600), "About 1 h left");
    assert_eq!(eta(3900), "About 1 h 5 min left");
}

#[test]
fn describes_what_is_syncing() {
    let detail = |state: &SyncState, refreshing, step| {
        SyncPhase::of(state, refreshing, step).map(|p| p.detail())
    };
    let songs = MetadataStep::Songs {
        done: 3500,
        total: 5784,
    };
    assert_eq!(detail(&SyncState::Idle, false, songs), None);
    assert_eq!(
        detail(&SyncState::Idle, true, songs).as_deref(),
        Some("Refreshing metadata… 3,500 of 5,784 songs")
    );
    assert_eq!(
        detail(&SyncState::Listing, false, MetadataStep::Starting).as_deref(),
        Some("Refreshing metadata…")
    );
    assert_eq!(
        detail(&SyncState::Idle, true, MetadataStep::Saving).as_deref(),
        Some("Saving metadata…")
    );
    // Downloading wins over a Refresh running alongside.
    assert_eq!(
        detail(&downloading(1234, 5784), true, songs).as_deref(),
        Some("Downloading 1,234 of 5,784…")
    );
    assert_eq!(
        detail(&SyncState::Failed("Disk full.".into()), true, songs).as_deref(),
        Some("Sync stopped: Disk full.")
    );
    // Progress is capped when more songs turn up than expected.
    assert_eq!(
        MetadataStep::Songs { done: 10, total: 8 }.fraction(),
        Some(1.0)
    );
    assert_eq!(MetadataStep::Saving.fraction(), None);
}

#[test]
fn labels_the_toolbar_indicator() {
    let phase = SyncPhase::of(&downloading(120, 5784), false, MetadataStep::Starting).unwrap();
    assert_eq!(phase.label(), "Syncing 120 / 5,784");
    assert_eq!(phase.progress(), Some(120.0 / 5784.0));
    let empty = SyncPhase::of(&downloading(0, 0), false, MetadataStep::Starting).unwrap();
    assert_eq!(empty.progress(), None);
    let failed = SyncPhase::Failed("Disk full.".into());
    assert_eq!(failed.label(), "Sync stopped");
    assert_eq!(failed.progress(), None);
    let refreshing = SyncPhase::Metadata(MetadataStep::Songs { done: 5, total: 10 });
    assert_eq!(refreshing.label(), "Refreshing 5 / 10");
    assert_eq!(refreshing.progress(), Some(0.5));
    assert_eq!(
        SyncPhase::Metadata(MetadataStep::Starting).label(),
        "Refreshing…"
    );
}

#[test]
fn status_while_downloading() {
    let phase = SyncPhase::Downloading {
        done: 120,
        total: 5784,
    };
    let activity = DownloadActivity {
        skipped: 3,
        ..Default::default()
    };
    assert_eq!(
        status_line(Some(&phase), None, None, &activity),
        "117 songs downloaded · 3 skipped · 5,664 remaining"
    );
    // Once the songs are done, the covers that are left.
    let done = SyncPhase::Downloading {
        done: 10,
        total: 10,
    };
    let covers = |n| DownloadActivity {
        covers_remaining: n,
        ..Default::default()
    };
    assert_eq!(
        status_line(Some(&done), None, None, &covers(1)),
        "Downloading cover art · 1 cover left"
    );
    assert_eq!(
        status_line(Some(&done), None, None, &covers(1200)),
        "Downloading cover art · 1,200 covers left"
    );
}

#[test]
fn status_when_idle() {
    let none = DownloadActivity::default();
    // What's syncing wins over everything else.
    assert_eq!(
        status_line(
            Some(&SyncPhase::Preparing),
            Some(&(2, "Not found.".into())),
            Some(&usage(10, 10)),
            &none
        ),
        "Preparing downloads…"
    );
    // Then songs the last sync skipped.
    assert_eq!(
        status_line(
            None,
            Some(&(1, "Not found.".into())),
            Some(&usage(10, 10)),
            &none
        ),
        "1 song skipped: Not found."
    );
    assert_eq!(
        status_line(None, Some(&(1500, "Not found.".into())), None, &none),
        "1,500 songs skipped, e.g. Not found."
    );
    // Then how much is downloaded, once every song is known.
    assert_eq!(
        status_line(None, None, Some(&usage(10, 10)), &none),
        "Up to date"
    );
    // Not while an album's cover is missing.
    let no_covers = |n| Usage {
        covers_missing: n,
        ..usage(10, 10)
    };
    assert_eq!(
        status_line(None, None, Some(&no_covers(1)), &none),
        "All songs downloaded · 1 cover missing"
    );
    assert_eq!(
        status_line(None, None, Some(&no_covers(1200)), &none),
        "All songs downloaded · 1,200 covers missing"
    );
    assert_eq!(
        status_line(None, None, Some(&usage(5784, 120)), &none),
        "120 of 5,784 songs downloaded"
    );
    assert_eq!(
        status_line(None, None, Some(&usage(0, 0)), &none),
        "0 of 0 songs downloaded"
    );
    let unsynced = Usage {
        metadata_synced: false,
        ..usage(10, 10)
    };
    assert_eq!(status_line(None, None, Some(&unsynced), &none), "");
    assert_eq!(status_line(None, None, None, &none), "");
}

#[test]
fn transfer_line_when_idle() {
    let none = DownloadActivity::default();
    let now = 1_000 + 300;
    assert_eq!(
        transfer_line(&SyncState::Idle, Some(&usage(1, 1)), &none, now),
        "Last synced 5 min ago"
    );
    let never = Usage {
        last_file_sync: None,
        ..usage(1, 0)
    };
    assert_eq!(
        transfer_line(&SyncState::Idle, Some(&never), &none, now),
        "Not synced yet"
    );
    assert_eq!(transfer_line(&SyncState::Idle, None, &none, now), "");
}

#[test]
fn transfer_line_while_downloading() {
    let line =
        |state: &SyncState, activity: DownloadActivity| transfer_line(state, None, &activity, 0);
    let busy = downloading(1, 10);
    assert_eq!(
        line(&busy, DownloadActivity::default()),
        "Measuring transfer speed…"
    );
    let fast = DownloadActivity {
        bytes_per_second: 2_500_000,
        eta: Some(Duration::from_secs(600)),
        ..Default::default()
    };
    assert_eq!(line(&busy, fast.clone()), "2.5 MB/s · About 10 min left");
    // Waiting for data wins over the speed, and a lost connection over both.
    let waiting = DownloadActivity {
        waiting: true,
        ..fast.clone()
    };
    assert_eq!(
        line(&busy, waiting.clone()),
        "Waiting for data… · About 10 min left"
    );
    let reconnecting = DownloadActivity {
        reconnecting: true,
        eta: None,
        ..waiting
    };
    assert_eq!(
        line(&busy, reconnecting),
        "Connection lost · waiting for the server…"
    );
    // Every song and cover done.
    assert_eq!(
        line(&downloading(10, 10), DownloadActivity { eta: None, ..fast }),
        "Finishing sync…"
    );
}

#[test]
fn measures_what_is_on_disk() {
    assert_eq!(local_bytes(&downloading(1, 2), Some(&usage(1, 1))), Some(1));
    assert_eq!(
        local_bytes(&SyncState::Idle, Some(&usage(1, 1))),
        Some(2_000_000_000)
    );
    assert_eq!(local_bytes(&SyncState::Idle, None), None);

    // The song count follows a download, as the size does.
    assert_eq!(local_songs(&downloading(7, 9), &usage(9, 0)), 7);
    assert_eq!(local_songs(&SyncState::Idle, &usage(9, 4)), 4);

    assert_eq!(fill_percent(Some(25), Some(100)), 25.0);
    assert_eq!(fill_percent(Some(150), Some(100)), 100.0);
    assert_eq!(fill_percent(Some(1), Some(0)), 0.0);
    assert_eq!(fill_percent(None, Some(100)), 0.0);
}

#[test]
fn describes_a_track_download() {
    let track = |received_bytes, size| TrackDownload {
        title: "Song".into(),
        received_bytes,
        size,
    };
    assert_eq!(
        track_detail(&track(500_000, Some(DownloadSize::Known(1_000_000)))),
        "50% · 500 KB"
    );
    assert!(
        track_detail(&track(500_000, Some(DownloadSize::Estimated(1_000_000)))).starts_with('~')
    );
    assert_eq!(track_detail(&track(0, None)), "Waiting…");
    assert_eq!(track_detail(&track(2_000_000, None)), "2.0 MB");
}

#[test]
fn offers_download_qualities() {
    assert_eq!(quality_choices(128), [96, 128, 160]);
    // One set in config.toml shows too.
    assert_eq!(quality_choices(192), [96, 128, 160, 192]);
    let names = quality_choices(192).into_iter().map(quality_name);
    assert!(names.eq(["Small", "Balanced", "High", "Highest"]));
}

#[test]
fn says_what_a_quality_means_for_the_library() {
    let full = Usage {
        qualities: vec![
            AtQuality {
                kbps: 96,
                bytes: 20,
                outdated: 10,
            },
            AtQuality {
                kbps: 128,
                bytes: 26,
                outdated: 0,
            },
        ],
        ..usage(10, 10)
    };
    assert_eq!(size_at(Some(&full), Some(3600), 96), Some(20));
    assert_eq!(size_at(Some(&full), Some(3600), 128), Some(26));
    assert_eq!(outdated(Some(&full), 96), 10);
    assert_eq!(outdated(Some(&full), 128), 0);
    assert_eq!(outdated(None, 96), 0);
    // Until every song is known, an estimate from the albums' length.
    let unsynced = Usage {
        metadata_synced: false,
        ..full
    };
    assert_eq!(size_at(Some(&unsynced), Some(3600), 96), Some(43_200_000));
    assert_eq!(size_at(None, None, 96), None);
}

#[test]
fn counts_songs() {
    assert_eq!(songs_count(1), "1 song");
    assert_eq!(songs_count(4919), "4,919 songs");
}

#[test]
fn says_what_automatic_sync_does_or_awaits() {
    let note = auto_sync_note;
    assert!(note(false, Some(true), None).starts_with("Off"));
    assert!(note(true, Some(false), None).starts_with("Starts after your first Sync"));
    assert_eq!(
        note(true, Some(true), None),
        "Downloads new music every 6 hours and when the server is back, while Nytra is open"
    );
    // Until the downloads are measured, say what it does.
    assert_eq!(note(true, None, None), note(true, Some(true), None));
    assert!(note(true, Some(true), Some(&Held::Metered)).contains("metered"));
    assert_eq!(
        note(
            true,
            Some(true),
            Some(&Held::Space {
                needed: 3_000_000_000,
                free: 2_000_000_000
            })
        ),
        "Waiting for room: needs ~3.0 GB, 2.0 GB free"
    );
}
