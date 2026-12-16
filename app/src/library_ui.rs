//! Library view models and async page loaders for the Slint UI:
//! [`AlbumGridModel`] (`AlbumsView`), `AlbumPageState` (`AlbumView`),
//! `ArtistPageState` (`ArtistView`), and playback helpers.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::{Rc, Weak};
use std::sync::Arc;

use library::StarKind;
use slint::{Image, Model, ModelNotify, ModelRc, ModelTracker, SharedString, VecModel};
use subsonic::{Album, AlbumWithSongs, Client, Song};

use crate::artist::{self, CreditPart, Filter, Group};
use crate::catalog::{self, Catalog};
use crate::covers::{CoverCache, Shown};
use crate::offline::{self, ArtistPageData, Offline};
use crate::state::{Popup, Shared};
use crate::{
    AlbumCardData, AlbumRowData, ArtistSectionData, ArtistTabData, CreditPartData, MainWindow,
    TrackRowData, album, fmt_duration, queues,
};

/// Default number of cards per row when viewport width isn't known yet.
pub const DEFAULT_COLUMNS: usize = 5;

/// Matches `Theme.card-min` (`182px`) + `Theme.card-gap` (`2px`) + `4px` scrollbar gutter.
pub fn columns_for_width(width_px: f32) -> usize {
    let avail = (width_px - 4.0).max(0.0);
    let cols = ((avail + 2.0) / 184.0).floor() as usize;
    cols.max(1)
}

pub fn credit_parts_to_slint(parts: &[CreditPart]) -> ModelRc<CreditPartData> {
    let items: Vec<CreditPartData> = parts
        .iter()
        .map(|part| match part {
            CreditPart::Artist { id, name } => CreditPartData {
                text: name.clone().into(),
                artist_id: id.clone().into(),
            },
            CreditPart::Text(text) => CreditPartData {
                text: text.clone().into(),
                artist_id: SharedString::new(),
            },
        })
        .collect();
    ModelRc::new(VecModel::from(items))
}

fn release_kind_slug(label: Option<&str>) -> &'static str {
    match label {
        Some("Album") => "album",
        Some("EP") => "ep",
        Some("Single") => "single",
        Some("Compilation") => "compilation",
        Some("Soundtrack") => "soundtrack",
        _ => "",
    }
}

pub struct CardFlags {
    pub kind: Option<(&'static str, &'static str)>,
    pub starred: bool,
    pub saved: bool,
    pub selected: bool,
}

pub fn album_card_data(
    album: &Album,
    flags: CardFlags,
    covers: &Arc<CoverCache>,
    shared: &Arc<Shared>,
    cover_size: u32,
) -> (AlbumCardData, bool) {
    let cover_opt = covers.get_or_load(
        shared,
        album.cover_art.as_deref(),
        cover_size,
        Some(&album.id),
        Shown::Grid,
    );
    let missing_cover =
        album.cover_art.as_deref().is_some_and(|s| !s.is_empty()) && cover_opt.is_none();
    let artist = album
        .display_artist
        .as_deref()
        .or(album.artist.as_deref())
        .unwrap_or("");
    let artist_id = album
        .artist_id
        .as_deref()
        .or_else(|| album.artists.first().map(|a| a.id.as_str()))
        .unwrap_or("");
    let year_label = album::year(album)
        .map(|y| y.to_string())
        .unwrap_or_default();
    let (release_label, release_kind) = flags.kind.unwrap_or(("", ""));
    let card = AlbumCardData {
        id: album.id.clone().into(),
        title: album.name.clone().into(),
        artist: artist.into(),
        artist_id: artist_id.into(),
        year_label: year_label.into(),
        release_kind: release_kind.into(),
        release_label: release_label.into(),
        cover: cover_opt.unwrap_or_default(),
        starred: flags.starred,
        saved: flags.saved,
        selected: flags.selected,
    };
    (card, missing_cover)
}

#[derive(Default)]
struct GridSnapshot {
    albums: Vec<Album>,
    order: Vec<usize>,
    columns: usize,
    selected_id: Option<String>,
}

