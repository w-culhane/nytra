//! The offline library: everything needed to browse and play without the server.
//!
//! One [`Store`] per account, in its own directory:
//!
//! - `library.db` (SQLite): albums, songs, and which songs have a file.
//!   Albums and songs are kept as JSON, so new fields need no migration.
//! - `tracks/<song id>.<ext>`: synced audio, Opus unless converting would
//!   only lose quality (see [`encoding`]).
//! - `covers/<cover id>-<size>`: each synced album's cover.
//!
//! [`Store::sync_metadata`] makes the albums and songs match the server's, and
//! [`Store::sync_files`] downloads their audio and covers (see [`sync`]).
//! Favourites changed here are saved at once and sent when the server can be
//! reached (see [`stars`]), and so are plays (see [`plays`]).
//! Covers shown before their files are synced are cached in a second directory
//! (under `$XDG_CACHE_HOME`), trimmed to a size limit; see [`Store::cover`] and
//! [`Store::fetch_cover`]. A cached cover's access time is when it was last
//! used (the least used go first when trimmed) and its modified time when it
//! was fetched (fetched again once [`COVER_MAX_AGE`] old).
//!
//! All calls are synchronous and quick (one SQLite connection behind a mutex),
//! except the syncs, which talk to the server.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::{Connection, OptionalExtension, params};
use subsonic::{
    Album, AlbumWithSongs, Artist, ArtistWithAlbums, Client, Playlist, PlaylistWithSongs, Song,
};
use tokio::io::AsyncWriteExt;

mod plays;
pub mod stars;
mod sync;
pub use plays::PlayReport;
pub use stars::{PendingStar, StarReport, Starred};
pub use subsonic::StarKind;
pub use sync::{
    AtQuality, Changes, DownloadProgress, DownloadSize, FileReport, MetadataReport, SyncOptions,
    SyncProgress, TrackDownload, Usage,
};

const APP: &str = "nytra";
const CACHE_TAG_NAME: &str = "CACHEDIR.TAG";
const CACHE_TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55\n\
    # Nytra can download this media again from the server.\n";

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
    /// A download got no data for [`STALL_LIMIT`]: the connection is likely
    /// dead (one that a suspend cut may never say so).
    #[error("no data from the server for {} s", STALL_LIMIT.as_secs_f32())]
    Stalled,
    /// A download that would replace a file is far smaller than that file
    /// makes likely: the server's transcode probably broke off.
    #[error("the server sent only {got} bytes")]
    CutShort { got: u64 },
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
            Self::Stalled => "The server stopped sending data.".into(),
            Self::CutShort { .. } => {
                "The server sent an incomplete file, so the old one was kept.".into()
            }
        }
    }

    /// The connection failed, not the request (see
    /// [`subsonic::Error::is_network`]): worth asking again once the server
    /// answers.
    pub fn is_network(&self) -> bool {
        match self {
            Self::Server(e) => e.is_network(),
            Self::Stalled => true,
            _ => false,
        }
    }
}

impl Error {
    /// Whether every other download would fail the same way. (Network
    /// failures are waited out instead; see [`Store::sync_files`].)
    fn stops_downloads(&self) -> bool {
        match self {
            Self::Server(e) => e.is_auth(),
            Self::Stalled | Self::CutShort { .. } => false,
            Self::Io(_)
            | Self::Db(_)
            | Self::Json(_)
            | Self::Scanning
            | Self::Incomplete { .. } => true,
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

/// The cover size synced for each album: the album page's, and a stand-in
/// for the smaller ones (the grid's, a row's).
pub const PINNED_COVER_SIZE: u32 = 600;

/// The large cover synced for each album as well: the now playing view's,
/// which draws it at over half the window's height (about 800 px in a
/// maximized 1440p window, 1200 in a 4K one). Kept apart from
/// [`PINNED_COVER_SIZE`] so the grid never decodes covers this big.
pub const PINNED_LARGE_COVER_SIZE: u32 = 1200;

/// Every cover size synced for each album, smallest first.
pub const PINNED_COVER_SIZES: [u32; 2] = [PINNED_COVER_SIZE, PINNED_LARGE_COVER_SIZE];

/// How to download a song: the server-side `format` to ask for (`"raw"` keeps
/// the original file) and the file extension that results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Encoding {
    pub format: &'static str,
    pub ext: String,
}

/// The bitrates a download can be encoded at ([`Usage::qualities`] measures
/// the library at each).
pub const BITRATES: [u32; 4] = [96, 128, 160, 192];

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

/// What [`Store::download_song`] saved, and the size of the file it replaced.
struct Downloaded {
    bytes: u64,
    replaced: Option<u64>,
}

/// A song's file about to be replaced.
struct OldFile {
    name: String,
    format: String,
    kbps: u32,
    bytes: u64,
}

impl OldFile {
    /// The least a complete replacement can plausibly take: going by the old
    /// file, as a quiet song takes far less than its bitrate says.
    fn least_bytes(&self, enc: &Encoding, kbps: u32) -> u64 {
        if self.format == "opus" && enc.format == "opus" {
            (self.bytes * u64::from(kbps) / u64::from(self.kbps.max(1)) / 2).max(1)
        } else {
            1
        }
    }
}

/// Whether a file downloaded as `format` at `file_kbps` is what `song` gets
/// at `kbps`.
fn is_at_quality(song: &Song, format: &str, file_kbps: u32, kbps: u32) -> bool {
    let enc = encoding(song, kbps);
    format == enc.format && (format == "raw" || file_kbps == kbps)
}

fn estimated_media_bytes(song: &Song, encoding: &Encoding, kbps: u32) -> Option<u64> {
    let bytes = if encoding.format == "raw" {
        song.size?
    } else {
        // Convert kilobits per second and duration into bytes.
        (u64::from(song.duration?) * 125).checked_mul(u64::from(kbps))?
    };
    (bytes > 0).then_some(bytes)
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
    /// Held while stars are sent (see [`Store::send_stars`]), one sender at a time.
    sending_stars: tokio::sync::Mutex<()>,
    /// Held while plays are sent (see [`Store::send_plays`]), one sender at a time.
    sending_plays: tokio::sync::Mutex<()>,
    /// Stars sent since the last metadata sync began listing: its listing may
    /// be from before them.
    sent_stars: Mutex<stars::Changed>,
    /// Covers being fetched from the server, at most [`COVER_FETCHES`], waking
    /// the most recent waiter first so visible covers aren't stuck behind ones
    /// scrolled past.
    cover_fetches: CoverGate,
    /// One lock per cover file being fetched: a second request for it waits,
    /// then finds the file.
    fetching_covers: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

/// Concurrency limit for cover fetches that wakes the most recent waiter first
/// (LIFO). Scrolling quickly through uncached albums queues hundreds of cover
/// requests; waking the newest first lets the covers currently on screen load
/// ahead of ones already scrolled past.
struct CoverGate {
    state: Mutex<CoverGateState>,
}

struct CoverGateState {
    available: usize,
    waiters: Vec<tokio::sync::oneshot::Sender<()>>,
}

struct CoverPermit<'a>(&'a CoverGate);

impl CoverGate {
    fn new(limit: usize) -> Self {
        Self {
            state: Mutex::new(CoverGateState {
                available: limit,
                waiters: Vec::new(),
            }),
        }
    }

    async fn acquire(&self) -> CoverPermit<'_> {
        struct Waiter<'a> {
            gate: &'a CoverGate,
            rx: Option<tokio::sync::oneshot::Receiver<()>>,
        }
        impl Drop for Waiter<'_> {
            fn drop(&mut self) {
                if let Some(mut rx) = self.rx.take() {
                    rx.close();
                    if rx.try_recv().is_ok() {
                        self.gate.release();
                    }
                }
            }
        }

