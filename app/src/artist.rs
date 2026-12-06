//! How an artist page presents its discography: releases grouped by kind
//! (Albums, EPs, Singles, Compilations, Soundtracks) and ordered newest first,
//! plus summary facts and top genres.

use std::cmp::Ordering;
use std::collections::HashMap;

use subsonic::{Album, ArtistRef, Song};

use crate::album;

/// One piece of a formatted artist credit: either a clickable artist link or
/// joining text (e.g. `" & "`, `" feat. "`, `", "`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreditPart {
    Artist { id: String, name: String },
    Text(String),
}

/// Case-insensitive substring search returning the `(start, end)` byte range in
/// `haystack`. Handles UTF-8 safely without byte-length assumptions.
fn find_ci(haystack: &str, needle: &str) -> Option<(usize, usize)> {
    if needle.is_empty() {
        return None;
    }
    let needle_chars: Vec<char> = needle.to_lowercase().chars().collect();
    let indices: Vec<(usize, char)> = haystack.char_indices().collect();
    if indices.len() < needle_chars.len() {
        return None;
    }
    for start in 0..=indices.len() - needle_chars.len() {
        let matched = needle_chars.iter().enumerate().all(|(offset, &nc)| {
            let mut lower = indices[start + offset].1.to_lowercase();
            lower.next() == Some(nc) && lower.next().is_none()
        });
        if matched {
            let byte_start = indices[start].0;
            let (last_idx, last_ch) = indices[start + needle_chars.len() - 1];
            return Some((byte_start, last_idx + last_ch.len_utf8()));
        }
    }
    None
}

/// Splits an artist credit into clickable artist links and joining text.
/// Preserves original joiners from `display` (e.g. `"Noisia & Joe Seven"`,
/// `"Flume feat. Kai"`) when every artist in `refs` appears in order; otherwise
/// joins `refs` with `", "`. Falls back to the single `fallback_name` /
/// `fallback_id` when `refs` is empty.
pub fn credits(
    display: Option<&str>,
    fallback_name: Option<&str>,
    fallback_id: Option<&str>,
    refs: &[ArtistRef],
) -> Vec<CreditPart> {
    if refs.is_empty() {
        let Some(name) = display
            .or(fallback_name)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Vec::new();
        };
        return vec![match fallback_id.filter(|id| !id.is_empty()) {
            Some(id) => CreditPart::Artist {
                id: id.to_owned(),
                name: name.to_owned(),
            },
            None => CreditPart::Text(name.to_owned()),
        }];
    }
    if let Some(text) = display
        .or(fallback_name)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let mut parts = Vec::new();
        let mut rest = text;
        let mut all_matched = true;
        for r in refs {
            if let Some((start, end)) = find_ci(rest, &r.name) {
                if start > 0 {
                    parts.push(CreditPart::Text(rest[..start].to_owned()));
                }
                parts.push(CreditPart::Artist {
                    id: r.id.clone(),
                    name: rest[start..end].to_owned(),
                });
                rest = &rest[end..];
            } else {
                all_matched = false;
                break;
            }
        }
        if all_matched {
            if !rest.is_empty() {
                parts.push(CreditPart::Text(rest.to_owned()));
            }
            return parts;
        }
    }
    let mut parts = Vec::with_capacity(refs.len() * 2);
    for (i, r) in refs.iter().enumerate() {
        if i > 0 {
            parts.push(CreditPart::Text(", ".to_owned()));
        }
        parts.push(CreditPart::Artist {
            id: r.id.clone(),
            name: r.name.clone(),
        });
    }
    parts
}

pub fn album_credits(album: &Album) -> Vec<CreditPart> {
    credits(
        album.display_artist.as_deref(),
        album.artist.as_deref(),
        album.artist_id.as_deref(),
        &album.artists,
    )
}

pub fn song_credits(song: &Song) -> Vec<CreditPart> {
    credits(
        song.display_artist.as_deref(),
        song.artist.as_deref(),
        song.artist_id.as_deref(),
        &song.artists,
    )
}