/// Virtualized row model for [`crate::AlbumsView`], chunking arranged albums
/// into grid rows and tracking which rows are waiting on cover art.
pub struct AlbumGridModel {
    shared: Arc<Shared>,
    covers: Arc<CoverCache>,
    snapshot: RefCell<GridSnapshot>,
    pending_cover_rows: RefCell<HashSet<usize>>,
    /// Each row's cards as last handed out, held weakly: alive only while a
    /// row on screen shows them. A change that keeps the grid's shape updates
    /// these in place, so the cards keep their instances (see `rows`).
    shown_cards: RefCell<HashMap<usize, Vec<Weak<VecModel<AlbumCardData>>>>>,
    notify: ModelNotify,
}

impl AlbumGridModel {
    pub fn new(shared: Arc<Shared>, covers: Arc<CoverCache>) -> Rc<Self> {
        Rc::new(Self {
            shared,
            covers,
            snapshot: RefCell::new(GridSnapshot {
                columns: DEFAULT_COLUMNS,
                ..Default::default()
            }),
            pending_cover_rows: RefCell::new(HashSet::new()),
            shown_cards: RefCell::new(HashMap::new()),
            notify: ModelNotify::default(),
        })
    }

    pub fn update(
        &self,
        albums: &[Album],
        order: Vec<usize>,
        columns: usize,
        selected_id: Option<&str>,
    ) {
        let columns = columns.max(1);
        let structural_change = {
            let snap = self.snapshot.borrow();
            snap.columns != columns
                || snap.order != order
                || snap.albums.len() != albums.len()
                || snap
                    .albums
                    .iter()
                    .zip(albums)
                    .any(|(a, b)| a.id != b.id || a.cover_art != b.cover_art)
        };
        {
            let mut snap = self.snapshot.borrow_mut();
            snap.albums = albums.to_vec();
            snap.order = order;
            snap.columns = columns;
            snap.selected_id = selected_id.map(str::to_owned);
        }
        if structural_change {
            self.pending_cover_rows.borrow_mut().clear();
            self.shown_cards.borrow_mut().clear();
            self.notify.reset();
        } else {
            let rows: Vec<usize> = self.shown_cards.borrow().keys().copied().collect();
            self.refresh_shown(rows);
        }
    }

    /// Whether a row on screen still waits on a cover (for the smoke run).
    pub fn waiting_on_covers(&self) -> bool {
        !self.pending_cover_rows.borrow().is_empty()
    }

    pub fn notify_loaded_covers(&self) {
        let rows: Vec<usize> = self.pending_cover_rows.borrow_mut().drain().collect();
        self.refresh_shown(rows);
    }

    /// Bring the cards of those `rows` still on screen up to date in place.
    fn refresh_shown(&self, rows: Vec<usize>) {
        for row in rows {
            let models: Vec<_> = {
                let mut shown = self.shown_cards.borrow_mut();
                let Some(weak) = shown.get_mut(&row) else {
                    continue;
                };
                weak.retain(|w| w.strong_count() > 0);
                let models = weak.iter().filter_map(Weak::upgrade).collect();
                if weak.is_empty() {
                    shown.remove(&row);
                }
                models
            };
            if models.is_empty() {
                continue;
            }
            let Some(cards) = self.cards(row) else {
                continue;
            };
            for model in models {
                crate::rows::sync(ModelRc::from(model), cards.clone());
            }
        }
    }

    /// The cards of grid row `row`, noting it as waiting on covers if any are
    /// still loading.
    fn cards(&self, row: usize) -> Option<Vec<AlbumCardData>> {
        let snap = self.snapshot.borrow();
        let cols = snap.columns.max(1);
        let start = row * cols;
        if start >= snap.order.len() {
            return None;
        }
        let end = (start + cols).min(snap.order.len());
        let starred = self.shared.starred();
        let saved = self.shared.saved();
        let mut cards = Vec::with_capacity(end - start);
        let mut any_missing = false;
        for &idx in &snap.order[start..end] {
            let Some(a) = snap.albums.get(idx) else {
                continue;
            };
            let is_starred = crate::favourites::has(&starred, StarKind::Album, &a.id);
            let is_saved = saved.contains(&a.id);
            let is_selected = snap.selected_id.as_deref() == Some(a.id.as_str());
            let (card, missing) = album_card_data(
                a,
                CardFlags {
                    kind: None,
                    starred: is_starred,
                    saved: is_saved,
                    selected: is_selected,
                },
                &self.covers,
                &self.shared,
                library::PINNED_COVER_SIZE,
            );
            if missing {
                any_missing = true;
            }
            cards.push(card);
        }
        if any_missing {
            self.pending_cover_rows.borrow_mut().insert(row);
        }
        Some(cards)
    }
}

