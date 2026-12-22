//! Minimal async client for the Subsonic / OpenSubsonic API as served by Navidrome.
//!
//! Every request is a `GET {server}/rest/{endpoint}` with auth params in the query
//! string. Responses are wrapped in `{"subsonic-response": {status, version, ...}}`;
//! [`Client::call`] unwraps that envelope and deserializes the payload field.

mod types;

pub use reqwest::Response;
pub use types::*;

use rand::distr::{Alphanumeric, SampleString};
use serde::de::DeserializeOwned;
use url::Url;

const API_VERSION: &str = "1.16.1";
const CLIENT_NAME: &str = "nytra";
/// Largest page `getAlbumList2` serves.
const PAGE: u32 = 500;
/// How long to wait for a connection before treating the server as unreachable.
/// Without it an unreachable host can hang a request for minutes.
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid server url: {0}")]
    Url(#[from] url::ParseError),
    /// Never carries the request URL: it holds the auth token.
    #[error("http error: {0}")]
    Http(reqwest::Error),
    #[error("malformed response: {0}")]
    Decode(#[from] serde_json::Error),
    #[error("server error {code}: {message}")]
    Api { code: u32, message: String },
    #[error("response missing field `{0}`")]
    MissingField(&'static str),
}

impl From<reqwest::Error> for Error {
    fn from(e: reqwest::Error) -> Self {
        Self::Http(e.without_url())
    }
}

impl Error {
    /// The server refused who we are (wrong or outdated credentials, or a login
    /// method it doesn't accept): asking again won't help, logging in will.
    pub fn is_auth(&self) -> bool {
        matches!(self, Self::Api { code: 40..=44, .. })
    }

    /// The server doesn't have what was asked for (Subsonic's error 70).
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::Api { code: 70, .. })
    }

    /// The server is busy and asked for fewer requests (HTTP 429): asking
    /// again later should work. Navidrome says so for artwork when more is
    /// asked for at once than it queues.
    pub fn is_throttled(&self) -> bool {
        matches!(self, Self::Http(e) if e.status() == Some(reqwest::StatusCode::TOO_MANY_REQUESTS))
    }

    /// The server couldn't be reached at all (offline, DNS, refused, timed out),
    /// as opposed to answering with an error.
    pub fn is_unreachable(&self) -> bool {
        matches!(self, Self::Http(e) if e.status().is_none() && (e.is_connect() || e.is_timeout() || e.is_request()))
    }

    /// The connection failed rather than the server answering with an error:
    /// it couldn't be reached, or a response broke off partway (e.g. across a
    /// suspend). The same request should work once the network is back.
    pub fn is_network(&self) -> bool {
        matches!(self, Self::Http(e) if e.status().is_none()
            && (e.is_connect() || e.is_timeout() || e.is_request() || e.is_body() || e.is_decode()))
    }

    /// A sentence for the person using the app (`Display` is for logs).
    pub fn describe(&self) -> String {
        match self {
            Self::Api { code, message } => match code {
                40 => "The server rejected the username or password.".into(),
                41..=44 => "The server doesn't accept this way of logging in.".into(),
                50 => "This account isn't allowed to do that.".into(),
                70 => {
                    "The server doesn't have it anymore. It may have been moved or deleted.".into()
                }
                20 | 30 => "The server's version isn't compatible with Nytra.".into(),
                _ => format!("The server said: {}", message.trim_end_matches('.')),
            },
            Self::Http(e) => match e.status() {
                Some(status) => format!("The server answered with HTTP {status}."),
                None if e.is_connect() || e.is_timeout() => {
                    "Couldn't reach the server. Check the address and your connection.".into()
                }
                None => format!("Network error: {e}"),
            },
            Self::Url(_) => "That server address isn't valid.".into(),
            Self::Decode(_) | Self::MissingField(_) => {
                "The server sent a response Nytra didn't understand.".into()
            }
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Checks a `{"subsonic-response": …}` envelope and returns its inner object,
/// or the server's error.
fn unwrap_envelope(mut body: serde_json::Value) -> Result<serde_json::Value> {
    let mut resp = body
        .get_mut("subsonic-response")
        .map(serde_json::Value::take)
        .ok_or(Error::MissingField("subsonic-response"))?;
    if resp.get("status").and_then(|s| s.as_str()) != Some("ok") {
        let err: ApiError = resp
            .get_mut("error")
            .map(|e| serde_json::from_value(e.take()))
            .transpose()?
            .unwrap_or_default();
        return Err(Error::Api {
            code: err.code,
            message: err.message,
        });
    }
    Ok(resp)
}

#[derive(Clone)]
pub struct Credentials {
    pub server: String,
    pub username: String,
    pub password: String,
}

/// Never prints the password.
impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("server", &self.server)
            .field("username", &self.username)
            .finish_non_exhaustive()
    }
}

/// A login that can be kept and restored without the password: Subsonic's
/// salted token `t = md5(password + salt)`. Equivalent to the password for this
/// server (keep it secret), but it doesn't reveal the password itself.
#[derive(Clone, PartialEq, Eq)]
pub struct SavedLogin {
    pub server: String,
    pub username: String,
    pub salt: String,
    pub token: String,
}

/// Never prints the token.
impl std::fmt::Debug for SavedLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SavedLogin")
            .field("server", &self.server)
            .field("username", &self.username)
            .finish_non_exhaustive()
    }
}