/// Inline guest credit on a single-artist album (e.g. `"feat. Kai"`), with any
/// credited guest artists from `song.artists` made clickable.
pub fn guest_credits(song: &Song, album: &Album) -> Option<Vec<CreditPart>> {
    let guest_text = album::guest(song, album.artist.as_deref())?;
    let album_ids: Vec<&str> = album
        .artists
        .iter()
        .map(|a| a.id.as_str())
        .chain(album.artist_id.as_deref())
        .collect();
    let guest_refs: Vec<ArtistRef> = song
        .artists
        .iter()
        .filter(|a| !album_ids.contains(&a.id.as_str()))
        .cloned()
        .collect();
    if guest_refs.is_empty() {
        return Some(vec![CreditPart::Text(guest_text)]);
    }
    Some(credits(Some(&guest_text), None, None, &guest_refs))
}

/// Credited remixers on a song (from OpenSubsonic `contributors` with role
/// `"remixer"`), formatted as `"remix by …"` with clickable artist links.
pub fn remixer_credits(song: &Song) -> Option<Vec<CreditPart>> {
    let mut remixers: Vec<ArtistRef> = Vec::new();
    for c in &song.contributors {
        if c.role.eq_ignore_ascii_case("remixer") && !remixers.iter().any(|r| r.id == c.artist.id) {
            remixers.push(c.artist.clone());
        }
    }
    if remixers.is_empty() {
        return None;
    }
    let mut parts = vec![CreditPart::Text("remix by ".to_owned())];
    parts.extend(credits(None, None, None, &remixers));
    Some(parts)
}

/// Sorts auxiliary album lists ("Remixed", "Appears on") newest first.
pub fn sort_appearances(albums: &[Album]) -> Vec<&Album> {
    let mut list: Vec<&Album> = albums.iter().collect();
    list.sort_by(|a, b| newest_first(a, b));
    list
}

/// One section of an artist's discography.
pub struct Section<'a> {
    pub group: Group,
    pub heading: &'static str,
    pub albums: Vec<&'a Album>,
}

/// Release-type bucket for an artist's own discography.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    Albums,
    Eps,
    Singles,
    Remixes,
    Compilations,
    Soundtracks,
    Other,
}

impl Group {
    pub fn of(album: &Album) -> Self {
        if album::is_remix(album) {
            return Self::Remixes;
        }
        match album::release_label(album) {
            Some("Album") => Self::Albums,
            Some("EP") => Self::Eps,
            Some("Single") => Self::Singles,
            Some("Compilation") => Self::Compilations,
            Some("Soundtrack") => Self::Soundtracks,
            _ => Self::Other,
        }
    }

    /// Singular label and CSS class for showing the release kind on a card in
    /// the unified "All" discography grid.
    pub fn card_kind(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Albums => Some(("Album", "album")),
            Self::Eps => Some(("EP", "ep")),
            Self::Singles => Some(("Single", "single")),
            Self::Remixes => Some(("Remix", "remix")),
            Self::Compilations => Some(("Compilation", "compilation")),
            Self::Soundtracks => Some(("Soundtrack", "soundtrack")),
            Self::Other => None,
        }
    }

    fn heading(self, any_typed: bool) -> &'static str {
        match self {
            Self::Albums => "Albums",
            Self::Eps => "EPs",
            Self::Singles => "Singles",
            Self::Remixes => "Remixes",
            Self::Compilations => "Compilations",
            Self::Soundtracks => "Soundtracks",
            // Servers without OpenSubsonic releaseTypes leave every release untyped.
            Self::Other if !any_typed => "Albums",
            Self::Other => "Other",
        }
    }
}

/// Which subset of releases is shown on an artist page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    /// All of the artist's own releases, newest first.
    All,
    /// One release-type bucket of the artist's own releases.
    Group(Group),
    /// Releases by other artists that this artist remixed.
    Remixed,
    /// Releases by other artists that this artist appears on.
    AppearsOn,
}

