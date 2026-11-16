//! How an album page presents its release: the kind of release, the discs, and
//! who is credited on each track.

use subsonic::{Album, AlbumWithSongs, Song};

/// "Album", "EP", "Single", "Compilation" or "Soundtrack", when the server says.
pub fn release_label(album: &Album) -> Option<&'static str> {
    let has = |t: &str| album.release_types.iter().any(|r| r.eq_ignore_ascii_case(t));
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
        assert_eq!(label(json!({ "releaseTypes": ["ep", "remix"] })), Some("EP"));
        assert_eq!(label(json!({ "releaseTypes": ["single"] })), Some("Single"));
        assert_eq!(label(json!({ "releaseTypes": ["album", "compilation"] })), Some("Compilation"));
        assert_eq!(label(json!({ "releaseTypes": ["album"] })), Some("Album"));
        assert_eq!(label(json!({})), None);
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