/// Cheap to clone; shares the underlying connection pool.
#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    base: Url,
    login: SavedLogin,
    /// Auth query params, computed once so media URLs are stable. Navidrome accepts a reused salt.
    auth: Vec<(&'static str, String)>,
}

/// Two clients are equal if they talk to the same server as the same identity.
impl PartialEq for Client {
    fn eq(&self, other: &Self) -> bool {
        self.base == other.base && self.auth == other.auth
    }
}

/// Never prints the token.
impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("login", &self.login)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Logs in with a password. Only its salted token is kept; the password
    /// itself is neither stored nor sent.
    pub fn new(creds: Credentials) -> Result<Self> {
        let salt = Alphanumeric.sample_string(&mut rand::rng(), 12);
        let token = format!("{:x}", md5::compute(format!("{}{salt}", creds.password)));
        Self::from_login(SavedLogin {
            server: creds.server.trim().trim_end_matches('/').to_owned(),
            username: creds.username,
            salt,
            token,
        })
    }

    /// Restores a client from a [`SavedLogin`] (no request is made).
    pub fn from_login(login: SavedLogin) -> Result<Self> {
        let mut base = Url::parse(&login.server)?;
        base.path_segments_mut()
            .map_err(|_| Error::Url(url::ParseError::RelativeUrlWithCannotBeABaseBase))?
            .push("rest");
        let auth = vec![
            ("u", login.username.clone()),
            ("t", login.token.clone()),
            ("s", login.salt.clone()),
            ("v", API_VERSION.into()),
            ("c", CLIENT_NAME.into()),
            ("f", "json".into()),
        ];
        Ok(Self {
            http: reqwest::Client::builder()
                .connect_timeout(CONNECT_TIMEOUT)
                // It would carry the login to wherever a request is redirected.
                .referer(false)
                .build()?,
            base,
            login,
            auth,
        })
    }

    /// What to keep to restore this client later.
    pub fn login(&self) -> &SavedLogin {
        &self.login
    }

    /// Builds an authenticated URL. Used directly for media endpoints
    /// (`stream`, `getCoverArt`) that are fetched by the player.
    pub fn url(&self, endpoint: &str, params: &[(&str, &str)]) -> Url {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .expect("base is hierarchical")
            .push(endpoint);
        {
            let mut q = url.query_pairs_mut();
            for (k, v) in &self.auth {
                q.append_pair(k, v);
            }
            for (k, v) in params {
                q.append_pair(k, v);
            }
        }
        url
    }

    /// Calls `endpoint` and deserializes the payload under `field`
    /// (e.g. `getAlbum` → `"album"`). Pass `None` for endpoints with no payload.
    pub async fn call<T: DeserializeOwned>(
        &self,
        endpoint: &str,
        field: Option<&'static str>,
        params: &[(&str, &str)],
    ) -> Result<T> {
        let body: serde_json::Value = self
            .http
            .get(self.url(endpoint, params))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let mut resp = unwrap_envelope(body)?;

        let payload = match field {
            Some(f) => resp
                .get_mut(f)
                .map(serde_json::Value::take)
                .ok_or(Error::MissingField(f))?,
            None => serde_json::Value::Null,
        };
        Ok(serde_json::from_value(payload)?)
    }

    /// Calls `endpoint` with `POST` (`application/x-www-form-urlencoded`), used
    /// for playlist mutations that can carry many `songId` parameters.
    pub async fn post<T: DeserializeOwned>(
        &self,
        endpoint: &str,
        field: Option<&'static str>,
        params: &[(&str, &str)],
    ) -> Result<T> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .expect("base is hierarchical")
            .push(endpoint);
        let mut form = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in &self.auth {
            form.append_pair(k, v);
        }
        for (k, v) in params {
            form.append_pair(k, v);
        }
        let body: serde_json::Value = self
            .http
            .post(url)
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(form.finish())
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let mut resp = unwrap_envelope(body)?;
        let payload = match field {
            Some(f) => resp
                .get_mut(f)
                .map(serde_json::Value::take)
                .ok_or(Error::MissingField(f))?,
            None => serde_json::Value::Null,
        };
        Ok(serde_json::from_value(payload)?)
    }

    // ---- Typed endpoints -------------------------------------------------

    pub async fn ping(&self) -> Result<()> {
        self.call::<serde_json::Value>("ping", None, &[])
            .await
            .map(drop)
    }

    pub async fn artists(&self) -> Result<Vec<Artist>> {
        let idx: ArtistsIndex = self.call("getArtists", Some("artists"), &[]).await?;
        Ok(idx.index.into_iter().flat_map(|i| i.artist).collect())
    }

    pub async fn artist(&self, id: &str) -> Result<ArtistWithAlbums> {
        self.call("getArtist", Some("artist"), &[("id", id)]).await
    }

    pub async fn album(&self, id: &str) -> Result<AlbumWithSongs> {
        self.call("getAlbum", Some("album"), &[("id", id)]).await
    }

    pub async fn playlists(&self) -> Result<Vec<Playlist>> {
        let list: PlaylistList = self.call("getPlaylists", Some("playlists"), &[]).await?;
        Ok(list.playlist)
    }

    pub async fn playlist(&self, id: &str) -> Result<PlaylistWithSongs> {
        self.call("getPlaylist", Some("playlist"), &[("id", id)])
            .await
    }

    /// Creates a new playlist on the server, optionally seeded with `song_ids`.
    pub async fn create_playlist(
        &self,
        name: &str,
        song_ids: &[String],
    ) -> Result<Option<PlaylistWithSongs>> {
        let mut params: Vec<(&str, &str)> = Vec::with_capacity(1 + song_ids.len());
        params.push(("name", name));
        for id in song_ids {
            params.push(("songId", id.as_str()));
        }
        match self
            .post::<PlaylistWithSongs>("createPlaylist", Some("playlist"), &params)
            .await
        {
            Ok(pl) => Ok(Some(pl)),
            Err(Error::MissingField("playlist")) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Replaces the entire track list of `playlist_id` with `song_ids` in order
    /// (Subsonic's `createPlaylist` with `playlistId`; used for reordering).
    pub async fn replace_playlist_songs(
        &self,
        playlist_id: &str,
        song_ids: &[String],
    ) -> Result<Option<PlaylistWithSongs>> {
        let mut params: Vec<(&str, &str)> = Vec::with_capacity(1 + song_ids.len());
        params.push(("playlistId", playlist_id));
        for id in song_ids {
            params.push(("songId", id.as_str()));
        }
        match self
            .post::<PlaylistWithSongs>("createPlaylist", Some("playlist"), &params)
            .await
        {
            Ok(pl) => Ok(Some(pl)),
            Err(Error::MissingField("playlist")) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Updates a playlist's metadata and/or adds or removes songs.
    pub async fn update_playlist(
        &self,
        playlist_id: &str,
        update: &PlaylistUpdate<'_>,
    ) -> Result<()> {
        let index_strings: Vec<String> = update
            .song_indices_to_remove
            .iter()
            .map(ToString::to_string)
            .collect();
        let mut params: Vec<(&str, &str)> = vec![("playlistId", playlist_id)];
        if let Some(name) = update.name {
            params.push(("name", name));
        }
        if let Some(comment) = update.comment {
            params.push(("comment", comment));
        }
        if let Some(public) = update.public {
            params.push(("public", if public { "true" } else { "false" }));
        }
        for id in update.song_ids_to_add {
            params.push(("songIdToAdd", id.as_str()));
        }
        for idx in &index_strings {
            params.push(("songIndexToRemove", idx.as_str()));
        }
        self.post::<serde_json::Value>("updatePlaylist", None, &params)
            .await
            .map(drop)
    }

    pub async fn delete_playlist(&self, id: &str) -> Result<()> {
        self.call::<serde_json::Value>("deletePlaylist", None, &[("id", id)])
            .await
            .map(drop)
    }

    pub async fn starred_songs(&self) -> Result<Vec<Song>> {
        let starred: Starred2 = self.call("getStarred2", Some("starred2"), &[]).await?;
        Ok(starred.song)
    }

    pub async fn album_list(
        &self,
        kind: AlbumListType,
        size: u32,
        offset: u32,
    ) -> Result<Vec<Album>> {
        let (size, offset) = (size.to_string(), offset.to_string());
        let list: AlbumList = self
            .call(
                "getAlbumList2",
                Some("albumList2"),
                &[
                    ("type", kind.as_str()),
                    ("size", &size),
                    ("offset", &offset),
                ],
            )
            .await?;
        Ok(list.album)
    }

    /// Roughly how many albums the library has, from a single request: the sum of
    /// every artist's album count. Albums credited to several album artists count
    /// once per artist (Navidrome), so this can run a little high — fine for a
    /// progress bar, not for exact totals.
    pub async fn album_count(&self) -> Result<usize> {
        Ok(self
            .artists()
            .await?
            .iter()
            .map(|a| a.album_count as usize)
            .sum())
    }

    /// Every album, fetched [`PAGE`] at a time. `progress` gets the number loaded
    /// so far after each page.
    pub async fn all_albums(&self, mut progress: impl FnMut(usize)) -> Result<Vec<Album>> {
        let mut all = Vec::new();
        loop {
            let page = self
                .album_list(AlbumListType::AlphabeticalByName, PAGE, all.len() as u32)
                .await?;
            let last = page.len() < PAGE as usize;
            all.extend(page);
            progress(all.len());
            if last {
                return Ok(all);
            }
        }
    }

    /// Every song, fetched [`PAGE`] at a time through `search3` with an empty
    /// query (Navidrome and other OpenSubsonic servers list everything for it).
    /// `progress` gets the number loaded so far after each page.
    pub async fn all_songs(&self, mut progress: impl FnMut(usize)) -> Result<Vec<Song>> {
        let mut all = Vec::new();
        loop {
            let offset = all.len().to_string();
            let page: SearchResult = self
                .call(
                    "search3",
                    Some("searchResult3"),
                    &[
                        ("query", ""),
                        ("songCount", &PAGE.to_string()),
                        ("songOffset", &offset),
                        ("artistCount", "0"),
                        ("albumCount", "0"),
                    ],
                )
                .await?;
            let last = page.song.len() < PAGE as usize;
            all.extend(page.song);
            progress(all.len());
            if last {
                return Ok(all);
            }
        }
    }

    /// Whether the server is scanning its library (its listings may be partial).
    pub async fn scan_status(&self) -> Result<ScanStatus> {
        self.call("getScanStatus", Some("scanStatus"), &[]).await
    }

    /// Tells the server that a song was played (`submission`), or is playing
    /// now, since `at` (Unix milliseconds).
    pub async fn scrobble(&self, song_id: &str, submission: bool, at: i64) -> Result<()> {
        let params = [
            ("id", song_id),
            ("submission", if submission { "true" } else { "false" }),
            ("time", &at.to_string()),
        ];
        self.call::<serde_json::Value>("scrobble", None, &params)
            .await
            .map(drop)
    }

    /// Stars (makes a favourite) or unstars a song, album or artist. Either
    /// way it's idempotent: starring something starred changes nothing.
    pub async fn set_starred(&self, kind: StarKind, id: &str, starred: bool) -> Result<()> {
        let endpoint = if starred { "star" } else { "unstar" };
        self.call::<serde_json::Value>(endpoint, None, &[(kind.param(), id)])
            .await
            .map(drop)
    }

    /// After a playback failure: asks the server what it makes of `stream_url`.
    /// Returns its complaint (a Subsonic error such as "not found", or an HTTP
    /// failure), or `None` if it serves media — then the problem lies elsewhere,
    /// e.g. decoding. Reads nothing of a media body.
    pub async fn check_stream(&self, stream_url: &str) -> Option<Error> {
        self.media(stream_url).await.err()
    }

    /// Requests a media URL (`stream`, `download`, `getCoverArt`) and returns
    /// the response once it is known to carry media: Subsonic reports failures
    /// as a JSON (or XML) document in place of the body, which becomes an error.
    pub async fn media(&self, url: &str) -> Result<Response> {
        let resp = self.http.get(url).send().await?.error_for_status()?;
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        if !(content_type.contains("json") || content_type.contains("xml")) {
            return Ok(resp);
        }
        let body: serde_json::Value = resp.json().await?;
        unwrap_envelope(body)?;
        Err(Error::MissingField("media"))
    }

    pub fn stream_url(&self, song_id: &str) -> Url {
        self.url("stream", &[("id", song_id)])
    }

    /// A stream of `song_id` transcoded by the server to `format` (one of its
    /// configured transcodings, e.g. `"opus"`, `"mp3"`; `"raw"` for the original
    /// file) at no more than `max_kbps`. Transcoded responses carry no
    /// Content-Length and can't be seeked; they are meant for downloading.
    pub fn transcoded_url(&self, song_id: &str, format: &str, max_kbps: u32) -> Url {
        self.url(
            "stream",
            &[
                ("id", song_id),
                ("format", format),
                ("maxBitRate", &max_kbps.to_string()),
            ],
        )
    }

    pub fn cover_art_url(&self, cover_id: &str, size: u32) -> Url {
        self.url(
            "getCoverArt",
            &[("id", cover_id), ("size", &size.to_string())],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> Client {
        Client::new(Credentials {
            server: "https://music.example.com/".into(),
            username: "alice".into(),
            password: "sesame".into(),
        })
        .unwrap()
    }

    #[test]
    fn builds_authenticated_url() {
        let url = client().stream_url("abc");
        assert_eq!(url.path(), "/rest/stream");
        let q: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(q["id"], "abc");
        assert_eq!(q["u"], "alice");
        let expected = format!("{:x}", md5::compute(format!("sesame{}", q["s"])));
        assert_eq!(q["t"], expected);
    }

    #[test]
    fn builds_transcoded_url() {
        let url = client().transcoded_url("abc", "opus", 128);
        assert_eq!(url.path(), "/rest/stream");
        let q: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(q["id"], "abc");
        assert_eq!(q["format"], "opus");
        assert_eq!(q["maxBitRate"], "128");
        assert!(q.contains_key("t"));
    }

    /// The server transcodes to Ogg Opus: checks the container and codec headers
    /// at the start of the body (Ogg page, then an `OpusHead` packet).
    /// `scripts/with-env.sh cargo test -p subsonic live_opus -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_opus_transcode() {
        let c = Client::new(Credentials {
            server: std::env::var("NYTRA_SERVER").unwrap(),
            username: std::env::var("NYTRA_USER").unwrap(),
            password: std::env::var("NYTRA_PASS").unwrap(),
        })
        .unwrap();
        let albums = c.album_list(AlbumListType::Newest, 1, 0).await.unwrap();
        let full = c.album(&albums[0].id).await.unwrap();
        let song = &full.song[0];
        println!(
            "source: {:?} {:?} kbps",
            song.suffix.as_deref(),
            song.bit_rate
        );
        let mut resp = c
            .http
            .get(c.transcoded_url(&song.id, "opus", 128))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        println!("content-type: {:?}", resp.headers().get("content-type"));
        let mut head = Vec::new();
        while head.len() < 64
            && let Some(chunk) = resp.chunk().await.unwrap()
        {
            head.extend_from_slice(&chunk);
        }
        assert!(
            head.starts_with(b"OggS"),
            "not Ogg: {:?}",
            &head[..head.len().min(16)]
        );
        assert!(
            head.windows(8).any(|w| w == b"OpusHead"),
            "Ogg but not Opus"
        );
    }

    #[test]
    fn restores_login_without_password() {
        let original = client();
        let restored = Client::from_login(original.login().clone()).unwrap();
        assert_eq!(restored, original);
        assert_eq!(restored.stream_url("x"), original.stream_url("x"));
        // The token never shows up in debug output.
        let shown = format!("{original:?}");
        assert!(!shown.contains(&original.login().token), "{shown}");
        assert_eq!(original.login().server, "https://music.example.com");
    }

    #[test]
    fn reads_failed_envelope() {
        let body = serde_json::json!({"subsonic-response": {"status": "failed",
            "error": {"code": 70, "message": "data not found"}}});
        let err = unwrap_envelope(body).unwrap_err();
        assert!(matches!(err, Error::Api { code: 70, .. }));
        assert!(
            err.describe()
                .starts_with("The server doesn't have it anymore")
        );
        let other = Error::Api {
            code: 0,
            message: "Boom.".into(),
        };
        assert_eq!(other.describe(), "The server said: Boom");
    }

    #[test]
    fn deserializes_playlists() {
        let empty: PlaylistList = serde_json::from_value(serde_json::json!({})).unwrap();
        assert!(empty.playlist.is_empty());

        let full: PlaylistWithSongs = serde_json::from_value(serde_json::json!({
            "id": "pl-1",
            "name": "Late Night",
            "comment": "Ambient & dub",
            "owner": "alice",
            "public": true,
            "songCount": 2,
            "duration": 420,
            "created": "2025-01-01T00:00:00Z",
            "changed": "2025-01-02T00:00:00Z",
            "coverArt": "pl-pl-1",
            "entry": [
                {"id": "s1", "title": "First"},
                {"id": "s2", "title": "Second", "duration": 210}
            ]
        }))
        .unwrap();
        assert_eq!(full.playlist.id, "pl-1");
        assert_eq!(full.playlist.name, "Late Night");
        assert_eq!(full.playlist.comment.as_deref(), Some("Ambient & dub"));
        assert_eq!(full.playlist.owner.as_deref(), Some("alice"));
        assert!(full.playlist.public);
        assert_eq!(full.playlist.song_count, 2);
        assert_eq!(full.playlist.duration, 420);
        assert_eq!(full.playlist.cover_art.as_deref(), Some("pl-pl-1"));
        assert_eq!(full.entry.len(), 2);
        assert_eq!(full.entry[0].id, "s1");
    }

    #[test]
    fn deserializes_replay_gain() {
        let song: Song = serde_json::from_value(serde_json::json!({
            "id": "s1",
            "title": "Loud",
            "replayGain": {
                "trackGain": -7.5,
                "albumGain": -6.25,
                "trackPeak": 0.98,
                "albumPeak": 1.0,
                "baseGain": 0.0,
                "fallbackGain": -4.0
            }
        }))
        .unwrap();
        let rg = song.replay_gain.expect("replayGain parsed");
        assert_eq!(rg.track_gain, Some(-7.5));
        assert_eq!(rg.album_gain, Some(-6.25));
        assert_eq!(rg.track_peak, Some(0.98));
        assert_eq!(rg.album_peak, Some(1.0));
        assert_eq!(rg.base_gain, Some(0.0));
        assert_eq!(rg.fallback_gain, Some(-4.0));

        // Partial OpenSubsonic payloads omit optional fields.
        let partial: Song = serde_json::from_value(serde_json::json!({
            "id": "s2",
            "title": "Partial",
            "replayGain": { "trackGain": -3.0 }
        }))
        .unwrap();
        let rg = partial.replay_gain.expect("partial replayGain parsed");
        assert_eq!(rg.track_gain, Some(-3.0));
        assert_eq!(rg.album_gain, None);
        assert_eq!(rg.base_gain, None);
        assert_eq!(rg.fallback_gain, None);
    }

    /// Timing probe for a real library: how long each step of a full load takes.
    /// `cargo test -p subsonic load_timings -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn load_timings() {
        use std::time::Instant;
        let c = Client::new(Credentials {
            server: std::env::var("NYTRA_SERVER").unwrap(),
            username: std::env::var("NYTRA_USER").unwrap(),
            password: std::env::var("NYTRA_PASS").unwrap(),
        })
        .unwrap();
        let t = Instant::now();
        c.ping().await.unwrap();
        println!("ping            {:>7.0?}", t.elapsed());
        let t = Instant::now();
        let artists = c.artists().await.unwrap();
        let total: u32 = artists.iter().map(|a| a.album_count).sum();
        println!(
            "getArtists      {:>7.0?}  ({} artists, {total} albums)",
            t.elapsed(),
            artists.len()
        );
        let t = Instant::now();
        let mut last = Instant::now();
        let all = c
            .all_albums(|n| {
                println!("  page → {n:>6} {:>7.0?}", last.elapsed());
                last = Instant::now();
            })
            .await
            .unwrap();
        println!(
            "all albums      {:>7.0?}  ({} albums)",
            t.elapsed(),
            all.len()
        );
    }

    /// Runs against a real server when NYTRA_SERVER / NYTRA_USER / NYTRA_PASS are set.
    #[tokio::test]
    #[ignore]
    async fn live_server() {
        let c = Client::new(Credentials {
            server: std::env::var("NYTRA_SERVER").unwrap(),
            username: std::env::var("NYTRA_USER").unwrap(),
            password: std::env::var("NYTRA_PASS").unwrap(),
        })
        .unwrap();
        c.ping().await.unwrap();
        // A restored login works without the password.
        Client::from_login(c.login().clone())
            .unwrap()
            .ping()
            .await
            .unwrap();
        let albums = c.album_list(AlbumListType::Newest, 5, 0).await.unwrap();
        if let Some(a) = albums.first() {
            let full = c.album(&a.id).await.unwrap();
            assert_eq!(full.album.id, a.id);
            // A real song streams media; a missing one gets the server's "not found".
            let song = &full.song[0];
            assert!(
                c.check_stream(c.stream_url(&song.id).as_str())
                    .await
                    .is_none()
            );
        }
        // The whole library, and a total that agrees with it.
        let mut reports = Vec::new();
        let all = c.all_albums(|n| reports.push(n)).await.unwrap();
        assert!(c.album_count().await.unwrap() >= all.len());
        assert_eq!(reports.last(), Some(&all.len()));
        assert!(all.iter().any(|a| a.created.is_some()));

        let missing = c.check_stream(c.stream_url("nytra-missing").as_str()).await;
        assert!(
            matches!(missing, Some(Error::Api { code: 70, .. })),
            "{missing:?}"
        );
    }
}
