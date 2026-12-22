//! Favourites (stars), changed here and kept until the server has them.
//!
//! [`Store::set_starred`] changes the saved song or album at once and records
//! the change in `star_outbox`, in one transaction, whether or not the server
//! can be reached: the change is on disk before anything is sent, and survives
//! quitting. [`Store::send_stars`] then sends what's recorded, and deletes
//! each record once the server has it.
//!
//! A record holds the state wanted, not "toggle": starring, unstarring and
//! starring again while offline leaves one record, "starred", and sending it
//! twice does no harm (the server's star and unstar are idempotent). Each
//! change bumps the record's `seq`, and a record is deleted only if its `seq`
//! is still the one sent, so a change made while the old state was on its way
//! is sent next time rather than lost.
//!
//! A metadata sync sends what's recorded before it lists the library, and
//! keeps whatever is still unsent over the listing (see
//! `Store::apply_listing`), so a Refresh never undoes a change the server
//! hasn't had yet. If another client changes the same star meanwhile, the
//! change made here wins when it's sent.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Serialize, de::DeserializeOwned};
use subsonic::{Album, Artist, Client, Song, StarKind};

use crate::{Result, Store};

/// A change to a star that the server hasn't had yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingStar {
    pub kind: StarKind,
    pub id: String,
    /// When it was starred (ISO 8601); `None`: unstarred.
    pub at: Option<String>,
    seq: i64,
}

/// What [`Store::send_stars`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StarReport {
    pub sent: usize,
    /// The server no longer has the song or album: dropped, as no retry
    /// would succeed.
    pub dropped: usize,
    /// Refused for another reason: kept, to try again next time.
    pub failed: usize,
    /// Still to send.
    pub waiting: usize,
}

/// Everything starred in the saved library, unsent changes included.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Starred {
    pub artists: HashSet<String>,
    pub albums: HashSet<String>,
    /// Starred songs, each with its album.
    pub songs: HashMap<String, String>,
}

/// Something saved with a `starred` timestamp.
pub(crate) trait HasStar: Serialize + DeserializeOwned {
    fn starred_mut(&mut self) -> &mut Option<String>;
}

impl HasStar for Song {
    fn starred_mut(&mut self) -> &mut Option<String> {
        &mut self.starred
    }
}

impl HasStar for Album {
    fn starred_mut(&mut self) -> &mut Option<String> {
        &mut self.starred
    }
}

impl HasStar for Artist {
    fn starred_mut(&mut self) -> &mut Option<String> {
        &mut self.starred
    }
}

