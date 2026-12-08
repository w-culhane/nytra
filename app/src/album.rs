//! How an album page presents its release: the kind of release, the discs, and
//! who is credited on each track.

use subsonic::{Album, AlbumWithSongs, ItemDate, Song};

/// "Album", "EP", "Single", "Compilation" or "Soundtrack", when the server says.
pub fn release_label(album: &Album) -> Option<&'static str> {
    let has = |t: &str| {
        album
            .release_types
            .iter()
            .any(|r| r.eq_ignore_ascii_case(t))
    };
    let primary = album.release_types.first()?.to_ascii_lowercase();
    Some(match primary.as_str() {
        "album" if has("compilation") || album.is_compilation == Some(true) => "Compilation",
        "album" if has("soundtrack") => "Soundtrack",
        "album" => "Album",
        "ep" => "EP",
        "single" => "Single",
        _ => return None,
    })
}

/// Whether the server marks this release as a remix release (`releaseTypes`
/// contains `"remix"`).
pub fn is_remix(album: &Album) -> bool {
    album
        .release_types
        .iter()
        .any(|r| r.eq_ignore_ascii_case("remix"))
}

/// Most genres shown on an album page, so a heavily tagged release cannot
/// push the play buttons far down the column.
pub const MAX_GENRES: usize = 6;

/// The album's genres from the OpenSubsonic list, or the single classic genre
/// when the server sends no list, up to [`MAX_GENRES`].
pub fn genres(album: &Album) -> Vec<&str> {
    let mut names: Vec<&str> = Vec::new();
    let listed = album.genres.iter().map(|g| g.name.trim());
    for name in listed.chain(album.genre.as_deref().map(str::trim)) {
        if !name.is_empty() && !names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
            names.push(name);
            if names.len() == MAX_GENRES {
                break;
            }
        }
    }
    names
}

/// The year the music first came out: the original release's, else the album's.
pub fn year(album: &Album) -> Option<u32> {
    album.original_release_date.year.or(album.year)
}

/// When and on what label it came out: "Released April 5, 2010 on Vision
/// Recordings", then "Reissued April 9, 2012" for a later edition. A bare year
/// reads "Released in 1997 on Rhino"; with neither date nor label, nothing.
pub fn release_lines(album: &Album) -> Vec<String> {
    let (original, edition) = (album.original_release_date, album.release_date);
    let first = if original.year.is_some() {
        original
    } else {
        edition
    };
    let when = match (first.month, date(first)) {
        (Some(_), Some(d)) => Some(d),
        (None, Some(year)) => Some(format!("in {year}")),
        _ => None,
    };
    // MusicBrainz names placeholders in brackets: "[no label]" marks a
    // self-release, "[unknown]" a gap. Neither is a label to name.
    let placeholder = |n: &str| n.starts_with('[') && n.ends_with(']');
    let labels: Vec<&str> = album
        .record_labels
        .iter()
        .map(|l| l.name.trim())
        .filter(|n| !n.is_empty() && !placeholder(n))
        .collect();
    let on = (!labels.is_empty()).then(|| format!("on {}", labels.join(", ")));
    let mut lines = Vec::new();
    if when.is_some() || on.is_some() {
        let parts: Vec<String> = ["Released".to_string()]
            .into_iter()
            .chain(when)
            .chain(on)
            .collect();
        lines.push(parts.join(" "));
    }
    if original.year.is_some() && edition.year.is_some() && edition != original {
        lines.extend(date(edition).map(|d| format!("Reissued {d}")));
    }
    lines
}

/// "April 5, 2010", "April 2010" or "2010", as far as the date is known.
fn date(d: ItemDate) -> Option<String> {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let year = d.year?;
    let month = d.month.and_then(|m| MONTHS.get(m.checked_sub(1)? as usize));
    Some(match (d.day, month) {
        (Some(day), Some(month)) => format!("{month} {day}, {year}"),
        (None, Some(month)) => format!("{month} {year}"),
        _ => year.to_string(),
    })
}

/// The release's length in words: "1 hr 53 min", "34 min"; a single track
/// shorter than that keeps its exact "3:09".
pub fn length(secs: u32, tracks: u32) -> String {
    let (h, m) = (secs / 3600, (secs % 3600 + 30) / 60);
    match (h, m) {
        (0, _) if tracks <= 1 || secs < 600 => crate::fmt_duration(secs),
        (0, 60) => "1 hr".to_string(),
        (0, m) => format!("{m} min"),
        (h, 60) => format!("{} hr", h + 1),
        (h, 0) => format!("{h} hr"),
        (h, m) => format!("{h} hr {m} min"),
    }
}

