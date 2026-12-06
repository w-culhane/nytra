//! How an artist page presents its discography: releases grouped by kind
//! (Albums, EPs, Singles, Compilations, Soundtracks) and ordered newest first,
//! plus summary facts and top genres.

use std::cmp::Ordering;
use std::collections::HashMap;

use subsonic::Album;

use crate::album;

/// One section of an artist's discography.
pub struct Section<'a> {
    pub heading: &'static str,
    pub albums: Vec<&'a Album>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Group {
    Albums,
    Eps,
    Singles,
    Compilations,
    Soundtracks,
    Other,
}

impl Group {
    fn of(album: &Album) -> Self {
        match album::release_label(album) {
            Some("Album") => Self::Albums,
            Some("EP") => Self::Eps,
            Some("Single") => Self::Singles,
            Some("Compilation") => Self::Compilations,
            Some("Soundtrack") => Self::Soundtracks,
            _ => Self::Other,
        }
    }

    fn heading(self, any_typed: bool) -> &'static str {
        match self {
            Self::Albums => "Albums",
            Self::Eps => "EPs",
            Self::Singles => "Singles",
            Self::Compilations => "Compilations",
            Self::Soundtracks => "Soundtracks",
            // Servers without OpenSubsonic releaseTypes leave every release untyped.
            Self::Other if !any_typed => "Albums",
            Self::Other => "Other",
        }
    }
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
            make_album("Best Of", Some(2023), &["album", "compilation"], &[]),
        ];
        let secs = sections(&albums);
        let headings: Vec<_> = secs.iter().map(|s| s.heading).collect();
        assert_eq!(headings, ["Albums", "EPs", "Singles", "Compilations"]);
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
    fn summarizes_discography_and_top_genres() {
        let albums = vec![
            make_album("A", Some(2020), &["album"], &["Electronic", "Ambient"]),
            make_album("B", Some(2022), &["album"], &["electronic", "IDM"]),
        ];
        assert_eq!(summary(&albums), "2 releases · 10 tracks · 30 min");
        assert_eq!(genres(&albums, 2), ["Electronic", "Ambient"]);
    }
}