/// Sets the saved item's `starred`, if it's saved. Through the
/// type (not a JSON patch) so the JSON comes out exactly as a sync writes it.
fn patch<T: HasStar>(conn: &Connection, table: &str, id: &str, at: Option<&str>) -> Result<()> {
    let json: Option<String> = conn
        .query_row(
            &format!("SELECT json FROM {table} WHERE id = ?1"),
            [id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(json) = json else {
        return Ok(());
    };
    let mut item: T = serde_json::from_str(&json)?;
    *item.starred_mut() = at.map(str::to_owned);
    conn.execute(
        &format!("UPDATE {table} SET json = ?2 WHERE id = ?1"),
        params![id, serde_json::to_string(&item)?],
    )?;
    Ok(())
}

/// Changes by kind and id: when it was starred, or `None` if unstarred.
pub(crate) type Changed = HashMap<(StarKind, String), Option<String>>;

/// The unsent changes: what a listing is overlaid with.
pub(crate) fn pending_overlay(conn: &Connection) -> Result<Changed> {
    Ok(read_pending(conn)?
        .into_iter()
        .map(|p| ((p.kind, p.id), p.at))
        .collect())
}

fn read_pending(conn: &Connection) -> Result<Vec<PendingStar>> {
    let mut stmt = conn.prepare("SELECT kind, id, at, seq FROM star_outbox ORDER BY seq")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, i64>(3)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (kind, id, at, seq) = row?;
        match StarKind::parse(&kind) {
            Some(kind) => out.push(PendingStar { kind, id, at, seq }),
            None => tracing::warn!(kind, id, "unknown kind of star; ignored"),
        }
    }
    Ok(out)
}

/// `item` as the outbox says it is now, if it has a change for it.
pub(crate) fn overlaid<T: HasStar + Clone>(
    item: &T,
    pending: &Changed,
    kind: StarKind,
    id: &str,
) -> Option<T> {
    let at = pending.get(&(kind, id.to_owned()))?;
    let mut item = item.clone();
    *item.starred_mut() = at.clone();
    Some(item)
}

impl Store {
    /// Stars or unstars something: at once in the saved library, and
    /// recorded to send to the server ([`Self::send_stars`]).
    pub fn set_starred(&self, kind: StarKind, id: &str, starred: bool) -> Result<()> {
        let at = starred.then(|| iso8601(crate::now()));
        let mut db = self.db();
        let tx = db.transaction()?;
        match kind {
            StarKind::Song => patch::<Song>(&tx, "song", id, at.as_deref())?,
            StarKind::Album => patch::<Album>(&tx, "album", id, at.as_deref())?,
            StarKind::Artist => patch::<Artist>(&tx, "artist", id, at.as_deref())?,
        }
        // Each change gets a seq above every other record's. Only the sender
        // deletes records, one at a time, so a seq it holds is never reused
        // for a newer change to the same record.
        tx.execute(
            "INSERT INTO star_outbox (kind, id, at, seq)
             VALUES (?1, ?2, ?3, (SELECT COALESCE(MAX(seq), 0) + 1 FROM star_outbox))
             ON CONFLICT (kind, id) DO UPDATE SET at = excluded.at, seq = excluded.seq",
            params![kind.as_str(), id, at],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// The changes the server hasn't had yet, oldest first.
    pub fn pending_stars(&self) -> Result<Vec<PendingStar>> {
        read_pending(&self.db())
    }

    /// How many changes the server hasn't had yet.
    pub fn pending_star_count(&self) -> Result<usize> {
        let n: i64 = self
            .db()
            .query_row("SELECT count(*) FROM star_outbox", [], |r| r.get(0))?;
        Ok(n as usize)
    }

    pub(crate) fn sent_stars(&self) -> std::sync::MutexGuard<'_, Changed> {
        self.sent_stars.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Forgets `sent`, unless it changed since (then the newer change waits).
    fn star_sent(&self, sent: &PendingStar) -> Result<()> {
        // Noted before it's forgotten, so a sync always finds it in one or the other.
        self.sent_stars()
            .insert((sent.kind, sent.id.clone()), sent.at.clone());
        self.db().execute(
            "DELETE FROM star_outbox WHERE kind = ?1 AND id = ?2 AND seq = ?3",
            params![sent.kind.as_str(), sent.id, sent.seq],
        )?;
        Ok(())
    }

    /// Sends the server every change it hasn't had, oldest first. One runs at
    /// a time; a call made meanwhile waits, then sends what's left.
    ///
    /// Stops at the first failure that every other change would meet too (the
    /// server unreachable, the login refused), keeping what's unsent. A song or
    /// album the server no longer has is dropped; other refusals are kept to
    /// try again on the next call.
    pub async fn send_stars(&self, client: &Client) -> Result<StarReport> {
        let _one = self.sending_stars.lock().await;
        let mut report = StarReport::default();
        for change in self.pending_stars()? {
            let starred = change.at.is_some();
            match client.set_starred(change.kind, &change.id, starred).await {
                Ok(()) => {
                    self.star_sent(&change)?;
                    report.sent += 1;
                }
                Err(e) if e.is_not_found() => {
                    tracing::info!(
                        kind = change.kind.as_str(),
                        id = change.id,
                        "the server no longer has it; star dropped"
                    );
                    self.star_sent(&change)?;
                    report.dropped += 1;
                }
                Err(e) if e.is_unreachable() || e.is_auth() => return Err(e.into()),
                Err(e) => {
                    tracing::warn!(
                        kind = change.kind.as_str(),
                        id = change.id,
                        "couldn't send a star: {e}"
                    );
                    report.failed += 1;
                }
            }
        }
        report.waiting = self.pending_star_count()?;
        if report != StarReport::default() {
            tracing::info!(?report, "stars sent");
        }
        Ok(report)
    }

    /// The saved library's starred artists, albums and songs (unsent changes
    /// included, as they're saved at once).
    pub fn starred(&self) -> Result<Starred> {
        let db = self.db();
        let mut starred = Starred::default();
        let mut artists =
            db.prepare("SELECT id FROM artist WHERE json_extract(json, '$.starred') IS NOT NULL")?;
        for id in artists.query_map([], |r| r.get::<_, String>(0))? {
            starred.artists.insert(id?);
        }
        let mut albums =
            db.prepare("SELECT id FROM album WHERE json_extract(json, '$.starred') IS NOT NULL")?;
        for id in albums.query_map([], |r| r.get::<_, String>(0))? {
            starred.albums.insert(id?);
        }
        let mut songs = db.prepare(
            "SELECT id, album_id FROM song WHERE json_extract(json, '$.starred') IS NOT NULL",
        )?;
        for row in songs.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (id, album) = row?;
            starred.songs.insert(id, album);
        }
        Ok(starred)
    }

    /// Every starred song in the saved library, most recently starred first.
    pub fn starred_songs(&self) -> Result<Vec<Song>> {
        let db = self.db();
        let mut stmt = db.prepare(
            "SELECT json FROM song
             WHERE json_extract(json, '$.starred') IS NOT NULL
             ORDER BY json_extract(json, '$.starred') DESC, id",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for json in rows {
            out.push(serde_json::from_str(&json?)?);
        }
        Ok(out)
    }
}

/// Unix time `secs` as ISO 8601 in UTC, e.g. "2026-11-18T21:04:05Z", as
/// Subsonic servers write their timestamps.
pub(crate) fn iso8601(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Store {
        fn is_starred(&self, kind: StarKind, id: &str) -> Result<bool> {
            let starred = self.starred()?;
            Ok(match kind {
                StarKind::Song => starred.songs.contains_key(id),
                StarKind::Album => starred.albums.contains(id),
                StarKind::Artist => starred.artists.contains(id),
            })
        }
    }
    use crate::tests::temp_store;
    use subsonic::AlbumWithSongs;

    fn album(id: &str, songs: &[&str]) -> AlbumWithSongs {
        serde_json::from_value(serde_json::json!({
            "id": id, "name": format!("Album {id}"), "songCount": songs.len(),
            "song": songs.iter().map(|s| serde_json::json!({
                "id": s, "title": format!("Song {s}"), "albumId": id,
            })).collect::<Vec<_>>(),
        }))
        .unwrap()
    }

    #[test]
    fn formats_timestamps() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(iso8601(1_795_035_845), "2026-11-18T21:04:05Z");
    }

    #[test]
    fn lists_starred_songs_newest_first() {
        let (store, dir) = temp_store("starred-songs-order");
        let mut alb = album("a", &["s1", "s2", "s3"]);
        alb.song[0].starred = Some("2025-01-01T00:00:00Z".into());
        alb.song[1].starred = Some("2025-06-01T00:00:00Z".into());
        store.save_album(&alb).unwrap();
        let ids: Vec<String> = store
            .starred_songs()
            .unwrap()
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(ids, ["s2", "s1"]);
        store.set_starred(StarKind::Song, "s1", false).unwrap();
        let ids: Vec<String> = store
            .starred_songs()
            .unwrap()
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(ids, ["s2"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn starring_saves_at_once_and_queues_the_change() {
        let (store, dir) = temp_store("stars-queue");
        store.save_album(&album("a", &["s1", "s2"])).unwrap();
        store.set_starred(StarKind::Song, "s1", true).unwrap();
        store.set_starred(StarKind::Album, "a", true).unwrap();
        // Something not saved yet is still queued.
        store
            .set_starred(StarKind::Song, "elsewhere", true)
            .unwrap();

        let saved = store.album("a").unwrap().unwrap();
        assert!(saved.album.starred.is_some());
        assert!(saved.song[0].starred.is_some() && saved.song[1].starred.is_none());
        assert!(store.is_starred(StarKind::Song, "s1").unwrap());
        assert!(!store.is_starred(StarKind::Song, "s2").unwrap());
        let starred = store.starred().unwrap();
        assert_eq!(starred.albums, HashSet::from(["a".to_owned()]));
        assert_eq!(
            starred.songs,
            HashMap::from([("s1".to_owned(), "a".to_owned())])
        );

        let pending = store.pending_stars().unwrap();
        let ids: Vec<_> = pending.iter().map(|p| (p.kind, p.id.as_str())).collect();
        assert_eq!(
            ids,
            [
                (StarKind::Song, "s1"),
                (StarKind::Album, "a"),
                (StarKind::Song, "elsewhere")
            ]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn changes_to_one_star_collapse_into_the_last() {
        let (store, dir) = temp_store("stars-collapse");
        store.save_album(&album("a", &["s1"])).unwrap();
        store.set_starred(StarKind::Song, "s1", true).unwrap();
        store.set_starred(StarKind::Song, "s1", false).unwrap();
        store.set_starred(StarKind::Song, "s1", true).unwrap();
        let pending = store.pending_stars().unwrap();
        assert_eq!(pending.len(), 1);
        assert!(pending[0].at.is_some());
        store.set_starred(StarKind::Song, "s1", false).unwrap();
        let pending = store.pending_stars().unwrap();
        assert_eq!((pending.len(), pending[0].at.as_deref()), (1, None));
        assert!(!store.is_starred(StarKind::Song, "s1").unwrap());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_change_made_while_sending_waits_for_the_next_send() {
        let (store, dir) = temp_store("stars-race");
        store.set_starred(StarKind::Song, "s1", true).unwrap();
        let sending = store.pending_stars().unwrap().remove(0);
        // Unstarred while the star was on its way to the server.
        store.set_starred(StarKind::Song, "s1", false).unwrap();
        store.star_sent(&sending).unwrap();
        let pending = store.pending_stars().unwrap();
        assert_eq!(pending.len(), 1, "the newer change was lost");
        assert_eq!(pending[0].at, None);
        store.star_sent(&pending[0]).unwrap();
        assert_eq!(store.pending_star_count().unwrap(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_listing_keeps_unsent_changes() {
        let (store, dir) = temp_store("stars-listing");
        let a = album("a", &["s1", "s2"]);
        let artist = Artist {
            id: "ar1".into(),
            name: "Artist".into(),
            album_count: 1,
            cover_art: None,
            starred: None,
        };
        store
            .apply_listing(
                std::slice::from_ref(&artist),
                std::slice::from_ref(&a.album),
                a.song.clone(),
            )
            .unwrap();
        store.set_starred(StarKind::Song, "s1", true).unwrap();
        store.set_starred(StarKind::Album, "a", true).unwrap();
        store.set_starred(StarKind::Artist, "ar1", true).unwrap();
        // The server's listing predates all three changes.
        let changes = store
            .apply_listing(
                std::slice::from_ref(&artist),
                std::slice::from_ref(&a.album),
                a.song.clone(),
            )
            .unwrap();
        assert_eq!(changes.updated, 0, "an unsent star counted as a change");
        assert!(store.is_starred(StarKind::Song, "s1").unwrap());
        assert!(store.is_starred(StarKind::Album, "a").unwrap());
        assert!(store.is_starred(StarKind::Artist, "ar1").unwrap());
        assert!(store.starred().unwrap().artists.contains("ar1"));
        // So does one the server got them during: it may be from before.
        for p in store.pending_stars().unwrap() {
            store.star_sent(&p).unwrap();
        }
        let list = || {
            store
                .apply_listing(
                    std::slice::from_ref(&artist),
                    std::slice::from_ref(&a.album),
                    a.song.clone(),
                )
                .unwrap()
        };
        assert_eq!(list().updated, 0);
        assert!(store.is_starred(StarKind::Song, "s1").unwrap());
        // In one begun after they were sent, the server's word goes again.
        store.sent_stars().clear();
        list();
        assert_eq!(store.starred().unwrap(), Starred::default());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saving_an_album_keeps_unsent_changes() {
        let (store, dir) = temp_store("stars-save");
        // Starred (say, from the queue) before its album was ever opened.
        store.set_starred(StarKind::Song, "s2", true).unwrap();
        store.save_album(&album("a", &["s1", "s2"])).unwrap();
        let saved = store.album("a").unwrap().unwrap();
        assert!(saved.song[0].starred.is_none() && saved.song[1].starred.is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unsent_changes_survive_reopening() {
        let (store, dir) = temp_store("stars-reopen");
        store.set_starred(StarKind::Album, "a", true).unwrap();
        drop(store);
        let store = Store::open(&dir, &dir.join("cache")).unwrap();
        assert_eq!(store.pending_star_count().unwrap(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Stars a real song while the server can't be reached, then sends it once
    /// it can; puts the song back as it was. (Navidrome accepts stars for ids
    /// it doesn't have, so dropping those, as for servers that refuse them, isn't
    /// tried here: it would leave such a star on the server.)
    /// `scripts/with-env.sh cargo test -p library live_stars -- --ignored`
    #[tokio::test]
    #[ignore]
    async fn live_stars() {
        let client = Client::new(subsonic::Credentials {
            server: std::env::var("NYTRA_SERVER").unwrap(),
            username: std::env::var("NYTRA_USER").unwrap(),
            password: std::env::var("NYTRA_PASS").unwrap(),
        })
        .unwrap();
        let mut login = client.login().clone();
        login.server = "http://127.0.0.1:9".into();
        let dead = Client::from_login(login).unwrap();
        let (store, dir) = temp_store("live-stars");

        let newest = client
            .album_list(subsonic::AlbumListType::Newest, 1, 0)
            .await
            .unwrap();
        let album = client.album(&newest[0].id).await.unwrap();
        store.save_album(&album).unwrap();
        let song = album.song[0].id.clone();
        let was = album.song[0].starred.is_some();
        let on_server = async |id: &str| {
            let a = client.album(&newest[0].id).await.unwrap();
            a.song
                .iter()
                .find(|s| s.id == id)
                .unwrap()
                .starred
                .is_some()
        };

        store.set_starred(StarKind::Song, &song, !was).unwrap();
        let err = store.send_stars(&dead).await.unwrap_err();
        assert!(
            matches!(&err, crate::Error::Server(e) if e.is_unreachable()),
            "{err}"
        );
        assert_eq!(store.pending_star_count().unwrap(), 1);
        assert_eq!(on_server(&song).await, was, "sent while unreachable?");

        let sent = store.send_stars(&client).await;
        // Whatever happened, put the song back as it was.
        let restore = client.set_starred(StarKind::Song, &song, was).await;
        let sent = sent.unwrap();
        assert_eq!((sent.sent, sent.waiting), (1, 0), "{sent:?}");
        restore.unwrap();
        assert_eq!(on_server(&song).await, was);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
