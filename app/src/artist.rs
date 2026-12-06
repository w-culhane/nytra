//! How an artist page presents its discography: releases grouped by kind
//! (Albums, EPs, Singles, Compilations, Soundtracks) and ordered newest first,
//! plus summary facts and top genres.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use library::RemixedTrack;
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

/// Case-insensitive whole-word search returning the `(start, end)` byte range
/// in `haystack`. Ensures matched remixer names aren't substrings of another word.
fn find_ci_word(haystack: &str, needle: &str) -> Option<(usize, usize)> {
    if needle.is_empty() {
        return None;
    }
    let needle_chars: Vec<char> = needle.to_lowercase().chars().collect();
    let indices: Vec<(usize, char)> = haystack.char_indices().collect();
    if indices.len() < needle_chars.len() {
        return None;
    }
    for start in 0..=indices.len() - needle_chars.len() {
        let before_ok = start == 0 || !indices[start - 1].1.is_alphanumeric();
        let after_idx = start + needle_chars.len();
        let after_ok = after_idx == indices.len() || !indices[after_idx].1.is_alphanumeric();
        if !before_ok || !after_ok {
            continue;
        }
        let matched = needle_chars.iter().enumerate().all(|(offset, &nc)| {
            let mut lower = indices[start + offset].1.to_lowercase();
            lower.next() == Some(nc) && lower.next().is_none()
        });
        if matched {
            let byte_start = indices[start].0;
            let (last_idx, last_ch) = indices[after_idx - 1];
            return Some((byte_start, last_idx + last_ch.len_utf8()));
        }
    }
    None
}

/// Text that joins the names in an artist credit. Matched ASCII
/// case-insensitively; longer joiners come before their own prefixes.
const JOINERS: &[&str] = &[
    " featuring ",
    " feat. ",
    " feat ",
    " with ",
    " and ",
    " vs. ",
    " ft. ",
    " vs ",
    " ft ",
    " & ",
    " x ",
    " / ",
    " • ",
    ", ",
    "; ",
];

/// The joiner starting at byte `at` of `text`, if any. At the very start of
/// the text a joiner may lack its leading space (e.g. `"feat. Kai"`).
fn joiner_at(text: &str, at: usize) -> Option<usize> {
    let rest = text.get(at..)?;
    JOINERS.iter().find_map(|j| {
        let j = if at == 0 { j.trim_start() } else { j };
        rest.get(..j.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(j))
            .then_some(j.len())
    })
}

/// Splits `gap`, a stretch of credit text naming none of the linked artists as
/// the server spells them, into the `(start, end)` byte ranges of the `count`
/// names it holds. A lone name keeps any joiner inside it (`"Simon & Garfunkel"`);
/// several names must be separated by exactly `count - 1` joiners.
fn alias_ranges(gap: &str, count: usize) -> Option<Vec<(usize, usize)>> {
    let mut names: Vec<(usize, usize)> = Vec::new();
    let mut name_start = None;
    let mut at = 0;
    while at < gap.len() {
        if let Some(len) = joiner_at(gap, at) {
            if let Some(start) = name_start.take() {
                names.push((start, at));
            }
            at += len;
        } else {
            name_start.get_or_insert(at);
            at += gap[at..].chars().next().map_or(1, char::len_utf8);
        }
    }
    if let Some(start) = name_start {
        names.push((start, gap.len()));
    }
    if count == 1 && !names.is_empty() {
        names = vec![(names[0].0, names[names.len() - 1].1)];
    }
    (names.len() == count
        && names
            .iter()
            .all(|&(start, end)| !gap[start..end].trim().is_empty()))
    .then_some(names)
}

