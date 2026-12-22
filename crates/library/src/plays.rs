//! Plays (scrobbles) the server hasn't been told of yet.
//!
//! [`Store::record_play`] saves each play in `play_outbox`, whether or not the
//! server can be reached, so what's played offline counts too and survives
//! quitting. [`Store::send_plays`] then sends what's recorded, each with the
//! time it was played, and deletes it once the server has it.

use rusqlite::params;
use subsonic::Client;

use crate::{Result, Store};

/// What [`Store::send_plays`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlayReport {
    pub sent: usize,
    /// The server no longer has the song.
    pub dropped: usize,
    /// Refused otherwise; kept to try again.
    pub failed: usize,
}

struct Play {
    seq: i64,
    song_id: String,
    at: i64,
}

impl Store {
    /// Records that `song_id` was played, starting `at` (Unix milliseconds).
    pub fn record_play(&self, song_id: &str, at: i64) -> Result<()> {
        self.db().execute(
            "INSERT INTO play_outbox (song_id, at) VALUES (?1, ?2)",
            params![song_id, at],
        )?;
        Ok(())
    }

    fn pending_plays(&self) -> Result<Vec<Play>> {
        let db = self.db();
        let mut stmt = db.prepare("SELECT seq, song_id, at FROM play_outbox ORDER BY seq")?;
        let plays = stmt
            .query_map([], |r| {
                Ok(Play {
                    seq: r.get(0)?,
                    song_id: r.get(1)?,
                    at: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(plays)
    }

    fn forget_play(&self, play: &Play) -> Result<()> {
        self.db()
            .execute("DELETE FROM play_outbox WHERE seq = ?1", [play.seq])?;
        Ok(())
    }

    /// Sends the server every play it hasn't had, oldest first. One runs at a
    /// time; a call made meanwhile waits, then sends what's left.
    ///
    /// Stops at the first failure that every other play would meet too (the
    /// server unreachable, the login refused), keeping what's unsent.
    pub async fn send_plays(&self, client: &Client) -> Result<PlayReport> {
        let _one = self.sending_plays.lock().await;
        let mut report = PlayReport::default();
        for play in self.pending_plays()? {
            match client.scrobble(&play.song_id, true, play.at).await {
                Ok(()) => {
                    self.forget_play(&play)?;
                    report.sent += 1;
                }
                Err(e) if e.is_not_found() => {
                    self.forget_play(&play)?;
                    report.dropped += 1;
                }
                Err(e) if e.is_unreachable() || e.is_auth() => return Err(e.into()),
                Err(e) => {
                    tracing::warn!(id = play.song_id, "couldn't send a play: {e}");
                    report.failed += 1;
                }
            }
        }
        if report != PlayReport::default() {
            tracing::info!(?report, "plays sent");
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::temp_store;

    #[tokio::test]
    async fn plays_wait_while_the_server_is_unreachable() {
        let (store, dir) = temp_store("plays-wait");
        let dead = Client::new(subsonic::Credentials {
            server: "http://127.0.0.1:9".into(),
            username: "u".into(),
            password: "p".into(),
        })
        .unwrap();
        store.record_play("s1", 1_000).unwrap();
        store.record_play("s1", 2_000).unwrap();
        assert!(store.send_plays(&dead).await.is_err());
        drop(store);
        // Both plays of the one song, in order, after a restart too.
        let store = Store::open(&dir, &dir.join("cache")).unwrap();
        let waiting: Vec<_> = store
            .pending_plays()
            .unwrap()
            .into_iter()
            .map(|p| (p.song_id, p.at))
            .collect();
        assert_eq!(waiting, [("s1".into(), 1_000), ("s1".into(), 2_000)]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// `scripts/with-env.sh cargo test -p library live_plays -- --ignored`
    /// Adds a play to the server's newest song.
    #[tokio::test]
    #[ignore]
    async fn live_plays() {
        let client = Client::new(subsonic::Credentials {
            server: std::env::var("NYTRA_SERVER").unwrap(),
            username: std::env::var("NYTRA_USER").unwrap(),
            password: std::env::var("NYTRA_PASS").unwrap(),
        })
        .unwrap();
        let newest = client
            .album_list(subsonic::AlbumListType::Newest, 1, 0)
            .await
            .unwrap();
        let song = client.album(&newest[0].id).await.unwrap().song[0]
            .id
            .clone();
        let play_count = async || {
            let song: serde_json::Value = client
                .call("getSong", Some("song"), &[("id", &song)])
                .await
                .unwrap();
            song["playCount"].as_i64().unwrap_or(0)
        };
        let before = play_count().await;
        let (store, dir) = temp_store("live-plays");
        store.record_play(&song, crate::now() * 1000).unwrap();
        store
            .record_play("nytra-missing", crate::now() * 1000)
            .unwrap();
        let report = store.send_plays(&client).await.unwrap();
        assert_eq!(report.sent + report.dropped + report.failed, 2);
        assert!(report.sent >= 1, "{report:?}");
        assert_eq!(play_count().await, before + 1);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