/// One selectable tab in the artist page's filter bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tab {
    pub filter: Filter,
    pub label: &'static str,
    pub count: usize,
    /// True for auxiliary tabs (`Remixed`, `Appears on`), separated from the
    /// artist's own discography tabs.
    pub auxiliary: bool,
}

/// Builds the filter tabs for an artist page and picks the default active tab.
///
/// Includes `"All"` only when the artist has 2+ release-type sections of their
/// own. Auxiliary tabs (`Remixed`, `Appears on`) follow when non-empty.
pub fn tabs(sections: &[Section<'_>], remixed: usize, appears_on: usize) -> Vec<Tab> {
    let mut out = Vec::new();
    let own_total: usize = sections.iter().map(|s| s.albums.len()).sum();
    if sections.len() > 1 {
        out.push(Tab {
            filter: Filter::All,
            label: "All",
            count: own_total,
            auxiliary: false,
        });
    }
    for sec in sections {
        out.push(Tab {
            filter: Filter::Group(sec.group),
            label: sec.heading,
            count: sec.albums.len(),
            auxiliary: false,
        });
    }
    if remixed > 0 {
        out.push(Tab {
            filter: Filter::Remixed,
            label: "Remixed",
            count: remixed,
            auxiliary: true,
        });
    }
    if appears_on > 0 {
        out.push(Tab {
            filter: Filter::AppearsOn,
            label: "Appears on",
            count: appears_on,
            auxiliary: true,
        });
    }
    out
}

/// All of the artist's own releases, ordered newest first (for the `"All"` view).
pub fn all_newest_first(albums: &[Album]) -> Vec<&Album> {
    let mut list: Vec<&Album> = albums.iter().collect();
    list.sort_by(|a, b| newest_first(a, b));
    list
}

/// When the music first came out: original release date, else edition date,
/// else bare year. Unknown month/day counts as 0.
fn released(album: &Album) -> Option<(u32, u32, u32)> {
    let (o, r) = (album.original_release_date, album.release_date);
    let d = if o.year.is_some() { o } else { r };
    match d.year {
        Some(y) => Some((y, d.month.unwrap_or(0), d.day.unwrap_or(0))),
        None => album.year.map(|y| (y, 0, 0)),
    }
}

/// Newest first, undated last, ties by sort name A–Z.
fn newest_first(a: &Album, b: &Album) -> Ordering {
    match (released(a), released(b)) {
        (Some(da), Some(db)) => db.cmp(&da),
        (da, db) => db.is_some().cmp(&da.is_some()),
    }
    .then_with(|| {
        let na = a.sort_name.as_deref().unwrap_or(&a.name).to_lowercase();
        let nb = b.sort_name.as_deref().unwrap_or(&b.name).to_lowercase();
        na.cmp(&nb)
    })
}

/// Groups `albums` by release type (Albums, EPs, Singles, Compilations,
/// Soundtracks, Other), with each group ordered newest first.
pub fn sections(albums: &[Album]) -> Vec<Section<'_>> {
    let mut by_group: Vec<(Group, Vec<&Album>)> = Vec::new();
    let any_typed = albums.iter().any(|a| Group::of(a) != Group::Other);
    for a in albums {
        let g = Group::of(a);
        match by_group.iter_mut().find(|(k, _)| *k == g) {
            Some((_, list)) => list.push(a),
            None => by_group.push((g, vec![a])),
        }
    }
    by_group.sort_by_key(|(g, _)| *g);
    by_group
        .into_iter()
        .map(|(g, mut list)| {
            list.sort_by(|a, b| newest_first(a, b));
            Section {
                group: g,
                heading: g.heading(any_typed),
                albums: list,
            }
        })
        .collect()
}