/// Lays `refs` over the credit `text` in order, keeping the text's own
/// joiners and spellings. An artist the text names differently from the server
/// (an alias such as `"N’to"` for `"NTO"`) takes the name left between its
/// neighbours. `None` if the text can't be divided among `refs` that way.
fn credits_over(text: &str, refs: &[ArtistRef]) -> Option<Vec<CreditPart>> {
    let mut parts = Vec::new();
    let mut cursor = 0;
    // Artists not found by name since the last one that was.
    let mut aliases: Vec<&ArtistRef> = Vec::new();
    let fill = |parts: &mut Vec<CreditPart>, gap: &str, aliases: &mut Vec<&ArtistRef>| {
        if aliases.is_empty() {
            if !gap.is_empty() {
                parts.push(CreditPart::Text(gap.to_owned()));
            }
            return Some(());
        }
        let mut at = 0;
        let ranges = alias_ranges(gap, aliases.len())?;
        for (r, (start, end)) in aliases.drain(..).zip(ranges) {
            if start > at {
                parts.push(CreditPart::Text(gap[at..start].to_owned()));
            }
            parts.push(CreditPart::Artist {
                id: r.id.clone(),
                name: gap[start..end].to_owned(),
            });
            at = end;
        }
        if at < gap.len() {
            parts.push(CreditPart::Text(gap[at..].to_owned()));
        }
        Some(())
    };
    for r in refs {
        let Some((start, end)) = find_ci(&text[cursor..], &r.name) else {
            aliases.push(r);
            continue;
        };
        let (start, end) = (cursor + start, cursor + end);
        fill(&mut parts, &text[cursor..start], &mut aliases)?;
        parts.push(CreditPart::Artist {
            id: r.id.clone(),
            name: text[start..end].to_owned(),
        });
        cursor = end;
    }
    fill(&mut parts, &text[cursor..], &mut aliases)?;
    Some(parts)
}

