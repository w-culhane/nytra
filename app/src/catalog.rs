//! The whole album library, from the offline library (or the server when
//! nothing is saved yet), sorted and searched locally, so both are
//! instant.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use dioxus::prelude::*;
use subsonic::{Album, Client};

use crate::offline::{LibrarySync, Offline, Server};
use crate::{Form, Popup, Popups, Session, show_popup};

#[derive(Debug, Clone, PartialEq)]
pub enum Catalog {
    /// `total` is known after the first request. `covers`: then the first
    /// screen's covers, (fetched, of), the first time.
    Loading {
        done: usize,
        total: Option<usize>,
        covers: Option<(usize, usize)>,
    },
    Ready(Arc<Vec<Album>>),
    Failed,
}

/// At startup: shows the saved library at once. Only when metadata has never
/// been fully synced (first launch, new account, or a library saved before
/// metadata sync existed) does it also run a metadata sync; otherwise nothing
/// contacts the server until Refresh.
pub async fn load(client: Client, mut catalog: Signal<Catalog>, popups: Popups) {
    if let Some(store) = try_consume_context::<Offline>().and_then(|o| o.0) {
        let saved = tokio::task::spawn_blocking(move || {
            store
                .albums()
                .map(|albums| (albums, store.metadata_synced()))
        })
        .await;
        match saved {
            Ok(Ok((albums, synced))) => {
                if !albums.is_empty() {
                    catalog.set(Catalog::Ready(Arc::new(albums)));
                }
                if synced {
                    return;
                }
            }
            Ok(Err(e)) => tracing::warn!("saved library: {e}"),
            Err(e) => tracing::warn!("saved library: {e}"),
        }
    }
    refresh(client, catalog, popups).await;
}

/// Refresh: a metadata sync (see `library::sync`), which updates the saved
/// albums and songs and the library shown. If the server can't be reached,
/// what's shown stays and the toolbar says Offline. Without an offline
/// library, just the album list is fetched.
pub async fn refresh(client: Client, mut catalog: Signal<Catalog>, popups: Popups) {
    let store = try_consume_context::<Offline>().and_then(|o| o.0);
    let Some(mut server) = try_consume_context::<Server>() else {
        return;
    };
    if *server.refreshing.peek()
        || try_consume_context::<LibrarySync>().is_some_and(|s| s.state.peek().running())
    {
        return;
    }
    server.refreshing.set(true);
    let showing = matches!(*catalog.peek(), Catalog::Ready(_));
    if !showing {
        catalog.set(Catalog::Loading {
            done: 0,
            total: None,
            covers: None,
        });
    }
    let result = match (store, try_consume_context::<LibrarySync>()) {
        (Some(store), Some(sync)) => {
            let stop = sync.begin();
            match crate::offline::sync_metadata(&client, store, server, catalog, sync, Some(stop))
                .await
            {
                Some(result) => result.map(drop),
                None => {
                    tracing::info!("refresh stopped");
                    if !matches!(*catalog.peek(), Catalog::Ready(_)) {
                        catalog.set(Catalog::Failed);
                    }
                    Ok(())
                }
            }
        }
        _ => fetch_albums(&client, catalog, showing).await,
    };
    server.refreshing.set(false);
    // The songs known changed, and with them Settings' estimate.
    if let (Some(sync), Some(offline)) = (
        try_consume_context::<LibrarySync>(),
        try_consume_context::<Offline>(),
    ) {
        spawn(sync.refresh_usage(offline));
    }
    let Err(e) = result else {
        return;
    };
    let server_error = match &e {
        library::Error::Server(e) => Some(e),
        _ => None,
    };
    if let Some(e) = server_error.filter(|e| e.is_auth()) {
        // A saved login that stopped working (e.g. the password changed).
        let contexts = (
            try_consume_context::<Session>(),
            try_consume_context::<Form>(),
            try_consume_context::<player::PlayerHandle>(),
        );
        if let (Some(session), Some(form), Some(player)) = contexts {
            let note = format!("{} Sign in again.", e.describe());
            crate::sign_out(session, form, player, Some(note)).await;
        }
        return;
    }
    let popup = |title: &str| Popup {
        title: title.to_owned(),
        detail: e.describe(),
        playback: false,
    };
    if showing && server_error.is_some_and(|e| e.is_unreachable()) {
        // Offline with a saved library: keep showing it (the toolbar says offline).
        tracing::info!("server unreachable, showing the saved library: {e}");
    } else if matches!(*catalog.peek(), Catalog::Ready(_)) {
        show_popup(popups, popup("Couldn't refresh the library"));
    } else {
        catalog.set(Catalog::Failed);
        show_popup(popups, popup("Couldn't load the library"));
    }
}