/// One disc's tracks, with each track's position in the album (its queue index).
pub struct Disc<'a> {
    /// "Disc 2 · The Mixtape"; `None` when the album has only one disc.
    pub heading: Option<String>,
    pub songs: Vec<(usize, &'a Song)>,
}

/// The album's songs in their order, split wherever the disc number changes.
pub fn discs(album: &AlbumWithSongs) -> Vec<Disc<'_>> {
    let mut discs: Vec<(u32, Vec<(usize, &Song)>)> = Vec::new();
    for (i, song) in album.song.iter().enumerate() {
        let n = song.disc_number.unwrap_or(1);
        match discs.last_mut() {
            Some((last, songs)) if *last == n => songs.push((i, song)),
            _ => discs.push((n, vec![(i, song)])),
        }
    }
    let several = discs.len() > 1;
    discs
        .into_iter()
        .map(|(n, songs)| Disc {
            heading: several.then(|| {
                let title = album
                    .album
                    .disc_titles
                    .iter()
                    .find(|d| d.disc == n)
                    .map(|d| d.title.trim())
                    .filter(|t| !t.is_empty());
                match title {
                    Some(t) => format!("Disc {n} · {t}"),
                    None => format!("Disc {n}"),
                }
            }),
            songs,
        })
        .collect()
}

/// Whether tracks need their own artist column: a compilation, or tracks by
/// someone other than the album artist. Guests ("Flume feat. Kai") don't count;
/// they are named beside the title instead (see [`guest`]).
pub fn artist_column(album: &AlbumWithSongs) -> bool {
    if album.album.is_compilation == Some(true) {
        return true;
    }
    let lead = album.album.artist.as_deref().unwrap_or("");
    album
        .song
        .iter()
        .filter_map(|s| s.artist.as_deref())
        .any(|artist| lead.is_empty() || remainder(artist, lead).is_none())
}

/// Who joins the album artist on a track, e.g. "feat. Kai" for "Flume feat. Kai"
/// on a Flume album, or "with Joe Seven" for "Noisia & Joe Seven".
pub fn guest(song: &Song, album_artist: Option<&str>) -> Option<String> {
    let rest = remainder(song.artist.as_deref()?, album_artist?)?.trim();
    if rest.is_empty() {
        return None;
    }
    // A bare joiner reads oddly beside a title; feat./vs./with stay as written.
    for joiner in ["&", ",", "and ", "x ", "+"] {
        if let Some(names) = rest.strip_prefix(joiner) {
            return Some(format!("with {}", names.trim_start()));
        }
    }
    Some(rest.to_string())
}