impl Model for AlbumGridModel {
    type Data = AlbumRowData;

    fn row_count(&self) -> usize {
        let snap = self.snapshot.borrow();
        snap.order.len().div_ceil(snap.columns.max(1))
    }

    fn row_data(&self, row: usize) -> Option<Self::Data> {
        let model = Rc::new(VecModel::from(self.cards(row)?));
        let mut shown = self.shown_cards.borrow_mut();
        let weak = shown.entry(row).or_default();
        weak.retain(|w| w.strong_count() > 0);
        weak.push(Rc::downgrade(&model));
        drop(shown);
        Some(AlbumRowData {
            items: ModelRc::from(model),
        })
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

pub enum PageStatus<T> {
    Loading,
    Failed,
    Ready(T),
}

/// Loaded pages the user has navigated away from, newest last, kept so that
/// going back to one shows it at once instead of loading it again.
pub struct PageStash<P> {
    pages: VecDeque<(String, P)>,
}

impl<P> PageStash<P> {
    /// More than enough for a back-button trail; pages are metadata only.
    const CAPACITY: usize = 16;

    pub fn new() -> Self {
        Self {
            pages: VecDeque::new(),
        }
    }

    /// Keeps `page` under `id`, replacing an older page with that id and
    /// dropping the oldest page once full.
    pub fn put(&mut self, id: String, page: P) {
        self.pages.retain(|(other, _)| *other != id);
        if self.pages.len() == Self::CAPACITY {
            self.pages.pop_front();
        }
        self.pages.push_back((id, page));
    }

    /// Removes and returns the page kept under `id`.
    pub fn take(&mut self, id: &str) -> Option<P> {
        let idx = self.pages.iter().position(|(other, _)| other == id)?;
        self.pages.remove(idx).map(|(_, page)| page)
    }

    pub fn clear(&mut self) {
        self.pages.clear();
    }
}

impl<P> Default for PageStash<P> {
    fn default() -> Self {
        Self::new()
    }
}

pub struct AlbumLoaded {
    pub data: AlbumWithSongs,
    pub files: Vec<Option<String>>,
}

pub struct AlbumPageState {
    pub id: String,
    pub req_seq: u64,
    pub status: PageStatus<AlbumLoaded>,
    pub selected_track: Option<usize>,
}

pub struct ArtistLoaded {
    pub data: ArtistPageData,
    pub remix_files: Vec<Option<String>>,
}

pub struct ArtistPageState {
    pub id: String,
    pub req_seq: u64,
    pub status: PageStatus<ArtistLoaded>,
    pub filter: Option<Filter>,
    pub selected_album: Option<String>,
    pub selected_remix: Option<usize>,
}

pub fn filter_to_key(filter: Filter) -> &'static str {
    match filter {
        Filter::All => "all",
        Filter::Group(Group::Albums) => "albums",
        Filter::Group(Group::Eps) => "eps",
        Filter::Group(Group::Singles) => "singles",
        Filter::Group(Group::Remixes) => "remixes",
        Filter::Group(Group::Compilations) => "compilations",
        Filter::Group(Group::Soundtracks) => "soundtracks",
        Filter::Group(Group::Other) => "other",
        Filter::Remixed => "remixed",
        Filter::AppearsOn => "appears_on",
    }
}

pub fn key_to_filter(key: &str) -> Option<Filter> {
    Some(match key {
        "all" => Filter::All,
        "albums" => Filter::Group(Group::Albums),
        "eps" => Filter::Group(Group::Eps),
        "singles" => Filter::Group(Group::Singles),
        "remixes" => Filter::Group(Group::Remixes),
        "compilations" => Filter::Group(Group::Compilations),
        "soundtracks" => Filter::Group(Group::Soundtracks),
        "other" => Filter::Group(Group::Other),
        "remixed" => Filter::Remixed,
        "appears_on" => Filter::AppearsOn,
        _ => return None,
    })
}

pub fn local_files_for_songs(offline: &Offline, songs: &[Song]) -> Vec<Option<String>> {
    songs
        .iter()
        .map(|s| offline::local_uri(offline, &s.id))
        .collect()
}

pub async fn fetch_album_page(
    shared: Arc<Shared>,
    client: Client,
    id: String,
) -> Result<AlbumLoaded, subsonic::Error> {
    let offline = shared.offline();
    let data = offline::load_album(&client, &offline, Some(&shared), &id).await?;
    let songs_clone = data.song.clone();
    let offline_clone = offline.clone();
    let files =
        tokio::task::spawn_blocking(move || local_files_for_songs(&offline_clone, &songs_clone))
            .await
            .unwrap_or_else(|_| vec![None; data.song.len()]);
    Ok(AlbumLoaded { data, files })
}

pub async fn fetch_artist_page(
    shared: Arc<Shared>,
    client: Client,
    id: String,
) -> Result<ArtistLoaded, subsonic::Error> {
    let offline = shared.offline();
    let data = offline::load_artist(&client, &offline, Some(&shared), &id).await?;
    let songs: Vec<Song> = data.remixes.iter().map(|r| r.song.clone()).collect();
    let offline_clone = offline.clone();
    let remix_files =
        tokio::task::spawn_blocking(move || local_files_for_songs(&offline_clone, &songs))
            .await
            .unwrap_or_else(|_| vec![None; data.remixes.len()]);
    Ok(ArtistLoaded { data, remix_files })
}

pub async fn fetch_album_remixers(offline: Offline) -> HashMap<String, String> {
    let Some(store) = offline.0 else {
        return HashMap::new();
    };
    tokio::task::spawn_blocking(move || store.album_remixers().unwrap_or_default())
        .await
        .unwrap_or_default()
}

pub fn sync_albums_view(
    app: &MainWindow,
    shared: &Arc<Shared>,
    grid: &Rc<AlbumGridModel>,
    columns: usize,
    remixers: Option<&HashMap<String, String>>,
    selected_id: Option<&str>,
) {
    let catalog = shared.catalog();
    let offline_mode = shared.unreachable();
    app.set_offline_mode(offline_mode);
    app.set_albums_columns(columns.max(1) as i32);

    match catalog {
        Catalog::Loading {
            done,
            total,
            covers,
        } => {
            app.set_albums_status("loading".into());
            let (progress, text) = match (total, covers) {
                (_, Some((cd, ct))) if ct > 0 => (
                    0.5 + 0.5 * (cd as f32 / ct as f32),
                    format!("Caching covers… {cd} of {ct}"),
                ),
                (Some(t), _) if t > 0 => (
                    (done as f32 / t as f32).min(1.0),
                    format!("{done} of {t} albums"),
                ),
                (None, _) if done > 0 => (0.25, format!("{done} albums…")),
                _ => (0.05, String::new()),
            };
            app.set_albums_loading_progress(progress);
            app.set_albums_loading_text(text.into());
        }
        Catalog::Failed => {
            app.set_albums_status("failed".into());
        }
        Catalog::Ready(albums) => {
            app.set_albums_status("ready".into());
            let lib = shared.library();
            let starred = shared.starred();
            let fav_set = if lib.favourites {
                Some(crate::favourites::albums(&starred))
            } else {
                None
            };
            let order =
                catalog::arrange(&albums, lib.order, &lib.query, fav_set.as_ref(), remixers);
            let empty = if order.is_empty() {
                if !lib.query.trim().is_empty() && lib.favourites {
                    "No favourite albums match that search."
                } else if !lib.query.trim().is_empty() {
                    "No albums match that search."
                } else if lib.favourites {
                    "No favourites yet."
                } else {
                    "No albums in the library yet."
                }
            } else {
                ""
            };
            app.set_albums_empty_text(empty.into());
            grid.update(&albums, order, columns, selected_id);
        }
    }
}

pub fn sync_album_view(
    app: &MainWindow,
    shared: &Arc<Shared>,
    covers: &Arc<CoverCache>,
    state: &AlbumPageState,
) {
    app.set_album_id(state.id.clone().into());
    app.set_offline_mode(shared.unreachable());
    match &state.status {
        PageStatus::Loading => {
            app.set_album_status("loading".into());
            app.set_album_has_wash(false);
        }
        PageStatus::Failed => {
            app.set_album_status("failed".into());
            app.set_album_has_wash(false);
        }
        PageStatus::Ready(loaded) => {
            let a = &loaded.data.album;
            let songs = &loaded.data.song;
            let look = shared.look();
            let starred = shared.starred();
            let saved = shared.saved();
            let offline_mode = shared.unreachable();
            let playing_id =
                shared.with_now_playing(|np| np.track.as_ref().map(|t| t.song.id.clone()));

            app.set_album_status("ready".into());
            app.set_album_title(a.name.clone().into());
            app.set_album_credits(credit_parts_to_slint(&artist::album_credits(a)));

            let rel_label = album::release_label(a);
            app.set_album_release_label(rel_label.unwrap_or("").into());
            app.set_album_release_kind(release_kind_slug(rel_label).into());
            app.set_album_is_remix(album::is_remix(a));

            let lines: Vec<SharedString> = album::release_lines(a)
                .into_iter()
                .map(SharedString::from)
                .collect();
            app.set_album_release_lines(ModelRc::new(VecModel::from(lines)));

            let total_secs: u32 = songs
                .iter()
                .map(|s| s.duration.unwrap_or(0))
                .fold(0u32, u32::saturating_add);
            let n = songs.len() as u32;
            let track_word = if n == 1 { "track" } else { "tracks" };
            let summary = if total_secs > 0 {
                format!("{n} {track_word} · {}", album::length(total_secs, n))
            } else {
                format!("{n} {track_word}")
            };
            app.set_album_summary_line(summary.into());

            let genres: Vec<SharedString> = album::genres(a)
                .into_iter()
                .map(SharedString::from)
                .collect();
            app.set_album_genres(ModelRc::new(VecModel::from(genres)));

            let cover = covers
                .get_or_load(
                    shared,
                    a.cover_art.as_deref(),
                    600,
                    Some(&a.id),
                    Shown::AlbumPage,
                )
                .unwrap_or_default();
            app.set_album_cover(cover);

            if let Some((wash, _)) =
                covers.wash_or_load(shared, a.cover_art.as_deref(), 600, Some(&a.id), look.dark)
            {
                app.set_album_wash(wash);
                app.set_album_has_wash(true);
            } else {
                app.set_album_has_wash(false);
            }

            app.set_album_starred(crate::favourites::has(&starred, StarKind::Album, &a.id));
            app.set_album_saved(saved.contains(&a.id));

            let show_artist_col = album::artist_column(&loaded.data);
            app.set_album_show_artist_column(show_artist_col);

            let mut rows = Vec::with_capacity(songs.len() + 2);
            for disc in album::discs(&loaded.data) {
                if let Some(heading) = disc.heading {
                    rows.push(TrackRowData {
                        index: -1,
                        is_disc_header: true,
                        disc_label: heading.into(),
                        ..Default::default()
                    });
                }
                for (song_idx, song) in disc.songs {
                    let (title_parts, remix_extra) = artist::title_with_remixers(song);
                    let mut extra_parts = Vec::new();
                    if !show_artist_col && let Some(guests) = artist::guest_credits(song, a) {
                        extra_parts.extend(guests);
                    }
                    if let Some(rmx) = remix_extra {
                        if !extra_parts.is_empty() {
                            extra_parts.push(CreditPart::Text(" · ".into()));
                        }
                        extra_parts.extend(rmx);
                    }
                    let artist_parts = if show_artist_col {
                        credit_parts_to_slint(&artist::song_credits(song))
                    } else {
                        ModelRc::default()
                    };
                    let downloaded = loaded
                        .files
                        .get(song_idx)
                        .and_then(|f| f.as_ref())
                        .is_some();
                    let track_num = song
                        .track
                        .map(|t| t.to_string())
                        .unwrap_or_else(|| (song_idx + 1).to_string());
                    rows.push(TrackRowData {
                        index: song_idx as i32,
                        is_disc_header: false,
                        disc_label: SharedString::new(),
                        song_id: song.id.clone().into(),
                        album_id: a.id.clone().into(),
                        track_num: track_num.into(),
                        title: song.title.clone().into(),
                        title_parts: credit_parts_to_slint(&title_parts),
                        extra_parts: credit_parts_to_slint(&extra_parts),
                        artist: song
                            .display_artist
                            .as_deref()
                            .or(song.artist.as_deref())
                            .unwrap_or("")
                            .into(),
                        artist_id: song.artist_id.as_deref().unwrap_or("").into(),
                        artist_parts,
                        album_name: SharedString::new(),
                        year_label: SharedString::new(),
                        duration: song.duration.map(fmt_duration).unwrap_or_default().into(),
                        playing: playing_id.as_deref() == Some(song.id.as_str()),
                        unavailable: offline_mode && !downloaded,
                        starred: crate::favourites::has(&starred, StarKind::Song, &song.id),
                        saved: downloaded,
                        selected: state.selected_track == Some(song_idx),
                        cover: Image::default(),
                    });
                }
            }
            app.set_album_tracks(crate::rows::sync(app.get_album_tracks(), rows));
        }
    }
}

pub fn active_artist_filter(requested: Option<Filter>, tabs: &[artist::Tab]) -> Option<Filter> {
    if let Some(f) = requested
        && tabs.iter().any(|t| t.filter == f)
    {
        return Some(f);
    }
    tabs.first().map(|t| t.filter)
}

pub fn sync_artist_view(
    app: &MainWindow,
    shared: &Arc<Shared>,
    covers: &Arc<CoverCache>,
    state: &ArtistPageState,
    columns: usize,
) {
    app.set_artist_id(state.id.clone().into());
    app.set_offline_mode(shared.unreachable());
    let columns = columns.max(1);

    match &state.status {
        PageStatus::Loading => {
            app.set_artist_status("loading".into());
            app.set_artist_has_avatar(false);
        }
        PageStatus::Failed => {
            app.set_artist_status("failed".into());
            app.set_artist_has_avatar(false);
        }
        PageStatus::Ready(loaded) => {
            let data = &loaded.data;
            let info = &data.artist.artist;
            let starred = shared.starred();
            let saved = shared.saved();
            let offline_mode = shared.unreachable();
            let playing_id =
                shared.with_now_playing(|np| np.track.as_ref().map(|t| t.song.id.clone()));

            app.set_artist_status("ready".into());
            app.set_artist_name(info.name.clone().into());
            app.set_artist_starred(crate::favourites::has(&starred, StarKind::Artist, &info.id));

            let fallback_cover = info.cover_art.as_deref().or_else(|| {
                data.artist
                    .album
                    .first()
                    .and_then(|a| a.cover_art.as_deref())
            });
            if let Some(avatar) =
                covers.get_or_load(shared, fallback_cover, 256, None, Shown::Px(120.0))
            {
                app.set_artist_avatar(avatar);
                app.set_artist_has_avatar(true);
            } else {
                app.set_artist_has_avatar(false);
            }

            let summary = if data.artist.album.is_empty() && !data.remixes.is_empty() {
                artist::remixes_summary(&data.remixes)
            } else {
                artist::summary(&data.artist.album)
            };
            app.set_artist_summary_line(summary.into());

            let genres_list = if data.artist.album.is_empty() && !data.remixes.is_empty() {
                artist::genres_from_remixes(&data.remixes, 6)
            } else {
                artist::genres(&data.artist.album, 6)
            };
            let genres: Vec<SharedString> =
                genres_list.into_iter().map(SharedString::from).collect();
            app.set_artist_genres(ModelRc::new(VecModel::from(genres)));

            let sections = artist::sections(&data.artist.album);
            let tabs = artist::tabs(&sections, data.remixes.len(), data.appears_on.len());
            let active = active_artist_filter(state.filter, &tabs);

            let tab_rows: Vec<ArtistTabData> = tabs
                .iter()
                .map(|t| ArtistTabData {
                    key: filter_to_key(t.filter).into(),
                    label: t.label.into(),
                    count: t.count as i32,
                    auxiliary: t.auxiliary,
                    selected: active == Some(t.filter),
                })
                .collect();
            app.set_artist_tabs(ModelRc::new(VecModel::from(tab_rows)));

            let remixed_active = active == Some(Filter::Remixed);
            app.set_artist_remixed_active(remixed_active);
            app.set_artist_show_card_kind(matches!(active, Some(Filter::All | Filter::AppearsOn)));

            if remixed_active {
                let sorted = artist::sort_remixed_tracks(&data.remixes);
                let remix_rows: Vec<TrackRowData> = sorted
                    .iter()
                    .enumerate()
                    .map(|(i, item)| {
                        let orig_idx = data
                            .remixes
                            .iter()
                            .position(|r| r.song.id == item.song.id)
                            .unwrap_or(i);
                        let (title_parts, extra_parts) = artist::title_with_remixers(&item.song);
                        let cover = covers
                            .get_or_load(
                                shared,
                                item.album.cover_art.as_deref(),
                                128,
                                Some(&item.album.id),
                                Shown::Px(38.0),
                            )
                            .unwrap_or_default();
                        let downloaded = loaded
                            .remix_files
                            .get(orig_idx)
                            .and_then(|f| f.as_ref())
                            .is_some();
                        let year_label = album::year(&item.album)
                            .map(|y| y.to_string())
                            .unwrap_or_default();
                        TrackRowData {
                            index: orig_idx as i32,
                            is_disc_header: false,
                            disc_label: SharedString::new(),
                            song_id: item.song.id.clone().into(),
                            album_id: item.album.id.clone().into(),
                            track_num: (i + 1).to_string().into(),
                            title: item.song.title.clone().into(),
                            title_parts: credit_parts_to_slint(&title_parts),
                            extra_parts: extra_parts
                                .as_deref()
                                .map(credit_parts_to_slint)
                                .unwrap_or_default(),
                            artist: item
                                .song
                                .display_artist
                                .as_deref()
                                .or(item.song.artist.as_deref())
                                .unwrap_or("")
                                .into(),
                            artist_id: item.song.artist_id.as_deref().unwrap_or("").into(),
                            artist_parts: credit_parts_to_slint(&artist::song_credits(&item.song)),
                            album_name: item.album.name.clone().into(),
                            year_label: year_label.into(),
                            duration: item
                                .song
                                .duration
                                .map(fmt_duration)
                                .unwrap_or_default()
                                .into(),
                            playing: playing_id.as_deref() == Some(item.song.id.as_str()),
                            unavailable: offline_mode && !downloaded,
                            starred: crate::favourites::has(
                                &starred,
                                StarKind::Song,
                                &item.song.id,
                            ),
                            saved: downloaded,
                            selected: state.selected_remix == Some(i),
                            cover,
                        }
                    })
                    .collect();
                app.set_artist_remix_tracks(crate::rows::sync(
                    app.get_artist_remix_tracks(),
                    remix_rows,
                ));
                app.set_artist_sections(ModelRc::default());
            } else {
                app.set_artist_remix_tracks(ModelRc::default());
                let build_rows =
                    |albums_slice: &[&Album], with_kind: bool| -> Vec<Vec<AlbumCardData>> {
                        albums_slice
                            .chunks(columns)
                            .map(|chunk| {
                                let items: Vec<AlbumCardData> = chunk
                                    .iter()
                                    .map(|a| {
                                        let kind = if with_kind {
                                            Group::of(a).card_kind()
                                        } else {
                                            None
                                        };
                                        let (card, _) = album_card_data(
                                            a,
                                            CardFlags {
                                                kind,
                                                starred: crate::favourites::has(
                                                    &starred,
                                                    StarKind::Album,
                                                    &a.id,
                                                ),
                                                saved: saved.contains(&a.id),
                                                selected: state.selected_album.as_deref()
                                                    == Some(a.id.as_str()),
                                            },
                                            covers,
                                            shared,
                                            library::PINNED_COVER_SIZE,
                                        );
                                        card
                                    })
                                    .collect();
                                items
                            })
                            .collect()
                    };

                let mut out_sections = Vec::new();
                match active {
                    Some(Filter::All) => {
                        let newest = artist::all_newest_first(&data.artist.album);
                        out_sections.push((
                            SharedString::new(),
                            newest.len() as i32,
                            build_rows(&newest, true),
                        ));
                    }
                    Some(Filter::Group(g)) => {
                        if let Some(sec) = sections.iter().find(|s| s.group == g) {
                            let hide_heading = tabs.len() <= 1;
                            out_sections.push((
                                if hide_heading {
                                    SharedString::new()
                                } else {
                                    sec.heading.into()
                                },
                                sec.albums.len() as i32,
                                build_rows(&sec.albums, false),
                            ));
                        }
                    }
                    Some(Filter::AppearsOn) => {
                        let sorted = artist::sort_appearances(&data.appears_on);
                        out_sections.push((
                            "Appears on".into(),
                            sorted.len() as i32,
                            build_rows(&sorted, true),
                        ));
                    }
                    Some(Filter::Remixed) | None => {}
                }
                // Each section's grid goes into the one shown at its place, so
                // its cards keep their instances (see `rows`).
                let shown = app.get_artist_sections();
                let out_sections = out_sections
                    .into_iter()
                    .enumerate()
                    .map(|(i, (heading, count, cards))| ArtistSectionData {
                        heading,
                        count,
                        rows: crate::rows::sync_grid(
                            shown.row_data(i).map(|s| s.rows).unwrap_or_default(),
                            cards,
                        ),
                    })
                    .collect();
                app.set_artist_sections(crate::rows::sync(shown, out_sections));
            }
        }
    }
}

pub fn play_album_by_id(
    shared: Arc<Shared>,
    id: String,
    name: String,
    shuffle: bool,
    start: usize,
) {
    let Some(client) = shared.client() else {
        return;
    };
    crate::runtime::spawn(async move {
        let offline = shared.offline();
        match offline::load_album(&client, &offline, Some(&shared), &id).await {
            Ok(album) => {
                let tracks = offline::to_tracks(&client, &offline, &album.song);
                let title = if name.is_empty() {
                    album.album.name.clone()
                } else {
                    name
                };
                queues::play(
                    &shared,
                    tracks,
                    start,
                    Some(shuffle),
                    &title,
                    Some(format!("album:{id}")),
                );
            }
            Err(e) => {
                shared.show_popup(Popup::load("Couldn't load this album", &e));
            }
        }
    });
}

pub fn play_artist_releases(
    shared: Arc<Shared>,
    artist_name: String,
    artist_id: String,
    album_ids: Vec<String>,
    shuffle: bool,
) {
    let Some(client) = shared.client() else {
        return;
    };
    crate::runtime::spawn(async move {
        let offline = shared.offline();
        let mut tracks = Vec::new();
        for id in album_ids {
            match offline::load_album(&client, &offline, Some(&shared), &id).await {
                Ok(album) => {
                    tracks.extend(offline::to_tracks(&client, &offline, &album.song));
                }
                Err(e) => {
                    shared.show_popup(Popup::load("Couldn't load this artist's tracks", &e));
                    return;
                }
            }
        }
        queues::play(
            &shared,
            tracks,
            0,
            Some(shuffle),
            &artist_name,
            Some(format!("artist:{artist_id}")),
        );
    });
}

#[cfg(test)]
mod tests {
    use super::PageStash;