        let rx = {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if state.available > 0 {
                state.available -= 1;
                return CoverPermit(self);
            }
            let (tx, rx) = tokio::sync::oneshot::channel();
            state.waiters.push(tx);
            rx
        };
        let mut waiter = Waiter {
            gate: self,
            rx: Some(rx),
        };
        let _ = waiter.rx.as_mut().unwrap().await;
        waiter.rx = None;
        CoverPermit(self)
    }

    fn release(&self) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        while let Some(tx) = state.waiters.pop() {
            if tx.send(()).is_ok() {
                return;
            }
        }
        state.available += 1;
    }
}

impl Drop for CoverPermit<'_> {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// Covers fetched from the server at once. Navidrome makes a few at a time
/// (4, or one per CPU) and queues a backlog of about 100, refusing the rest
/// with 429: covers not cached yet, scrolled through quickly, overflowed it
/// and showed blank. A few more than it makes keeps it busy.
const COVER_FETCHES: usize = 8;

/// The first wait before asking again for a cover the server refused as too
/// busy (429); it doubles, up to [`COVER_RETRY_MAX`].
const COVER_RETRY: std::time::Duration = std::time::Duration::from_millis(500);
const COVER_RETRY_MAX: std::time::Duration = std::time::Duration::from_secs(8);

/// How long a download may go without data before it's given up as
/// [`Error::Stalled`]. The HTTP client has no read timeout, and a connection
/// a suspend cut can wait forever.
#[cfg(not(test))]
pub const STALL_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);
#[cfg(test)]
pub const STALL_LIMIT: std::time::Duration = std::time::Duration::from_millis(300);

/// `fut`, or [`Error::Stalled`] if it takes longer than [`STALL_LIMIT`].
async fn unless_stalled<T>(
    fut: impl Future<Output = std::result::Result<T, subsonic::Error>>,
) -> Result<T> {
    match tokio::time::timeout(STALL_LIMIT, fut).await {
        Ok(result) => Ok(result?),
        Err(_) => Err(Error::Stalled),
    }
}

/// How long a cached cover is trusted. Some servers (unlike Navidrome, which
/// puts a timestamp in the id) keep a cover's id when its art changes, so
/// covers this old are fetched again (see [`Store::cover_is_stale`]).
pub const COVER_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(30 * 24 * 60 * 60);