/// What follows `lead` at the start of `artist`, if it starts there as a whole name.
fn remainder<'a>(artist: &'a str, lead: &str) -> Option<&'a str> {
    let head = artist.get(..lead.len())?;
    let rest = &artist[lead.len()..];
    let whole_name = rest.chars().next().is_none_or(|c| !c.is_alphanumeric());
    (head.eq_ignore_ascii_case(lead) && whole_name).then_some(rest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn album(value: serde_json::Value) -> AlbumWithSongs {
        let mut value = value;
        value["id"] = json!("a");
        value["name"] = json!("A");
        serde_json::from_value(value).unwrap()
    }

    fn song(artist: &str, disc: u32) -> serde_json::Value {
        json!({ "id": format!("{artist}{disc}"), "title": "t", "artist": artist, "discNumber": disc })
    }

    #[test]
    fn labels_releases() {
        let label = |v| release_label(&album(v).album);
        assert_eq!(
            label(json!({ "releaseTypes": ["ep", "remix"] })),
            Some("EP")
        );
        assert_eq!(label(json!({ "releaseTypes": ["single"] })), Some("Single"));
        assert_eq!(
            label(json!({ "releaseTypes": ["album", "compilation"] })),
            Some("Compilation")
        );
        assert_eq!(label(json!({ "releaseTypes": ["album"] })), Some("Album"));
        assert_eq!(label(json!({})), None);
    }

    #[test]
    fn lists_genres_up_to_the_cap() {
        let g = |v| {
            genres(&album(v).album)
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            g(json!({ "genre": "Drum and Bass",
                "genres": [{ "name": "Drum and Bass" }, { "name": "Neurofunk" }] })),
            ["Drum and Bass", "Neurofunk"]
        );
        assert_eq!(g(json!({ "genre": "Ambient" })), ["Ambient"]);
        assert!(g(json!({ "genre": "", "genres": [] })).is_empty());
        let many: Vec<_> = (0..MAX_GENRES + 3)
            .map(|i| json!({ "name": format!("Genre {i}") }))
            .collect();
        assert_eq!(g(json!({ "genres": many })).len(), MAX_GENRES);
    }

    #[test]
    fn release_lines_with_label() {
        let lines = |v| release_lines(&album(v).album);
        // A reissue: first released 2010, this edition 2012.
        let reissue = json!({
            "year": 2010,
            "originalReleaseDate": { "year": 2010, "month": 4, "day": 5 },
            "releaseDate": { "year": 2012, "month": 4, "day": 9 },
            "recordLabels": [{ "name": "Vision Recordings" }],
        });
        assert_eq!(year(&album(reissue.clone()).album), Some(2010));
        assert_eq!(
            lines(reissue),
            [
                "Released April 5, 2010 on Vision Recordings",
                "Reissued April 9, 2012"
            ]
        );
        let same = json!({ "year": 2024, "month": 5, "day": 5 });
        assert_eq!(
            lines(json!({ "originalReleaseDate": same, "releaseDate": same,
                "recordLabels": [{ "name": "Flyance Records" }] })),
            ["Released May 5, 2024 on Flyance Records"]
        );
        assert_eq!(
            lines(
                json!({ "originalReleaseDate": { "year": 1997 }, "recordLabels": [{ "name": "Rhino" }] })
            ),
            ["Released in 1997 on Rhino"]
        );
        assert_eq!(
            lines(json!({ "recordLabels": [{ "name": "Rhino" }] })),
            ["Released on Rhino"]
        );
        // No label (none listed, a blank name, or MusicBrainz's "[no label]"
        // for a self-release): no "on …" at all.
        let day = json!({ "year": 2017, "month": 5, "day": 26 });
        assert_eq!(
            lines(json!({ "originalReleaseDate": day })),
            ["Released May 26, 2017"]
        );
        assert_eq!(
            lines(json!({ "originalReleaseDate": day, "recordLabels": [{ "name": " " }] })),
            ["Released May 26, 2017"]
        );
        assert_eq!(
            lines(
                json!({ "originalReleaseDate": day, "recordLabels": [{ "name": "[no label]" }] })
            ),
            ["Released May 26, 2017"]
        );
        assert!(lines(json!({ "originalReleaseDate": {}, "releaseDate": {} })).is_empty());
    }

    #[test]
    fn lengths_in_words() {
        assert_eq!(length(189, 1), "3:09");
        assert_eq!(length(581, 2), "9:41");
        assert_eq!(length(2095, 6), "35 min");
        assert_eq!(length(6776, 17), "1 hr 53 min");
        assert_eq!(length(3600, 12), "1 hr");
        assert_eq!(length(7170, 30), "2 hr");
    }

    #[test]
    fn splits_discs_with_titles() {
        let a = album(json!({
            "discTitles": [{ "disc": 1, "title": "" }, { "disc": 2, "title": "The Mixtape" }],
            "song": [song("x", 1), song("y", 1), song("z", 2)],
        }));
        let d = discs(&a);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].heading.as_deref(), Some("Disc 1"));
        assert_eq!(d[1].heading.as_deref(), Some("Disc 2 · The Mixtape"));
        assert_eq!(d[1].songs[0].0, 2);

        let one = album(json!({ "song": [song("x", 1), song("y", 1)] }));
        assert!(discs(&one)[0].heading.is_none());
    }

    #[test]
    fn guests_stay_inline() {
        let a = album(json!({
            "artist": "Flume",
            "song": [song("Flume", 1), song("Flume feat. Kai", 1), song("flume & Joe Seven", 1)],
        }));
        assert!(!artist_column(&a));
        let g = |i: usize| guest(&a.song[i], Some("Flume"));
        assert_eq!(g(0), None);
        assert_eq!(g(1).as_deref(), Some("feat. Kai"));
        assert_eq!(g(2).as_deref(), Some("with Joe Seven"));

        // "Flumeboy" is someone else, not Flume.
        let b = album(json!({ "artist": "Flume", "song": [song("Flumeboy", 1)] }));
        assert!(artist_column(&b));
        let c = album(json!({ "artist": "Various Artists", "song": [song("AVIS", 1)] }));
        assert!(artist_column(&c));
    }
}
