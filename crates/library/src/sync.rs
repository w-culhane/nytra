//! Syncing with the server, in two parts.
//!
//! **Metadata** ([`Store::sync_metadata`]) lists every album and song (a dozen
//! requests even for thousands of songs), then in one transaction:
//!
//! - adds new albums and songs,
//! - updates changed metadata (fixed tags) without downloading anything again,
//! - forgets songs whose audio changed (see [`audio_key`]), so they're downloaded again,
//! - deletes albums and songs the server no longer has, with their files and covers.
//!
//! Nothing is changed unless the listing is complete: not while the server is
//! scanning, and not when it lists fewer songs than its albums hold. Stars
//! changed here are sent first, and any still unsent are kept over the
//! listing (see [`crate::stars`]).
//!
//! **Files** ([`Store::sync_files`]) downloads every saved song that has no
//! file yet, newest albums first, and each album's cover. It can be stopped at
//! any point (each file is saved atomically); the next one carries on.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use rusqlite::{OptionalExtension, params};
use subsonic::{Album, Artist, Client, Song, StarKind};

use crate::stars::{overlaid, pending_overlay};
use crate::{
    BITRATES, Downloaded, Error, PINNED_COVER_SIZES, Result, Store, encoding,
    estimated_media_bytes, is_at_quality, now,
};

/// What a downloaded file was made from: when the server's song no longer
/// matches, the audio itself changed (re-encoded, replaced) and the file is
/// downloaded again. Tags aren't part of it: the app shows metadata from the
/// database, not from the files, so fixing them needs no new download.
pub fn audio_key(song: &Song) -> String {
    let n = |v: Option<u32>| v.map(|v| v.to_string()).unwrap_or_default();
    format!(
        "{}|{}|{}|{}|{}|{}",
        song.suffix.as_deref().unwrap_or_default(),
        n(song.duration),
        n(song.bit_rate),
        n(song.sampling_rate),
        n(song.bit_depth),
        n(song.channel_count),
    )
}

#[derive(Debug, Clone)]
pub struct SyncOptions {
    /// Bitrate of Opus files (see [`encoding`]).
    pub kbps: u32,
    /// Download at most this many songs (smoke tests); the metadata is always
    /// synced in full.
    pub limit: Option<usize>,
    /// Songs downloaded at once (each one is a transcode on the server).
    pub parallel: usize,
    /// Instead of downloading what's missing, replace the files kept at
    /// another quality than `kbps`.
    pub convert: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SyncProgress {
    /// Listing the server's albums: how many so far, of roughly `total`.
    Albums {
        done: usize,
        total: usize,
    },
    /// The server's album list, before it's checked and saved (to show at once).
    AlbumsListed(Vec<Album>),
    /// Listing the server's songs: how many so far, of `total` (what the
    /// albums hold; the count can pass it if songs were added meanwhile).
    Songs {
        done: usize,
        total: usize,
    },
    /// Saving the listing (one transaction; a while for a big library).
    Saving,
    Downloading(DownloadProgress),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DownloadProgress {
    pub total: usize,
    pub downloaded: usize,
    pub skipped: usize,
    pub covers_remaining: usize,
    /// Bytes added to the offline library by this run.
    pub saved_bytes: u64,
    /// Of `downloaded`, the songs that replaced a file (see
    /// [`SyncOptions::convert`]), and the bytes those files took.
    pub replaced: usize,
    pub replaced_bytes: u64,
    /// Response body bytes received this run, including unfinished transfers.
    pub received_bytes: u64,
    /// Each active song keeps its slot until its job finishes.
    pub tracks: Vec<Option<TrackDownload>>,
    /// The connection failed: no new downloads start until the server
    /// answers again (see [`Store::sync_files`]).
    pub waiting_for_server: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackDownload {
    pub title: String,
    pub received_bytes: u64,
    pub size: Option<DownloadSize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadSize {
    Known(u64),
    Estimated(u64),
}

impl TrackDownload {
    /// How far along, from 0 to 100. With an estimated size, the last stretch
    /// eases towards 100 without reaching it, so a file that turns out bigger
    /// than estimated keeps moving instead of stopping short.
    pub fn percent(&self) -> Option<f64> {
        let (total, estimated) = match self.size? {
            DownloadSize::Known(total) => (total, false),
            DownloadSize::Estimated(total) => (total, true),
        };
        if total == 0 {
            return None;
        }
        let linear = 100.0 * self.received_bytes as f64 / total as f64;
        Some(if !estimated {
            linear.min(100.0)
        } else if linear <= EASE_FROM {
            linear
        } else {
            // Continues the line's slope at EASE_FROM, then flattens out.
            let span = 100.0 - EASE_FROM;
            (100.0 - span * (-(linear - EASE_FROM) / span).exp()).min(99.0)
        })
    }
}

/// Where an estimated download's progress stops being linear (in percent).
const EASE_FROM: f64 = 90.0;

/// How the Opus files really compare with their estimated size (`kbps` ×
/// duration): VBR and the container usually make them a little bigger. Starts
/// from the files already downloaded and learns from each one this sync adds.
struct SizeCalibration {
    /// Sums over finished downloads: (actual bytes, estimated bytes).
    sums: Mutex<(f64, f64)>,
}

impl SizeCalibration {
    fn new(actual: u64, estimated: u64) -> Self {
        Self {
            sums: Mutex::new((actual as f64, estimated as f64)),
        }
    }

    fn scale(&self, estimate: u64) -> u64 {
        let (actual, estimated) = *self.sums.lock().unwrap();
        // Too little history to go on: trust the estimate.
        if estimated < 1e6 {
            return estimate;
        }
        (estimate as f64 * (actual / estimated).clamp(0.5, 2.0)).round() as u64
    }

    fn record(&self, actual: u64, estimated: u64) {
        let mut sums = self.sums.lock().unwrap();
        sums.0 += actual as f64;
        sums.1 += estimated as f64;
    }
}

/// What a listing changed in the saved library.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    pub added: usize,
    /// Metadata changed (e.g. fixed tags).
    pub updated: usize,
    pub removed: usize,
    /// Audio changed: the old file was deleted, to be downloaded again.
    pub redownload: usize,
}

#[derive(Debug)]
pub struct MetadataReport {
    pub changes: Changes,
    /// The server's albums, as now saved.
    pub albums: Vec<Album>,
}

#[derive(Debug)]
pub struct FileReport {
    pub downloaded: usize,
    /// Songs the server failed to serve, with why; tried again next time.
    pub skipped: Vec<(Song, Error)>,
}

/// The offline library's size and state, for Settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Usage {
    /// Songs in the saved library.
    pub songs: usize,
    /// Of those, downloaded.
    pub offline: usize,
    /// On disk: downloaded songs and covers.
    pub bytes: u64,
    /// Roughly how much the songs not downloaded yet will take.
    pub remaining: u64,
    /// When the last file sync finished (Unix seconds).
    pub last_file_sync: Option<i64>,
    /// Whether a metadata sync has completed: until then `songs` and
    /// `remaining` cover only the albums opened so far.
    pub metadata_synced: bool,
    /// Album covers not saved yet at every one of [`PINNED_COVER_SIZES`]: the
    /// library isn't fully offline until they are.
    pub covers_missing: usize,
    /// The library at each of [`BITRATES`], for choosing one.
    pub qualities: Vec<AtQuality>,
}

/// What choosing a quality means for the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtQuality {
    pub kbps: u32,
    /// Roughly what all of it takes with every song at this quality.
    pub bytes: u64,
    /// Downloaded songs kept at another quality.
    pub outdated: usize,
}

/// After a download's connection fails: the first wait before asking whether
/// the server answers, doubling up to [`RECONNECT_MAX`].
#[cfg(not(test))]
const RECONNECT_FIRST: Duration = Duration::from_secs(2);
#[cfg(test)]
const RECONNECT_FIRST: Duration = Duration::from_millis(20);
#[cfg(not(test))]
const RECONNECT_MAX: Duration = Duration::from_secs(30);
#[cfg(test)]
const RECONNECT_MAX: Duration = Duration::from_millis(50);

/// How long a file sync waits for the server to answer again before it
/// stops (e.g. a laptop that woke up somewhere else).
#[cfg(not(test))]
const RECONNECT_GIVE_UP: Duration = Duration::from_secs(10 * 60);
#[cfg(test)]
const RECONNECT_GIVE_UP: Duration = Duration::from_millis(500);

/// The longest a ping may take: one on a connection a suspend cut may never
/// end on its own.
#[cfg(not(test))]
const PING_LIMIT: Duration = Duration::from_secs(10);
#[cfg(test)]
const PING_LIMIT: Duration = Duration::from_millis(200);

/// How many times one download may lose its connection, each after the server
/// answered again, before it's skipped: a song whose stream always breaks off
/// (e.g. a transcode that crashes) shouldn't hold up the sync for ever.
const NETWORK_RETRIES: u32 = 3;

/// Waits until the server answers a ping, asking now and then (see
/// [`RECONNECT_FIRST`]). Fails if it hasn't by [`RECONNECT_GIVE_UP`], or
/// answers with an error (e.g. the login stopped working).
async fn wait_for_server(client: &Client) -> Result<()> {
    let since = tokio::time::Instant::now();
    let mut wait = RECONNECT_FIRST;
    loop {
        tokio::time::sleep(wait).await;
        let error = match tokio::time::timeout(PING_LIMIT, client.ping()).await {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(e)) if !e.is_network() => return Err(e.into()),
            Ok(Err(e)) => e.into(),
            Err(_) => Error::Stalled,
        };
        if since.elapsed() >= RECONNECT_GIVE_UP {
            return Err(error);
        }
        tracing::debug!("the server still doesn't answer: {error}");
        wait = (wait * 2).min(RECONNECT_MAX);
    }
}

