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
//! - `covers/<cover id>-<size>`: cover art of downloaded albums, kept with them.
//!
//! Cover art of everything else that has been shown is cached in a second
//! directory (under `$XDG_CACHE_HOME`), trimmed to a size limit; see
//! [`Store::cover`] and [`Store::fetch_cover`].
//!
//! All calls are synchronous and quick (one SQLite connection behind a mutex),
//! except [`Store::download_album`], which streams files from the server.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use rusqlite::{Connection, OptionalExtension, params};
use subsonic::{Album, AlbumWithSongs, Client, Song};
use tokio::io::AsyncWriteExt;

mod sync;
pub use sync::{SyncOptions, SyncProgress, SyncReport, Usage};

const APP: &str = "nytra";
/// Bumped whenever the schema changes; see [`migrate`].
const SCHEMA_VERSION: i32 = 2;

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
    /// The server is scanning its library, so its listings may be partial.
    #[error("the server is scanning its library")]
    Scanning,
    /// The server listed fewer songs than its albums hold.
    #[error("the server listed {got} of {expected} songs")]
    Incomplete { got: usize, expected: usize },
}

impl Error {
    /// A sentence for the person using the app.
    pub fn describe(&self) -> String {
        match self {
            Self::Server(e) => e.describe(),
            Self::Io(e) => format!("Couldn't write to disk: {e}."),
            Self::Db(_) | Self::Json(_) => format!("The offline library is damaged ({self})."),
            Self::Scanning => {
                "The server is scanning its library. Nytra will sync once it's done.".into()
            }
            Self::Incomplete { got, expected } => format!(
                "The server listed only {got} of its {expected} songs, so nothing was changed."
            ),
        }
    }
}

impl Error {
    /// Whether every other download would fail the same way.
    fn stops_downloads(&self) -> bool {
        match self {
            Self::Server(e) => e.is_unreachable() || e.is_auth(),
            Self::Io(_) | Self::Db(_) | Self::Json(_) | Self::Scanning | Self::Incomplete { .. } => {
                true
            }
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Where an account's library lives: `$XDG_DATA_HOME/nytra/accounts/<key>`
/// (else under `~/.local/share`), one directory per server and user so
/// accounts never mix, and the same under `$XDG_CACHE_HOME` (`~/.cache`) for
/// the cover cache. Downloads aren't in the cache directory: they are
/// expensive to redo and cleaners empty caches.
pub fn default_dirs(server: &str, username: &str) -> Option<(PathBuf, PathBuf)> {
    let xdg = |var: &str, fallback: &str| {
        std::env::var_os(var)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(fallback)))
    };
    let key = format!("{:x}", md5::compute(format!("{server}\n{username}")));
    let account = |base: PathBuf| base.join(APP).join("accounts").join(&key[..16]);
    Some((
        account(xdg("XDG_DATA_HOME", ".local/share")?),
        account(xdg("XDG_CACHE_HOME", ".cache")?),
    ))
}

/// The cover size kept with downloaded albums: the largest the app shows, and
/// a stand-in for the smaller ones when offline.
pub const PINNED_COVER_SIZE: u32 = 600;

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
    /// Covers of downloaded albums.
    covers: PathBuf,
    /// Covers of everything else shown; may be emptied at any time.
    cover_cache: PathBuf,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("tracks", &self.tracks)
            .field("cover_cache", &self.cover_cache)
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
    if version < 2 {
        conn.execute_batch(
            "BEGIN;
             -- The song's audio when it was downloaded (see sync::audio_key); when the
             -- server's differs, the file is downloaded again. '' = not recorded.
             ALTER TABLE file ADD COLUMN audio TEXT NOT NULL DEFAULT '';
             -- Settings and sync state: sync_enabled, last_sync (Unix seconds).
             CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             PRAGMA user_version = 2;
             COMMIT;",
        )?;
    }
    debug_assert_eq!(SCHEMA_VERSION, 2);
    Ok(())
}

/// A temporary name next to `path`, unique so that simultaneous downloads of
/// the same file (e.g. one cover shown twice) don't write into each other.
fn part_path(path: &Path) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(format!(".{n}.part"));
    path.with_file_name(name)
}