/// The album list alone, with progress, for when there's no offline library.
async fn fetch_albums(
    client: &Client,
    mut catalog: Signal<Catalog>,
    showing: bool,
) -> library::Result<()> {
    let mut progress = move |done, total| {
        if !showing {
            catalog.set(Catalog::Loading {
                done,
                total,
                covers: None,
            });
        }
    };
    let total = client.album_count().await?;
    progress(0, Some(total));
    let albums = client
        .all_albums(|done| progress(done, Some(total.max(done))))
        .await?;
    catalog.set(Catalog::Ready(Arc::new(albums)));
    Ok(())
}

/// What the album grid is ordered by.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Name,
    Artist,
    Released,
    Added,
}

impl Sort {
    pub const ALL: [Self; 4] = [Self::Name, Self::Artist, Self::Released, Self::Added];

    pub fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Artist => "Artist",
            Self::Released => "Release Date",
            Self::Added => "Recently Added",
        }
    }

    /// Name and Artist run A–Z; the others start from the newest.
    fn descending(self) -> bool {
        matches!(self, Self::Released | Self::Added)
    }

    /// The direction in words, as `reversed` or not.
    pub fn direction(self, reversed: bool) -> &'static str {
        let [natural, reverse] = match self {
            Self::Name | Self::Artist => ["A–Z", "Z–A"],
            Self::Released | Self::Added => ["Newest first", "Oldest first"],
        };
        if reversed { reverse } else { natural }
    }
}

/// A sort and whether it runs against its natural direction.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SortOrder {
    pub by: Sort,
    pub reversed: bool,
}

impl From<Sort> for SortOrder {
    fn from(by: Sort) -> Self {
        Self {
            by,
            reversed: false,
        }
    }
}

impl SortOrder {
    /// Whether the list runs from the greatest value down.
    pub fn descending(self) -> bool {
        self.by.descending() != self.reversed
    }
}

/// Known values in the given direction, then every unknown one: reversing
/// an order never brings the albums without a year or date to the top.
fn known_first<T: Ord>(a: Option<T>, b: Option<T>, descending: bool) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) if descending => b.cmp(&a),
        (Some(a), Some(b)) => a.cmp(&b),
        (a, b) => b.is_some().cmp(&a.is_some()),
    }
}

/// When the music first came out, as far as known: the original release's
/// date, else this edition's, else the bare year. An unknown month or day
/// counts as 0, so it comes before the dated releases of its year.
fn released(album: &Album) -> Option<(u32, u32, u32)> {
    let (o, r) = (album.original_release_date, album.release_date);
    let d = if o.year.is_some() { o } else { r };
    match d.year {
        Some(y) => Some((y, d.month.unwrap_or(0), d.day.unwrap_or(0))),
        None => album.year.map(|y| (y, 0, 0)),
    }
}

/// Text as search compares it: lowercased, without accents (`rufus` finds
/// `RÜFÜS`), and with typographic apostrophes as the one on the keyboard
/// (`n'to` finds `N’to`).
fn fold(text: &str) -> String {
    let decomposed = icu_normalizer::DecomposingNormalizerBorrowed::new_nfd().normalize(text);
    let mut out = String::with_capacity(decomposed.len());
    for c in decomposed.chars().flat_map(char::to_lowercase) {
        match c {
            // Combining marks, split from their letters by the decomposition.
            '\u{300}'..='\u{36f}'
            | '\u{1ab0}'..='\u{1aff}'
            | '\u{1dc0}'..='\u{1dff}'
            | '\u{20d0}'..='\u{20ff}'
            | '\u{fe20}'..='\u{fe2f}' => {}
            '‘' | '’' | 'ʼ' | '′' => out.push('\''),
            // Letters that are whole characters, not a letter and a mark.
            'ø' => out.push('o'),
            'ł' => out.push('l'),
            'đ' | 'ð' => out.push('d'),
            'ß' => out.push_str("ss"),
            'æ' => out.push_str("ae"),
            'œ' => out.push_str("oe"),
            c => out.push(c),
        }
    }
    out
}

