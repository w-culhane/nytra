//! Reports what's played to the server, which keeps play counts and passes
//! them on to services such as Last.fm if it's set up to.
//!
//! The server is told which song is playing when it starts. The song counts as
//! played once half of it, or [`LONG_ENOUGH`], has been heard: skipping ahead
//! is not hearing. Plays are saved in the offline library until the server has
//! them (`library::plays`), so those made offline are sent later: at the next
//! play, at startup, when the server is back, and with each metadata sync.

use std::sync::Arc;
use std::time::Duration;

use player::{EntryId, Event, Queue};
use subsonic::Client;

use crate::state::Shared;

/// A song this far played counts, however long it is.
const LONG_ENOUGH: Duration = Duration::from_secs(4 * 60);
/// The most the position moves between two reports by playing (they come a few
/// times a second); more is a seek.
const STEP: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Report {
    /// The song began.
    Playing { song: String, at: i64 },
    /// Enough of it was heard; `at` is when it began.
    Played { song: String, at: i64 },
}

/// The current song, and how much of it has been heard.
#[derive(Debug)]
struct Hearing {
    entry: EntryId,
    song: String,
    /// How much makes it count.
    enough: Duration,
    position: Duration,
    heard: Duration,
    /// When it began (Unix milliseconds), once it has.
    began: Option<i64>,
    counted: bool,
}

/// Follows the player's events, working out what to report.
#[derive(Debug, Default)]
pub struct Plays {
    hearing: Option<Hearing>,
}

impl Plays {
    pub fn event(&mut self, shared: &Arc<Shared>, event: &Event) {
        let report = match event {
            Event::QueueChanged(queue) => {
                self.queue(queue);
                None
            }
            Event::Position(position) => self.position(*position, now_ms()),
            _ => None,
        };
        // Smoke runs play to nobody.
        if let Some(report) = report
            && crate::smoke::dir().is_none()
        {
            send(shared, report);
        }
    }

    fn queue(&mut self, queue: &Queue) {
        let current = queue.current();
        if self.hearing.as_ref().map(|h| h.entry) == current.map(|e| e.id) {
            return;
        }
        self.hearing = current.map(|e| Hearing {
            entry: e.id,
            song: e.track.song.id.clone(),
            enough: e.track.song.duration.map_or(LONG_ENOUGH, |secs| {
                LONG_ENOUGH.min(Duration::from_secs(secs.into()) / 2)
            }),
            position: Duration::ZERO,
            heard: Duration::ZERO,
            began: None,
            counted: false,
        });
    }