/// Streams a media response into `path`, via a temporary file that is renamed
/// once complete. Returns the size.
async fn save_media(mut resp: subsonic::Response, path: &Path) -> Result<u64> {
    let part = part_path(path);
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
    tokio::fs::rename(&part, path).await?;
    Ok(bytes)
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
    /// Opens (creating if needed) the library in `dir`, caching covers in
    /// `cache_dir`.
    pub fn open(dir: &Path, cache_dir: &Path) -> Result<Self> {
        let tracks = dir.join("tracks");
        let covers = dir.join("covers");
        let cover_cache = cache_dir.join("covers");
        for d in [&tracks, &covers, &cover_cache] {
            std::fs::create_dir_all(d)?;
            remove_partial(d);
        }
        let conn = Connection::open(dir.join("library.db"))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        migrate(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            tracks,
            covers,
            cover_cache,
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

    /// Every album with downloaded songs: album id → (songs downloaded, songs).
    pub fn download_counts(&self) -> Result<std::collections::HashMap<String, (usize, usize)>> {
        let db = self.db();
        let mut stmt = db.prepare(
            "SELECT song.album_id, count(file.song_id), count(*) FROM song
             LEFT JOIN file ON file.song_id = song.id
             GROUP BY song.album_id HAVING count(file.song_id) > 0",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                (r.get::<_, i64>(1)? as usize, r.get::<_, i64>(2)? as usize),
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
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
        // The cover goes back to the cache: still useful, no longer kept.
        if let Some(cover) = self.album_cover(album_id) {
            let name = Self::cover_name(&cover, PINNED_COVER_SIZE);
            let pinned = self.covers.join(&name);
            if pinned.is_file()
                && let Err(e) = std::fs::rename(&pinned, self.cover_cache.join(&name))
            {
                tracing::warn!("couldn't move {name} to the cache: {e}");
                let _ = std::fs::remove_file(&pinned);
            }
        }
        Ok(())
    }

    fn cover_name(cover_id: &str, size: u32) -> String {
        format!("{}-{size}", file_stem(cover_id))
    }

    /// The saved cover at exactly `size`, kept with downloads or cached.
    pub fn cover(&self, cover_id: &str, size: u32) -> Option<PathBuf> {
        let name = Self::cover_name(cover_id, size);
        [&self.covers, &self.cover_cache]
            .into_iter()
            .map(|dir| dir.join(&name))
            .find(|p| p.is_file())
    }

    /// The best saved stand-in for the cover at `size`, for when the server
    /// can't be asked: the smallest of `sizes` at least as big, else the biggest.
    pub fn nearest_cover(&self, cover_id: &str, size: u32, sizes: &[u32]) -> Option<PathBuf> {
        let mut sizes: Vec<u32> = sizes.iter().copied().chain([PINNED_COVER_SIZE]).collect();
        sizes.sort_unstable_by_key(|&s| (s < size, if s < size { u32::MAX - s } else { s }));
        sizes.dedup();
        sizes.into_iter().find_map(|s| self.cover(cover_id, s))
    }

    /// Fetches the cover at `size` from the server into the cache.
    pub async fn fetch_cover(&self, client: &Client, cover_id: &str, size: u32) -> Result<PathBuf> {
        let path = self.cover_cache.join(Self::cover_name(cover_id, size));
        let resp = client
            .media(client.cover_art_url(cover_id, size).as_str())
            .await?;
        save_media(resp, &path).await?;
        Ok(path)
    }

    /// Keeps the album's cover with its downloads (fetching it if it isn't cached).
    async fn pin_cover(&self, client: &Client, cover_id: &str) -> Result<()> {
        let name = Self::cover_name(cover_id, PINNED_COVER_SIZE);
        let pinned = self.covers.join(&name);
        if pinned.is_file() {
            return Ok(());
        }
        let cached = self.cover_cache.join(&name);
        if std::fs::rename(&cached, &pinned).is_ok() {
            return Ok(());
        }
        let resp = client
            .media(client.cover_art_url(cover_id, PINNED_COVER_SIZE).as_str())
            .await?;
        save_media(resp, &pinned).await?;
        Ok(())
    }

    /// The cover of a saved album, e.g. to stand in for a song's own cover.
    pub fn album_cover(&self, album_id: &str) -> Option<String> {
        let json: String = self
            .db()
            .query_row("SELECT json FROM album WHERE id = ?1", [album_id], |r| {
                r.get(0)
            })
            .optional()
            .ok()??;
        serde_json::from_str::<Album>(&json).ok()?.cover_art
    }

    /// Deletes the oldest cached covers until the cache is at most `max_bytes`.
    /// Slow on a big cache (it lists the directory): call off the UI thread.
    pub fn trim_cover_cache(&self, max_bytes: u64) -> Result<()> {
        let mut files = Vec::new();
        let mut total = 0;
        for entry in std::fs::read_dir(&self.cover_cache)?.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_file() {
                total += meta.len();
                let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                files.push((modified, meta.len(), entry.path()));
            }
        }
        if total <= max_bytes {
            return Ok(());
        }
        files.sort_unstable();
        let mut removed = 0;
        for (_, len, path) in files {
            if total <= max_bytes {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                total -= len;
                removed += 1;
            }
        }
        tracing::info!(removed, "trimmed the cover cache");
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
        if let Some(cover) = &album.album.cover_art
            && let Err(e) = self.pin_cover(client, cover).await
        {
            // The music matters more; the cover is fetched again next time.
            if e.stops_downloads() {
                return Err(e);
            }
            tracing::warn!(album = %album.album.name, "couldn't keep the cover: {e}");
        }
        let total = album.song.len();
        let mut done = 0;
        let mut skipped = Vec::new();
        for song in &album.song {
            if self.has_file(&song.id)? {
                done += 1;
                continue;
            }
            progress(done, total);
            match self
                .download_song(client, &album.album.id, song, kbps)
                .await
            {
                Ok(_) => done += 1,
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
    ) -> Result<u64> {
        let enc = encoding(song, kbps);
        let name = format!("{}.{}", file_stem(&song.id), enc.ext);
        let url = client.transcoded_url(&song.id, enc.format, kbps);
        let resp = client.media(url.as_str()).await?;
        let bytes = save_media(resp, &self.tracks.join(&name)).await?;
        let kept = self.db().execute(
            "INSERT INTO file (song_id, name, format, kbps, bytes, added, audio)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?8
             WHERE EXISTS (SELECT 1 FROM song WHERE id = ?1 AND album_id = ?7)
             ON CONFLICT (song_id) DO UPDATE SET name = excluded.name, format = excluded.format,
                 kbps = excluded.kbps, bytes = excluded.bytes, added = excluded.added,
                 audio = excluded.audio",
            params![
                song.id,
                name,
                enc.format,
                kbps,
                bytes as i64,
                now(),
                album_id,
                sync::audio_key(song)
            ],
        )?;
        if kept == 0 {
            // The album changed while this song downloaded and no longer has it.
            self.remove_file(&name);
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn temp_store(name: &str) -> (Store, PathBuf) {
        let dir = std::env::temp_dir().join(format!("nytra-library-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        (Store::open(&dir, &dir.join("cache")).unwrap(), dir)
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
                "INSERT INTO file VALUES (?1, ?2, 'opus', 128, 4, 0, '')",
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
        let store = Store::open(&dir, &dir.join("cache")).unwrap();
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
        let counts = store.download_counts().unwrap();
        assert_eq!(
            counts.into_iter().collect::<Vec<_>>(),
            [("a".to_string(), (1, 2))]
        );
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
        let store = Store::open(&dir, &dir.join("cache")).unwrap();
        assert!(!store.tracks.join("x.opus.part").exists());
        assert!(store.tracks.join("y.opus").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn covers_stand_in_for_each_other() {
        let (store, dir) = temp_store("covers");
        let put = |d: &Path, size: u32| {
            std::fs::write(d.join(Store::cover_name("c", size)), b"x").unwrap()
        };
        assert_eq!(store.cover("c", 300), None);
        assert_eq!(store.nearest_cover("c", 300, &[96, 300]), None);
        put(&store.cover_cache, 96);
        // Nothing bigger: the biggest there is.
        assert_eq!(
            store.nearest_cover("c", 300, &[96, 300]),
            Some(store.cover_cache.join("c-96"))
        );
        put(&store.covers, 600);
        // Bigger beats smaller.
        assert_eq!(
            store.nearest_cover("c", 300, &[96, 300]),
            Some(store.covers.join("c-600"))
        );
        put(&store.cover_cache, 300);
        assert_eq!(
            store.nearest_cover("c", 300, &[96, 300]),
            Some(store.cover_cache.join("c-300"))
        );
        assert_eq!(store.cover("c", 600), Some(store.covers.join("c-600")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn removing_downloads_moves_the_cover_to_the_cache() {
        let (store, dir) = temp_store("unpin");
        let mut a = album("a", &["a1"]);
        a.album.cover_art = Some("al-a".into());
        store.save_album(&a).unwrap();
        fake_file(&store, "a1");
        std::fs::write(store.covers.join("al-a-600"), b"x").unwrap();
        assert_eq!(store.album_cover("a").as_deref(), Some("al-a"));
        store.remove_downloads("a").unwrap();
        assert_eq!(
            store.cover("al-a", 600),
            Some(store.cover_cache.join("al-a-600"))
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn trims_the_oldest_cached_covers() {
        let (store, dir) = temp_store("trim");
        for (i, name) in ["old", "mid", "new"].iter().enumerate() {
            let path = store.cover_cache.join(name);
            std::fs::write(&path, [0u8; 100]).unwrap();
            let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000 * (i as u64 + 1));
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(t)
                .unwrap();
        }
        std::fs::write(store.covers.join("kept"), [0u8; 100]).unwrap();
        store.trim_cover_cache(250).unwrap();
        assert!(!store.cover_cache.join("old").exists());
        assert!(store.cover_cache.join("mid").exists());
        assert!(store.cover_cache.join("new").exists());
        assert!(store.covers.join("kept").exists());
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
        if let Some(cover) = &a.album.cover_art {
            let path = store.cover(cover, PINNED_COVER_SIZE).unwrap();
            assert!(path.starts_with(&store.covers));
            assert!(std::fs::metadata(&path).unwrap().len() > 1000);
        }

        // A song the server doesn't have is skipped; the others still download.
        let mut b = client.album(&newest[0].id).await.unwrap();
        b.song.truncate(2);
        let mut missing = b.song[0].clone();
        missing.id = "nytra-test-missing-song".into();
        b.song.insert(0, missing);
        let skipped = store
            .download_album(&client, &b, 128, |_, _| {})
            .await
            .unwrap();
        let skipped: Vec<_> = skipped.iter().map(|(s, _)| s.id.as_str()).collect();
        assert_eq!(skipped, ["nytra-test-missing-song"]);
        assert_eq!(
            store.album_downloads(&b.album.id).unwrap(),
            (b.song.len() - 1, b.song.len())
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
