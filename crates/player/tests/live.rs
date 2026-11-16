//! End-to-end playback against a real server, through the silent null output.
//! NYTRA_SERVER=… NYTRA_USER=… NYTRA_PASS=… cargo test -p player -- --ignored

use std::time::Duration;

use player::{Command, Event, Output, PlaybackState, Track};
use subsonic::{AlbumListType, Client, Credentials};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::timeout;

async fn wait_for(
    rx: &mut UnboundedReceiver<Event>,
    what: &str,
    mut pred: impl FnMut(&Event) -> bool,
) -> Event {
    timeout(Duration::from_secs(20), async {
        loop {
            let e = rx.recv().await.expect("engine alive");
            if let Event::Error { title, detail, .. } = &e {
                panic!("player error while waiting for {what}: {title}: {detail}");
            }
            if pred(&e) {
                return e;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

fn client() -> Client {
    let env = |k| std::env::var(k).unwrap_or_else(|_| panic!("{k} not set"));
    Client::new(Credentials {
        server: env("NYTRA_SERVER"),
        username: env("NYTRA_USER"),
        password: env("NYTRA_PASS"),
    })
    .unwrap()
}

/// Ogg Opus, via Navidrome's on-the-fly transcoding (`format=opus`).
#[tokio::test]
#[ignore]
async fn plays_and_seeks_opus() {
    let client = client();
    let album = client
        .album_list(AlbumListType::Newest, 1, 0)
        .await
        .unwrap()
        .remove(0);
    let song = client.album(&album.id).await.unwrap().song.remove(0);
    let mut url = client.stream_url(&song.id);
    url.query_pairs_mut()
        .append_pair("format", "opus")
        .append_pair("maxBitRate", "96");
    let track = Track {
        song,
        stream_url: url.to_string(),
    };

    let (player, mut rx) = player::spawn(Output::Null);
    player.send(Command::PlayQueue {
        tracks: vec![track],
        start: 0,
    });
    wait_for(&mut rx, "playing", |e| {
        *e == Event::StateChanged(PlaybackState::Playing)
    })
    .await;
    wait_for(
        &mut rx,
        "position > 1s",
        |e| matches!(e, Event::Position(p) if *p > Duration::from_secs(1)),
    )
    .await;
    player.send(Command::Seek(Duration::from_secs(30)));
    wait_for(&mut rx, "position ≥ 30s", |e| {
        matches!(e, Event::Position(p) if *p >= Duration::from_secs(30) && *p < Duration::from_secs(35))
    })
    .await;
}

#[tokio::test]
#[ignore]
async fn plays_seeks_and_advances() {
    let client = client();
    // Any library: the first album with 2+ tracks (singles are common).
    let candidates = client
        .album_list(AlbumListType::AlphabeticalByName, 50, 0)
        .await
        .unwrap();
    let id = candidates
        .iter()
        .find(|a| a.song_count >= 2)
        .expect("an album with 2+ tracks")
        .id
        .clone();
    let album = client.album(&id).await.unwrap();
    let tracks: Vec<Track> = album
        .song
        .iter()
        .map(|s| Track {
            song: s.clone(),
            stream_url: client.stream_url(&s.id).to_string(),
        })
        .collect();

    let (player, mut rx) = player::spawn(Output::Null);
    player.send(Command::PlayQueue {
        tracks: tracks.clone(),
        start: 0,
    });

    wait_for(&mut rx, "playing", |e| {
        *e == Event::StateChanged(PlaybackState::Playing)
    })
    .await;
    wait_for(
        &mut rx,
        "position > 1s",
        |e| matches!(e, Event::Position(p) if *p > Duration::from_secs(1)),
    )
    .await;

    player.send(Command::Seek(Duration::from_secs(60)));
    wait_for(&mut rx, "position ≈ 60s", |e| {
        matches!(e, Event::Position(p) if *p >= Duration::from_secs(60) && *p < Duration::from_secs(65))
    })
    .await;

    player.send(Command::TogglePause);
    wait_for(&mut rx, "paused", |e| {
        *e == Event::StateChanged(PlaybackState::Paused)
    })
    .await;
    player.send(Command::TogglePause);

    player.send(Command::Next);
    let e = wait_for(&mut rx, "track 2", |e| {
        matches!(e, Event::TrackChanged { .. })
    })
    .await;
    let Event::TrackChanged { index, track } = e else {
        unreachable!()
    };
    assert_eq!(index, 1);
    assert_eq!(track.song.id, tracks[1].song.id);
    wait_for(&mut rx, "playing track 2", |e| {
        *e == Event::StateChanged(PlaybackState::Playing)
    })
    .await;

    // Track end → auto-advance (or stop, if it was the last track).
    let dur = Duration::from_secs(tracks[1].song.duration.expect("duration").into());
    player.send(Command::Seek(dur - Duration::from_secs(2)));
    let e = wait_for(&mut rx, "auto-advance after track end", |e| {
        matches!(
            e,
            Event::TrackChanged { .. } | Event::StateChanged(PlaybackState::Stopped)
        )
    })
    .await;
    if let Event::TrackChanged { index, .. } = e {
        assert_eq!(index, 2);
    }
}

/// A track that fails stops playback (no skipping); Next resumes with the rest.
#[tokio::test]
#[ignore]
async fn error_stops_playback() {
    let client = client();
    let album = client
        .album_list(AlbumListType::Newest, 1, 0)
        .await
        .unwrap()
        .remove(0);
    let good = client.album(&album.id).await.unwrap().song.remove(0);
    let mut broken = good.clone();
    broken.id = "nytra-test-missing-song".into();
    broken.title = "Broken".into();
    let track = |s: subsonic::Song| Track {
        stream_url: client.stream_url(&s.id).to_string(),
        song: s,
    };

    let (player, mut rx) = player::spawn(Output::Null);
    player.send(Command::PlayQueue {
        tracks: vec![track(broken), track(good.clone())],
        start: 0,
    });

    let mut stopped = false;
    let mut errored = false;
    timeout(Duration::from_secs(20), async {
        while !(stopped && errored) {
            match rx.recv().await.expect("engine alive") {
                Event::Error { title, .. } => {
                    assert_eq!(title, "Couldn't play Broken");
                    errored = true;
                }
                Event::StateChanged(PlaybackState::Stopped) => stopped = true,
                Event::TrackChanged { index, .. } => assert_eq!(index, 0, "must not skip ahead"),
                _ => {}
            }
        }
    })
    .await
    .expect("error + stop");

    player.send(Command::Next);
    let e = wait_for(&mut rx, "track 2", |e| {
        matches!(e, Event::TrackChanged { .. })
    })
    .await;
    let Event::TrackChanged { index, track } = e else {
        unreachable!()
    };
    assert_eq!((index, track.song.id.as_str()), (1, good.id.as_str()));
    wait_for(&mut rx, "playing track 2", |e| {
        *e == Event::StateChanged(PlaybackState::Playing)
    })
    .await;
}

/// After a seek, reported positions never fall back toward the old position
/// (the UI would jump around).
#[tokio::test]
#[ignore]
async fn seek_reports_no_stale_positions() {
    let client = client();
    let album = client
        .album_list(AlbumListType::Newest, 1, 0)
        .await
        .unwrap()
        .remove(0);
    let song = client.album(&album.id).await.unwrap().song.remove(0);
    let track = Track {
        stream_url: client.stream_url(&song.id).to_string(),
        song,
    };

    let (player, mut rx) = player::spawn(Output::Null);
    player.send(Command::PlayQueue {
        tracks: vec![track],
        start: 0,
    });
    wait_for(
        &mut rx,
        "position > 2s",
        |e| matches!(e, Event::Position(p) if *p > Duration::from_secs(2)),
    )
    .await;

    for target in [40, 20, 50] {
        let target = Duration::from_secs(target);
        player.send(Command::Seek(target));
        let mut seen = Vec::new();
        let _ = timeout(Duration::from_secs(2), async {
            while let Some(e) = rx.recv().await {
                if let Event::Position(p) = e {
                    seen.push(p);
                }
            }
        })
        .await;
        let bad: Vec<_> = seen
            .iter()
            .filter(|p| {
                **p + Duration::from_millis(500) < target || **p > target + Duration::from_secs(3)
            })
            .collect();
        assert!(
            bad.is_empty(),
            "seek to {target:?}: stale positions {bad:?} (all: {seen:?})"
        );
    }
}

/// Timing probe: from PlayQueue to audio playing, for a few tracks.
/// `scripts/with-env.sh cargo test -p player --test live start_latency -- --ignored --nocapture`
#[tokio::test]
#[ignore]
async fn start_latency() {
    use std::time::Instant;
    let client = client();
    let albums = client
        .album_list(AlbumListType::Random, 3, 0)
        .await
        .unwrap();
    let (player, mut rx) = player::spawn(Output::Null);
    for a in albums {
        let song = client.album(&a.id).await.unwrap().song.remove(0);
        let info = format!(
            "{} ({}, {} kbps)",
            song.title,
            song.suffix.clone().unwrap_or_default(),
            song.bit_rate.unwrap_or(0)
        );
        let track = Track {
            stream_url: client.stream_url(&song.id).to_string(),
            song,
        };
        let t = Instant::now();
        player.send(Command::PlayQueue {
            tracks: vec![track],
            start: 0,
        });
        wait_for(&mut rx, "playing", |e| {
            *e == Event::StateChanged(PlaybackState::Playing)
        })
        .await;
        let playing = t.elapsed();
        // Then the first second of audio, noting any buffering stalls on the way.
        let mut stalls = 0;
        wait_for(&mut rx, "1s of audio", |e| {
            if *e == Event::StateChanged(PlaybackState::Loading) {
                stalls += 1;
            }
            matches!(e, Event::Position(p) if *p >= Duration::from_secs(1))
        })
        .await;
        println!(
            "playing {playing:>6.0?}, 1s of audio at {:>6.0?}, {stalls} stalls  {info}",
            t.elapsed()
        );
    }
}