    fn position(&mut self, position: Duration, now: i64) -> Option<Report> {
        let h = self.hearing.as_mut()?;
        let step = position.checked_sub(h.position);
        h.position = position;
        if h.counted && step.is_none() && position < STEP {
            // Repeated, or started over by hand: another play.
            h.counted = false;
            h.heard = Duration::ZERO;
            h.began = None;
        }
        h.heard += step.filter(|step| !step.is_zero() && *step <= STEP)?;
        let song = h.song.clone();
        let Some(at) = h.began else {
            h.began = Some(now);
            return Some(Report::Playing { song, at: now });
        };
        if h.counted || h.heard < h.enough {
            return None;
        }
        h.counted = true;
        Some(Report::Played { song, at })
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn send(shared: &Arc<Shared>, report: Report) {
    let Some(client) = shared.client() else {
        return;
    };
    let shared = Arc::clone(shared);
    crate::runtime::spawn(async move {
        match report {
            // Only true now, so it's not kept if the server can't be told.
            Report::Playing { song, at } => {
                if !shared.unreachable()
                    && let Err(e) = client.scrobble(&song, false, at).await
                {
                    tracing::info!("couldn't tell the server what's playing: {e}");
                }
            }
            Report::Played { song, at } => {
                let Some(store) = shared.offline().0 else {
                    if let Err(e) = client.scrobble(&song, true, at).await {
                        tracing::warn!("play not reported: {e}");
                    }
                    return;
                };
                let saved = tokio::task::spawn_blocking(move || store.record_play(&song, at)).await;
                match saved {
                    Ok(Ok(())) => send_waiting(&shared, &client).await,
                    Ok(Err(e)) => tracing::warn!("play not saved: {e}"),
                    Err(e) => tracing::warn!("play not saved: {e}"),
                }
            }
        }
    });
}

/// Sends the plays the server hasn't had; what can't be sent waits.
pub async fn send_waiting(shared: &Arc<Shared>, client: &Client) {
    // Another account's library may be open by now.
    if !shared.is_session(client) {
        return;
    }
    if let Some(store) = shared.offline().0
        && let Err(e) = store.send_plays(client).await
    {
        tracing::info!("plays not sent: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(secs: Option<u32>) -> Queue {
        let mut queue = Queue::new(1);
        let track = |id: &str| player::Track {
            song: subsonic::Song {
                id: id.into(),
                duration: secs,
                ..Default::default()
            },
            stream_url: String::new(),
            file: None,
        };
        queue.replace(vec![track("a"), track("b")], 0);
        queue
    }

    /// Plays from `from` to `to` seconds, reporting twice a second.
    fn play(plays: &mut Plays, from: u64, to: u64) -> Vec<Report> {
        (from * 2..=to * 2)
            .filter_map(|half| plays.position(Duration::from_millis(half * 500), half as i64))
            .collect()
    }

    fn played(reports: &[Report]) -> usize {
        reports
            .iter()
            .filter(|r| matches!(r, Report::Played { .. }))
            .count()
    }

    #[test]
    fn a_song_counts_once_half_is_heard() {
        let mut plays = Plays::default();
        plays.queue(&queue(Some(100)));
        assert_eq!(
            play(&mut plays, 0, 49),
            [Report::Playing {
                song: "a".into(),
                at: 1
            }]
        );
        // With the time it began.
        assert_eq!(
            play(&mut plays, 49, 100),
            [Report::Played {
                song: "a".into(),
                at: 1
            }]
        );
    }

    #[test]
    fn four_minutes_of_a_long_song_are_enough() {
        for secs in [Some(3600), None] {
            let mut plays = Plays::default();
            plays.queue(&queue(secs));
            assert_eq!(played(&play(&mut plays, 0, 239)), 0);
            assert_eq!(played(&play(&mut plays, 239, 241)), 1);
        }
    }

    #[test]
    fn skipping_ahead_is_not_hearing() {
        let mut plays = Plays::default();
        plays.queue(&queue(Some(100)));
        play(&mut plays, 0, 10);
        assert_eq!(played(&play(&mut plays, 80, 100)), 0);
    }

    #[test]
    fn a_repeated_song_counts_again() {
        let mut plays = Plays::default();
        plays.queue(&queue(Some(100)));
        assert_eq!(played(&play(&mut plays, 0, 100)), 1);
        assert_eq!(played(&play(&mut plays, 0, 100)), 1);
        // Going back within it doesn't.
        assert_eq!(played(&play(&mut plays, 30, 100)), 0);
    }

    #[test]
    fn the_next_song_starts_over_and_queue_edits_do_not() {
        let mut plays = Plays::default();
        let mut q = queue(Some(100));
        plays.queue(&q);
        play(&mut plays, 0, 40);
        q.set_repeat(player::Repeat::All);
        plays.queue(&q);
        assert_eq!(played(&play(&mut plays, 40, 45)), 0);
        q.set_current(q.next(false));
        plays.queue(&q);
        assert_eq!(
            play(&mut plays, 0, 40),
            [Report::Playing {
                song: "b".into(),
                at: 1
            }]
        );
        assert_eq!(played(&play(&mut plays, 40, 60)), 1);
    }

    /// `scripts/with-env.sh cargo test -p nytra live_plays -- --ignored`
    /// Hears half of the server's shortest recent song, which adds a play to it.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn live_plays_are_counted() {
        let env = |k: &str| std::env::var(k).unwrap();
        let client = Client::new(subsonic::Credentials {
            server: env("NYTRA_SERVER"),
            username: env("NYTRA_USER"),
            password: env("NYTRA_PASS"),
        })
        .unwrap();
        let newest = client
            .album_list(subsonic::AlbumListType::Newest, 20, 0)
            .await
            .unwrap();
        let mut songs = Vec::new();
        for album in &newest {
            songs.extend(client.album(&album.id).await.unwrap().song);
        }
        let song = songs
            .into_iter()
            .filter(|s| s.duration.is_some_and(|d| d > 0))
            .min_by_key(|s| s.duration)
            .unwrap();
        let count = async || {
            let song: serde_json::Value = client
                .call("getSong", Some("song"), &[("id", &song.id)])
                .await
                .unwrap();
            song["playCount"].as_i64().unwrap_or(0)
        };
        let before = count().await;

        let shared = Shared::new(
            crate::look::Look::detect(),
            crate::state::LoginForm::default(),
            crate::volume::Volume {
                level: 1.0,
                muted: false,
            },
        );
        shared.set_session(Some(client.clone()));
        let (player, mut events) = player::spawn(player::Output::Null);
        player.send(player::Command::PlayQueue {
            tracks: vec![player::Track {
                stream_url: client.stream_url(&song.id).to_string(),
                file: None,
                song: song.clone(),
            }],
            start: 0,
        });
        let mut plays = Plays::default();
        let end = tokio::time::Instant::now()
            + Duration::from_secs(u64::from(song.duration.unwrap()) / 2 + 5);
        while let Ok(Some(event)) = tokio::time::timeout_at(end, events.recv()).await {
            plays.event(&shared, &event);
        }
        assert_eq!(count().await, before + 1);
    }
}
