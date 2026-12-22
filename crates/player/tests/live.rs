//! End-to-end playback against a real server, through the silent null output.
//! NYTRA_SERVER=… NYTRA_USER=… NYTRA_PASS=… cargo test -p player -- --ignored

use std::time::Duration;

use player::{Command, Event, Output, Place, PlaybackState, SavedQueue, Track};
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

/// The song id of the current entry and its index, if `e` is a queue snapshot.
fn current(e: &Event) -> Option<(usize, String)> {
    let Event::QueueChanged(q) = e else {
        return None;
    };
    Some((q.current_index()?, q.current()?.track.song.id.clone()))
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

/// Ogg Opus, from Navidrome's transcoding (`format=opus`), played and seeked
/// as the app does: downloaded first, then from the file. (Streamed as it's
/// converted, it can't be seeked until the server has cached it whole.)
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
    let url = client.transcoded_url(&song.id, "opus", 96);
    let opus = client
        .media(url.as_str())
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let path = std::env::temp_dir().join(format!("nytra-live-{}.opus", std::process::id()));
    std::fs::write(&path, &opus).unwrap();
    let track = Track {
        song,
        stream_url: format!("file://{}", path.display()),
        file: None,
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
    player.send(Command::Stop);
    std::fs::remove_file(&path).unwrap();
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
            file: None,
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
        current(e).is_some_and(|(i, _)| i == 1)
    })
    .await;
    assert_eq!(current(&e).unwrap().1, tracks[1].song.id);
    wait_for(&mut rx, "playing track 2", |e| {
        *e == Event::StateChanged(PlaybackState::Playing)
    })
    .await;

    // Track end → auto-advance (or stop, if it was the last track).
    let dur = Duration::from_secs(tracks[1].song.duration.expect("duration").into());
    player.send(Command::Seek(dur - Duration::from_secs(2)));
    let e = wait_for(&mut rx, "auto-advance after track end", |e| {
        current(e).is_some_and(|(i, _)| i != 1) || *e == Event::StateChanged(PlaybackState::Stopped)
    })
    .await;
    if let Some((index, _)) = current(&e) {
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
        file: None,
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
                e => {
                    if let Some((index, _)) = current(&e) {
                        assert_eq!(index, 0, "must not skip ahead");
                    }
                }
            }
        }
    })
    .await
    .expect("error + stop");

    player.send(Command::Next);
    let e = wait_for(&mut rx, "track 2", |e| {
        current(e).is_some_and(|(i, _)| i == 1)
    })
    .await;
    assert_eq!(current(&e).unwrap().1, good.id);
    wait_for(&mut rx, "playing track 2", |e| {
        *e == Event::StateChanged(PlaybackState::Playing)
    })
    .await;
}