/// Indices into `albums` in display order: those matching every word of `query`
/// (in name, artist as credited, the names its artists go by now, or remixer
/// credits when `remixers` is given), and with `only`, among those, in `order`.
/// Ties go by name, A–Z.
pub fn arrange(
    albums: &[Album],
    order: SortOrder,
    query: &str,
    only: Option<&HashSet<String>>,
    remixers: Option<&HashMap<String, String>>,
) -> Vec<usize> {
    let terms: Vec<String> = query.split_whitespace().map(fold).collect();
    let mut shown: Vec<usize> = (0..albums.len())
        .filter(|&i| only.is_none_or(|only| only.contains(&albums[i].id)))
        .filter(|&i| {
            if terms.is_empty() {
                return true;
            }
            let a = &albums[i];
            let remixer = remixers
                .and_then(|m| m.get(&a.id))
                .map(String::as_str)
                .unwrap_or("");
            let mut hay = format!(
                "{} {} {}",
                a.name,
                a.artist.as_deref().unwrap_or(""),
                remixer
            );
            for artist in &a.artists {
                hay.push(' ');
                hay.push_str(&artist.name);
            }
            let hay = fold(&hay);
            terms.iter().all(|t| hay.contains(t.as_str()))
        })
        .collect();

    // Lowercased once per album, not per comparison.
    let names: Vec<String> = albums
        .iter()
        .map(|a| a.sort_name.as_deref().unwrap_or(&a.name).to_lowercase())
        .collect();
    let artists: Vec<String> = match order.by {
        Sort::Artist => albums
            .iter()
            .map(|a| a.artist.as_deref().unwrap_or("").to_lowercase())
            .collect(),
        _ => Vec::new(),
    };
    let dates: Vec<Option<(u32, u32, u32)>> = match order.by {
        Sort::Artist | Sort::Released => albums.iter().map(released).collect(),
        _ => Vec::new(),
    };
    let descending = order.descending();
    let by_name = |a: usize, b: usize| names[a].cmp(&names[b]);
    shown.sort_by(|&a, &b| match order.by {
        Sort::Name if descending => by_name(b, a),
        Sort::Name => by_name(a, b),
        // Within an artist, their albums oldest first.
        Sort::Artist => {
            let artist = artists[a].cmp(&artists[b]);
            (if descending { artist.reverse() } else { artist })
                .then_with(|| known_first(dates[a], dates[b], false))
                .then_with(|| by_name(a, b))
        }
        Sort::Released => known_first(dates[a], dates[b], descending).then_with(|| by_name(a, b)),
        // ISO 8601 timestamps sort chronologically as text.
        Sort::Added => known_first(
            albums[a].created.as_deref(),
            albums[b].created.as_deref(),
            descending,
        )
        .then_with(|| by_name(a, b)),
    });
    shown
}

