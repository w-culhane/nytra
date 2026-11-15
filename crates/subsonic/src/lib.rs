//! Minimal async client for the Subsonic / OpenSubsonic API as served by Navidrome.
//!
//! Every request is a `GET {server}/rest/{endpoint}` with auth params in the query
//! string. Responses are wrapped in `{"subsonic-response": {status, version, ...}}`;
//! [`Client::call`] unwraps that envelope and deserializes the payload field.

mod types;

pub use types::*;

use rand::distr::{Alphanumeric, SampleString};
use serde::de::DeserializeOwned;
use url::Url;

const API_VERSION: &str = "1.16.1";
const CLIENT_NAME: &str = "nytra";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid server url: {0}")]
    Url(#[from] url::ParseError),
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("malformed response: {0}")]
    Decode(#[from] serde_json::Error),
    #[error("server error {code}: {message}")]
    Api { code: u32, message: String },
    #[error("response missing field `{0}`")]
    MissingField(&'static str),
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone)]
pub struct Credentials {
    pub server: String,
    pub username: String,
    pub password: String,
}

/// Cheap to clone; shares the underlying connection pool.
#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    base: Url,
    /// Auth query params, computed once so media URLs are stable (and thus cacheable
    /// by the webview). Navidrome accepts a reused salt.
    auth: Vec<(&'static str, String)>,
}

/// Two clients are equal if they talk to the same server as the same identity.
/// (Lets `Client` be passed as a Dioxus component prop.)
impl PartialEq for Client {
    fn eq(&self, other: &Self) -> bool {
        self.base == other.base && self.auth == other.auth
    }
}

impl Client {
    pub fn new(creds: Credentials) -> Result<Self> {
        let mut base = Url::parse(creds.server.trim_end_matches('/'))?;
        base.path_segments_mut()
            .map_err(|_| Error::Url(url::ParseError::RelativeUrlWithCannotBeABaseBase))?
            .push("rest");
        // Salted-token auth: t = md5(password + salt). The password itself is never sent.
        let salt = Alphanumeric.sample_string(&mut rand::rng(), 12);
        let token = format!("{:x}", md5::compute(format!("{}{salt}", creds.password)));
        let auth = vec![
            ("u", creds.username),
            ("t", token),
            ("s", salt),
            ("v", API_VERSION.into()),
            ("c", CLIENT_NAME.into()),
            ("f", "json".into()),
        ];
        Ok(Self {
            http: reqwest::Client::new(),
            base,
            auth,
        })
    }

    /// Builds an authenticated URL. Used directly for media endpoints
    /// (`stream`, `getCoverArt`) that are fetched by the player or the webview.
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
        let mut body: serde_json::Value = self
            .http
            .get(self.url(endpoint, params))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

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

    pub async fn search(&self, query: &str) -> Result<SearchResult> {
        self.call("search3", Some("searchResult3"), &[("query", query)])
            .await
    }

    pub async fn scrobble(&self, song_id: &str, submission: bool) -> Result<()> {
        let sub = if submission { "true" } else { "false" };
        self.call::<serde_json::Value>("scrobble", None, &[("id", song_id), ("submission", sub)])
            .await
            .map(drop)
    }

    pub fn stream_url(&self, song_id: &str) -> Url {
        self.url("stream", &[("id", song_id)])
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
        let albums = c.album_list(AlbumListType::Newest, 5, 0).await.unwrap();
        if let Some(a) = albums.first() {
            let full = c.album(&a.id).await.unwrap();
            assert_eq!(full.album.id, a.id);
        }
    }
}