/// Queue edits take effect at the next track boundary, even when made as the
/// current track ends (after GStreamer may already have lined up the old next
/// track for a gapless switch). Removing the playing entry plays the next one.
#[tokio::test]
#[ignore]
async fn edits_near_track_end() {
    let client = client();
    let candidates = client
        .album_list(AlbumListType::AlphabeticalByName, 50, 0)
        .await
        .unwrap();
    let id = candidates
        .iter()
        .find(|a| a.song_count >= 4)
        .expect("an album with 4+ tracks")
        .id
        .clone();
    let album = client.album(&id).await.unwrap();
    let tracks: Vec<Track> = album
        .song
        .iter()
        .map(|s| Track {
            song: s.clone(),
            stream_url: client.stream_url(&s.id).to_string(),
            file: None,
        })
        .collect();

    let (player, mut rx) = player::spawn(Output::Null);
    player.send(Command::PlayQueue {
        tracks: tracks[..2].to_vec(),
        start: 0,
    });
    wait_for(&mut rx, "playing", |e| {
        *e == Event::StateChanged(PlaybackState::Playing)
    })
    .await;

    // Seek to the last seconds, then queue track 4 to play next.
    let dur = Duration::from_secs(tracks[0].song.duration.expect("duration").into());
    player.send(Command::Seek(dur - Duration::from_secs(2)));
    wait_for(
        &mut rx,
        "near the end",
        |e| matches!(e, Event::Position(p) if *p + Duration::from_secs(2) >= dur),
    )
    .await;
    player.send(Command::Add {
        tracks: vec![tracks[3].clone()],
        place: Place::Next,
    });
    let e = wait_for(&mut rx, "the added track", |e| {
        current(e).is_some_and(|(i, _)| i == 1)
    })
    .await;
    assert_eq!(current(&e).unwrap().1, tracks[3].song.id);
    wait_for(
        &mut rx,
        "playing it",
        |e| matches!(e, Event::Position(p) if *p >= Duration::from_secs(1)),
    )
    .await;

    // Remove it while it plays: track 2 (now at index 1) takes over.
    let Event::QueueChanged(q) = e else {
        unreachable!()
    };
    player.send(Command::Remove(vec![q.current_id().unwrap()]));
    let e = wait_for(&mut rx, "the following track", |e| {
        current(e).is_some_and(|(_, id)| id != tracks[3].song.id)
    })
    .await;
    assert_eq!(current(&e).unwrap(), (1, tracks[1].song.id.clone()));
    wait_for(&mut rx, "playing it", |e| {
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
    // The longest, for the seeks to be inside it.
    let songs = client.album(&album.id).await.unwrap().song;
    let song = songs.into_iter().max_by_key(|s| s.duration).unwrap();
    let track = Track {
        stream_url: client.stream_url(&song.id).to_string(),
        file: None,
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
            file: None,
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

/// The volume reported is this app's in the system mixer (as GNOME's mixer
/// shows it), once audio plays. Needs a desktop audio session, not a server:
/// plays a silent WAV to the real output under the app's name, and only reads
/// the volume, so the user's setting is left alone. Compare with `pactl list
/// sink-inputs` (`application.name = "com.nytra.desktop"`).
/// `cargo test -p player --test live reports_system_volume -- --ignored --nocapture`
#[tokio::test]
#[ignore]
async fn reports_system_volume() {
    gstreamer::glib::set_prgname(Some("com.nytra.desktop"));
    gstreamer::glib::set_application_name("com.nytra.desktop");
    let path = std::env::temp_dir().join(format!("nytra-silence-{}.wav", std::process::id()));
    std::fs::write(&path, silent_wav(3)).unwrap();

    let (player, mut rx) = player::spawn(Output::Device);
    player.send(Command::PlayQueue {
        tracks: vec![Track {
            song: subsonic::Song {
                id: "silence".into(),
                title: "Silence".into(),
                ..Default::default()
            },
            stream_url: format!("file://{}", path.display()),
            file: None,
        }],
        start: 0,
    });
    let e = wait_for(&mut rx, "the system volume", |e| {
        matches!(e, Event::Volume { .. })
    })
    .await;
    player.send(Command::Stop);
    std::fs::remove_file(&path).unwrap();
    let Event::Volume { level, muted } = e else {
        unreachable!()
    };
    println!("system volume: {:.0}%, muted {muted}", level * 100.0);
    assert!((0.0..=1.0).contains(&level));
}

/// `seconds` of 16-bit stereo silence at 44.1 kHz, as a WAV file.
fn silent_wav(seconds: u32) -> Vec<u8> {
    let data_len: u32 = 44_100 * 4 * seconds;
    let mut wav = Vec::with_capacity(44 + data_len as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // fmt chunk size
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&2u16.to_le_bytes()); // channels
    wav.extend_from_slice(&44_100u32.to_le_bytes());
    wav.extend_from_slice(&(44_100u32 * 4).to_le_bytes());
    wav.extend_from_slice(&4u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.resize(44 + data_len as usize, 0);
    wav
}

/// A song that can't be seeked plays on when asked to, from where it was.
/// Served as Navidrome serves a song it's still converting: chunked, with no
/// length and no byte ranges. Needs no server (its own, on localhost).
#[tokio::test]
#[ignore]
async fn plays_on_when_a_seek_cant_be_done() {
    use std::io::{BufRead, BufReader, Write};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let wav = silent_wav(30);
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let wav = wav.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                    line.clear();
                }
                _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\n\
                      Accept-Ranges: none\r\nTransfer-Encoding: chunked\r\n\r\n",
                );
                for chunk in wav.chunks(64 * 1024) {
                    let head = format!("{:x}\r\n", chunk.len());
                    if stream.write_all(head.as_bytes()).is_err()
                        || stream.write_all(chunk).is_err()
                        || stream.write_all(b"\r\n").is_err()
                    {
                        return;
                    }
                }
                _ = stream.write_all(b"0\r\n\r\n");
            });
        }
    });

    let (player, mut rx) = player::spawn(Output::Null);
    player.send(Command::PlayQueue {
        tracks: vec![Track {
            song: subsonic::Song {
                id: "converting".into(),
                title: "Converting".into(),
                duration: Some(30),
                ..Default::default()
            },
            stream_url: format!("http://{addr}/stream"),
            file: None,
        }],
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
    player.send(Command::Seek(Duration::from_secs(20)));
    // Told the seek couldn't be done, then playing on, short of where it
    // was sent.
    let (mut refused, mut played_on) = (false, None);
    timeout(Duration::from_secs(20), async {
        while played_on.is_none() {
            match rx.recv().await.expect("engine alive") {
                Event::Error { title, .. } if title == "Couldn't seek" => refused = true,
                Event::Error { title, detail, .. } => panic!("{title}: {detail}"),
                Event::StateChanged(s) if s != PlaybackState::Playing => {
                    panic!("playback {s:?} after the seek")
                }
                Event::Position(p) if refused && p > Duration::from_secs(2) => played_on = Some(p),
                _ => {}
            }
        }
    })
    .await
    .expect("playing on after the seek");
    let p = played_on.unwrap();
    assert!(p < Duration::from_secs(15), "at {p:?}, as if it had seeked");
    player.send(Command::Stop);
}

/// The first album with at least `n` tracks, as stream tracks.
async fn album_tracks(client: &Client, n: usize) -> Vec<Track> {
    let candidates = client
        .album_list(AlbumListType::AlphabeticalByName, 50, 0)
        .await
        .unwrap();
    let id = &candidates
        .iter()
        .find(|a| a.song_count as usize >= n)
        .unwrap_or_else(|| panic!("an album with {n}+ tracks"))
        .id;
    client
        .album(id)
        .await
        .unwrap()
        .song
        .iter()
        .map(|s| Track {
            song: s.clone(),
            stream_url: client.stream_url(&s.id).to_string(),
            file: None,
        })
        .collect()
}

fn duration(t: &Track) -> Duration {
    Duration::from_secs(t.song.duration.expect("duration").into())
}

/// Seeks to the last 2 s of `track` and waits until playback is there.
async fn near_end(player: &player::PlayerHandle, rx: &mut UnboundedReceiver<Event>, track: &Track) {
    let dur = duration(track);
    player.send(Command::Seek(dur - Duration::from_secs(2)));
    wait_for(
        rx,
        "near the end",
        |e| matches!(e, Event::Position(p) if *p + Duration::from_secs(3) >= dur),
    )
    .await;
}

/// The queue in `e`, if it is a snapshot.
fn queue(e: &Event) -> Option<std::sync::Arc<player::Queue>> {
    match e {
        Event::QueueChanged(q) => Some(q.clone()),
        _ => None,
    }
}

/// Repeat-one plays the track again when it ends (playbin is handed the same
/// URI for the gapless switch), keeping the same entry current.
#[tokio::test]
#[ignore]
async fn repeat_one_replays() {
    let client = client();
    let tracks = album_tracks(&client, 2).await;
    let (player, mut rx) = player::spawn(Output::Null);
    player.send(Command::SetRepeat(player::Repeat::One));
    player.send(Command::PlayQueue {
        tracks: tracks.clone(),
        start: 0,
    });
    let e = wait_for(&mut rx, "playing", |e| {
        queue(e).is_some_and(|q| q.repeat() == player::Repeat::One && q.current().is_some())
    })
    .await;
    let entry = queue(&e).unwrap().current_id();
    wait_for(&mut rx, "playing", |e| {
        *e == Event::StateChanged(PlaybackState::Playing)
    })
    .await;
    near_end(&player, &mut rx, &tracks[0]).await;
    timeout(Duration::from_secs(20), async {
        loop {
            match rx.recv().await.expect("engine alive") {
                Event::Position(p) if p < Duration::from_secs(2) => {}
                Event::QueueChanged(q) => {
                    assert_eq!(q.current_id(), entry, "moved off the repeated entry");
                    continue;
                }
                Event::StateChanged(PlaybackState::Stopped) => {
                    panic!("stopped instead of repeating")
                }
                Event::Error { title, detail, .. } => panic!("{title}: {detail}"),
                _ => continue,
            }
            break;
        }
    })
    .await
    .expect("the track to start again");
    wait_for(&mut rx, "playing it again", |e| {
        matches!(e, Event::Position(p) if *p >= Duration::from_secs(1) && *p < Duration::from_secs(5))
    })
    .await;
}

/// Repeat-all goes from the last entry back to the first.
#[tokio::test]
#[ignore]
async fn repeat_all_wraps() {
    let client = client();
    let tracks = album_tracks(&client, 2).await;
    let last = tracks.len() - 1;
    let (player, mut rx) = player::spawn(Output::Null);
    player.send(Command::SetRepeat(player::Repeat::All));
    player.send(Command::PlayQueue {
        tracks: tracks.clone(),
        start: last,
    });
    wait_for(&mut rx, "playing the last track", |e| {
        *e == Event::StateChanged(PlaybackState::Playing)
    })
    .await;
    near_end(&player, &mut rx, &tracks[last]).await;
    let e = wait_for(&mut rx, "the first track", |e| {
        current(e).is_some_and(|(i, _)| i == 0)
    })
    .await;
    assert_eq!(current(&e).unwrap().1, tracks[0].song.id);
    wait_for(&mut rx, "playing it", |e| {
        matches!(e, Event::Position(p) if *p >= Duration::from_secs(1) && *p < Duration::from_secs(5))
    })
    .await;
}

/// The same song queued twice in a row plays twice: the second entry becomes
/// current (same URI handed over), then the next song follows.
#[tokio::test]
#[ignore]
async fn same_song_twice_in_a_row() {
    let client = client();
    let tracks = album_tracks(&client, 2).await;
    let (player, mut rx) = player::spawn(Output::Null);
    player.send(Command::PlayQueue {
        tracks: vec![tracks[0].clone(), tracks[0].clone(), tracks[1].clone()],
        start: 0,
    });
    wait_for(&mut rx, "playing", |e| {
        *e == Event::StateChanged(PlaybackState::Playing)
    })
    .await;
    near_end(&player, &mut rx, &tracks[0]).await;
    let e = wait_for(&mut rx, "the second copy", |e| {
        current(e).is_some_and(|(i, _)| i != 0)
    })
    .await;
    assert_eq!(current(&e).unwrap(), (1, tracks[0].song.id.clone()));
    wait_for(&mut rx, "playing it", |e| {
        matches!(e, Event::Position(p) if *p >= Duration::from_secs(1) && *p < Duration::from_secs(5))
    })
    .await;
    near_end(&player, &mut rx, &tracks[0]).await;
    let e = wait_for(&mut rx, "the next song", |e| {
        current(e).is_some_and(|(i, _)| i != 1)
    })
    .await;
    assert_eq!(current(&e).unwrap(), (2, tracks[1].song.id.clone()));
}

/// Jump plays an entry; Move reorders without interrupting it; shuffling keeps
/// it playing and current; Clear stops and empties the queue.
#[tokio::test]
#[ignore]
async fn jump_move_shuffle_clear() {
    let client = client();
    let tracks = album_tracks(&client, 3).await;
    let (player, mut rx) = player::spawn(Output::Null);
    player.send(Command::PlayQueue {
        tracks: tracks.clone(),
        start: 0,
    });
    let e = wait_for(&mut rx, "the queue", |e| queue(e).is_some()).await;
    let ids: Vec<_> = queue(&e)
        .unwrap()
        .entries()
        .iter()
        .map(|en| en.id)
        .collect();
    wait_for(&mut rx, "playing", |e| {
        *e == Event::StateChanged(PlaybackState::Playing)
    })
    .await;

    player.send(Command::Jump(ids[2]));
    let e = wait_for(&mut rx, "jumped", |e| {
        queue(e).is_some_and(|q| q.current_id() == Some(ids[2]))
    })
    .await;
    assert_eq!(current(&e).unwrap().1, tracks[2].song.id);
    wait_for(
        &mut rx,
        "playing it",
        |e| matches!(e, Event::Position(p) if *p >= Duration::from_secs(1)),
    )
    .await;

    // Moving the playing entry to the front: still current, still playing,
    // position carries on (no reload).
    player.send(Command::Move { id: ids[2], to: 0 });
    let e = wait_for(&mut rx, "moved", |e| {
        queue(e).is_some_and(|q| q.entries()[0].id == ids[2])
    })
    .await;
    assert_eq!(queue(&e).unwrap().current_id(), Some(ids[2]));
    wait_for(&mut rx, "carrying on", |e| match e {
        Event::Position(p) if *p < Duration::from_secs(1) => panic!("restarted after a move"),
        Event::Position(p) => *p >= Duration::from_secs(2),
        _ => false,
    })
    .await;

    player.send(Command::SetShuffle(true));
    let e = wait_for(&mut rx, "shuffled", |e| {
        queue(e).is_some_and(|q| q.shuffle())
    })
    .await;
    assert_eq!(queue(&e).unwrap().current_id(), Some(ids[2]));
    wait_for(&mut rx, "still playing", |e| match e {
        Event::Position(p) if *p < Duration::from_secs(1) => panic!("restarted after shuffling"),
        Event::Position(p) => *p >= Duration::from_secs(3),
        _ => false,
    })
    .await;

    player.send(Command::Clear);
    wait_for(&mut rx, "stopped", |e| {
        *e == Event::StateChanged(PlaybackState::Stopped)
    })
    .await;
    wait_for(&mut rx, "emptied", |e| {
        queue(e).is_some_and(|q| q.is_empty())
    })
    .await;
}

/// A restored queue waits, stopped, on its current entry; Play resumes that
/// entry where it was.
#[tokio::test]
#[ignore]
async fn restore_resumes_where_it_was() {
    let client = client();
    let tracks = album_tracks(&client, 2).await;
    let (player, mut rx) = player::spawn(Output::Null);
    player.send(Command::Restore(SavedQueue {
        tracks: tracks.clone(),
        current: Some(1),
        unshuffled: None,
        repeat: player::Repeat::All,
        position: Duration::from_secs(30),
    }));
    let e = wait_for(&mut rx, "the restored queue", |e| queue(e).is_some()).await;
    let q = queue(&e).unwrap();
    assert_eq!(q.len(), tracks.len());
    assert_eq!(current(&e).unwrap(), (1, tracks[1].song.id.clone()));
    assert_eq!(q.repeat(), player::Repeat::All);
    wait_for(&mut rx, "the saved position shown", |e| {
        *e == Event::Position(Duration::from_secs(30))
    })
    .await;

    player.send(Command::TogglePause);
    wait_for(&mut rx, "playing", |e| {
        *e == Event::StateChanged(PlaybackState::Playing)
    })
    .await;
    wait_for(&mut rx, "playing from 30 s", |e| match e {
        Event::Position(p) if *p > Duration::from_secs(1) && *p < Duration::from_secs(29) => {
            panic!("played from {p:?}, not the saved position")
        }
        Event::Position(p) => *p >= Duration::from_secs(31) && *p < Duration::from_secs(36),
        _ => false,
    })
    .await;
}

/// The queue switched out as it was, `token` and all.
fn switched_out(e: &Event, token: u64) -> Option<(std::sync::Arc<player::Queue>, Duration)> {
    match e {
        Event::SwitchedOut {
            token: t,
            queue,
            position,
        } if *t == token => Some((queue.clone(), *position)),
        _ => None,
    }
}

/// Switching queues hands back the one playing exactly where it was, and
/// plays the other from where it was; switching back resumes the first.
/// Switching without `play` leaves the new queue waiting, and a queue that
/// was waiting comes back with its saved position.
#[tokio::test]
#[ignore]
async fn switch_keeps_both_queues() {
    let client = client();
    let tracks = album_tracks(&client, 3).await;
    let (player, mut rx) = player::spawn(Output::Null);
    player.send(Command::PlayQueue {
        tracks: tracks.clone(),
        start: 0,
    });
    wait_for(
        &mut rx,
        "playing A from 3 s",
        |e| matches!(e, Event::Position(p) if *p >= Duration::from_secs(3)),
    )
    .await;

    // To B (the same songs, another current entry), playing from 20 s.
    let b = SavedQueue {
        tracks: tracks.clone(),
        current: Some(2),
        unshuffled: None,
        repeat: player::Repeat::One,
        position: Duration::from_secs(20),
    };
    player.send(Command::Switch {
        token: 1,
        to: b,
        play: true,
    });
    let e = wait_for(&mut rx, "A switched out", |e| switched_out(e, 1).is_some()).await;
    let (a, a_at) = switched_out(&e, 1).unwrap();
    assert_eq!(a.current_index(), Some(0));
    assert_eq!(a.len(), tracks.len());
    assert!(
        a_at >= Duration::from_secs(3) && a_at < Duration::from_secs(6),
        "A was at {a_at:?}"
    );
    let e = wait_for(&mut rx, "B current", |e| current(e).is_some()).await;
    assert_eq!(current(&e).unwrap(), (2, tracks[2].song.id.clone()));
    assert_eq!(queue(&e).unwrap().repeat(), player::Repeat::One);
    wait_for(&mut rx, "B playing from 20 s", |e| match e {
        Event::Position(p) if *p > Duration::from_secs(1) && *p < Duration::from_secs(19) => {
            panic!("B played from {p:?}, not its position")
        }
        Event::Position(p) => *p >= Duration::from_secs(21),
        _ => false,
    })
    .await;

    // Back to A without playing: it waits at its position; B comes back as it was.
    player.send(Command::Switch {
        token: 2,
        to: SavedQueue::of(&a, a_at),
        play: false,
    });
    let e = wait_for(&mut rx, "B switched out", |e| switched_out(e, 2).is_some()).await;
    let (b, b_at) = switched_out(&e, 2).unwrap();
    assert_eq!(b.current_index(), Some(2));
    assert!(b_at >= Duration::from_secs(21), "B was at {b_at:?}");
    wait_for(&mut rx, "stopped", |e| {
        *e == Event::StateChanged(PlaybackState::Stopped)
    })
    .await;
    let e = wait_for(&mut rx, "A current", |e| current(e).is_some()).await;
    assert_eq!(current(&e).unwrap(), (0, tracks[0].song.id.clone()));

    // A waiting queue switched out keeps its saved position, not 0.
    player.send(Command::Switch {
        token: 3,
        to: SavedQueue::of(&b, b_at),
        play: false,
    });
    let e = wait_for(&mut rx, "A switched out again", |e| {
        switched_out(e, 3).is_some()
    })
    .await;
    assert_eq!(switched_out(&e, 3).unwrap().1, a_at);

    // And A, played again, resumes where it was.
    player.send(Command::Switch {
        token: 4,
        to: SavedQueue::of(&a, a_at),
        play: true,
    });
    wait_for(&mut rx, "A resuming", |e| match e {
        Event::Position(p)
            if *p > Duration::from_millis(500) && *p + Duration::from_millis(500) < a_at =>
        {
            panic!("A resumed at {p:?}, not {a_at:?}")
        }
        Event::Position(p) => *p >= a_at + Duration::from_secs(1),
        _ => false,
    })
    .await;
}