    #[test]
    fn stash_returns_a_page_once() {
        let mut stash = PageStash::new();
        stash.put("a".to_owned(), 1);
        stash.put("b".to_owned(), 2);
        assert_eq!(stash.take("a"), Some(1));
        assert_eq!(stash.take("a"), None);
        assert_eq!(stash.take("b"), Some(2));
    }

    #[test]
    fn stash_replaces_a_page_with_the_same_id() {
        let mut stash = PageStash::new();
        stash.put("a".to_owned(), 1);
        stash.put("a".to_owned(), 2);
        assert_eq!(stash.take("a"), Some(2));
        assert_eq!(stash.take("a"), None);
    }

    #[test]
    fn stash_drops_the_oldest_page_when_full() {
        let mut stash = PageStash::new();
        let cap = PageStash::<usize>::CAPACITY;
        for i in 0..=cap {
            stash.put(i.to_string(), i);
        }
        assert_eq!(stash.take("0"), None);
        assert_eq!(stash.take("1"), Some(1));
        assert_eq!(stash.take(&cap.to_string()), Some(cap));
    }

    #[test]
    fn stash_clear_forgets_everything() {
        let mut stash = PageStash::new();
        stash.put("a".to_owned(), 1);
        stash.clear();
        assert_eq!(stash.take("a"), None);
    }
}
