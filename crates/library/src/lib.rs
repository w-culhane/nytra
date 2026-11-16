//! The offline library: everything needed to browse and play without the server.
//!
//! One [`Store`] per account, in its own directory:
//!
//! - `library.db` (SQLite): the album list, the songs of every album that has
//!   been opened or downloaded, and which songs have a downloaded file.
//!   Albums and songs are kept as the server's JSON, so new fields need no
//!   migration.
//! - `tracks/<song id>.<ext>`: downloaded audio, Opus unless converting would
//!   only lose quality (see [`encoding`]).
//!
//! All calls are synchronous and quick (one SQLite connection behind a mutex),
//! except [`Store::download_album`], which streams files from the server.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use rusqlite::{Connection, OptionalExtension, params};
use subsonic::{Album, AlbumWithSongs, Client, Song};
use tokio::io::AsyncWriteExt;

const APP: &str = "nytra";
/// Bumped whenever the schema changes; see [`migrate`].
const SCHEMA_VERSION: i32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("disk: {0}")]
    Io(#[from] std::io::Error),
    #[error("stored data: {0}")]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Server(#[from] subsonic::Error),
}

impl Error {
    /// A sentence for the person using the app.
    pub fn describe(&self) -> String {
        match self {
            Self::Server(e) => e.describe(),
            Self::Io(e) => format!("Couldn't write to disk: {e}."),
            Self::Db(_) | Self::Json(_) => format!("The offline library is damaged ({self})."),
        }
    }
}

impl Error {
    /// Whether every other download would fail the same way.
    fn stops_downloads(&self) -> bool {
        match self {
            Self::Server(e) => e.is_unreachable() || e.is_auth(),
            Self::Io(_) | Self::Db(_) | Self::Json(_) => true,
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// `$XDG_DATA_HOME/nytra/accounts/<key>`, else under `~/.local/share`: one
/// directory per server and user, so accounts never mix. Not the cache
/// directory: downloads are expensive to redo and cleaners empty caches.
pub fn default_dir(server: &str, username: &str) -> Option<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
    let key = format!("{:x}", md5::compute(format!("{server}\n{username}")));
    Some(base.join(APP).join("accounts").join(&key[..16]))
}

/// How to download a song: the server-side `format` to ask for (`"raw"` keeps
/// the original file) and the file extension that results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Encoding {
    pub format: &'static str,
    pub ext: String,
}

const LOSSLESS: &[&str] = &[
    "flac", "wav", "aif", "aiff", "ape", "wv", "alac", "tta", "dsf", "dff",
];

/// Opus at `kbps`, except where that would only lose quality: songs that are
/// already Opus, and lossy songs no bigger than the target, are kept as they are.
pub fn encoding(song: &Song, kbps: u32) -> Encoding {
    let suffix = song.suffix.as_deref().unwrap_or("").to_ascii_lowercase();
    let opus = Encoding {
        format: "opus",
        ext: "opus".into(),
    };
    let raw = |ext: String| Encoding { format: "raw", ext };
    // .m4a holds either AAC (lossy) or ALAC (lossless); the bitrate tells.
    let lossless = LOSSLESS.contains(&suffix.as_str())
        || (suffix == "m4a" && song.bit_rate.is_some_and(|b| b > 400));
    match suffix.as_str() {
        "opus" => raw(suffix),
        "" => opus,
        _ if lossless => opus,
        _ if song.bit_rate.is_some_and(|b| b <= kbps) => raw(suffix),
        _ => opus,
    }
}

/// A file name for `song_id` that is safe on any filesystem.
fn file_stem(song_id: &str) -> String {
    if !song_id.is_empty()
        && song_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        song_id.to_owned()
    } else {
        format!("{:x}", md5::compute(song_id))
    }
}

pub struct Store {
    conn: Mutex<Connection>,
    tracks: PathBuf,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("tracks", &self.tracks)
            .finish_non_exhaustive()
    }
}

fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    let version: i32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version < 1 {
        conn.execute_batch(
            "BEGIN;
             CREATE TABLE album (
                 id TEXT PRIMARY KEY,
                 json TEXT NOT NULL,
                 -- 1 once the album's songs are saved (getAlbum), not just the list entry.
                 has_songs INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE song (
                 id TEXT PRIMARY KEY,
                 album_id TEXT NOT NULL,
                 pos INTEGER NOT NULL,
                 json TEXT NOT NULL
             );
             CREATE INDEX song_by_album ON song (album_id, pos);
             CREATE TABLE file (
                 song_id TEXT PRIMARY KEY,
                 name TEXT NOT NULL,
                 format TEXT NOT NULL,
                 kbps INTEGER NOT NULL,
                 bytes INTEGER NOT NULL,
                 added INTEGER NOT NULL
             );
             PRAGMA user_version = 1;
             COMMIT;",
        )?;
    }
    debug_assert_eq!(SCHEMA_VERSION, 1);
    Ok(())
}

/// Deletes `*.part` files: downloads cut short by the app quitting or crashing.
fn remove_partial(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "part") && path.is_file() {
            match std::fs::remove_file(&path) {
                Ok(()) => tracing::info!("removed unfinished download {}", path.display()),
                Err(e) => tracing::warn!("couldn't remove {}: {e}", path.display()),
            }
        }
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

