//! Playback of local files, without a server or a sound device.

use std::time::Duration;

use player::*;
use tokio::sync::mpsc::UnboundedReceiver;

/// Silence, `ms` long, as a WAV file.
fn wav(ms: u32) -> Vec<u8> {
    const RATE: u32 = 8000;
    let len = RATE * ms / 1000 * 2;
    let mut w = b"RIFF".to_vec();
    w.extend((36 + len).to_le_bytes());
    w.extend(b"WAVEfmt ");
    w.extend(16u32.to_le_bytes());
    w.extend(1u16.to_le_bytes()); // PCM
    w.extend(1u16.to_le_bytes()); // mono
    w.extend(RATE.to_le_bytes());
    w.extend((RATE * 2).to_le_bytes());
    w.extend(2u16.to_le_bytes());
    w.extend(16u16.to_le_bytes());
    w.extend(b"data");
    w.extend(len.to_le_bytes());
    w.resize(44 + len as usize, 0);
    w
}

struct Files(std::path::PathBuf);

impl Files {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("nytra-player-{test}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    /// A track of a file `ms` long, or of a missing one for 0.
    fn track(&self, name: &str, ms: u32) -> Track {
        let path = self.0.join(format!("{name}.wav"));
        if ms > 0 {
            std::fs::write(&path, wav(ms)).unwrap();
        }
        Track {
            song: subsonic::Song {
                id: name.into(),
                title: name.into(),
                ..Default::default()
            },
            stream_url: format!("file://{}", path.display()),
            file: None,
        }
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Every event up to and including the first that `last` picks.
async fn until(rx: &mut UnboundedReceiver<Event>, last: impl Fn(&Event) -> bool) -> Vec<Event> {
    let mut seen = Vec::new();
    let done = tokio::time::timeout(Duration::from_secs(20), async {
        while let Some(event) = rx.recv().await {
            let stop = last(&event);
            seen.push(event);
            if stop {
                return;
            }
        }
    });
    if done.await.is_err() {
        panic!("never came, only: {seen:#?}");
    }
    seen
}

fn now_on(event: &Event, name: &str) -> bool {
    matches!(event, Event::QueueChanged(q)
        if q.current().is_some_and(|e| e.track.song.id == name))
}

fn errors(events: &[Event]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Error { title, .. } => Some(title.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_broken_next_track_leaves_the_current_one_to_finish() {
    let files = Files::new("broken-next");
    let (player, mut rx) = spawn(Output::Null);
    player.send(Command::PlayQueue {
        tracks: vec![files.track("good", 5000), files.track("missing", 0)],
        start: 0,
    });
    let events = until(&mut rx, |e| matches!(e, Event::Error { .. })).await;
    assert_eq!(errors(&events), ["Couldn't play missing"]);
    let moved_on = events.iter().position(|e| now_on(e, "missing")).unwrap();
    let reached = events[..moved_on]
        .iter()
        .filter_map(|e| match e {
            Event::Position(p) => Some(*p),
            _ => None,
        })
        .max()
        .unwrap();
    assert!(reached > Duration::from_millis(4500), "only {reached:?}");
}

#[tokio::test]
async fn previous_while_loading_restarts_quietly() {
    let files = Files::new("previous");
    let (player, mut rx) = spawn(Output::Null);
    player.send(Command::PlayQueue {
        tracks: vec![files.track("only", 3000)],
        start: 0,
    });
    player.send(Command::Previous);
    let events = until(
        &mut rx,
        |e| matches!(e, Event::Position(p) if *p > Duration::from_millis(500)),
    )
    .await;
    assert!(errors(&events).is_empty(), "{events:#?}");
}

#[tokio::test]
async fn removing_the_last_track_wraps_when_repeating() {
    let files = Files::new("remove-last");
    let (player, mut rx) = spawn(Output::Null);
    player.send(Command::SetRepeat(Repeat::All));
    player.send(Command::PlayQueue {
        tracks: vec![files.track("one", 5000), files.track("two", 5000)],
        start: 1,
    });
    let playing = |e: &Event| matches!(e, Event::StateChanged(PlaybackState::Playing));
    let events = until(&mut rx, playing).await;
    let id = events
        .iter()
        .find_map(|e| match e {
            Event::QueueChanged(q) => q.current_id(),
            _ => None,
        })
        .unwrap();
    player.send(Command::Remove(vec![id]));
    until(&mut rx, |e| now_on(e, "one")).await;
    until(&mut rx, playing).await;
}

#[tokio::test]
async fn a_deleted_download_plays_from_the_server() {
    let files = Files::new("deleted");
    let (player, mut rx) = spawn(Output::Null);
    let mut track = files.track("song", 3000);
    track.file = Some(format!("file://{}/gone.opus", files.0.display()));
    player.send(Command::PlayQueue {
        tracks: vec![track],
        start: 0,
    });
    let events = until(&mut rx, |e| {
        matches!(
            e,
            Event::StateChanged(PlaybackState::Playing) | Event::Error { .. }
        )
    })
    .await;
    assert!(errors(&events).is_empty(), "{events:#?}");
}