/// How often a cached cover's access time is moved up as it's used: often
/// enough to tell the covers in use from the rest, rarely enough that showing
/// one seldom writes to the disk.
const COVER_TOUCH_EVERY: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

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
             -- Sync state: last_file_sync (Unix seconds).
             CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             PRAGMA user_version = 2;
             COMMIT;",
        )?;
    }
    if version < 3 {
        conn.execute_batch(
            "BEGIN;
             -- Favourites changed here that the server hasn't had yet (see stars.rs):
             -- the state wanted (at: when starred; NULL: unstarred), and seq, bumped
             -- on every change.
             CREATE TABLE star_outbox (
                 kind TEXT NOT NULL,
                 id TEXT NOT NULL,
                 at TEXT,
                 seq INTEGER NOT NULL,
                 PRIMARY KEY (kind, id)
             );
             PRAGMA user_version = 3;
             COMMIT;",
        )?;
    }
    if version < 4 {
        conn.execute_batch(
            "BEGIN;
             CREATE TABLE artist (
                 id TEXT PRIMARY KEY,
                 json TEXT NOT NULL
             );
             PRAGMA user_version = 4;
             COMMIT;",
        )?;
    }
    if version < 5 {
        conn.execute_batch(
            "BEGIN;
             CREATE TABLE playlist (
                 id TEXT PRIMARY KEY,
                 json TEXT NOT NULL,
                 -- 1 once the playlist's entries are saved (getPlaylist), not just the list entry.
                 has_entries INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE playlist_song (
                 playlist_id TEXT NOT NULL,
                 pos INTEGER NOT NULL,
                 song_id TEXT NOT NULL,
                 json TEXT NOT NULL,
                 PRIMARY KEY (playlist_id, pos)
             );
             PRAGMA user_version = 5;
             COMMIT;",
        )?;
    }
    if version < 6 {
        conn.execute_batch(
            "BEGIN;
             CREATE INDEX IF NOT EXISTS song_starred
                 ON song (json_extract(json, '$.starred'))
                 WHERE json_extract(json, '$.starred') IS NOT NULL;
             PRAGMA user_version = 6;
             COMMIT;",
        )?;
    }
    if version < 7 {
        conn.execute_batch(
            "BEGIN;
             -- Plays the server hasn't been told of yet (see plays.rs); at: when
             -- the song began (Unix milliseconds).
             CREATE TABLE play_outbox (
                 seq INTEGER PRIMARY KEY AUTOINCREMENT,
                 song_id TEXT NOT NULL,
                 at INTEGER NOT NULL
             );
             PRAGMA user_version = 7;
             COMMIT;",
        )?;
    }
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

/// Streams a media response into `path`, via a temporary file that replaces
/// what's there only once it's complete and at least `min_bytes` long. An
/// empty one never is: that's what a server sends when it fails after it has
/// started to answer. Returns the size.
async fn save_media(
    mut resp: subsonic::Response,
    path: &Path,
    min_bytes: u64,
    on_bytes: impl Fn(u64),
) -> Result<u64> {
    let part = part_path(path);
    let mut file = tokio::fs::File::create(&part).await?;
    let mut bytes = 0u64;
    let written = async {
        while let Some(chunk) =
            unless_stalled(async { resp.chunk().await.map_err(subsonic::Error::from) }).await?
        {
            let len = chunk.len() as u64;
            on_bytes(len);
            file.write_all(&chunk).await?;
            bytes += len;
        }
        if bytes < min_bytes.max(1) {
            return Err(Error::CutShort { got: bytes });
        }
        // The last write runs in the background, and only a flush reports its error.
        file.flush().await?;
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

/// How long ago `t` was (zero if it's in the future).
fn age(t: std::time::SystemTime) -> std::time::Duration {
    t.elapsed().unwrap_or_default()
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// A track remixed by an artist, paired with its parent album for context
/// (release date, genres, cover art, album navigation).
#[derive(Debug, Clone, PartialEq)]
pub struct RemixedTrack {
    pub song: Song,
    pub album: Album,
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
        for d in [&tracks, &covers] {
            let tag = d.join(CACHE_TAG_NAME);
            if !std::fs::read(&tag).is_ok_and(|contents| contents == CACHE_TAG.as_bytes()) {
                // Keep playback available even if writing the backup marker fails.
                if let Err(e) = std::fs::write(&tag, CACHE_TAG) {
                    tracing::warn!("couldn't write {}: {e}", tag.display());
                }
            }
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
            sending_stars: tokio::sync::Mutex::new(()),
            sending_plays: tokio::sync::Mutex::new(()),
            sent_stars: Mutex::default(),
            cover_fetches: CoverGate::new(COVER_FETCHES),
            fetching_covers: Mutex::new(HashMap::new()),
        })
    }

    fn db(&self) -> MutexGuard<'_, Connection> {
        let start = std::time::Instant::now();
        // A panic mid-call can't leave SQLite inconsistent (transactions roll back).
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        // Diagnostics: who waits on whom (e.g. the UI thread on a sync).
        let waited = start.elapsed();
        if waited >= std::time::Duration::from_millis(2) {
            tracing::debug!(
                target: "library::lock",
                waited_ms = waited.as_millis() as u64,
                thread = std::thread::current().name().unwrap_or("?"),
                "waited for the database"
            );
        }
        conn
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

    /// The saved artist list, in no particular order.
    pub fn artists(&self) -> Result<Vec<Artist>> {
        let db = self.db();
        let mut stmt = db.prepare("SELECT json FROM artist")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for json in rows {
            out.push(serde_json::from_str(&json?)?);
        }
        Ok(out)
    }

    /// An artist with their saved albums, if the artist has been saved.
    pub fn artist(&self, id: &str) -> Result<Option<ArtistWithAlbums>> {
        let db = self.db();
        let Some(json) = db
            .query_row("SELECT json FROM artist WHERE id = ?1", [id], |r| {
                r.get::<_, String>(0)
            })
            .optional()?
        else {
            return Ok(None);
        };
        let artist: Artist = serde_json::from_str(&json)?;
        let album = Self::albums_by_artist(&db, id)?;
        Ok(Some(ArtistWithAlbums { artist, album }))
    }

    /// Synthesizes an artist from saved albums or track credits when the
    /// `artist` table doesn't have them (e.g. offline before sync, or a
    /// remixer / featured artist with no own albums).
    pub fn artist_from_albums(&self, id: &str) -> Result<Option<ArtistWithAlbums>> {
        let db = self.db();
        let album = Self::albums_by_artist(&db, id)?;
        let name = if !album.is_empty() {
            album
                .iter()
                .find_map(|a| {
                    a.artists
                        .iter()
                        .find(|ar| ar.id == id)
                        .map(|ar| ar.name.clone())
                        .or_else(|| {
                            (a.artist_id.as_deref() == Some(id)).then(|| a.artist.clone())?
                        })
                })
                .unwrap_or_else(|| id.to_owned())
        } else {
            let Some(name) = Self::artist_name_from_songs(&db, id)? else {
                return Ok(None);
            };
            name
        };
        let artist = Artist {
            id: id.to_owned(),
            name,
            album_count: album.len() as u32,
            cover_art: None,
            starred: None,
        };
        Ok(Some(ArtistWithAlbums { artist, album }))
    }

    fn artist_name_from_songs(db: &Connection, artist_id: &str) -> Result<Option<String>> {
        let name: Option<String> = db
            .query_row(
                "SELECT json_extract(c.value, '$.artist.name')
                 FROM song, json_each(song.json, '$.contributors') AS c
                 WHERE json_extract(c.value, '$.artist.id') = ?1
                 LIMIT 1",
                [artist_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(name) = name.filter(|s| !s.is_empty()) {
            return Ok(Some(name));
        }
        let name: Option<String> = db
            .query_row(
                "SELECT json_extract(a.value, '$.name')
                 FROM song, json_each(song.json, '$.artists') AS a
                 WHERE json_extract(a.value, '$.id') = ?1
                 LIMIT 1",
                [artist_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(name) = name.filter(|s| !s.is_empty()) {
            return Ok(Some(name));
        }
        let name: Option<String> = db
            .query_row(
                "SELECT json_extract(song.json, '$.artist')
                 FROM song
                 WHERE json_extract(song.json, '$.artistId') = ?1
                 LIMIT 1",
                [artist_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(name.filter(|s| !s.is_empty()))
    }

    fn albums_by_artist(db: &Connection, artist_id: &str) -> Result<Vec<Album>> {
        let mut stmt = db.prepare(
            "SELECT album.json FROM album
             WHERE json_extract(album.json, '$.artistId') = ?1
                OR EXISTS (
                    SELECT 1 FROM json_each(album.json, '$.artists')
                    WHERE json_extract(value, '$.id') = ?1
                )",
        )?;
        let mut out = Vec::new();
        for json in stmt.query_map([artist_id], |r| r.get::<_, String>(0))? {
            out.push(serde_json::from_str(&json?)?);
        }
        Ok(out)
    }

    /// Albums where `artist_id` is credited on at least one track (as `artistId`
    /// or in `artists`), excluding albums where they are already an album artist
    /// and excluding tracks where they are credited as a remixer.
    pub fn artist_appearances(&self, artist_id: &str) -> Result<Vec<Album>> {
        let db = self.db();
        let mut stmt = db.prepare(
            "SELECT DISTINCT album.json FROM album
             JOIN song ON song.album_id = album.id
             WHERE (
                 json_extract(song.json, '$.artistId') = ?1
                 OR EXISTS (
                     SELECT 1 FROM json_each(song.json, '$.artists')
                     WHERE json_extract(value, '$.id') = ?1
                 )
             )
             AND COALESCE(json_extract(album.json, '$.artistId'), '') != ?1
             AND NOT EXISTS (
                 SELECT 1 FROM json_each(album.json, '$.artists')
                 WHERE json_extract(value, '$.id') = ?1
             )
             AND NOT EXISTS (
                 SELECT 1 FROM json_each(song.json, '$.contributors') AS c
                 WHERE lower(json_extract(c.value, '$.role')) = 'remixer'
                   AND json_extract(c.value, '$.artist.id') = ?1
             )",
        )?;
        let mut out = Vec::new();
        for json in stmt.query_map([artist_id], |r| r.get::<_, String>(0))? {
            out.push(serde_json::from_str(&json?)?);
        }
        Ok(out)
    }

    /// Tracks on albums by other artists where `artist_id` is credited as a
    /// `remixer` contributor, paired with their parent album.
    pub fn artist_remixed_tracks(&self, artist_id: &str) -> Result<Vec<RemixedTrack>> {
        let db = self.db();
        let mut stmt = db.prepare(
            "SELECT song.json, album.json FROM song
             JOIN album ON album.id = song.album_id
             WHERE EXISTS (
                 SELECT 1 FROM json_each(song.json, '$.contributors')
                 WHERE lower(json_extract(value, '$.role')) = 'remixer'
                   AND json_extract(value, '$.artist.id') = ?1
             )
             AND COALESCE(json_extract(album.json, '$.artistId'), '') != ?1
             AND NOT EXISTS (
                 SELECT 1 FROM json_each(album.json, '$.artists')
                 WHERE json_extract(value, '$.id') = ?1
             )
             ORDER BY song.album_id, song.pos",
        )?;
        let mut out = Vec::new();
        for row in stmt.query_map([artist_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })? {
            let (song_json, album_json) = row?;
            out.push(RemixedTrack {
                song: serde_json::from_str(&song_json)?,
                album: serde_json::from_str(&album_json)?,
            });
        }
        Ok(out)
    }

    /// Lowercased remixer names per album, for searching the album grid by
    /// remixer. Only albums with at least one `remixer` contributor are present.
    pub fn album_remixers(&self) -> Result<HashMap<String, String>> {
        let db = self.db();
        let mut stmt = db.prepare(
            "SELECT song.album_id, json_extract(c.value, '$.artist.name')
             FROM song, json_each(song.json, '$.contributors') AS c
             WHERE lower(json_extract(c.value, '$.role')) = 'remixer'
               AND json_extract(c.value, '$.artist.name') IS NOT NULL",
        )?;
        let mut map: HashMap<String, Vec<String>> = HashMap::new();
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (album_id, name) = row?;
            let lower = name.to_lowercase();
            let entry = map.entry(album_id).or_default();
            if !entry.contains(&lower) {
                entry.push(lower);
            }
        }
        Ok(map
            .into_iter()
            .map(|(id, names)| (id, names.join(" ")))
            .collect())
    }

    /// Saves an artist and any of their albums not yet in the library; stars
    /// changed here and not sent yet stay as they are.
    pub fn save_artist(&self, artist: &ArtistWithAlbums) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let stars = stars::pending_overlay(&tx)?;
        let a = &artist.artist;
        let json = match stars::overlaid(a, &stars, StarKind::Artist, &a.id) {
            Some(a) => serde_json::to_string(&a)?,
            None => serde_json::to_string(a)?,
        };
        tx.execute(
            "INSERT INTO artist (id, json) VALUES (?1, ?2)
             ON CONFLICT (id) DO UPDATE SET json = excluded.json",
            params![a.id, json],
        )?;
        let mut insert_album =
            tx.prepare("INSERT OR IGNORE INTO album (id, json, has_songs) VALUES (?1, ?2, 0)")?;
        for alb in &artist.album {
            let json = match stars::overlaid(alb, &stars, StarKind::Album, &alb.id) {
                Some(alb) => serde_json::to_string(&alb)?,
                None => serde_json::to_string(alb)?,
            };
            insert_album.execute(params![alb.id, json])?;
        }
        drop(insert_album);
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

    /// Saves an album and its songs. Songs it no longer has lose their
    /// downloads; stars changed here and not sent yet stay as they are.
    pub fn save_album(&self, album: &AlbumWithSongs) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let stars = stars::pending_overlay(&tx)?;
        let a = &album.album;
        let json = match stars::overlaid(a, &stars, StarKind::Album, &a.id) {
            Some(a) => serde_json::to_string(&a)?,
            None => serde_json::to_string(a)?,
        };
        tx.execute(
            "INSERT INTO album (id, json, has_songs) VALUES (?1, ?2, 1)
             ON CONFLICT (id) DO UPDATE SET json = excluded.json, has_songs = 1",
            params![album.album.id, json],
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
                let json = match stars::overlaid(s, &stars, StarKind::Song, &s.id) {
                    Some(s) => serde_json::to_string(&s)?,
                    None => serde_json::to_string(s)?,
                };
                upsert.execute(params![s.id, album.album.id, pos as i64, json])?;
            }
        }
        tx.commit()?;
        drop(db);
        for name in orphans {
            self.remove_file(&name);
        }
        Ok(())
    }

    /// The saved playlist list, in no particular order.
    pub fn playlists(&self) -> Result<Vec<Playlist>> {
        let db = self.db();
        let mut stmt = db.prepare("SELECT json FROM playlist")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for json in rows {
            out.push(serde_json::from_str(&json?)?);
        }
        Ok(out)
    }

    /// A playlist with its entries, if they have been saved. Uses the `song`
    /// table when available so tag fixes and offline star changes show up here.
    pub fn playlist(&self, id: &str) -> Result<Option<PlaylistWithSongs>> {
        let db = self.db();
        let Some(json) = db
            .query_row(
                "SELECT json FROM playlist WHERE id = ?1 AND has_entries = 1",
                [id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        else {
            return Ok(None);
        };
        let playlist: Playlist = serde_json::from_str(&json)?;
        let mut stmt = db.prepare(
            "SELECT COALESCE(song.json, playlist_song.json)
             FROM playlist_song
             LEFT JOIN song ON song.id = playlist_song.song_id
             WHERE playlist_song.playlist_id = ?1
             ORDER BY playlist_song.pos",
        )?;
        let mut entry = Vec::new();
        for json in stmt.query_map([id], |r| r.get::<_, String>(0))? {
            entry.push(serde_json::from_str(&json?)?);
        }
        Ok(Some(PlaylistWithSongs { playlist, entry }))
    }

    /// Saves a complete listing of playlists from the server. Playlists removed
    /// on the server are deleted along with their entries; playlists whose
    /// `changed` timestamp or `song_count` changed are marked stale so their
    /// entries are fetched again.
    pub fn save_playlists(&self, playlists: &[Playlist]) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let existing: HashMap<String, (Playlist, bool)> = {
            let mut stmt = tx.prepare("SELECT id, json, has_entries FROM playlist")?;
            let mut map = HashMap::new();
            for row in stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)? != 0,
                ))
            })? {
                let (id, json, has_entries) = row?;
                if let Ok(pl) = serde_json::from_str::<Playlist>(&json) {
                    map.insert(id, (pl, has_entries));
                }
            }
            map
        };
        tx.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS listed_playlist (id TEXT PRIMARY KEY);
             DELETE FROM listed_playlist;",
        )?;
        {
            let mut upsert = tx.prepare(
                "INSERT INTO playlist (id, json, has_entries) VALUES (?1, ?2, ?3)
                 ON CONFLICT (id) DO UPDATE SET json = excluded.json, has_entries = excluded.has_entries",
            )?;
            let mut listed =
                tx.prepare("INSERT OR IGNORE INTO listed_playlist (id) VALUES (?1)")?;
            for pl in playlists {
                let keep_entries = existing.get(&pl.id).is_some_and(|(old, has)| {
                    *has && old.changed == pl.changed && old.song_count == pl.song_count
                });
                let json = serde_json::to_string(pl)?;
                upsert.execute(params![pl.id, json, i64::from(keep_entries)])?;
                listed.execute([&pl.id])?;
            }
        }
        tx.execute_batch(
            "DELETE FROM playlist_song WHERE playlist_id NOT IN (SELECT id FROM listed_playlist);
             DELETE FROM playlist WHERE id NOT IN (SELECT id FROM listed_playlist);
             DELETE FROM listed_playlist;",
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Saves a playlist and its ordered entries; stars changed here and not
    /// sent yet stay as they are.
    pub fn save_playlist(&self, playlist: &PlaylistWithSongs) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let stars = stars::pending_overlay(&tx)?;
        let json = serde_json::to_string(&playlist.playlist)?;
        tx.execute(
            "INSERT INTO playlist (id, json, has_entries) VALUES (?1, ?2, 1)
             ON CONFLICT (id) DO UPDATE SET json = excluded.json, has_entries = 1",
            params![playlist.playlist.id, json],
        )?;
        tx.execute(
            "DELETE FROM playlist_song WHERE playlist_id = ?1",
            [&playlist.playlist.id],
        )?;
        {
            let mut insert = tx.prepare(
                "INSERT INTO playlist_song (playlist_id, pos, song_id, json) VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (pos, s) in playlist.entry.iter().enumerate() {
                let json = match stars::overlaid(s, &stars, StarKind::Song, &s.id) {
                    Some(s) => serde_json::to_string(&s)?,
                    None => serde_json::to_string(s)?,
                };
                insert.execute(params![playlist.playlist.id, pos as i64, s.id, json])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Removes a playlist and its cached entries from the offline library.
    pub fn delete_playlist(&self, id: &str) -> Result<()> {
        let mut db = self.db();
        let tx = db.transaction()?;
        tx.execute("DELETE FROM playlist_song WHERE playlist_id = ?1", [id])?;
        tx.execute("DELETE FROM playlist WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    /// IDs of playlists in `playlists` whose entries aren't saved yet or whose
    /// `changed` timestamp / `song_count` differs from what's saved.
    pub fn stale_playlist_ids(&self, playlists: &[Playlist]) -> Result<Vec<String>> {
        let db = self.db();
        let mut stmt = db.prepare("SELECT id, json, has_entries FROM playlist")?;
        let mut existing: HashMap<String, (Playlist, bool)> = HashMap::new();
        for row in stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)? != 0,
            ))
        })? {
            let (id, json, has_entries) = row?;
            if let Ok(pl) = serde_json::from_str::<Playlist>(&json) {
                existing.insert(id, (pl, has_entries));
            }
        }
        Ok(playlists
            .iter()
            .filter(|pl| {
                !existing.get(&pl.id).is_some_and(|(old, has)| {
                    *has && old.changed == pl.changed && old.song_count == pl.song_count
                })
            })
            .map(|pl| pl.id.clone())
            .collect())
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

    /// Every downloaded song's `file://` URI, in one query (for long lists
    /// such as playlists).
    pub fn local_uris(&self) -> Result<HashMap<String, String>> {
        let db = self.db();
        let mut stmt = db.prepare("SELECT song_id, name FROM file")?;
        let mut out = HashMap::new();
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (song_id, name) = row?;
            let path = self.tracks.join(&name);
            if let Ok(uri) = url::Url::from_file_path(path) {
                out.insert(song_id, uri.into());
            }
        }
        Ok(out)
    }

    fn cover_name(cover_id: &str, size: u32) -> String {
        format!("{}-{size}", file_stem(cover_id))
    }

    /// The saved cover at exactly `size`, kept with downloads or cached. A
    /// cached one is marked as used, so trimming keeps it.
    pub fn cover(&self, cover_id: &str, size: u32) -> Option<PathBuf> {
        let name = Self::cover_name(cover_id, size);
        let pinned = self.covers.join(&name);
        if pinned.is_file() {
            return Some(pinned);
        }
        let cached = self.cover_cache.join(&name);
        let meta = std::fs::metadata(&cached).ok().filter(|m| m.is_file())?;
        if meta
            .accessed()
            .map_or(true, |t| age(t) >= COVER_TOUCH_EVERY)
        {
            let touched = std::fs::File::open(&cached).and_then(|f| {
                f.set_times(std::fs::FileTimes::new().set_accessed(std::time::SystemTime::now()))
            });
            if let Err(e) = touched {
                tracing::debug!("couldn't mark {} as used: {e}", cached.display());
            }
        }
        Some(cached)
    }

    /// Whether `path`, a cover from [`Store::cover`], was cached longer ago
    /// than [`COVER_MAX_AGE`] and should be fetched again ([`Store::fetch_cover`]
    /// does). Covers kept with downloads never are.
    pub fn cover_is_stale(&self, path: &Path) -> bool {
        path.starts_with(&self.cover_cache)
            && std::fs::metadata(path)
                .and_then(|m| m.modified())
                .is_ok_and(|t| age(t) >= COVER_MAX_AGE)
    }

    /// When `path`, a cached cover from [`Store::cover`], was fetched before
    /// `album_cover` was first saved (at any of `sizes`, or kept with
    /// downloads): that time, to fetch it again since
    /// ([`Store::fetch_cover_since`]). An album's cover id changes with its
    /// art, but a song's own (Navidrome's disc covers, `dc-…`) may not, so a
    /// copy older than the album's current cover may still show the old art.
    pub fn cover_predates(
        &self,
        path: &Path,
        album_cover: &str,
        sizes: &[u32],
    ) -> Option<std::time::SystemTime> {
        if !path.starts_with(&self.cover_cache) {
            return None;
        }
        let modified = |p: PathBuf| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        let since = sizes
            .iter()
            .copied()
            .chain(PINNED_COVER_SIZES)
            .map(|size| Self::cover_name(album_cover, size))
            .flat_map(|name| [self.covers.join(&name), self.cover_cache.join(&name)])
            .filter_map(modified)
            .min()?;
        (modified(path.to_owned())? < since).then_some(since)
    }

    /// The best saved stand-in for the cover at `size`, for when the server
    /// can't be asked: the smallest of `sizes` at least as big, else the biggest;
    /// with the size it's saved at.
    pub fn nearest_cover(
        &self,
        cover_id: &str,
        size: u32,
        sizes: &[u32],
    ) -> Option<(PathBuf, u32)> {
        let mut sizes: Vec<u32> = sizes.iter().copied().chain(PINNED_COVER_SIZES).collect();
        sizes.sort_unstable_by_key(|&s| (s < size, if s < size { u32::MAX - s } else { s }));
        sizes.dedup();
        sizes
            .into_iter()
            .find_map(|s| Some((self.cover(cover_id, s)?, s)))
    }

    /// Fetches the cover at `size` from the server into the cache, unless it's
    /// cached and not stale ([`Store::cover_is_stale`]). Requests for the same
    /// one share a fetch.
    pub async fn fetch_cover(&self, client: &Client, cover_id: &str, size: u32) -> Result<PathBuf> {
        self.fetch_cover_since(client, cover_id, size, None).await
    }

    /// Like [`Store::fetch_cover`], but a cached cover fetched before `since`
    /// is fetched again too ([`Store::cover_predates`]).
    pub async fn fetch_cover_since(
        &self,
        client: &Client,
        cover_id: &str,
        size: u32,
        since: Option<std::time::SystemTime>,
    ) -> Result<PathBuf> {
        let name = Self::cover_name(cover_id, size);
        let path = self.cover_cache.join(&name);
        let lock = Arc::clone(
            self.fetching_covers
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .entry(name.clone())
                .or_default(),
        );
        let result = async {
            let _fetching = lock.lock().await;
            // Fetched while this one waited.
            let fresh = std::fs::metadata(&path).is_ok_and(|m| {
                m.is_file() && since.is_none_or(|t| m.modified().is_ok_and(|at| at >= t))
            });
            if fresh && !self.cover_is_stale(&path) {
                return Ok(0);
            }
            self.fetch_cover_to(client, cover_id, size, &path, |_| {})
                .await
        }
        .await;
        let mut fetching = self
            .fetching_covers
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        // No one else waiting (the map holds one, this the other).
        if Arc::strong_count(&lock) == 2 {
            fetching.remove(&name);
        }
        result.map(|_| path)
    }

    /// Fetches a cover to `path`, as one of at most [`COVER_FETCHES`], and
    /// asks again while the server is too busy. Returns its size in bytes.
    async fn fetch_cover_to(
        &self,
        client: &Client,
        cover_id: &str,
        size: u32,
        path: &Path,
        on_bytes: impl Fn(u64),
    ) -> Result<u64> {
        let url = client.cover_art_url(cover_id, size);
        let mut wait = COVER_RETRY;
        loop {
            let fetched = {
                let _turn = self.cover_fetches.acquire().await;
                match unless_stalled(client.media(url.as_str())).await {
                    Ok(resp) => save_media(resp, path, 0, &on_bytes).await,
                    Err(e) => Err(e),
                }
            };
            match fetched {
                Err(Error::Server(e)) if e.is_throttled() && wait <= COVER_RETRY_MAX => {
                    tracing::debug!(cover = %cover_id, "the server is busy; asking again in {wait:?}");
                    tokio::time::sleep(wait).await;
                    wait *= 2;
                }
                other => return other,
            }
        }
    }

    /// Keeps the album's cover at `size` (one of [`PINNED_COVER_SIZES`]) with
    /// the synced library (taken from the cache if it's there).
    async fn pin_cover(
        &self,
        client: &Client,
        cover_id: &str,
        size: u32,
        on_bytes: impl Fn(u64),
    ) -> Result<u64> {
        let name = Self::cover_name(cover_id, size);
        let pinned = self.covers.join(&name);
        if pinned.is_file() {
            return Ok(0);
        }
        let cached = self.cover_cache.join(&name);
        if std::fs::rename(&cached, &pinned).is_ok() {
            return Ok(std::fs::metadata(&pinned).map_or(0, |m| m.len()));
        }
        self.fetch_cover_to(client, cover_id, size, &pinned, on_bytes)
            .await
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

    /// Fetches into the cache the cover at `size` of each of `cover_ids` that
    /// has none saved (at that size, or synced, which stands in for it),
    /// starting in the order given, `parallel` at a time: e.g. the album grid's,
    /// in its order, so it shows at once, and offline. `on_left` hears how many
    /// are left to fetch, first all of them, then as each finishes. Stops at
    /// the first error that isn't about one cover (the server can't be reached,
    /// or refuses the login). Returns how many were fetched.
    pub async fn cache_covers(
        &self,
        client: &Client,
        cover_ids: impl IntoIterator<Item = String>,
        size: u32,
        parallel: usize,
        mut on_left: impl FnMut(usize),
    ) -> Result<usize> {
        use futures_util::StreamExt;

        // Checked without marking them as used, unlike `cover`.
        let saved = |id: &str, size: u32| {
            self.covers.join(Self::cover_name(id, size)).is_file()
                || self.cover_cache.join(Self::cover_name(id, size)).is_file()
        };
        let mut seen = std::collections::HashSet::new();
        let missing: Vec<String> = cover_ids
            .into_iter()
            .filter(|id| !saved(id, size) && !saved(id, PINNED_COVER_SIZE))
            .filter(|id| seen.insert(id.clone()))
            .collect();
        let total = missing.len();
        on_left(total);
        if total == 0 {
            return Ok(0);
        }
        // Owned ids: borrowed ones make the future too general to spawn.
        let mut fetches = futures_util::stream::iter(missing)
            .map(|id| async move { self.fetch_cover(client, &id, size).await })
            .buffer_unordered(parallel.max(1));
        let (mut fetched, mut left) = (0, total);
        while let Some(result) = fetches.next().await {
            left -= 1;
            on_left(left);
            match result {
                Ok(_) => fetched += 1,
                Err(Error::Server(e)) if e.is_unreachable() || e.is_auth() => {
                    return Err(Error::Server(e));
                }
                Err(e) => tracing::debug!("couldn't cache a cover: {e}"),
            }
        }
        tracing::info!(fetched, of = total, size, "cached covers");
        Ok(fetched)
    }

    /// Deletes the least recently used cached covers until the cache is at most
    /// `max_bytes`. Slow on a big cache (it lists the directory): call off the
    /// UI thread.
    pub fn trim_cover_cache(&self, max_bytes: u64) -> Result<()> {
        let mut files = Vec::new();
        let mut total = 0;
        for entry in std::fs::read_dir(&self.cover_cache)?.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_file() {
                total += meta.len();
                let used = meta
                    .accessed()
                    .or_else(|_| meta.modified())
                    .unwrap_or(std::time::UNIX_EPOCH);
                files.push((used, meta.len(), entry.path()));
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

    /// Downloads `song`, in place of the file it has, if any.
    async fn download_song(
        &self,
        client: &Client,
        album_id: &str,
        song: &Song,
        kbps: u32,
        on_progress: impl Fn(Option<DownloadSize>, u64),
    ) -> Result<Downloaded> {
        let enc = encoding(song, kbps);
        let old = self
            .db()
            .query_row(
                "SELECT name, format, kbps, bytes FROM file WHERE song_id = ?1",
                [&song.id],
                |r| {
                    Ok(OldFile {
                        name: r.get(0)?,
                        format: r.get(1)?,
                        kbps: r.get(2)?,
                        bytes: r.get::<_, i64>(3)?.max(0) as u64,
                    })
                },
            )
            .optional()?;
        let min_bytes = old.as_ref().map_or(0, |old| old.least_bytes(&enc, kbps));
        let name = format!("{}.{}", file_stem(&song.id), enc.ext);
        let url = client.transcoded_url(&song.id, enc.format, kbps);
        let resp = unless_stalled(client.media(url.as_str())).await?;
        let size = resp
            .content_length()
            .filter(|&n| n > 0)
            .map(DownloadSize::Known)
            .or_else(|| estimated_media_bytes(song, &enc, kbps).map(DownloadSize::Estimated));
        on_progress(size, 0);
        let bytes = save_media(resp, &self.tracks.join(&name), min_bytes, |n| {
            on_progress(size, n)
        })
        .await?;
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
        if let Some(old) = &old
            && old.name != name
        {
            self.remove_file(&old.name);
        }
        Ok(Downloaded {
            bytes,
            replaced: old.map(|old| old.bytes),
        })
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

    /// A server for covers: refuses its first request as too busy (429),
    /// then answers each with "cover <id>" after a moment. Counts requests by
    /// cover, and the most at once.
    async fn cover_server() -> (String, Arc<Mutex<(HashMap<String, usize>, usize)>>) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::AsyncReadExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new((HashMap::new(), 0)));
        let (counts, now, first) = (
            Arc::clone(&seen),
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        );
        tokio::spawn(async move {
            loop {
                let (mut conn, _) = listener.accept().await.unwrap();
                let (counts, now, first) =
                    (Arc::clone(&counts), Arc::clone(&now), Arc::clone(&first));
                tokio::spawn(async move {
                    let mut buf = vec![0; 4096];
                    let n = conn.read(&mut buf).await.unwrap();
                    let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let id = head
                        .split(['?', '&', ' '])
                        .find_map(|p| p.strip_prefix("id="))
                        .unwrap_or_default()
                        .to_owned();
                    let at_once = now.fetch_add(1, Ordering::SeqCst) + 1;
                    {
                        let mut c = counts.lock().unwrap();
                        *c.0.entry(id.clone()).or_default() += 1;
                        c.1 = c.1.max(at_once);
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                    now.fetch_sub(1, Ordering::SeqCst);
                    let resp = if first.fetch_add(1, Ordering::SeqCst) == 0 {
                        "HTTP/1.1 429 Too Many Requests\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_owned()
                    } else {
                        let body = format!("cover {id}");
                        format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: image/jpeg\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    };
                    conn.write_all(resp.as_bytes()).await.unwrap();
                });
            }
        });
        (url, seen)
    }

    #[tokio::test]
    async fn covers_are_fetched_once_each_a_few_at_a_time_and_again_if_refused() {
        let (url, seen) = cover_server().await;
        let client = Client::new(subsonic::Credentials {
            server: url,
            username: "u".into(),
            password: "p".into(),
        })
        .unwrap();
        let (store, dir) = temp_store("cover-fetches");
        // Twelve covers, each asked for twice at once.
        let ids: Vec<String> = (0..12).map(|i| format!("c{i}")).collect();
        let fetches = ids
            .iter()
            .chain(&ids)
            .map(|id| store.fetch_cover(&client, id, 300));
        let paths = futures_util::future::join_all(fetches).await;
        for (path, id) in paths.into_iter().zip(ids.iter().chain(&ids)) {
            let path = path.unwrap_or_else(|e| panic!("{id}: {e}"));
            assert_eq!(
                std::fs::read_to_string(path).unwrap(),
                format!("cover {id}")
            );
        }
        {
            let (counts, most) = &*seen.lock().unwrap();
            assert!(*most <= COVER_FETCHES, "{most} at once");
            // One request per cover, and one more for the cover refused.
            assert_eq!(counts.len(), ids.len());
            assert_eq!(counts.values().sum::<usize>(), ids.len() + 1);
        }
        assert!(store.fetching_covers.lock().unwrap().is_empty());

        // A fresh cover isn't asked for again; a stale one is.
        let path = store.cover_cache.join(Store::cover_name("c0", 300));
        let asked = || seen.lock().unwrap().0["c0"];
        let before = asked();
        store.fetch_cover(&client, "c0", 300).await.unwrap();
        assert_eq!(asked(), before);
        std::fs::write(&path, b"old").unwrap();
        let long_ago = std::time::SystemTime::now() - COVER_MAX_AGE;
        set_times(&path, long_ago, long_ago);
        store.fetch_cover(&client, "c0", 300).await.unwrap();
        assert_eq!(asked(), before + 1);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "cover c0");

        // Nor is one fetched before its album's art changed: the album's new
        // cover was first saved after it.
        let earlier = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        set_times(&path, earlier, earlier);
        let albums = store.covers.join(Store::cover_name("al-new", 600));
        std::fs::write(&albums, b"x").unwrap();
        let since = store.cover_predates(&path, "al-new", &[300]);
        assert!(since.is_some());
        // The album's own, and a cover kept with downloads, never do.
        assert_eq!(store.cover_predates(&albums, "al-new", &[300]), None);
        assert_eq!(store.cover_predates(&path, "al-unsaved", &[300]), None);
        let before = asked();
        store
            .fetch_cover_since(&client, "c0", 300, since)
            .await
            .unwrap();
        assert_eq!(asked(), before + 1);
        assert_eq!(store.cover_predates(&path, "al-new", &[300]), None);
        store
            .fetch_cover_since(&client, "c0", 300, since)
            .await
            .unwrap();
        assert_eq!(asked(), before + 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn cover_gate_wakes_newest_waiter_first_and_releases_on_cancel() {
        let gate = Arc::new(CoverGate::new(1));
        let first = gate.acquire().await;
        let order = Arc::new(Mutex::new(Vec::new()));

        let spawn_waiter = |id: usize| {
            let gate = Arc::clone(&gate);
            let order = Arc::clone(&order);
            tokio::spawn(async move {
                let _permit = gate.acquire().await;
                order.lock().unwrap().push(id);
            })
        };

        let w1 = spawn_waiter(1);
        tokio::task::yield_now().await;
        let w2 = spawn_waiter(2);
        tokio::task::yield_now().await;
        let w3 = spawn_waiter(3);
        tokio::task::yield_now().await;
        // Cancel the newest waiter before releasing: w2 should wake next, not leak.
        w3.abort();
        let _ = w3.await;

        drop(first);
        w2.await.unwrap();
        w1.await.unwrap();
        assert_eq!(*order.lock().unwrap(), vec![2, 1]);
        // Gate still has its single permit available.
        let _again = gate.acquire().await;
    }

    #[tokio::test]
    async fn caches_the_covers_not_saved_yet() {
        let (url, seen) = cover_server().await;
        let client = Client::new(subsonic::Credentials {
            server: url,
            username: "u".into(),
            password: "p".into(),
        })
        .unwrap();
        let (store, dir) = temp_store("album-covers");
        // c2 is synced (and stands in for 300 px), c3 cached already.
        std::fs::write(
            store
                .covers
                .join(Store::cover_name("c2", PINNED_COVER_SIZE)),
            b"x",
        )
        .unwrap();
        std::fs::write(store.cover_cache.join(Store::cover_name("c3", 300)), b"x").unwrap();

        let ids = ["c5", "c1", "c2", "c3", "c1"].map(String::from);
        let mut lefts = Vec::new();
        let fetched = store
            .cache_covers(&client, ids.clone(), 300, 1, |l| lefts.push(l))
            .await
            .unwrap();
        assert_eq!(fetched, 2);
        // c2 is synced and c3 cached; c1 asked for once. One at a time, in order.
        assert_eq!(lefts, [2, 1, 0]);
        let mut asked: Vec<String> = seen.lock().unwrap().0.keys().cloned().collect();
        asked.sort();
        assert_eq!(asked, ["c1", "c5"]);
        for id in ["c1", "c5"] {
            assert!(store.cover_cache.join(Store::cover_name(id, 300)).is_file());
        }
        // All there now: nothing more to ask for.
        let mut lefts = Vec::new();
        let fetched = store
            .cache_covers(&client, ids, 300, 1, |l| lefts.push(l))
            .await
            .unwrap();
        assert_eq!((fetched, lefts), (0, vec![0]));
        let _ = std::fs::remove_dir_all(dir);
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
        store.save_album(&a).unwrap();
        assert_eq!(store.albums().unwrap(), vec![a.album.clone()]);
        assert_eq!(store.album("a1").unwrap(), Some(a.clone()));
        // Reopening finds the same data.
        drop(store);
        let store = Store::open(&dir, &dir.join("cache")).unwrap();
        assert_eq!(store.album("a1").unwrap(), Some(a));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// How many of the album's songs have a file.
    pub(crate) fn offline_count(store: &Store, album_id: &str) -> usize {
        store
            .db()
            .query_row(
                "SELECT count(*) FROM file JOIN song ON song.id = file.song_id
                 WHERE song.album_id = ?1",
                [album_id],
                |r| r.get::<_, i64>(0),
            )
            .unwrap() as usize
    }

    #[test]
    fn songs_dropped_from_an_album_lose_their_files() {
        let (store, dir) = temp_store("orphans");
        store.save_album(&album("a", &["a1", "a2"])).unwrap();
        fake_file(&store, "a1");
        fake_file(&store, "a2");
        store.save_album(&album("a", &["a2"])).unwrap();
        assert_eq!(offline_count(&store, "a"), 1);
        assert!(!store.tracks.join("a1.opus").exists());
        // A file deleted by hand is noticed.
        std::fs::remove_file(store.tracks.join("a2.opus")).unwrap();
        assert_eq!(store.local_uri("a2"), None);
        assert_eq!(offline_count(&store, "a"), 0);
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
            Some((store.cover_cache.join("c-96"), 96))
        );
        put(&store.covers, 600);
        // Bigger beats smaller.
        assert_eq!(
            store.nearest_cover("c", 300, &[96, 300]),
            Some((store.covers.join("c-600"), 600))
        );
        put(&store.cover_cache, 300);
        assert_eq!(
            store.nearest_cover("c", 300, &[96, 300]),
            Some((store.cover_cache.join("c-300"), 300))
        );
        assert_eq!(store.cover("c", 600), Some(store.covers.join("c-600")));
        // The large synced cover is found without being asked for by size,
        // and only stands in for a smaller one when nothing nearer is saved.
        assert_eq!(
            store.nearest_cover("c", 1200, &[96, 300]),
            Some((store.covers.join("c-600"), 600))
        );
        put(&store.covers, PINNED_LARGE_COVER_SIZE);
        assert_eq!(
            store.nearest_cover("c", 1200, &[96, 300]),
            Some((store.covers.join("c-1200"), 1200))
        );
        assert_eq!(
            store.nearest_cover("c", 300, &[96, 300]),
            Some((store.cover_cache.join("c-300"), 300))
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Sets a file's access (last used) and modified (fetched) times.
    fn set_times(path: &Path, used: std::time::SystemTime, fetched: std::time::SystemTime) {
        std::fs::File::open(path)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_accessed(used)
                    .set_modified(fetched),
            )
            .unwrap();
    }

    #[test]
    fn trims_the_least_recently_used_cached_covers() {
        let (store, dir) = temp_store("trim");
        let at = |s: u64| std::time::UNIX_EPOCH + std::time::Duration::from_secs(s);
        // Fetched newest first, but used in the opposite order.
        for (i, name) in ["old", "mid", "new"].iter().enumerate() {
            let path = store.cover_cache.join(name);
            std::fs::write(&path, [0u8; 100]).unwrap();
            let i = i as u64 + 1;
            set_times(&path, at(1000 * i), at(10_000 - 1000 * i));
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
    fn using_a_cached_cover_keeps_it_and_old_ones_go_stale() {
        let (store, dir) = temp_store("cover-use");
        let long_ago = std::time::SystemTime::now() - COVER_MAX_AGE - COVER_TOUCH_EVERY;
        let cached = store.cover_cache.join(Store::cover_name("c", 300));
        std::fs::write(&cached, b"x").unwrap();
        set_times(&cached, long_ago, long_ago);
        assert!(store.cover_is_stale(&cached));

        assert_eq!(store.cover("c", 300), Some(cached.clone()));
        let meta = std::fs::metadata(&cached).unwrap();
        assert!(
            age(meta.accessed().unwrap()) < COVER_TOUCH_EVERY,
            "marked as used"
        );
        // Using it doesn't make it fresh: only fetching it again does.
        assert!(store.cover_is_stale(&cached));

        let pinned = store.covers.join(Store::cover_name("c", PINNED_COVER_SIZE));
        std::fs::write(&pinned, b"x").unwrap();
        set_times(&pinned, long_ago, long_ago);
        assert!(!store.cover_is_stale(&pinned));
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

    #[test]
    fn multi_artist_albums_and_track_appearances() {
        let (store, dir) = temp_store("multi-artist");
        let collab: AlbumWithSongs = serde_json::from_value(serde_json::json!({
            "id": "al-collab",
            "name": "Collab LP",
            "artist": "Alice & Bob",
            "artistId": "ar-alice",
            "artists": [
                { "id": "ar-alice", "name": "Alice" },
                { "id": "ar-bob", "name": "Bob" }
            ],
            "songCount": 1,
            "song": [{
                "id": "s1",
                "title": "Joint Track",
                "albumId": "al-collab",
                "artist": "Alice & Bob",
                "artistId": "ar-alice",
                "artists": [
                    { "id": "ar-alice", "name": "Alice" },
                    { "id": "ar-bob", "name": "Bob" }
                ]
            }]
        }))
        .unwrap();
        let feature_album: AlbumWithSongs = serde_json::from_value(serde_json::json!({
            "id": "al-charlie",
            "name": "Charlie LP",
            "artist": "Charlie",
            "artistId": "ar-charlie",
            "artists": [{ "id": "ar-charlie", "name": "Charlie" }],
            "songCount": 1,
            "song": [{
                "id": "s2",
                "title": "Guest Spot",
                "albumId": "al-charlie",
                "artist": "Charlie feat. Bob",
                "artistId": "ar-charlie",
                "artists": [
                    { "id": "ar-charlie", "name": "Charlie" },
                    { "id": "ar-bob", "name": "Bob" }
                ]
            }]
        }))
        .unwrap();
        store.save_album(&collab).unwrap();
        store.save_album(&feature_album).unwrap();

        // Bob is the second artist on collab, so artist_from_albums finds him and names him "Bob".
        let bob = store.artist_from_albums("ar-bob").unwrap().unwrap();
        assert_eq!(bob.artist.name, "Bob");
        assert_eq!(bob.album.len(), 1);
        assert_eq!(bob.album[0].id, "al-collab");

        // Bob's appearances include Charlie LP, without duplicating Collab LP.
        let appearances = store.artist_appearances("ar-bob").unwrap();
        assert_eq!(appearances.len(), 1);
        assert_eq!(appearances[0].id, "al-charlie");

        // Alice has no outside appearances.
        assert!(store.artist_appearances("ar-alice").unwrap().is_empty());

        // Remixer contributor shows up in artist_remixes (and not duplicated in appearances).
        let remix_album: AlbumWithSongs = serde_json::from_value(serde_json::json!({
            "id": "al-remix",
            "name": "Track (Dana remix)",
            "artist": "Charlie",
            "artistId": "ar-charlie",
            "artists": [{ "id": "ar-charlie", "name": "Charlie" }],
            "releaseTypes": ["single", "remix"],
            "songCount": 1,
            "song": [{
                "id": "s3",
                "title": "Track (Dana remix)",
                "albumId": "al-remix",
                "artist": "Charlie",
                "artistId": "ar-charlie",
                "artists": [{ "id": "ar-charlie", "name": "Charlie" }],
                "contributors": [{
                    "role": "remixer",
                    "artist": { "id": "ar-dana", "name": "Dana" }
                }]
            }]
        }))
        .unwrap();
        store.save_album(&remix_album).unwrap();
        let remixes = store.artist_remixed_tracks("ar-dana").unwrap();
        assert_eq!(remixes.len(), 1);
        assert_eq!(remixes[0].song.id, "s3");
        assert_eq!(remixes[0].album.id, "al-remix");
        assert!(store.artist_appearances("ar-dana").unwrap().is_empty());

        // Remix-only artist (0 own albums) can still be synthesized offline.
        let dana = store.artist_from_albums("ar-dana").unwrap().unwrap();
        assert_eq!(dana.artist.name, "Dana");
        assert!(dana.album.is_empty());

        // Remixer search index maps albums to their lowercased remixer names.
        let remixers = store.album_remixers().unwrap();
        assert_eq!(remixers.get("al-remix").map(String::as_str), Some("dana"));
        assert!(!remixers.contains_key("al-collab"));

        // If an artist is a guest on one track and a remixer on a different track
        // of the same album, the album still shows up in appearances.
        let mixed_album: AlbumWithSongs = serde_json::from_value(serde_json::json!({
            "id": "al-mixed",
            "name": "Mixed LP",
            "artist": "Charlie",
            "artistId": "ar-charlie",
            "artists": [{ "id": "ar-charlie", "name": "Charlie" }],
            "songCount": 2,
            "song": [
                {
                    "id": "s4",
                    "title": "Vocal Feature",
                    "albumId": "al-mixed",
                    "artist": "Charlie feat. Dana",
                    "artistId": "ar-charlie",
                    "artists": [
                        { "id": "ar-charlie", "name": "Charlie" },
                        { "id": "ar-dana", "name": "Dana" }
                    ]
                },
                {
                    "id": "s5",
                    "title": "Bonus (Dana remix)",
                    "albumId": "al-mixed",
                    "artist": "Charlie",
                    "artistId": "ar-charlie",
                    "artists": [{ "id": "ar-charlie", "name": "Charlie" }],
                    "contributors": [{
                        "role": "remixer",
                        "artist": { "id": "ar-dana", "name": "Dana" }
                    }]
                }
            ]
        }))
        .unwrap();
        store.save_album(&mixed_album).unwrap();
        assert_eq!(store.artist_remixed_tracks("ar-dana").unwrap().len(), 2);
        let dana_appearances = store.artist_appearances("ar-dana").unwrap();
        assert_eq!(dana_appearances.len(), 1);
        assert_eq!(dana_appearances[0].id, "al-mixed");

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn playlists_save_preserve_duplicates_and_prune() {
        let dir = std::env::temp_dir().join(format!("nytra-test-playlists-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::open(&dir, &dir.join("cache")).unwrap();

        let pl1 = Playlist {
            id: "pl-1".into(),
            name: "Late Night".into(),
            song_count: 2,
            duration: 300,
            changed: Some("2025-01-01T00:00:00Z".into()),
            ..Default::default()
        };
        let pl2 = Playlist {
            id: "pl-2".into(),
            name: "Road Trip".into(),
            song_count: 1,
            duration: 180,
            changed: Some("2025-01-01T00:00:00Z".into()),
            ..Default::default()
        };
        // Both are stale before entries are saved.
        assert_eq!(
            store
                .stale_playlist_ids(&[pl1.clone(), pl2.clone()])
                .unwrap(),
            vec!["pl-1", "pl-2"]
        );
        store.save_playlists(&[pl1.clone(), pl2.clone()]).unwrap();
        assert_eq!(store.playlists().unwrap().len(), 2);
        assert_eq!(store.playlist("pl-1").unwrap(), None);

        // Save pl-1 with a duplicate track.
        let s1 = Song {
            id: "s1".into(),
            title: "First".into(),
            ..Default::default()
        };
        store
            .save_playlist(&PlaylistWithSongs {
                playlist: pl1.clone(),
                entry: vec![s1.clone(), s1.clone()],
            })
            .unwrap();
        let loaded = store.playlist("pl-1").unwrap().unwrap();
        assert_eq!(loaded.entry.len(), 2);
        assert_eq!(loaded.entry[0].id, "s1");
        assert_eq!(loaded.entry[1].id, "s1");

        // Unchanged pl-1 is no longer stale; pl-2 still has no entries.
        assert_eq!(
            store
                .stale_playlist_ids(&[pl1.clone(), pl2.clone()])
                .unwrap(),
            vec!["pl-2"]
        );

        // Updating changed timestamp marks pl-1 stale again, and omitting pl-2 prunes it.
        let mut pl1_updated = pl1.clone();
        pl1_updated.changed = Some("2025-02-01T00:00:00Z".into());
        assert_eq!(
            store.stale_playlist_ids(&[pl1_updated.clone()]).unwrap(),
            vec!["pl-1"]
        );
        store.save_playlists(&[pl1_updated]).unwrap();
        assert_eq!(store.playlists().unwrap().len(), 1);
        assert_eq!(store.playlist("pl-1").unwrap(), None);

        std::fs::remove_dir_all(dir).unwrap();
    }
}