impl Store {
    /// Opens (creating if needed) the library in `dir`.
    pub fn open(dir: &Path) -> Result<Self> {
        let tracks = dir.join("tracks");
        std::fs::create_dir_all(&tracks)?;
        remove_partial(&tracks);
        let conn = Connection::open(dir.join("library.db"))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        migrate(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            tracks,
        })
    }

    fn db(&self) -> MutexGuard<'_, Connection> {
        // A panic mid-call can't leave SQLite inconsistent (transactions roll back).
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The saved album list, in no particular order.
    pub fn albums(&self) -> Result<Vec<Album>> {
        let db = self.db();
        let mut stmt = db.prepare("SELECT json FROM album")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for json in rows {
            out.push(serde_json::from_str(&json?)?);
        }
        Ok(out)
    }

    /// Replaces the album list with the server's. Albums no longer on the server
    /// are forgotten, unless they have downloaded songs: those stay until their
    /// downloads are removed, so a bad server response can never wipe them.
    pub fn replace_albums(&self, albums: &[Album]) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        tx.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS keep (id TEXT PRIMARY KEY); DELETE FROM keep;",
        )?;
        {
            let mut upsert = tx.prepare(
                "INSERT INTO album (id, json) VALUES (?1, ?2)
                 ON CONFLICT (id) DO UPDATE SET json = excluded.json",
            )?;
            let mut keep = tx.prepare("INSERT OR IGNORE INTO keep (id) VALUES (?1)")?;
            for a in albums {
                upsert.execute(params![a.id, serde_json::to_string(a)?])?;
                keep.execute([&a.id])?;
            }
        }
        tx.execute_batch(
            "CREATE TEMP TABLE gone AS
                 SELECT id FROM album
                 WHERE id NOT IN (SELECT id FROM keep)
                   AND NOT EXISTS (SELECT 1 FROM song JOIN file ON file.song_id = song.id
                                   WHERE song.album_id = album.id);
             DELETE FROM song WHERE album_id IN (SELECT id FROM gone);
             DELETE FROM album WHERE id IN (SELECT id FROM gone);
             DROP TABLE gone;
             DELETE FROM keep;",
        )?;
        tx.commit()?;
        Ok(())
    }

    /// An album with its songs, if they have been saved.
    pub fn album(&self, id: &str) -> Result<Option<AlbumWithSongs>> {
        let db = self.db();
        let Some(json) = db
            .query_row(
                "SELECT json FROM album WHERE id = ?1 AND has_songs = 1",
                [id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        else {
            return Ok(None);
        };
        let album: Album = serde_json::from_str(&json)?;
        let mut stmt = db.prepare("SELECT json FROM song WHERE album_id = ?1 ORDER BY pos")?;
        let mut song = Vec::new();
        for json in stmt.query_map([id], |r| r.get::<_, String>(0))? {
            song.push(serde_json::from_str(&json?)?);
        }
        Ok(Some(AlbumWithSongs { album, song }))
    }

    /// Saves an album and its songs. Songs it no longer has lose their downloads.
    pub fn save_album(&self, album: &AlbumWithSongs) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        tx.execute(
            "INSERT INTO album (id, json, has_songs) VALUES (?1, ?2, 1)
             ON CONFLICT (id) DO UPDATE SET json = excluded.json, has_songs = 1",
            params![album.album.id, serde_json::to_string(&album.album)?],
        )?;
        let old: Vec<String> = {
            let mut stmt = tx.prepare("SELECT id FROM song WHERE album_id = ?1")?;
            stmt.query_map([&album.album.id], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        let mut orphans = Vec::new();
        for id in old
            .iter()
            .filter(|id| !album.song.iter().any(|s| &s.id == *id))
        {
            if let Some(name) = tx
                .query_row(
                    "DELETE FROM file WHERE song_id = ?1 RETURNING name",
                    [id],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            {
                orphans.push(name);
            }
            tx.execute("DELETE FROM song WHERE id = ?1", [id])?;
        }
        {
            let mut upsert = tx.prepare(
                "INSERT INTO song (id, album_id, pos, json) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (id) DO UPDATE SET album_id = excluded.album_id,
                     pos = excluded.pos, json = excluded.json",
            )?;
            for (pos, s) in album.song.iter().enumerate() {
                upsert.execute(params![
                    s.id,
                    album.album.id,
                    pos as i64,
                    serde_json::to_string(s)?
                ])?;
            }
        }
        tx.commit()?;
        drop(db);
        for name in orphans {
            self.remove_file(&name);
        }
        Ok(())
    }

    fn remove_file(&self, name: &str) {
        match std::fs::remove_file(self.tracks.join(name)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => tracing::warn!("couldn't delete {name}: {e}"),
        }
    }

    /// A `file://` URI for the song's downloaded audio, if it has some.
    pub fn local_uri(&self, song_id: &str) -> Option<String> {
        let name: String = self
            .db()
            .query_row("SELECT name FROM file WHERE song_id = ?1", [song_id], |r| {
                r.get(0)
            })
            .optional()
            .inspect_err(|e| tracing::warn!("offline lookup: {e}"))
            .ok()??;
        let path = self.tracks.join(&name);
        if !path.is_file() {
            // Deleted behind our back: forget it, so it can be downloaded again.
            let _ = self
                .db()
                .execute("DELETE FROM file WHERE song_id = ?1", [song_id]);
            return None;
        }
        url::Url::from_file_path(path).ok().map(String::from)
    }

    /// Forgets downloads of the album whose files are gone (deleted by hand),
    /// so they count as missing and can be downloaded again.
    fn forget_missing(&self, album_id: &str) -> Result<()> {
        let files: Vec<(String, String)> = {
            let db = self.db();
            let mut stmt = db.prepare(
                "SELECT file.song_id, file.name FROM file JOIN song ON song.id = file.song_id
                 WHERE song.album_id = ?1",
            )?;
            stmt.query_map([album_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        for (song_id, name) in files {
            if !self.tracks.join(&name).is_file() {
                tracing::info!("{name} is gone; forgetting the download");
                self.db()
                    .execute("DELETE FROM file WHERE song_id = ?1", [&song_id])?;
            }
        }
        Ok(())
    }

    /// How many of the album's saved songs are downloaded, and how many it has.
    pub fn album_downloads(&self, album_id: &str) -> Result<(usize, usize)> {
        self.forget_missing(album_id)?;
        let (done, total): (i64, i64) = self.db().query_row(
            "SELECT count(file.song_id), count(*) FROM song
             LEFT JOIN file ON file.song_id = song.id WHERE song.album_id = ?1",
            [album_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok((done as usize, total as usize))
    }

    /// Deletes the album's downloaded files (its metadata stays).
    pub fn remove_downloads(&self, album_id: &str) -> Result<()> {
        let names: Vec<String> = {
            let db = self.db();
            let mut stmt = db.prepare(
                "DELETE FROM file WHERE song_id IN (SELECT id FROM song WHERE album_id = ?1)
                 RETURNING name",
            )?;
            stmt.query_map([album_id], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        for name in names {
            self.remove_file(&name);
        }
        Ok(())
    }

    fn has_file(&self, song_id: &str) -> Result<bool> {
        Ok(self
            .db()
            .query_row("SELECT 1 FROM file WHERE song_id = ?1", [song_id], |_| {
                Ok(())
            })
            .optional()?
            .is_some())
    }

    /// Saves `album` and downloads every song that isn't downloaded yet, one at a
    /// time, as [`encoding`] says (`kbps` is the Opus bitrate). `progress` gets
    /// (downloaded, total) at the start and after each song. Each file is
    /// written under a temporary name and renamed when complete, so an
    /// interrupted download leaves nothing half-written behind.
    ///
    /// A song the server fails to serve is skipped, and the rest still
    /// download; the skipped ones are returned with why. Failures that would
    /// fail every song (the disk, the server unreachable, the login refused)
    /// stop the download and are the error.
    pub async fn download_album(
        &self,
        client: &Client,
        album: &AlbumWithSongs,
        kbps: u32,
        mut progress: impl FnMut(usize, usize),
    ) -> Result<Vec<(Song, Error)>> {
        self.save_album(album)?;
        self.forget_missing(&album.album.id)?;
        let total = album.song.len();
        let mut done = 0;
        let mut skipped = Vec::new();
        for song in &album.song {
            if self.has_file(&song.id)? {
                done += 1;
                continue;
            }
            progress(done, total);
            match self.download_song(client, &album.album.id, song, kbps).await {
                Ok(()) => done += 1,
                Err(e) if e.stops_downloads() => return Err(e),
                Err(e) => {
                    tracing::warn!(song = %song.title, "download skipped: {e}");
                    skipped.push((song.clone(), e));
                }
            }
        }
        progress(done, total);
        Ok(skipped)
    }

    async fn download_song(
        &self,
        client: &Client,
        album_id: &str,
        song: &Song,
        kbps: u32,
    ) -> Result<()> {
        let enc = encoding(song, kbps);
        let name = format!("{}.{}", file_stem(&song.id), enc.ext);
        let url = client.transcoded_url(&song.id, enc.format, kbps);
        let mut resp = client.media(url.as_str()).await?;
        let part = self.tracks.join(format!("{name}.part"));
        let mut file = tokio::fs::File::create(&part).await?;
        let mut bytes = 0u64;
        let written = async {
            while let Some(chunk) = resp.chunk().await.map_err(subsonic::Error::from)? {
                file.write_all(&chunk).await?;
                bytes += chunk.len() as u64;
            }
            file.sync_all().await?;
            Ok::<_, Error>(())
        }
        .await;
        drop(file);
        if let Err(e) = written {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(e);
        }
        tokio::fs::rename(&part, self.tracks.join(&name)).await?;
        let kept = self.db().execute(
            "INSERT INTO file (song_id, name, format, kbps, bytes, added)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6 WHERE EXISTS (SELECT 1 FROM song WHERE id = ?1 AND album_id = ?7)
             ON CONFLICT (song_id) DO UPDATE SET name = excluded.name, format = excluded.format,
                 kbps = excluded.kbps, bytes = excluded.bytes, added = excluded.added",
            params![song.id, name, enc.format, kbps, bytes as i64, now(), album_id],
        )?;
        if kept == 0 {
            // The album changed while this song downloaded and no longer has it.
            self.remove_file(&name);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(name: &str) -> (Store, PathBuf) {
        let dir = std::env::temp_dir().join(format!("nytra-library-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        (Store::open(&dir).unwrap(), dir)
    }

    fn album(id: &str, songs: &[&str]) -> AlbumWithSongs {
        serde_json::from_value(serde_json::json!({
            "id": id, "name": format!("Album {id}"), "artist": "Someone",
            "releaseDate": {"year": 2020},
            "song": songs.iter().map(|s| serde_json::json!({
                "id": s, "title": format!("Song {s}"), "albumId": id,
                "suffix": "flac", "bitRate": 900, "replayGain": {"trackGain": -6.5},
            })).collect::<Vec<_>>(),
        }))
        .unwrap()
    }

    /// Pretends `song_id` was downloaded.
    fn fake_file(store: &Store, song_id: &str) {
        let name = format!("{song_id}.opus");
        std::fs::write(store.tracks.join(&name), b"OggS").unwrap();
        store
            .db()
            .execute(
                "INSERT INTO file VALUES (?1, ?2, 'opus', 128, 4, 0)",
                params![song_id, name],
            )
            .unwrap();
    }

    #[test]
    fn albums_round_trip() {
        let (store, dir) = temp_store("round-trip");
        let a = album("a1", &["s1", "s2"]);
        assert_eq!(store.album("a1").unwrap(), None);
        store
            .replace_albums(std::slice::from_ref(&a.album))
            .unwrap();
        assert_eq!(store.albums().unwrap(), vec![a.album.clone()]);
        // Listed, but its songs aren't known yet.
        assert_eq!(store.album("a1").unwrap(), None);
        store.save_album(&a).unwrap();
        assert_eq!(store.album("a1").unwrap(), Some(a.clone()));
        // Reopening finds the same data.
        drop(store);
        let store = Store::open(&dir).unwrap();
        assert_eq!(store.album("a1").unwrap(), Some(a));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn downloads_survive_the_album_leaving_the_server() {
        let (store, dir) = temp_store("prune");
        let (a, b) = (album("a", &["a1", "a2"]), album("b", &["b1"]));
        store
            .replace_albums(&[a.album.clone(), b.album.clone()])
            .unwrap();
        store.save_album(&a).unwrap();
        store.save_album(&b).unwrap();
        fake_file(&store, "a1");
        assert_eq!(store.album_downloads("a").unwrap(), (1, 2));
        assert!(store.local_uri("a1").unwrap().starts_with("file:///"));
        assert_eq!(store.local_uri("a2"), None);

        // Neither is on the server anymore: only the downloaded one stays.
        store.replace_albums(&[]).unwrap();
        let ids: Vec<_> = store.albums().unwrap().into_iter().map(|a| a.id).collect();
        assert_eq!(ids, ["a"]);
        assert_eq!(store.album("b").unwrap(), None);

        // Removing the download deletes the file.
        store.remove_downloads("a").unwrap();
        assert_eq!(store.album_downloads("a").unwrap(), (0, 2));
        assert!(!store.tracks.join("a1.opus").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn songs_dropped_from_an_album_lose_their_files() {
        let (store, dir) = temp_store("orphans");
        store.save_album(&album("a", &["a1", "a2"])).unwrap();
        fake_file(&store, "a1");
        fake_file(&store, "a2");
        store.save_album(&album("a", &["a2"])).unwrap();
        assert_eq!(store.album_downloads("a").unwrap(), (1, 1));
        assert!(!store.tracks.join("a1.opus").exists());
        // A file deleted by hand is noticed.
        std::fs::remove_file(store.tracks.join("a2.opus")).unwrap();
        assert_eq!(store.local_uri("a2"), None);
        assert_eq!(store.album_downloads("a").unwrap(), (0, 1));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn files_deleted_by_hand_count_as_missing() {
        let (store, dir) = temp_store("missing");
        store.save_album(&album("a", &["a1", "a2"])).unwrap();
        fake_file(&store, "a1");
        fake_file(&store, "a2");
        std::fs::remove_file(store.tracks.join("a1.opus")).unwrap();
        // Without the song being looked up first.
        assert_eq!(store.album_downloads("a").unwrap(), (1, 2));
        assert!(!store.has_file("a1").unwrap());
        assert!(store.has_file("a2").unwrap());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unfinished_downloads_are_removed_on_open() {
        let (store, dir) = temp_store("partial");
        std::fs::write(store.tracks.join("x.opus.part"), b"Ogg").unwrap();
        std::fs::write(store.tracks.join("y.opus"), b"OggS").unwrap();
        drop(store);
        let store = Store::open(&dir).unwrap();
        assert!(!store.tracks.join("x.opus.part").exists());
        assert!(store.tracks.join("y.opus").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn picks_an_encoding() {
        let song = |suffix: &str, kbps: u32| -> Song {
            serde_json::from_value(serde_json::json!({
                "id": "x", "title": "x", "suffix": suffix, "bitRate": kbps,
            }))
            .unwrap()
        };
        let enc = |s: &Song| {
            let e = encoding(s, 128);
            (e.format, e.ext)
        };
        assert_eq!(enc(&song("flac", 900)), ("opus", "opus".into()));
        assert_eq!(enc(&song("opus", 160)), ("raw", "opus".into()));
        assert_eq!(enc(&song("mp3", 320)), ("opus", "opus".into()));
        assert_eq!(enc(&song("mp3", 128)), ("raw", "mp3".into()));
        assert_eq!(enc(&song("m4a", 256)), ("opus", "opus".into()));
        assert_eq!(enc(&song("m4a", 96)), ("raw", "m4a".into()));
        assert_eq!(enc(&song("m4a", 1000)), ("opus", "opus".into()));
        assert_eq!(file_stem("abc-123_X"), "abc-123_X");
        assert_eq!(file_stem("../etc").len(), 32);
    }

    /// Downloads the newest album's first song from a real server and checks
    /// it is stored as Ogg Opus and resolves to a local file.
    /// `scripts/with-env.sh cargo test -p library live_download -- --ignored`
    #[tokio::test]
    #[ignore]
    async fn live_download() {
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
        let mut a = client.album(&newest[0].id).await.unwrap();
        a.song.truncate(1);
        let (store, dir) = temp_store("live");
        let mut reports = Vec::new();
        let skipped = store
            .download_album(&client, &a, 128, |d, t| reports.push((d, t)))
            .await
            .unwrap();
        assert!(skipped.is_empty(), "{skipped:?}");
        assert_eq!(reports, [(0, 1), (1, 1)]);
        let uri = store.local_uri(&a.song[0].id).unwrap();
        let path = url::Url::parse(&uri).unwrap().to_file_path().unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let enc = encoding(&a.song[0], 128);
        println!(
            "{} → {} ({} KiB)",
            a.song[0].suffix.as_deref().unwrap_or("?"),
            enc.ext,
            bytes.len() / 1024
        );
        if enc.format == "opus" {
            assert!(bytes.starts_with(b"OggS"));
        }
        assert_eq!(store.album_downloads(&a.album.id).unwrap(), (1, 1));

        // A song the server doesn't have is skipped; the others still download.
        let mut b = client.album(&newest[0].id).await.unwrap();
        b.song.truncate(2);
        let mut missing = b.song[0].clone();
        missing.id = "nytra-test-missing-song".into();
        b.song.insert(0, missing);
        let skipped = store.download_album(&client, &b, 128, |_, _| {}).await.unwrap();
        let skipped: Vec<_> = skipped.iter().map(|(s, _)| s.id.as_str()).collect();
        assert_eq!(skipped, ["nytra-test-missing-song"]);
        assert_eq!(
            store.album_downloads(&b.album.id).unwrap(),
            (b.song.len() - 1, b.song.len())
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
