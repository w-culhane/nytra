//! Response types. Fields not every server sends are `Option` / `#[serde(default)]`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Deserialize, Serialize)]
pub(crate) struct ApiError {
    #[serde(default)]
    pub code: u32,
    #[serde(default)]
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlbumListType {
    Newest,
    Recent,
    Frequent,
    Random,
    Starred,
    AlphabeticalByName,
    AlphabeticalByArtist,
}

impl AlbumListType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Newest => "newest",
            Self::Recent => "recent",
            Self::Frequent => "frequent",
            Self::Random => "random",
            Self::Starred => "starred",
            Self::AlphabeticalByName => "alphabeticalByName",
            Self::AlphabeticalByArtist => "alphabeticalByArtist",
        }
    }
}

/// What can be starred (made a favourite): each is starred on its own, so
/// starring an album doesn't star its songs, nor the reverse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StarKind {
    Song,
    Album,
    Artist,
}

impl StarKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Song => "song",
            Self::Album => "album",
            Self::Artist => "artist",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "song" => Some(Self::Song),
            "album" => Some(Self::Album),
            "artist" => Some(Self::Artist),
            _ => None,
        }
    }

    /// The `star` / `unstar` parameter that names one.
    pub(crate) fn param(self) -> &'static str {
        match self {
            Self::Song => "id",
            Self::Album => "albumId",
            Self::Artist => "artistId",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Artist {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub album_count: u32,
    pub cover_art: Option<String>,
    pub starred: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct ArtistsIndex {
    #[serde(default)]
    pub index: Vec<IndexEntry>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct IndexEntry {
    #[serde(default)]
    pub artist: Vec<Artist>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct ArtistWithAlbums {
    #[serde(flatten)]
    pub artist: Artist,
    #[serde(default)]
    pub album: Vec<Album>,
}

/// An artist credit (id and name) from OpenSubsonic's `artists` / `albumArtists`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ArtistRef {
    pub id: String,
    pub name: String,
}

/// A credited contributor (e.g. remixer, producer) from OpenSubsonic's
/// `contributors` array.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Contributor {
    pub role: String,
    pub sub_role: Option<String>,
    pub artist: ArtistRef,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Album {
    pub id: String,
    pub name: String,
    pub artist: Option<String>,
    pub artist_id: Option<String>,
    /// All credited artists. OpenSubsonic.
    #[serde(default)]
    pub artists: Vec<ArtistRef>,
    /// Formatted artist credit string (e.g. "Noisia & Joe Seven"). OpenSubsonic.
    pub display_artist: Option<String>,
    pub cover_art: Option<String>,
    #[serde(default)]
    pub song_count: u32,
    /// Seconds.
    #[serde(default)]
    pub duration: u32,
    pub year: Option<u32>,
    /// The first genre only; see `genres` for all of them.
    pub genre: Option<String>,
    /// Every genre. OpenSubsonic.
    #[serde(default)]
    pub genres: Vec<ItemGenre>,
    pub starred: Option<String>,
    /// When it was added to the library (ISO 8601, so it sorts as text).
    pub created: Option<String>,
    /// When it was last played (ISO 8601). OpenSubsonic.
    pub played: Option<String>,
    /// OpenSubsonic.
    pub play_count: Option<u64>,
    /// Name for sorting, e.g. without a leading article. OpenSubsonic.
    pub sort_name: Option<String>,
    /// Lowercase MusicBrainz types, primary first: "album", "ep", "single",
    /// then secondary ones such as "compilation" or "remix". OpenSubsonic.
    #[serde(default)]
    pub release_types: Vec<String>,
    /// OpenSubsonic.
    pub is_compilation: Option<bool>,
    /// Names of the discs that have one. OpenSubsonic.
    #[serde(default)]
    pub disc_titles: Vec<DiscTitle>,
    /// OpenSubsonic.
    #[serde(default)]
    pub record_labels: Vec<RecordLabel>,
    /// When this edition came out. OpenSubsonic; empty when unknown.
    #[serde(default)]
    pub release_date: ItemDate,
    /// When the music first came out, for a reissue. OpenSubsonic.
    #[serde(default)]
    pub original_release_date: ItemDate,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct RecordLabel {
    pub name: String,
}

/// A date that may be known only to the year or month.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct ItemDate {
    pub year: Option<u32>,
    pub month: Option<u32>,
    pub day: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct ItemGenre {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct DiscTitle {
    pub disc: u32,
    #[serde(default)]
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct AlbumWithSongs {
    #[serde(flatten)]
    pub album: Album,
    #[serde(default)]
    pub song: Vec<Song>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct AlbumList {
    #[serde(default)]
    pub album: Vec<Album>,
}

/// Subsonic calls this `Child`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Song {
    pub id: String,
    pub title: String,
    pub album: Option<String>,
    pub album_id: Option<String>,
    pub artist: Option<String>,
    pub artist_id: Option<String>,
    /// All credited track artists. OpenSubsonic.
    #[serde(default)]
    pub artists: Vec<ArtistRef>,
    /// Formatted track artist string. OpenSubsonic.
    pub display_artist: Option<String>,
    /// All credited album artists. OpenSubsonic.
    #[serde(default)]
    pub album_artists: Vec<ArtistRef>,
    /// Formatted album artist string. OpenSubsonic.
    pub display_album_artist: Option<String>,
    /// Credited contributors (e.g. `role: "remixer"`). OpenSubsonic.
    #[serde(default)]
    pub contributors: Vec<Contributor>,
    pub track: Option<u32>,
    pub disc_number: Option<u32>,
    pub year: Option<u32>,
    /// Seconds.
    pub duration: Option<u32>,
    pub bit_rate: Option<u32>,
    pub suffix: Option<String>,
    pub content_type: Option<String>,
    /// Bytes of the original file.
    pub size: Option<u64>,
    /// OpenSubsonic.
    pub sampling_rate: Option<u32>,
    /// OpenSubsonic.
    pub bit_depth: Option<u32>,
    /// OpenSubsonic.
    pub channel_count: Option<u32>,
    pub cover_art: Option<String>,
    pub starred: Option<String>,
    /// When it was added to the library (ISO 8601).
    pub created: Option<String>,
    /// OpenSubsonic extension.
    pub replay_gain: Option<ReplayGain>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayGain {
    pub track_gain: Option<f32>,
    pub album_gain: Option<f32>,
    pub track_peak: Option<f32>,
    pub album_peak: Option<f32>,
    pub base_gain: Option<f32>,
    pub fallback_gain: Option<f32>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
pub struct SearchResult {
    #[serde(default)]
    pub artist: Vec<Artist>,
    #[serde(default)]
    pub album: Vec<Album>,
    #[serde(default)]
    pub song: Vec<Song>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
pub struct ScanStatus {
    #[serde(default)]
    pub scanning: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Playlist {
    pub id: String,
    pub name: String,
    pub comment: Option<String>,
    pub owner: Option<String>,
    #[serde(default)]
    pub public: bool,
    #[serde(default)]
    pub song_count: u32,
    /// Seconds.
    #[serde(default)]
    pub duration: u32,
    /// When it was created (ISO 8601).
    pub created: Option<String>,
    /// When it was last modified (ISO 8601).
    pub changed: Option<String>,
    pub cover_art: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct PlaylistList {
    #[serde(default)]
    pub playlist: Vec<Playlist>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
pub struct PlaylistWithSongs {
    #[serde(flatten)]
    pub playlist: Playlist,
    #[serde(default)]
    pub entry: Vec<Song>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
pub(crate) struct Starred2 {
    #[serde(default)]
    pub song: Vec<Song>,
}

/// Changes to apply with [`crate::Client::update_playlist`].
#[derive(Debug, Default, Clone)]
pub struct PlaylistUpdate<'a> {
    pub name: Option<&'a str>,
    pub comment: Option<&'a str>,
    pub public: Option<bool>,
    pub song_ids_to_add: &'a [String],
    pub song_indices_to_remove: &'a [usize],
}