/// "5 releases · 48 tracks · 3 hr 12 min" (omitting tracks/duration if 0).
pub fn summary(albums: &[Album]) -> String {
    let n = albums.len();
    let releases = if n == 1 {
        "1 release".to_owned()
    } else {
        format!("{n} releases")
    };
    let tracks: u32 = albums.iter().map(|a| a.song_count).sum();
    let duration: u32 = albums.iter().map(|a| a.duration).sum();
    if tracks == 0 {
        return releases;
    }
    let track_label = if tracks == 1 { "track" } else { "tracks" };
    if duration == 0 {
        return format!("{releases} · {tracks} {track_label}");
    }
    format!(
        "{releases} · {tracks} {track_label} · {}",
        album::length(duration, tracks)
    )
}

/// Up to `limit` genres across `albums`, most common first (case-insensitive).
pub fn genres(albums: &[Album], limit: usize) -> Vec<String> {
    let mut counts: HashMap<String, (String, usize)> = HashMap::new();
    for a in albums {
        for g in album::genres(a) {
            let key = g.to_lowercase();
            counts
                .entry(key)
                .and_modify(|(_, c)| *c += 1)
                .or_insert_with(|| (g.to_owned(), 1));
        }
    }
    let mut list: Vec<(String, usize)> = counts.into_values().collect();
    list.sort_by(|(na, ca), (nb, cb)| {
        cb.cmp(ca)
            .then_with(|| na.to_lowercase().cmp(&nb.to_lowercase()))
    });
    list.into_iter().take(limit).map(|(name, _)| name).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn make_album(name: &str, year: Option<u32>, types: &[&str], genres: &[&str]) -> Album {
        serde_json::from_value(json!({
            "id": name,
            "name": name,
            "year": year,
            "releaseTypes": types,
            "genres": genres.iter().map(|g| json!({ "name": g })).collect::<Vec<_>>(),
            "songCount": 5,
            "duration": 900,
        }))
        .unwrap()
    }

    #[test]
    fn groups_by_release_type_newest_first() {
        let albums = vec![
            make_album("Single B", Some(2020), &["single"], &[]),
            make_album("Old LP", Some(2015), &["album"], &[]),
            make_album("New LP", Some(2024), &["album"], &[]),
            make_album("Undated LP", None, &["album"], &[]),
            make_album("An EP", Some(2022), &["ep"], &[]),
            make_album("Remix LP", Some(2021), &["album", "remix"], &[]),
            make_album("Best Of", Some(2023), &["album", "compilation"], &[]),
        ];
        let secs = sections(&albums);
        let headings: Vec<_> = secs.iter().map(|s| s.heading).collect();
        assert_eq!(
            headings,
            ["Albums", "EPs", "Singles", "Remixes", "Compilations"]
        );
        let lp_names: Vec<_> = secs[0].albums.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(lp_names, ["New LP", "Old LP", "Undated LP"]);
    }

    #[test]
    fn untyped_releases_fall_under_albums_when_all_untyped() {
        let albums = vec![
            make_album("First", Some(2018), &[], &[]),
            make_album("Second", Some(2021), &[], &[]),
        ];
        let secs = sections(&albums);
        assert_eq!(secs.len(), 1);
        assert_eq!(secs[0].heading, "Albums");
        assert_eq!(secs[0].albums[0].name, "Second");
    }

    #[test]
    fn builds_tabs_with_all_only_for_multiple_release_types() {
        let single_type = vec![make_album("LP", Some(2022), &["album"], &[])];
        let secs = sections(&single_type);
        let t = tabs(&secs, 0, 2);
        assert_eq!(
            t.iter()
                .map(|t| (t.label, t.count, t.auxiliary))
                .collect::<Vec<_>>(),
            vec![("Albums", 1, false), ("Appears on", 2, true)]
        );

        let multi_type = vec![
            make_album("LP", Some(2020), &["album"], &[]),
            make_album("An EP", Some(2023), &["ep"], &[]),
            make_album("A Single", Some(2024), &["single"], &[]),
        ];
        let secs = sections(&multi_type);
        let t = tabs(&secs, 1, 0);
        assert_eq!(
            t.iter()
                .map(|t| (t.label, t.count, t.auxiliary))
                .collect::<Vec<_>>(),
            vec![
                ("All", 3, false),
                ("Albums", 1, false),
                ("EPs", 1, false),
                ("Singles", 1, false),
                ("Remixed", 1, true),
            ]
        );
        let newest: Vec<_> = all_newest_first(&multi_type)
            .iter()
            .map(|a| a.name.as_str())
            .collect();
        assert_eq!(newest, ["A Single", "An EP", "LP"]);
    }

    #[test]
    fn summarizes_discography_and_top_genres() {
        let albums = vec![
            make_album("A", Some(2020), &["album"], &["Electronic", "Ambient"]),
            make_album("B", Some(2022), &["album"], &["electronic", "IDM"]),
        ];
        assert_eq!(summary(&albums), "2 releases · 10 tracks · 30 min");
        assert_eq!(genres(&albums, 2), ["Electronic", "Ambient"]);
    }

    #[test]
    fn splits_multi_artist_credits_preserving_joiners() {
        let refs = vec![
            ArtistRef {
                id: "1".into(),
                name: "Noisia".into(),
            },
            ArtistRef {
                id: "2".into(),
                name: "Joe Seven".into(),
            },
        ];
        assert_eq!(
            credits(Some("Noisia & Joe Seven"), None, Some("1"), &refs),
            vec![
                CreditPart::Artist {
                    id: "1".into(),
                    name: "Noisia".into(),
                },
                CreditPart::Text(" & ".into()),
                CreditPart::Artist {
                    id: "2".into(),
                    name: "Joe Seven".into(),
                },
            ]
        );
        // Falls back to comma-separated when display doesn't match all names.
        assert_eq!(
            credits(Some("Various"), None, None, &refs),
            vec![
                CreditPart::Artist {
                    id: "1".into(),
                    name: "Noisia".into(),
                },
                CreditPart::Text(", ".into()),
                CreditPart::Artist {
                    id: "2".into(),
                    name: "Joe Seven".into(),
                },
            ]
        );
        // Falls back to single artistId when OpenSubsonic artists array is absent.
        assert_eq!(
            credits(None, Some("Flume"), Some("f1"), &[]),
            vec![CreditPart::Artist {
                id: "f1".into(),
                name: "Flume".into(),
            }]
        );
    }

    #[test]
    fn links_inline_guest_artists() {
        let alb: Album = serde_json::from_value(json!({
            "id": "a1",
            "name": "Skin",
            "artist": "Flume",
            "artistId": "ar-flume",
            "artists": [{ "id": "ar-flume", "name": "Flume" }],
        }))
        .unwrap();
        let song: Song = serde_json::from_value(json!({
            "id": "s1",
            "title": "Never Be Like You",
            "artist": "Flume feat. Kai",
            "artistId": "ar-flume",
            "artists": [
                { "id": "ar-flume", "name": "Flume" },
                { "id": "ar-kai", "name": "Kai" }
            ],
        }))
        .unwrap();
        assert_eq!(
            guest_credits(&song, &alb),
            Some(vec![
                CreditPart::Text("feat. ".into()),
                CreditPart::Artist {
                    id: "ar-kai".into(),
                    name: "Kai".into(),
                },
            ])
        );
    }

    #[test]
    fn formats_remixer_contributors() {
        let song: Song = serde_json::from_value(json!({
            "id": "s1",
            "title": "C O S M (Daniel Avery remix)",
            "contributors": [
                { "role": "producer", "artist": { "id": "p1", "name": "Prod" } },
                { "role": "remixer", "artist": { "id": "r1", "name": "Daniel Avery" } }
            ]
        }))
        .unwrap();
        assert_eq!(
            remixer_credits(&song),
            Some(vec![
                CreditPart::Text("remix by ".into()),
                CreditPart::Artist {
                    id: "r1".into(),
                    name: "Daniel Avery".into(),
                },
            ])
        );
    }
}