/// A fresh seed, for shuffling.
pub fn seed() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |d| d.as_nanos() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn album(name: &str, artist: &str, created: Option<&str>, year: Option<u32>) -> Album {
        serde_json::from_value(serde_json::json!({
            "id": name, "name": name, "artist": artist, "created": created, "year": year,
        }))
        .unwrap()
    }

    #[test]
    fn searches_credited_and_current_artist_names() {
        let albums: Vec<Album> = vec![
            serde_json::from_value(serde_json::json!({
                "id": "h5", "name": "Hungry 5",
                "artist": "Worakls, N’to & Joachim Pastor",
                "artists": [
                    { "id": "w", "name": "Worakls" },
                    { "id": "n", "name": "NTO" },
                    { "id": "j", "name": "Joachim Pastor" },
                ],
            }))
            .unwrap(),
            album("Skydancer", "Kenton Slash Demon", None, None),
        ];
        let found = |query: &str| -> Vec<&str> {
            arrange(&albums, Sort::Name.into(), query, None, None)
                .into_iter()
                .map(|i| albums[i].name.as_str())
                .collect()
        };
        // As credited, with either apostrophe.
        assert_eq!(found("n'to"), ["Hungry 5"]);
        assert_eq!(found("N’TO"), ["Hungry 5"]);
        // By the name the artist is listed under now.
        assert_eq!(found("nto"), ["Hungry 5", "Skydancer"]);
        assert_eq!(found("nto worakls"), ["Hungry 5"]);
    }

    #[test]
    fn search_ignores_accents() {
        let albums = vec![
            album("Atlas", "RÜFÜS", None, None),
            album("Ágætis byrjun", "Sigur Rós", None, None),
            album("Trøllabundin", "Eivør", None, None),
        ];
        let found = |query: &str| -> Vec<&str> {
            arrange(&albums, Sort::Name.into(), query, None, None)
                .into_iter()
                .map(|i| albums[i].name.as_str())
                .collect()
        };
        assert_eq!(found("rufus"), ["Atlas"]);
        assert_eq!(found("RÜFÜS"), ["Atlas"]);
        assert_eq!(found("sigur ros agaetis"), ["Ágætis byrjun"]);
        assert_eq!(found("eivor trolla"), ["Trøllabundin"]);
        assert_eq!(fold("Straße İstanbul"), "strasse istanbul");
    }

    #[test]
    fn sorts_both_ways_and_searches() {
        let albums = vec![
            album("beta", "Zed", Some("2024-01-01T00:00:00Z"), Some(1999)),
            album(
                "Alpha",
                "Polish Ambassador",
                Some("2025-01-01T00:00:00Z"),
                Some(2010),
            ),
            album("gamma", "Abe", Some("2023-01-01T00:00:00Z"), Some(2010)),
            album("delta", "Abe", None, None),
            album("epsilon", "Abe", Some("2022-01-01T00:00:00Z"), Some(1980)),
        ];
        let names = |by: Sort, reversed: bool| {
            arrange(&albums, SortOrder { by, reversed }, "", None, None)
                .iter()
                .map(|&i| albums[i].name.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(Sort::Name, false),
            ["Alpha", "beta", "delta", "epsilon", "gamma"]
        );
        assert_eq!(
            names(Sort::Name, true),
            ["gamma", "epsilon", "delta", "beta", "Alpha"]
        );
        // By artist; an artist's albums oldest first, the undated last.
        assert_eq!(
            names(Sort::Artist, false),
            ["epsilon", "gamma", "delta", "Alpha", "beta"]
        );
        assert_eq!(
            names(Sort::Artist, true),
            ["beta", "Alpha", "epsilon", "gamma", "delta"]
        );
        // Newest first; ties by name; unknown last either way.
        assert_eq!(
            names(Sort::Released, false),
            ["Alpha", "gamma", "beta", "epsilon", "delta"]
        );
        assert_eq!(
            names(Sort::Released, true),
            ["epsilon", "beta", "Alpha", "gamma", "delta"]
        );
        assert_eq!(
            names(Sort::Added, false),
            ["Alpha", "beta", "gamma", "epsilon", "delta"]
        );
        assert_eq!(
            names(Sort::Added, true),
            ["epsilon", "gamma", "beta", "Alpha", "delta"]
        );
        assert!(SortOrder::from(Sort::Added).descending());
        assert!(!SortOrder::from(Sort::Name).descending());

        // Every word must match, in name, artist, or remixer, ignoring case.
        let found = arrange(&albums, Sort::Name.into(), "polish al", None, None);
        assert_eq!(
            found
                .iter()
                .map(|&i| albums[i].name.as_str())
                .collect::<Vec<_>>(),
            ["Alpha"]
        );
        assert!(arrange(&albums, Sort::Name.into(), "nothing", None, None).is_empty());

        let remixers = HashMap::from([("beta".to_owned(), "daniel avery".to_owned())]);
        let by_remixer = arrange(&albums, Sort::Name.into(), "avery", None, Some(&remixers));
        assert_eq!(
            by_remixer
                .iter()
                .map(|&i| albums[i].name.as_str())
                .collect::<Vec<_>>(),
            ["beta"]
        );

        // Only favourites, searched and sorted as before.
        let favourites =
            HashSet::from(["gamma".to_owned(), "delta".to_owned(), "Alpha".to_owned()]);
        let only = |query: &str| {
            arrange(&albums, Sort::Name.into(), query, Some(&favourites), None)
                .iter()
                .map(|&i| albums[i].name.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(only(""), ["Alpha", "delta", "gamma"]);
        assert_eq!(only("abe"), ["delta", "gamma"]);
    }

    #[test]
    fn release_date_sorts_by_the_full_original_date() {
        let dated = |name: &str, original: serde_json::Value, edition: serde_json::Value| {
            serde_json::from_value::<Album>(serde_json::json!({
                "id": name, "name": name, "artist": "Abe",
                "originalReleaseDate": original, "releaseDate": edition,
            }))
            .unwrap()
        };
        let albums = vec![
            // Same year, dates opposite to their names.
            dated(
                "Aardvark",
                json_date(2026, Some(4), Some(9)),
                json_date(2026, Some(4), Some(9)),
            ),
            dated(
                "Zebra",
                json_date(2026, Some(10), Some(16)),
                serde_json::json!({}),
            ),
            // A reissue goes by its original date, not the edition's.
            dated(
                "Reissue",
                json_date(2010, Some(3), None),
                json_date(2026, Some(12), Some(1)),
            ),
            // Only the edition's date known; then only the bare year.
            dated(
                "Edition",
                serde_json::json!({}),
                json_date(2026, None, None),
            ),
            album("Bare", "Abe", None, Some(2010)),
        ];
        let names = |by: Sort, reversed: bool| {
            arrange(&albums, SortOrder { by, reversed }, "", None, None)
                .iter()
                .map(|&i| albums[i].name.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(Sort::Released, false),
            ["Zebra", "Aardvark", "Edition", "Reissue", "Bare"]
        );
        assert_eq!(
            names(Sort::Released, true),
            ["Bare", "Reissue", "Edition", "Aardvark", "Zebra"]
        );
        // An artist's albums in the same order, oldest first.
        assert_eq!(
            names(Sort::Artist, false),
            ["Bare", "Reissue", "Edition", "Aardvark", "Zebra"]
        );
    }

    fn json_date(year: u32, month: Option<u32>, day: Option<u32>) -> serde_json::Value {
        serde_json::json!({ "year": year, "month": month, "day": day })
    }
}