enum Job {
    /// An album's cover at one of [`PINNED_COVER_SIZES`].
    Cover(String, u32),
    Song {
        album_id: String,
        song: Box<Song>,
    },
}

impl Store {
    fn meta(&self, key: &str) -> Option<String> {
        self.db()
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .optional()
            .inspect_err(|e| tracing::warn!("meta {key}: {e}"))
            .ok()?
    }

    fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.db().execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            [key, value],
        )?;
        Ok(())
    }

    /// Whether any song is downloaded: an offline library someone has started,
    /// which automatic syncs keep current. Removing the downloads ends it.
    pub fn has_downloads(&self) -> Result<bool> {
        Ok(self
            .db()
            .query_row("SELECT EXISTS (SELECT 1 FROM file)", [], |r| r.get(0))?)
    }

    /// Where downloaded songs are saved (to ask how much room is left).
    pub fn media_dir(&self) -> &std::path::Path {
        &self.tracks
    }

    /// When the last file sync finished (Unix seconds).
    pub fn last_file_sync(&self) -> Option<i64> {
        self.meta("last_file_sync")?.parse().ok()
    }

    /// Deletes every downloaded song and the covers kept with them, and
    /// forgets the last file sync. The saved library stays (albums, songs,
    /// favourite changes waiting to be sent), so it still browses offline and
    /// plays from the server. Not while a sync runs: it would download again.
    pub fn remove_downloads(&self) -> Result<()> {
        {
            // Forget the files first, so nothing points at one that's gone.
            let mut db = self.db();
            let tx = db.transaction()?;
            tx.execute("DELETE FROM file", [])?;
            tx.execute("DELETE FROM meta WHERE key = 'last_file_sync'", [])?;
            tx.commit()?;
        }
        for dir in [&self.tracks, &self.covers] {
            for entry in std::fs::read_dir(dir)?.flatten() {
                if entry.file_name() == crate::CACHE_TAG_NAME {
                    continue;
                }
                if let Err(e) = std::fs::remove_file(entry.path()) {
                    tracing::warn!("couldn't delete {}: {e}", entry.path().display());
                }
            }
        }
        tracing::info!("removed the downloads");
        Ok(())
    }

    /// The size of the cover cache (covers of albums not downloaded). Lists
    /// the directory: call off the UI thread.
    pub fn cover_cache_bytes(&self) -> u64 {
        std::fs::read_dir(&self.cover_cache).map_or(0, |entries| {
            entries
                .flatten()
                .filter_map(|e| e.metadata().ok())
                .filter(|m| m.is_file())
                .map(|m| m.len())
                .sum()
        })
    }

    /// Whether a metadata sync has ever completed, so every album's songs are
    /// saved (not just those of albums opened).
    pub fn metadata_synced(&self) -> bool {
        self.meta("last_metadata_sync").is_some()
    }

    /// Lists the server's library and makes the saved library match it,
    /// deleting the files of songs that are gone or whose audio changed.
    /// `progress` is told how far it got.
    ///
    /// Fails without changing anything if the server is scanning or its
    /// listing is incomplete.
    pub async fn sync_metadata(
        &self,
        client: &Client,
        mut progress: impl FnMut(SyncProgress),
    ) -> Result<MetadataReport> {
        // So the listing has them (and if the server can't be reached,
        // this is where that shows).
        self.send_stars(client).await?;
        self.sent_stars().clear();
        if client.scan_status().await?.scanning {
            return Err(Error::Scanning);
        }
        let artists = client.artists().await?;
        let total = artists.iter().map(|a| a.album_count as usize).sum();
        progress(SyncProgress::Albums { done: 0, total });
        let albums = client
            .all_albums(|done| {
                progress(SyncProgress::Albums {
                    done,
                    total: total.max(done),
                })
            })
            .await?;
        progress(SyncProgress::AlbumsListed(albums.clone()));
        let expected = albums.iter().map(|a| a.song_count as usize).sum();
        progress(SyncProgress::Songs {
            done: 0,
            total: expected,
        });
        let songs = client
            .all_songs(|done| {
                progress(SyncProgress::Songs {
                    done,
                    total: expected,
                })
            })
            .await?;
        if songs.len() < expected {
            return Err(Error::Incomplete {
                got: songs.len(),
                expected,
            });
        }
        // A scan that started meanwhile may have changed the listing midway.
        if client.scan_status().await?.scanning {
            return Err(Error::Scanning);
        }
        progress(SyncProgress::Saving);
        let changes = self.apply_listing(&artists, &albums, songs)?;
        tracing::info!(?changes, "library metadata synced");
        if let Err(e) = self.sync_playlists(client).await {
            tracing::warn!("couldn't sync playlists: {e}");
        }
        Ok(MetadataReport { changes, albums })
    }

    /// Lists the server's playlists and fetches entries for any that are new or
    /// changed since they were last saved.
    pub async fn sync_playlists(&self, client: &Client) -> Result<Vec<subsonic::Playlist>> {
        let playlists = client.playlists().await?;
        let stale = self.stale_playlist_ids(&playlists)?;
        self.save_playlists(&playlists)?;
        for id in stale {
            match client.playlist(&id).await {
                Ok(full) => self.save_playlist(&full)?,
                Err(e) if e.is_not_found() => {
                    tracing::debug!(playlist = %id, "playlist disappeared during sync");
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(playlists)
    }

    /// Downloads every saved song that has no file yet, and each album's
    /// cover; with [`SyncOptions::convert`], instead the songs kept at another
    /// quality, whose old file stays until the new one is complete. Run [`Self::sync_metadata`] first so the songs are current.
    ///
    /// A song the server won't serve is skipped (and reported); failures that
    /// would hit every song (disk, login refused) stop it. When a connection
    /// fails (the server can't be reached, or a download breaks off or
    /// stalls, as across a suspend), the download goes back in the queue and
    /// no new ones start until the server answers again; the sync stops only
    /// if it doesn't for [`RECONNECT_GIVE_UP`].
    pub async fn sync_files(
        &self,
        client: &Client,
        options: &SyncOptions,
        mut progress: impl FnMut(SyncProgress),
    ) -> Result<FileReport> {
        self.forget_all_missing()?;
        let jobs = self.jobs(options)?;
        let total = jobs
            .iter()
            .filter(|j| matches!(j, Job::Song { .. }))
            .count();
        let mut status = DownloadProgress {
            total,
            covers_remaining: jobs.len() - total,
            ..DownloadProgress::default()
        };
        let mut skipped = Vec::new();
        let received = AtomicU64::new(0);
        let on_bytes = |n| {
            received.fetch_add(n, Ordering::Relaxed);
        };
        let parallel = options.parallel.max(1);
        let tracks = Mutex::new(vec![None; jobs.len().min(parallel)]);
        let active = &tracks;
        let calibration = self.size_calibration(options.kbps)?;
        let calibration = &calibration;
        progress(SyncProgress::Downloading(status.clone()));
        // Each job with how many times its connection failed.
        let mut queue: VecDeque<(Job, u32)> = jobs.into_iter().map(|j| (j, 0)).collect();
        let mut running = FuturesUnordered::new();
        // While a connection has failed: waiting for the server to answer.
        let mut reconnect = None;

        // Publish snapshots even while requests are stalled or files are still
        // streaming, without sending an event to the UI for each body chunk.
        let period = Duration::from_millis(250);
        let first = tokio::time::Instant::now() + period;
        let mut tick = tokio::time::interval_at(first, period);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let snapshot = |status: &DownloadProgress| {
            SyncProgress::Downloading(DownloadProgress {
                received_bytes: received.load(Ordering::Relaxed),
                tracks: tracks.lock().unwrap().clone(),
                ..status.clone()
            })
        };
        loop {
            if reconnect.is_none() {
                while running.len() < parallel
                    && let Some((job, failures)) = queue.pop_front()
                {
                    running.push(async move {
                        let result = self
                            .run_job(client, &job, options.kbps, active, calibration, on_bytes)
                            .await;
                        (job, failures, result)
                    });
                }
            }
            if running.is_empty() && reconnect.is_none() {
                break;
            }
            let (job, failures, result) = tokio::select! {
                _ = tick.tick() => {
                    progress(snapshot(&status));
                    continue;
                }
                answered = async { reconnect.as_mut().unwrap().await }, if reconnect.is_some() => {
                    reconnect = None;
                    answered?;
                    tracing::info!("the server answers again; downloads resume");
                    status.waiting_for_server = false;
                    progress(snapshot(&status));
                    continue;
                }
                Some(done) = running.next(), if !running.is_empty() => done,
            };
            if let Err(e) = &result
                && e.is_network()
                && failures < NETWORK_RETRIES
            {
                tracing::info!("a download's connection failed; waiting for the server: {e}");
                queue.push_front((job, failures + 1));
                if reconnect.is_none() {
                    reconnect = Some(Box::pin(wait_for_server(client)));
                    status.waiting_for_server = true;
                    progress(snapshot(&status));
                }
                continue;
            }
            let song = match job {
                Job::Song { song, .. } => Some(song),
                Job::Cover(..) => None,
            };
            if song.is_none() {
                status.covers_remaining -= 1;
            }
            match (song, result) {
                (_, Err(e)) if e.stops_downloads() => return Err(e),
                (None, Err(e)) => tracing::warn!("couldn't save a cover: {e}"),
                (None, Ok(done)) => status.saved_bytes += done.bytes,
                (Some(_), Ok(done)) => {
                    status.downloaded += 1;
                    status.saved_bytes += done.bytes;
                    if let Some(bytes) = done.replaced {
                        status.replaced += 1;
                        status.replaced_bytes += bytes;
                    }
                }
                (Some(song), Err(e)) => {
                    tracing::warn!(song = %song.title, "download skipped: {e}");
                    skipped.push((*song, e));
                    status.skipped = skipped.len();
                }
            }
        }
        if !options.convert {
            self.set_meta("last_file_sync", &now().to_string())?;
        }
        status.received_bytes = received.load(Ordering::Relaxed);
        let downloaded = status.downloaded;
        progress(SyncProgress::Downloading(status));
        Ok(FileReport {
            downloaded,
            skipped,
        })
    }

    async fn run_job(
        &self,
        client: &Client,
        job: &Job,
        kbps: u32,
        tracks: &Mutex<Vec<Option<TrackDownload>>>,
        calibration: &SizeCalibration,
        on_bytes: impl Fn(u64),
    ) -> Result<Downloaded> {
        match job {
            Job::Cover(id, size) => {
                let bytes = self.pin_cover(client, id, *size, on_bytes).await?;
                Ok(Downloaded {
                    bytes,
                    replaced: None,
                })
            }
            Job::Song { album_id, song } => {
                let slot = {
                    let mut tracks = tracks.lock().unwrap();
                    let slot = tracks.iter().position(Option::is_none).unwrap();
                    tracks[slot] = Some(TrackDownload {
                        title: song.title.clone(),
                        received_bytes: 0,
                        size: None,
                    });
                    slot
                };
                let opus = encoding(song, kbps).format == "opus";
                // The uncalibrated Opus estimate, to learn from once it's done.
                let opus_estimate = AtomicU64::new(0);
                let result = self
                    .download_song(client, album_id, song, kbps, |size, n| {
                        on_bytes(n);
                        let size = match size {
                            Some(DownloadSize::Estimated(e)) if opus => {
                                opus_estimate.store(e, Ordering::Relaxed);
                                Some(DownloadSize::Estimated(calibration.scale(e)))
                            }
                            size => size,
                        };
                        let mut tracks = tracks.lock().unwrap();
                        let track = tracks[slot].as_mut().unwrap();
                        track.size = size;
                        track.received_bytes += n;
                    })
                    .await;
                tracks.lock().unwrap()[slot] = None;
                let estimate = opus_estimate.load(Ordering::Relaxed);
                if let (Ok(done), true) = (&result, estimate > 0) {
                    calibration.record(done.bytes, estimate);
                }
                result
            }
        }
    }

    /// Makes the saved library match a complete listing of the server's.
    /// Files of songs that are gone or whose audio changed are deleted, as are
    /// covers no album uses anymore.
    pub fn apply_listing(
        &self,
        artists: &[Artist],
        albums: &[Album],
        mut songs: Vec<Song>,
    ) -> Result<Changes> {
        // The server lists a song's roles in no fixed order: kept in one, so
        // an unchanged song doesn't count as updated. Each role keeps the
        // server's order of its artists.
        for s in &mut songs {
            s.contributors
                .sort_by(|a, b| (&a.role, &a.sub_role).cmp(&(&b.role, &b.sub_role)));
        }
        let album_ids: HashSet<&str> = albums.iter().map(|a| a.id.as_str()).collect();
        // Each album's songs in order: disc, then track (the listing's order is
        // the server's, not the album's).
        let mut by_album: HashMap<&str, Vec<&Song>> = HashMap::new();
        for s in &songs {
            match s.album_id.as_deref().filter(|id| album_ids.contains(id)) {
                Some(id) => by_album.entry(id).or_default().push(s),
                None => tracing::warn!(song = %s.title, "song outside any album; not saved"),
            }
        }
        for list in by_album.values_mut() {
            list.sort_by_key(|s| (s.disc_number.unwrap_or(1), s.track.unwrap_or(0)));
        }

        let mut changes = Changes::default();
        let mut stale_files = Vec::new();
        let mut db = self.db();
        let tx = db.transaction()?;
        // Stars changed here that the server hasn't had yet, or got while it
        // was being listed, stay as they are (in the same transaction, so a
        // change made meanwhile can't slip by).
        let pending = pending_overlay(&tx)?;
        let mut stars = self.sent_stars().clone();
        stars.extend(pending);
        let old_songs: HashMap<String, String> = {
            let mut stmt = tx.prepare("SELECT id, json FROM song")?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        let old_files: HashMap<String, (String, String)> = {
            let mut stmt = tx.prepare("SELECT song_id, name, audio FROM file")?;
            stmt.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
                .collect::<rusqlite::Result<_>>()?
        };
        let old_covers: Vec<String> = {
            let mut stmt = tx.prepare("SELECT json FROM album")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            let mut covers = Vec::new();
            for json in rows {
                if let Some(c) = serde_json::from_str::<Album>(&json?)?.cover_art {
                    covers.push(c);
                }
            }
            covers
        };

        tx.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS listed (id TEXT PRIMARY KEY); DELETE FROM listed;",
        )?;
        {
            let mut album_upsert = tx.prepare(
                "INSERT INTO album (id, json, has_songs) VALUES (?1, ?2, 1)
                 ON CONFLICT (id) DO UPDATE SET json = excluded.json, has_songs = 1",
            )?;
            let mut song_upsert = tx.prepare(
                "INSERT INTO song (id, album_id, pos, json) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (id) DO UPDATE SET album_id = excluded.album_id,
                     pos = excluded.pos, json = excluded.json",
            )?;
            let mut listed = tx.prepare("INSERT OR IGNORE INTO listed (id) VALUES (?1)")?;
            let mut forget = tx.prepare("DELETE FROM file WHERE song_id = ?1")?;
            let mut record = tx.prepare("UPDATE file SET audio = ?2 WHERE song_id = ?1")?;
            for a in albums {
                let json = match overlaid(a, &stars, StarKind::Album, &a.id) {
                    Some(a) => serde_json::to_string(&a)?,
                    None => serde_json::to_string(a)?,
                };
                album_upsert.execute(params![a.id, json])?;
                for (pos, s) in by_album
                    .get(a.id.as_str())
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    let json = match overlaid(*s, &stars, StarKind::Song, &s.id) {
                        Some(s) => serde_json::to_string(&s)?,
                        None => serde_json::to_string(s)?,
                    };
                    match old_songs.get(&s.id) {
                        None => changes.added += 1,
                        Some(old) if *old != json => changes.updated += 1,
                        Some(_) => {}
                    }
                    song_upsert.execute(params![s.id, a.id, pos as i64, json])?;
                    listed.execute([&s.id])?;
                    if let Some((name, audio)) = old_files.get(&s.id) {
                        let key = audio_key(s);
                        if audio.is_empty() {
                            // Downloaded before keys were recorded: take it as current.
                            record.execute([&s.id, &key])?;
                        } else if *audio != key {
                            forget.execute([&s.id])?;
                            stale_files.push(name.clone());
                            changes.redownload += 1;
                        }
                    }
                }
            }
        }
        for (id, (name, _)) in &old_files {
            if !old_songs.contains_key(id) {
                continue;
            }
            let still: bool = tx
                .query_row("SELECT 1 FROM listed WHERE id = ?1", [id], |_| Ok(()))
                .optional()?
                .is_some();
            if !still {
                stale_files.push(name.clone());
            }
        }
        changes.removed = tx.execute(
            "DELETE FROM song WHERE id NOT IN (SELECT id FROM listed)",
            [],
        )?;
        tx.execute(
            "DELETE FROM file WHERE song_id NOT IN (SELECT id FROM song)",
            [],
        )?;
        tx.execute_batch("CREATE TEMP TABLE IF NOT EXISTS listed_album (id TEXT PRIMARY KEY); DELETE FROM listed_album;")?;
        {
            let mut listed = tx.prepare("INSERT OR IGNORE INTO listed_album (id) VALUES (?1)")?;
            for a in albums {
                listed.execute([&a.id])?;
            }
        }
        tx.execute_batch(
            "DELETE FROM album WHERE id NOT IN (SELECT id FROM listed_album);
             DELETE FROM listed; DELETE FROM listed_album;",
        )?;
        tx.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS listed_artist (id TEXT PRIMARY KEY); DELETE FROM listed_artist;",
        )?;
        {
            let mut artist_upsert = tx.prepare(
                "INSERT INTO artist (id, json) VALUES (?1, ?2)
                 ON CONFLICT (id) DO UPDATE SET json = excluded.json",
            )?;
            let mut listed = tx.prepare("INSERT OR IGNORE INTO listed_artist (id) VALUES (?1)")?;
            for artist in artists {
                let json = match overlaid(artist, &stars, StarKind::Artist, &artist.id) {
                    Some(a) => serde_json::to_string(&a)?,
                    None => serde_json::to_string(artist)?,
                };
                artist_upsert.execute(params![artist.id, json])?;
                listed.execute([&artist.id])?;
            }
        }
        tx.execute_batch(
            "DELETE FROM artist WHERE id NOT IN (SELECT id FROM listed_artist);
             DELETE FROM listed_artist;",
        )?;
        tx.execute(
            "INSERT INTO meta (key, value) VALUES ('last_metadata_sync', ?1)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            [now().to_string()],
        )?;
        tx.commit()?;
        drop(db);

        for name in stale_files {
            self.remove_file(&name);
        }
        let covers: HashSet<&str> = albums
            .iter()
            .filter_map(|a| a.cover_art.as_deref())
            .collect();
        for old in old_covers.iter().filter(|c| !covers.contains(c.as_str())) {
            for size in PINNED_COVER_SIZES {
                let path = self.covers.join(Self::cover_name(old, size));
                if path.is_file()
                    && let Err(e) = std::fs::remove_file(&path)
                {
                    tracing::warn!("couldn't delete {}: {e}", path.display());
                }
            }
        }
        Ok(changes)
    }

    /// Forgets downloads whose files are gone (deleted by hand).
    fn forget_all_missing(&self) -> Result<()> {
        let files: Vec<(String, String)> = {
            let db = self.db();
            let mut stmt = db.prepare("SELECT song_id, name FROM file")?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        for (song_id, name) in files {
            if !self.tracks.join(&name).is_file() {
                tracing::info!("{name} is gone; it will be downloaded again");
                self.db()
                    .execute("DELETE FROM file WHERE song_id = ?1", [&song_id])?;
            }
        }
        Ok(())
    }

    /// What's left to download, newest albums first: each album's cover (at
    /// each of [`PINNED_COVER_SIZES`] not kept yet) and its songs without a
    /// file; or, to convert, the songs kept at another quality. At most
    /// `limit` songs.
    fn jobs(&self, options: &SyncOptions) -> Result<Vec<Job>> {
        let limit = options.limit;
        let mut albums = self.albums()?;
        albums.sort_by(|a, b| b.created.cmp(&a.created));
        let db = self.db();
        let mut kept = db.prepare(
            "SELECT song.json, file.format, file.kbps FROM song
             JOIN file ON file.song_id = song.id
             WHERE song.album_id = ?1 ORDER BY song.pos",
        )?;
        let mut missing = db.prepare(
            "SELECT song.json FROM song LEFT JOIN file ON file.song_id = song.id
             WHERE song.album_id = ?1 AND file.song_id IS NULL ORDER BY song.pos",
        )?;
        let (mut jobs, mut songs) = (Vec::new(), 0);
        if options.convert {
            for a in &albums {
                let rows = kept.query_map([&a.id], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, u32>(2)?,
                    ))
                })?;
                for row in rows {
                    if limit.is_some_and(|l| songs >= l) {
                        return Ok(jobs);
                    }
                    let (json, format, kbps) = row?;
                    let song: Song = serde_json::from_str(&json)?;
                    if !is_at_quality(&song, &format, kbps, options.kbps) {
                        jobs.push(Job::Song {
                            album_id: a.id.clone(),
                            song: Box::new(song),
                        });
                        songs += 1;
                    }
                }
            }
            return Ok(jobs);
        }
        let mut queued_covers = HashSet::new();
        for a in &albums {
            if limit.is_some_and(|l| songs >= l) {
                break;
            }
            if let Some(cover) = &a.cover_art
                && queued_covers.insert(cover.clone())
            {
                for size in PINNED_COVER_SIZES {
                    if !self.covers.join(Self::cover_name(cover, size)).is_file() {
                        jobs.push(Job::Cover(cover.clone(), size));
                    }
                }
            }
            for json in missing.query_map([&a.id], |r| r.get::<_, String>(0))? {
                if limit.is_some_and(|l| songs >= l) {
                    break;
                }
                let song: Song = serde_json::from_str(&json?)?;
                jobs.push(Job::Song {
                    album_id: a.id.clone(),
                    song: Box::new(song),
                });
                songs += 1;
            }
        }
        Ok(jobs)
    }

    /// Albums with every song downloaded (as far as the database knows: a file
    /// deleted by hand is noticed when it's next played or synced).
    pub fn saved_albums(&self) -> Result<std::collections::HashSet<String>> {
        let db = self.db();
        let mut stmt = db.prepare(
            "SELECT song.album_id FROM song LEFT JOIN file ON file.song_id = song.id
             GROUP BY song.album_id HAVING count(file.song_id) = count(*)",
        )?;
        let ids = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    /// Starts from the Opus files at `kbps` already downloaded.
    fn size_calibration(&self, kbps: u32) -> Result<SizeCalibration> {
        let (actual, seconds): (i64, i64) = self.db().query_row(
            "SELECT coalesce(sum(file.bytes), 0),
                    coalesce(sum(json_extract(song.json, '$.duration')), 0)
             FROM file JOIN song ON song.id = file.song_id
             WHERE file.format = 'opus' AND file.kbps = ?1
               AND json_extract(song.json, '$.duration') > 0",
            [kbps],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let estimated = (seconds.max(0) as u64) * 125 * u64::from(kbps);
        Ok(SizeCalibration::new(actual.max(0) as u64, estimated))
    }

    /// Every saved song with its file, if it's downloaded. The rows are parsed
    /// after the database is let go, so as not to hold up the UI's reads.
    fn songs_and_files(&self) -> Result<Vec<(Song, Option<KeptFile>)>> {
        let rows = {
            let db = self.db();
            let mut stmt = db.prepare(
                "SELECT song.json, file.format, file.kbps, file.bytes
                 FROM song LEFT JOIN file ON file.song_id = song.id",
            )?;
            stmt.query_map([], |r| {
                let file = match r.get::<_, Option<String>>(1)? {
                    Some(format) => Some(KeptFile {
                        format,
                        kbps: r.get(2)?,
                        bytes: r.get::<_, i64>(3)?.max(0) as u64,
                    }),
                    None => None,
                };
                Ok((r.get::<_, String>(0)?, file))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        rows.into_iter()
            .map(|(json, file)| Ok((serde_json::from_str(&json)?, file)))
            .collect()
    }

    /// The offline library's size and state. Reads every song and lists the
    /// covers: call off the UI thread.
    pub fn usage(&self, kbps: u32) -> Result<Usage> {
        // A restored database can still list media excluded from the backup.
        self.forget_all_missing()?;
        let mut usage = Usage {
            last_file_sync: self.last_file_sync(),
            metadata_synced: self.metadata_synced(),
            ..Usage::default()
        };
        {
            let db = self.db();
            let (songs, offline, bytes): (i64, i64, i64) = db.query_row(
                "SELECT (SELECT count(*) FROM song), count(*), coalesce(sum(bytes), 0)
                 FROM file WHERE song_id IN (SELECT id FROM song)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            usage.songs = songs as usize;
            usage.offline = offline as usize;
            usage.bytes = bytes as u64;
        }
        let songs = self.songs_and_files()?;
        for (song, file) in &songs {
            if file.is_none() {
                usage.remaining +=
                    estimated_media_bytes(song, &encoding(song, kbps), kbps).unwrap_or_default();
            }
        }
        usage.qualities = at_qualities(&songs);
        let mut saved = HashSet::new();
        for entry in std::fs::read_dir(&self.covers)?.flatten() {
            if entry.file_name() != crate::CACHE_TAG_NAME {
                let bytes = entry.metadata().map_or(0, |m| m.len());
                usage.bytes += bytes;
                for q in &mut usage.qualities {
                    q.bytes += bytes;
                }
                saved.insert(entry.file_name().to_string_lossy().into_owned());
            }
        }
        let covers: HashSet<String> = self
            .albums()?
            .into_iter()
            .filter_map(|a| a.cover_art)
            .collect();
        usage.covers_missing = covers
            .iter()
            .filter(|id| {
                PINNED_COVER_SIZES
                    .iter()
                    .any(|&size| !saved.contains(&Self::cover_name(id, size)))
            })
            .count();
        Ok(usage)
    }
}

struct KeptFile {
    format: String,
    kbps: u32,
    bytes: u64,
}

/// The songs at each of [`BITRATES`]: files already at it count as they are,
/// the rest as estimated, corrected by how the Opus files here turned out.
fn at_qualities(songs: &[(Song, Option<KeptFile>)]) -> Vec<AtQuality> {
    let (mut actual, mut estimated) = (0, 0);
    for (song, file) in songs {
        if let (Some(file), Some(secs)) = (file, song.duration)
            && file.format == "opus"
            && secs > 0
        {
            actual += file.bytes;
            estimated += u64::from(secs) * 125 * u64::from(file.kbps);
        }
    }
    let calibration = SizeCalibration::new(actual, estimated);
    BITRATES
        .iter()
        .map(|&kbps| {
            let (mut bytes, mut outdated) = (0, 0);
            for (song, file) in songs {
                match file {
                    Some(f) if is_at_quality(song, &f.format, f.kbps, kbps) => {
                        bytes += f.bytes;
                        continue;
                    }
                    Some(_) => outdated += 1,
                    None => {}
                }
                let enc = encoding(song, kbps);
                let estimate = estimated_media_bytes(song, &enc, kbps).unwrap_or_default();
                bytes += if enc.format == "opus" {
                    calibration.scale(estimate)
                } else {
                    estimate
                };
            }
            AtQuality {
                kbps,
                bytes,
                outdated,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{offline_count, temp_store};

    fn album(id: &str, created: &str, songs: u32) -> Album {
        serde_json::from_value(serde_json::json!({
            "id": id, "name": format!("Album {id}"), "coverArt": format!("al-{id}"),
            "created": created, "songCount": songs,
        }))
        .unwrap()
    }

    fn song(id: &str, album: &str, track: u32, title: &str, duration: u32) -> Song {
        serde_json::from_value(serde_json::json!({
            "id": id, "title": title, "albumId": album, "track": track,
            "suffix": "flac", "bitRate": 900, "duration": duration, "size": 30_000_000,
        }))
        .unwrap()
    }

    /// Pretends `song` was downloaded as it is now.
    fn fake_file(store: &Store, song: &Song) {
        let name = format!("{}.opus", song.id);
        std::fs::write(store.tracks.join(&name), b"OggS").unwrap();
        store
            .db()
            .execute(
                "INSERT INTO file VALUES (?1, ?2, 'opus', 128, 4, 0, ?3)",
                params![song.id, name, audio_key(song)],
            )
            .unwrap();
    }

    fn titles(store: &Store, album: &str) -> Vec<String> {
        let a = store.album(album).unwrap().unwrap();
        a.song.into_iter().map(|s| s.title).collect()
    }

    #[test]
    fn estimates_progress_for_opus_without_a_content_length() {
        let song = song("s", "a", 1, "Test song", 60);
        let format = encoding(&song, 128);
        let total = estimated_media_bytes(&song, &format, 128).unwrap();
        assert_eq!(total, 960_000);
        let mut track = TrackDownload {
            title: song.title,
            received_bytes: total / 2,
            size: Some(DownloadSize::Estimated(total)),
        };
        assert_eq!(track.percent(), Some(50.0));
        // Past the estimate, it keeps creeping towards 100 without reaching it.
        let mut last = 0.0;
        for received in [total * 9 / 10, total, total * 11 / 10, total * 13 / 10] {
            track.received_bytes = received;
            let pct = track.percent().unwrap();
            assert!(pct > last && pct < 100.0, "{received}: {pct}");
            last = pct;
        }
        track.received_bytes = total * 10;
        assert_eq!(track.percent(), Some(99.0));
        track.received_bytes = total + 1;
        track.size = Some(DownloadSize::Known(total + 1));
        assert_eq!(track.percent(), Some(100.0));
        track.size = None;
        assert_eq!(track.percent(), None);
    }

    #[test]
    fn calibrates_opus_estimates_from_downloaded_files() {
        let (store, dir) = temp_store("sync-calibration");
        store
            .apply_listing(
                &[],
                &[album("a", "2024", 1)],
                vec![song("a1", "a", 1, "One", 100)],
            )
            .unwrap();
        // Too little history: estimates are taken as they are.
        let calibration = store.size_calibration(128).unwrap();
        assert_eq!(calibration.scale(1_000_000), 1_000_000);
        // 100 s at 128 kbps is estimated at 1.6 MB; the file came out 10% bigger.
        store
            .db()
            .execute(
                "INSERT INTO file VALUES ('a1', 'a1.opus', 'opus', 128, 1760000, 0, '')",
                [],
            )
            .unwrap();
        let calibration = store.size_calibration(128).unwrap();
        assert_eq!(calibration.scale(1_000_000), 1_100_000);
        assert_eq!(
            store.size_calibration(96).unwrap().scale(1_000_000),
            1_000_000
        );
        // And it learns from what this sync downloads.
        calibration.record(1_000_000, 1_600_000);
        assert_eq!(calibration.scale(1_000_000), 862_500);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn roles_listed_in_another_order_are_no_change() {
        let (store, dir) = temp_store("sync-role-order");
        let albums = [album("a", "2024", 1)];
        let credited = |roles: [(&str, &str); 3]| -> Song {
            let mut s = song("a1", "a", 1, "First", 100);
            s.contributors = roles
                .iter()
                .map(|(role, artist)| {
                    serde_json::from_value(serde_json::json!({
                        "role": role, "artist": { "id": artist, "name": artist },
                    }))
                    .unwrap()
                })
                .collect();
            s
        };
        let first = credited([("producer", "p"), ("remixer", "r2"), ("remixer", "r1")]);
        let again = credited([("remixer", "r2"), ("remixer", "r1"), ("producer", "p")]);
        store.apply_listing(&[], &albums, vec![first]).unwrap();
        let changes = store.apply_listing(&[], &albums, vec![again]).unwrap();
        assert_eq!(changes, Changes::default());
        // Artists sharing a role stay in the server's order.
        let swapped = credited([("producer", "p"), ("remixer", "r1"), ("remixer", "r2")]);
        let changes = store.apply_listing(&[], &albums, vec![swapped]).unwrap();
        assert_eq!(changes.updated, 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn listing_adds_updates_and_removes() {
        let (store, dir) = temp_store("sync-listing");
        let albums = [album("a", "2024", 2), album("b", "2025", 1)];
        let songs = vec![
            song("a2", "a", 2, "Second", 200),
            song("a1", "a", 1, "First", 100),
            song("b1", "b", 1, "Only", 300),
        ];
        assert!(!store.metadata_synced());
        let changes = store.apply_listing(&[], &albums, songs.clone()).unwrap();
        assert!(store.metadata_synced());
        assert_eq!(
            changes,
            Changes {
                added: 3,
                ..Changes::default()
            }
        );
        // In track order, not listing order.
        assert_eq!(titles(&store, "a"), ["First", "Second"]);
        for s in &songs {
            fake_file(&store, s);
        }
        for size in PINNED_COVER_SIZES {
            std::fs::write(store.covers.join(format!("al-b-{size}")), b"x").unwrap();
        }

        // A tag fixed, an audio change, and album b gone.
        let mut fixed = song("a1", "a", 1, "First (fixed)", 100);
        let mut remastered = song("a2", "a", 2, "Second", 200);
        remastered.duration = Some(201);
        fixed.year = Some(1999);
        let changes = store
            .apply_listing(&[], &albums[..1], vec![fixed, remastered])
            .unwrap();
        assert_eq!(
            changes,
            Changes {
                added: 0,
                updated: 2,
                removed: 1,
                redownload: 1
            }
        );
        assert_eq!(titles(&store, "a"), ["First (fixed)", "Second"]);
        // The tag fix keeps its file; the changed audio and the removed song lose theirs.
        assert!(store.tracks.join("a1.opus").exists());
        assert!(!store.tracks.join("a2.opus").exists());
        assert!(!store.tracks.join("b1.opus").exists());
        assert_eq!(store.album("b").unwrap(), None);
        for size in PINNED_COVER_SIZES {
            assert!(!store.covers.join(format!("al-b-{size}")).exists());
        }
        assert_eq!(offline_count(&store, "a"), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// How a [`flaky_server`] answers a song's stream requests.
    #[derive(Clone, Copy)]
    enum Flake {
        /// The first breaks off partway (the connection closes).
        Cut,
        /// Every one is empty, as when the server can't convert the song.
        Empty,
        /// The first sends a little, then nothing (a connection a suspend cut).
        Stall,
        /// Every one breaks off.
        Always,
        /// The first breaks off, and the server is gone from then on.
        Vanish,
    }

    /// A server for file syncs whose song downloads go wrong as `flake`
    /// says for each song id (whole otherwise, 1000 bytes); it answers pings
    /// and covers. Counts requests by song id, and pings.
    async fn flaky_server(
        flake: fn(&str) -> Option<Flake>,
    ) -> (String, std::sync::Arc<Mutex<HashMap<String, usize>>>) {
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(HashMap::new()));
        let counts = Arc::clone(&seen);
        let gone = Arc::new(tokio::sync::Notify::new());
        tokio::spawn(async move {
            loop {
                let (mut conn, _) = tokio::select! {
                    accepted = listener.accept() => accepted.unwrap(),
                    // Dropping the listener refuses everything after.
                    _ = gone.notified() => return,
                };
                let (counts, gone) = (Arc::clone(&counts), Arc::clone(&gone));
                tokio::spawn(async move {
                    let mut buf = vec![0; 4096];
                    let n = conn.read(&mut buf).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let path = head.split(' ').nth(1).unwrap_or_default().to_owned();
                    let endpoint = path
                        .strip_prefix("/rest/")
                        .and_then(|p| p.split('?').next())
                        .unwrap_or_default();
                    let id = path
                        .split(['?', '&'])
                        .find_map(|p| p.strip_prefix("id="))
                        .unwrap_or_default()
                        .to_owned();
                    let (kind, body) = match endpoint {
                        "ping" => {
                            *counts.lock().unwrap().entry("ping".into()).or_default() += 1;
                            let ok = r#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#;
                            ("application/json", ok.as_bytes().to_vec())
                        }
                        "stream" if matches!(flake(&id), Some(Flake::Empty)) => {
                            ("audio/ogg", Vec::new())
                        }
                        "stream" => ("audio/ogg", vec![b'x'; 1000]),
                        _ => ("image/jpeg", b"cover".to_vec()),
                    };
                    let head = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        body.len()
                    );
                    if endpoint == "stream" {
                        let asked = {
                            let mut c = counts.lock().unwrap();
                            let n = c.entry(id.clone()).or_default();
                            *n += 1;
                            *n
                        };
                        let broken = match flake(&id) {
                            Some(Flake::Always) => Some(false),
                            Some(Flake::Cut | Flake::Vanish) if asked == 1 => Some(false),
                            Some(Flake::Stall) if asked == 1 => Some(true),
                            _ => None,
                        };
                        if let Some(stall) = broken {
                            let _ = conn.write_all(head.as_bytes()).await;
                            let _ = conn.write_all(&body[..100]).await;
                            if matches!(flake(&id), Some(Flake::Vanish)) {
                                gone.notify_one();
                            }
                            if stall {
                                tokio::time::sleep(Duration::from_secs(30)).await;
                            }
                            return;
                        }
                    }
                    let _ = conn.write_all(head.as_bytes()).await;
                    let _ = conn.write_all(&body).await;
                });
            }
        });
        (url, seen)
    }

    fn flaky_client(url: String) -> Client {
        Client::new(subsonic::Credentials {
            server: url,
            username: "u".into(),
            password: "p".into(),
        })
        .unwrap()
    }

    fn limited(limit: Option<usize>) -> SyncOptions {
        SyncOptions {
            limit,
            ..sync_options()
        }
    }

    fn sync_options() -> SyncOptions {
        SyncOptions {
            kbps: 128,
            limit: None,
            parallel: 2,
            convert: false,
        }
    }

    #[tokio::test]
    async fn downloads_cut_off_are_tried_again_once_the_server_answers() {
        let (url, seen) = flaky_server(|id| match id {
            "cut" => Some(Flake::Cut),
            "stall" => Some(Flake::Stall),
            "always" => Some(Flake::Always),
            _ => None,
        })
        .await;
        let (store, dir) = temp_store("sync-flaky");
        let songs = vec![
            song("cut", "a", 1, "Cut", 60),
            song("stall", "a", 2, "Stall", 60),
            song("always", "a", 3, "Always", 60),
            song("fine", "a", 4, "Fine", 60),
        ];
        store
            .apply_listing(&[], &[album("a", "2024", 4)], songs)
            .unwrap();
        let mut waited = false;
        let report = store
            .sync_files(&flaky_client(url), &sync_options(), |p| {
                if let SyncProgress::Downloading(p) = p {
                    waited |= p.waiting_for_server;
                }
            })
            .await
            .unwrap();

        // Cut off and stalled songs download on their next try; one that's
        // always cut off is skipped once it has had its tries.
        assert_eq!(report.downloaded, 3);
        assert_eq!(report.skipped.len(), 1);
        let (song, e) = &report.skipped[0];
        assert_eq!(song.id, "always");
        assert!(e.is_network(), "{e}");
        for id in ["cut", "stall", "fine"] {
            let bytes = std::fs::metadata(store.tracks.join(format!("{id}.opus"))).unwrap();
            assert_eq!(bytes.len(), 1000, "{id}");
        }
        let seen = seen.lock().unwrap();
        assert_eq!((seen["cut"], seen["stall"], seen["fine"]), (2, 2, 1));
        assert_eq!(seen["always"], NETWORK_RETRIES as usize + 1);
        // Each retry waited for the server to answer first.
        assert!(seen["ping"] >= 1);
        // At least the stall (300 ms) was long enough to be reported.
        assert!(waited);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn an_empty_download_is_not_kept() {
        let (url, _) = flaky_server(|id| (id == "empty").then_some(Flake::Empty)).await;
        let (store, dir) = temp_store("sync-empty");
        let songs = vec![
            song("empty", "a", 1, "Empty", 60),
            song("fine", "a", 2, "Fine", 60),
        ];
        store
            .apply_listing(&[], &[album("a", "2024", 2)], songs)
            .unwrap();
        let report = store
            .sync_files(&flaky_client(url), &sync_options(), |_| {})
            .await
            .unwrap();
        assert_eq!(report.downloaded, 1);
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(store.local_uri("empty"), None);
        assert!(!store.tracks.join("empty.opus").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn converts_songs_kept_at_another_quality() {
        let (url, seen) = flaky_server(|id| (id == "cut").then_some(Flake::Always)).await;
        let (store, dir) = temp_store("sync-convert");
        let mut mp3 = song("mp3", "a", 4, "Mp3", 60);
        mp3.suffix = Some("mp3".into());
        mp3.bit_rate = Some(160);
        let songs = vec![
            song("old", "a", 1, "Old", 60),
            song("cut", "a", 2, "Cut", 60),
            song("short", "a", 3, "Short", 60),
            mp3.clone(),
            song("new", "a", 5, "New", 60),
        ];
        store
            .apply_listing(&[], &[album("a", "2024", 5)], songs.clone())
            .unwrap();
        // The server sends 1,000 bytes a song: likely for `old`, not `short`.
        for (song, bytes) in [(&songs[0], 1200), (&songs[1], 1200), (&songs[2], 90_000)] {
            fake_file(&store, song);
            let set = "UPDATE file SET bytes = ?2 WHERE song_id = ?1";
            store.db().execute(set, params![song.id, bytes]).unwrap();
        }
        std::fs::write(store.tracks.join("mp3.mp3"), b"ID3").unwrap();
        store
            .db()
            .execute(
                "INSERT INTO file VALUES ('mp3', 'mp3.mp3', 'raw', 160, 2000, 0, ?1)",
                [audio_key(&mp3)],
            )
            .unwrap();
        let outdated = |kbps| {
            let usage = store.usage(128).unwrap();
            let at = usage.qualities.iter().find(|q| q.kbps == kbps);
            at.unwrap().outdated
        };
        // The MP3 is kept as it is from 160 kbps up.
        assert_eq!([96, 128, 160, 192].map(outdated), [4, 1, 3, 3]);

        // A plain sync leaves them be, whatever the quality.
        let client = flaky_client(url);
        let mut options = SyncOptions {
            kbps: 96,
            ..sync_options()
        };
        let report = store.sync_files(&client, &options, |_| {}).await.unwrap();
        assert_eq!(report.downloaded, 1);
        assert_eq!(outdated(96), 4);

        // Converting leaves what's missing to a sync.
        store
            .db()
            .execute("DELETE FROM file WHERE song_id = 'new'", [])
            .unwrap();
        options.convert = true;
        let mut last = DownloadProgress::default();
        let report = store
            .sync_files(&client, &options, |p| {
                if let SyncProgress::Downloading(p) = p {
                    last = p;
                }
            })
            .await
            .unwrap();
        assert_eq!((report.downloaded, report.skipped.len()), (2, 2));
        assert_eq!((last.replaced, last.replaced_bytes), (2, 3200));
        assert_eq!(outdated(96), 2);
        let len = |name: &str| std::fs::metadata(store.tracks.join(name)).map(|m| m.len());
        assert_eq!(len("old.opus").unwrap(), 1000);
        // A song whose format changed leaves no second file behind.
        assert_eq!(len("mp3.opus").unwrap(), 1000);
        assert!(len("mp3.mp3").is_err());
        // Replacements that failed or came out far too small change nothing.
        assert_eq!(len("cut.opus").unwrap(), 4);
        assert_eq!(len("short.opus").unwrap(), 4);
        let seen = seen.lock().unwrap();
        assert_eq!((seen["old"], seen["new"]), (1, 1));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sizes_the_library_at_each_quality() {
        let (store, dir) = temp_store("sync-qualities");
        let songs = vec![
            song("a1", "a", 1, "One", 100),
            song("a2", "a", 2, "Two", 100),
        ];
        store
            .apply_listing(&[], &[album("a", "2024", 2)], songs)
            .unwrap();
        // 10% bigger than estimated, as the other song is then expected to be.
        store
            .db()
            .execute(
                "INSERT INTO file VALUES ('a1', 'a1.opus', 'opus', 128, 1760000, 0, '')",
                [],
            )
            .unwrap();
        std::fs::write(store.tracks.join("a1.opus"), b"OggS").unwrap();
        let usage = store.usage(128).unwrap();
        let sizes: Vec<_> = usage.qualities.iter().map(|q| (q.kbps, q.bytes)).collect();
        assert_eq!(
            sizes,
            [
                (96, 2_640_000),
                (128, 3_520_000),
                (160, 4_400_000),
                (192, 5_280_000)
            ]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_sync_stops_if_the_server_never_answers_again() {
        let (url, seen) = flaky_server(|id| (id == "s1").then_some(Flake::Vanish)).await;
        let (store, dir) = temp_store("sync-vanish");
        store
            .apply_listing(
                &[],
                &[album("a", "2024", 1)],
                vec![song("s1", "a", 1, "S1", 60)],
            )
            .unwrap();
        let started = tokio::time::Instant::now();
        let e = store
            .sync_files(&flaky_client(url), &sync_options(), |_| {})
            .await
            .unwrap_err();
        assert!(e.is_network(), "{e}");
        assert!(started.elapsed() >= RECONNECT_GIVE_UP);
        assert_eq!(seen.lock().unwrap()["s1"], 1);
        assert_eq!(offline_count(&store, "a"), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn downloads_newest_albums_first_up_to_the_limit() {
        let (store, dir) = temp_store("sync-jobs");
        let albums = [album("old", "2020", 2), album("new", "2025", 2)];
        let songs = vec![
            song("o1", "old", 1, "o1", 60),
            song("o2", "old", 2, "o2", 60),
            song("n1", "new", 1, "n1", 60),
            song("n2", "new", 2, "n2", 60),
        ];
        store.apply_listing(&[], &albums, songs.clone()).unwrap();
        fake_file(&store, &songs[2]);
        let names = |jobs: Vec<Job>| -> Vec<String> {
            jobs.into_iter()
                .map(|j| match j {
                    Job::Cover(c, size) => format!("{c}@{size}"),
                    Job::Song { song, .. } => song.id,
                })
                .collect()
        };
        assert_eq!(
            names(store.jobs(&limited(None)).unwrap()),
            [
                "al-new@600",
                "al-new@1200",
                "n2",
                "al-old@600",
                "al-old@1200",
                "o1",
                "o2"
            ]
        );
        assert_eq!(
            names(store.jobs(&limited(Some(2))).unwrap()),
            [
                "al-new@600",
                "al-new@1200",
                "n2",
                "al-old@600",
                "al-old@1200",
                "o1"
            ]
        );
        // A library synced before the large cover was kept gets only that one.
        std::fs::write(store.covers.join("al-new-600"), b"x").unwrap();
        assert_eq!(
            names(store.jobs(&limited(Some(1))).unwrap()),
            ["al-new@1200", "n2"]
        );
        std::fs::remove_file(store.covers.join("al-new-600")).unwrap();

        assert!(store.saved_albums().unwrap().is_empty());
        fake_file(&store, &songs[3]);
        assert_eq!(
            store.saved_albums().unwrap(),
            std::collections::HashSet::from(["new".to_owned()])
        );
        store
            .db()
            .execute("DELETE FROM file WHERE song_id = 'n2'", [])
            .unwrap();

        let usage = store.usage(128).unwrap();
        assert_eq!((usage.songs, usage.offline, usage.bytes), (4, 1, 4));
        // Three minutes of Opus at 128 kbps.
        assert_eq!(usage.remaining, 180 * 128 * 125);
        assert_eq!(usage.last_file_sync, None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn usage_counts_covers_missing_any_pinned_size() {
        let (store, dir) = temp_store("sync-covers-missing");
        store
            .apply_listing(
                &[],
                &[album("a", "2024", 1), album("b", "2024", 1)],
                vec![song("a1", "a", 1, "a1", 60), song("b1", "b", 1, "b1", 60)],
            )
            .unwrap();
        assert_eq!(store.usage(128).unwrap().covers_missing, 2);
        for size in PINNED_COVER_SIZES {
            std::fs::write(store.covers.join(Store::cover_name("al-a", size)), b"x").unwrap();
        }
        // Only one size of b's: still missing.
        std::fs::write(store.covers.join(Store::cover_name("al-b", 600)), b"x").unwrap();
        assert_eq!(store.usage(128).unwrap().covers_missing, 1);
        std::fs::write(store.covers.join(Store::cover_name("al-b", 1200)), b"x").unwrap();
        assert_eq!(store.usage(128).unwrap().covers_missing, 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn removing_downloads_keeps_the_library() {
        let (store, dir) = temp_store("sync-remove");
        let songs = vec![song("a1", "a", 1, "a1", 60), song("a2", "a", 2, "a2", 60)];
        store
            .apply_listing(&[], &[album("a", "2024", 2)], songs.clone())
            .unwrap();
        fake_file(&store, &songs[0]);
        fake_file(&store, &songs[1]);
        std::fs::write(store.covers.join("a-600"), b"cover").unwrap();
        std::fs::write(store.cover_cache.join("b-300"), b"cached").unwrap();
        store.set_meta("last_file_sync", "1000").unwrap();
        assert_eq!(store.usage(128).unwrap().offline, 2);
        assert!(store.has_downloads().unwrap());

        store.remove_downloads().unwrap();
        assert!(
            !store.has_downloads().unwrap(),
            "nothing left to keep current"
        );
        let usage = store.usage(128).unwrap();
        assert_eq!((usage.songs, usage.offline, usage.bytes), (2, 0, 0));
        assert_eq!(usage.last_file_sync, None);
        assert_eq!(store.local_uri("a1"), None);
        assert_eq!(titles(&store, "a").len(), 2, "the album's songs stay");
        for media in ["tracks", "covers"] {
            let left: Vec<_> = std::fs::read_dir(dir.join(media))
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            assert_eq!(left, [crate::CACHE_TAG_NAME], "{media}");
        }
        // The cover cache is separate.
        assert_eq!(store.cover_cache_bytes(), 6);
        store.trim_cover_cache(0).unwrap();
        assert_eq!(store.cover_cache_bytes(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn restored_library_queues_missing_media() {
        let (store, dir) = temp_store("sync-missing");
        let songs = vec![song("a1", "a", 1, "a1", 60), song("a2", "a", 2, "a2", 60)];
        store
            .apply_listing(&[], &[album("a", "2024", 2)], songs.clone())
            .unwrap();
        fake_file(&store, &songs[0]);
        fake_file(&store, &songs[1]);
        drop(store);

        // Simulate a backup that kept the account database and cache tags.
        for media in ["tracks", "covers"] {
            let tag = dir.join(media).join(crate::CACHE_TAG_NAME);
            assert_eq!(std::fs::read_to_string(tag).unwrap(), crate::CACHE_TAG);
        }
        assert!(!dir.join(crate::CACHE_TAG_NAME).exists());
        for song in &songs {
            std::fs::remove_file(dir.join("tracks").join(format!("{}.opus", song.id))).unwrap();
        }
        let store = Store::open(&dir, &dir.join("cache")).unwrap();
        let usage = store.usage(128).unwrap();
        assert_eq!((usage.songs, usage.offline, usage.bytes), (2, 0, 0));
        let jobs: Vec<_> = store
            .jobs(&sync_options())
            .unwrap()
            .into_iter()
            .filter_map(|j| match j {
                Job::Song { song, .. } => Some(song.id),
                Job::Cover(..) => None,
            })
            .collect();
        assert_eq!(jobs, ["a1", "a2"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Syncs the real library's metadata, then its newest songs, two at a time.
    /// `scripts/with-env.sh cargo test -p library live_sync -- --ignored`
    #[tokio::test]
    #[ignore]
    async fn live_sync() {
        let client = Client::new(subsonic::Credentials {
            server: std::env::var("NYTRA_SERVER").unwrap(),
            username: std::env::var("NYTRA_USER").unwrap(),
            password: std::env::var("NYTRA_PASS").unwrap(),
        })
        .unwrap();
        let (store, dir) = temp_store("live-sync");
        let options = SyncOptions {
            kbps: 128,
            limit: Some(2),
            parallel: 2,
            convert: false,
        };
        let (mut listed, mut songs, mut saving) = (None, None, false);
        let meta = store
            .sync_metadata(&client, |p| match p {
                SyncProgress::AlbumsListed(albums) => listed = Some(albums.len()),
                SyncProgress::Songs { done, total } => songs = Some((done, total)),
                SyncProgress::Saving => saving = true,
                _ => {}
            })
            .await
            .unwrap();
        assert_eq!(listed, Some(meta.albums.len()));
        // The songs' progress ends at its total, and saving is announced.
        let (done, total) = songs.unwrap();
        assert!(done >= total && total > 0, "{done} of {total}");
        assert!(saving);
        // Metadata alone downloads nothing.
        let usage = store.usage(128).unwrap();
        println!("{:?}\n{usage:?}", meta.changes);
        assert_eq!(usage.songs, meta.changes.added);
        assert_eq!((usage.offline, usage.last_file_sync), (0, None));

        let mut last = None;
        let files = store
            .sync_files(&client, &options, |p| last = Some(p))
            .await
            .unwrap();
        assert!(files.skipped.is_empty(), "{:?}", files.skipped);
        assert_eq!(files.downloaded, 2);
        assert_eq!(
            last,
            Some(SyncProgress::Downloading(DownloadProgress {
                total: 2,
                downloaded: 2,
                saved_bytes: store.usage(128).unwrap().bytes,
                received_bytes: store.usage(128).unwrap().bytes,
                ..DownloadProgress::default()
            }))
        );
        let usage = store.usage(128).unwrap();
        assert_eq!(usage.offline, 2);
        assert!(usage.last_file_sync.is_some());
        // Lossless songs become Ogg Opus.
        let flac = store
            .db()
            .query_row(
                "SELECT file.name FROM file JOIN song ON song.id = file.song_id
                 WHERE file.format = 'opus' LIMIT 1",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .unwrap();
        if let Some(name) = flac {
            assert!(
                std::fs::read(store.tracks.join(name))
                    .unwrap()
                    .starts_with(b"OggS")
            );
        }
        // Nothing changed on the server since: metadata changes nothing, and
        // files carry on where they stopped.
        let again = store.sync_metadata(&client, |_| {}).await.unwrap();
        assert_eq!(again.changes, Changes::default());
        store.sync_files(&client, &options, |_| {}).await.unwrap();
        assert_eq!(store.usage(128).unwrap().offline, 4);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