/// Splits an artist credit into clickable artist links and joining text.
/// Preserves the wording of `display` (e.g. `"Noisia & Joe Seven"`,
/// `"Flume feat. Kai"`) when it can be divided among `refs` in order, linking
/// a name the server spells differently to the artist in that position;
/// otherwise joins `refs` with `", "`. Falls back to the single
/// `fallback_name` / `fallback_id` when `refs` is empty.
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
    if let Some(parts) = display
        .or(fallback_name)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|text| credits_over(text, refs))
    {
        return parts;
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

/// Deduplicated `remixer` contributors on a song.
pub fn remixer_refs(song: &Song) -> Vec<ArtistRef> {
    let mut remixers: Vec<ArtistRef> = Vec::new();
    for c in &song.contributors {
        if c.role.eq_ignore_ascii_case("remixer") && !remixers.iter().any(|r| r.id == c.artist.id) {
            remixers.push(c.artist.clone());
        }
    }
    remixers
}

/// Splits a song title so any `remixer` contributor already named in the title
/// (e.g. `"C O S M (Daniel Avery remix)"`) becomes a clickable artist link in
/// place, avoiding a duplicate `"remix by …"` suffix. Any remixer not named in
/// the title is returned as `"remix by …"` in the second element.
pub fn title_with_remixers(song: &Song) -> (Vec<CreditPart>, Option<Vec<CreditPart>>) {
    let remixers = remixer_refs(song);
    if remixers.is_empty() {
        return (vec![CreditPart::Text(song.title.clone())], None);
    }
    let mut spans: Vec<(usize, usize, &ArtistRef)> = Vec::new();
    let mut unmatched: Vec<ArtistRef> = Vec::new();
    for r in &remixers {
        if let Some((start, end)) = find_ci_word(&song.title, &r.name)
            && !spans.iter().any(|&(s, e, _)| start < e && end > s)
        {
            spans.push((start, end, r));
        } else {
            unmatched.push(r.clone());
        }
    }
    let title_parts = if spans.is_empty() {
        vec![CreditPart::Text(song.title.clone())]
    } else {
        spans.sort_by_key(|&(start, _, _)| start);
        let mut parts = Vec::with_capacity(spans.len() * 2 + 1);
        let mut cursor = 0;
        for (start, end, r) in spans {
            if start > cursor {
                parts.push(CreditPart::Text(song.title[cursor..start].to_owned()));
            }
            parts.push(CreditPart::Artist {
                id: r.id.clone(),
                name: song.title[start..end].to_owned(),
            });
            cursor = end;
        }
        if cursor < song.title.len() {
            parts.push(CreditPart::Text(song.title[cursor..].to_owned()));
        }
        parts
    };
    let extra = if unmatched.is_empty() {
        None
    } else {
        let mut parts = vec![CreditPart::Text("remix by ".to_owned())];
        parts.extend(credits(None, None, None, &unmatched));
        Some(parts)
    };
    (title_parts, extra)
}

/// Sorts auxiliary album lists ("Appears on") newest first.
pub fn sort_appearances(albums: &[Album]) -> Vec<&Album> {
    let mut list: Vec<&Album> = albums.iter().collect();
    list.sort_by(|a, b| newest_first(a, b));
    list
}

/// Sorts tracks remixed by an artist newest first by parent album, then track order.
pub fn sort_remixed_tracks(tracks: &[RemixedTrack]) -> Vec<&RemixedTrack> {
    let mut list: Vec<&RemixedTrack> = tracks.iter().collect();
    list.sort_by(|a, b| {
        newest_first(&a.album, &b.album)
            .then_with(|| a.album.id.cmp(&b.album.id))
            .then_with(|| {
                (
                    a.song.disc_number.unwrap_or(1),
                    a.song.track.unwrap_or(0),
                    a.song.title.to_lowercase(),
                )
                    .cmp(&(
                        b.song.disc_number.unwrap_or(1),
                        b.song.track.unwrap_or(0),
                        b.song.title.to_lowercase(),
                    ))
            })
    });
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

/// "5 remixes · 28 min" (for remix-only artists with no own releases).
pub fn remixes_summary(tracks: &[RemixedTrack]) -> String {
    let n = tracks.len();
    let label = if n == 1 {
        "1 remix".to_owned()
    } else {
        format!("{n} remixes")
    };
    let duration: u32 = tracks
        .iter()
        .map(|t| t.song.duration.unwrap_or(0))
        .fold(0u32, u32::saturating_add);
    if duration == 0 {
        return label;
    }
    format!("{label} · {}", album::length(duration, n as u32))
}

/// Up to `limit` genres from the unique parent albums of `tracks`.
pub fn genres_from_remixes(tracks: &[RemixedTrack], limit: usize) -> Vec<String> {
    let mut seen = HashSet::new();
    let albums: Vec<Album> = tracks
        .iter()
        .filter(|t| seen.insert(t.album.id.as_str()))
        .map(|t| t.album.clone())
        .collect();
    genres(&albums, limit)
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

    fn artist_ref(id: &str, name: &str) -> ArtistRef {
        ArtistRef {
            id: id.into(),
            name: name.into(),
        }
    }

    fn linked(id: &str, name: &str) -> CreditPart {
        CreditPart::Artist {
            id: id.into(),
            name: name.into(),
        }
    }

    fn text(s: &str) -> CreditPart {
        CreditPart::Text(s.into())
    }

    #[test]
    fn links_alias_spellings_to_the_artist_in_that_position() {
        // One artist credited under an earlier spelling, between two exact names.
        let refs = [
            artist_ref("w", "Worakls"),
            artist_ref("n", "NTO"),
            artist_ref("j", "Joachim Pastor"),
        ];
        assert_eq!(
            credits(Some("Worakls, N’to & Joachim Pastor"), None, None, &refs),
            vec![
                linked("w", "Worakls"),
                text(", "),
                linked("n", "N’to"),
                text(" & "),
                linked("j", "Joachim Pastor"),
            ]
        );
        // A sole artist credited under a former name, joiner and all.
        assert_eq!(
            credits(
                Some("RÜFÜS"),
                None,
                None,
                &[artist_ref("r", "RÜFÜS DU SOL")]
            ),
            vec![linked("r", "RÜFÜS")]
        );
        assert_eq!(
            credits(
                Some("Simon & Garfunkel"),
                None,
                None,
                &[artist_ref("s", "Simon and Garfunkel")]
            ),
            vec![linked("s", "Simon & Garfunkel")]
        );
        // Aliases at either end, and two in a row.
        let refs = [artist_ref("n", "NTO"), artist_ref("r", "RÜFÜS DU SOL")];
        assert_eq!(
            credits(Some("N’to feat. RÜFÜS"), None, None, &refs),
            vec![linked("n", "N’to"), text(" feat. "), linked("r", "RÜFÜS")]
        );
        // A guest credit starts with its joiner.
        assert_eq!(
            credits(Some("feat. N’to"), None, None, &[artist_ref("n", "NTO")]),
            vec![text("feat. "), linked("n", "N’to")]
        );
        // Too few names for the artists: list the artists as the server names them.
        let refs = [artist_ref("w", "Worakls"), artist_ref("n", "NTO")];
        assert_eq!(
            credits(Some("Worakls"), None, None, &refs),
            vec![linked("w", "Worakls"), text(", "), linked("n", "NTO")]
        );
        // A lone alias takes everything between its neighbours' joiners.
        let refs = [
            artist_ref("w", "Worakls"),
            artist_ref("n", "NTO"),
            artist_ref("j", "Joachim Pastor"),
        ];
        assert_eq!(
            credits(Some("Worakls, A, B, C & Joachim Pastor"), None, None, &refs).len(),
            5
        );
        assert_eq!(
            credits(Some("Worakls, A, B, C & Joachim Pastor"), None, None, &refs)[2],
            linked("n", "A, B, C")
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
        // When the remixer is already named in the title, link in place with no suffix.
        assert_eq!(
            title_with_remixers(&song),
            (
                vec![
                    CreditPart::Text("C O S M (".into()),
                    CreditPart::Artist {
                        id: "r1".into(),
                        name: "Daniel Avery".into(),
                    },
                    CreditPart::Text(" remix)".into()),
                ],
                None,
            )
        );
        // When not named in the title (or only a substring of another word), keep the suffix.
        let unmentioned: Song = serde_json::from_value(json!({
            "id": "s2",
            "title": "Track (Club Mix)",
            "contributors": [
                { "role": "remixer", "artist": { "id": "r2", "name": "Mix" } },
                { "role": "remixer", "artist": { "id": "r3", "name": "Clu" } },
                { "role": "remixer", "artist": { "id": "r4", "name": "Burial" } }
            ]
        }))
        .unwrap();
        let (title_parts, extra) = title_with_remixers(&unmentioned);
        assert_eq!(
            title_parts,
            vec![
                CreditPart::Text("Track (Club ".into()),
                CreditPart::Artist {
                    id: "r2".into(),
                    name: "Mix".into(),
                },
                CreditPart::Text(")".into()),
            ]
        );
        assert_eq!(
            extra,
            Some(vec![
                CreditPart::Text("remix by ".into()),
                CreditPart::Artist {
                    id: "r3".into(),
                    name: "Clu".into(),
                },
                CreditPart::Text(", ".into()),
                CreditPart::Artist {
                    id: "r4".into(),
                    name: "Burial".into(),
                },
            ])
        );
    }

    #[test]
    fn summarizes_remix_only_artists() {
        let alb = make_album("Orig", Some(2023), &["album"], &["Techno"]);
        let make = |id: &str, dur: u32| RemixedTrack {
            song: serde_json::from_value(json!({
                "id": id,
                "title": id,
                "duration": dur,
            }))
            .unwrap(),
            album: alb.clone(),
        };
        assert_eq!(remixes_summary(&[make("s1", 252)]), "1 remix · 4:12");
        assert_eq!(
            remixes_summary(&[make("s1", 360), make("s2", 360)]),
            "2 remixes · 12 min"
        );
        assert_eq!(
            genres_from_remixes(&[make("s1", 200), make("s2", 200)], 5),
            ["Techno"]
        );
    }
}
