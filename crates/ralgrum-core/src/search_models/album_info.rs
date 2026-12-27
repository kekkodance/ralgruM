use serde_json::Value;

use super::normalize::release_date as normalized_release_date;

/// Metadata surfaced by the "About this album" popover. Album rows follow
/// the track Info tag set for every field Deezer exposes at album level.
/// Track-only tags (ISRC, BPM, gain, per-track credits) stay off this
/// dialog. Playlists keep the original author/created/modified layout.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AlbumInfo {
    pub title: String,
    pub subtitle: String,
    pub artists: String,
    pub album_artist: String,
    pub album_type: String,
    pub label: String,
    pub genres: Vec<String>,
    pub explicit: Option<bool>,
    pub copyright: String,
    pub barcode: String,
    pub duration_seconds: Option<u64>,
    pub disc_count: Option<u64>,
    pub release_date: String,
    pub modified_date: String,
    pub description: String,
    pub track_count: Option<u64>,
}

impl AlbumInfo {
    pub fn has_content(&self) -> bool {
        !self.title.is_empty()
            || !self.subtitle.is_empty()
            || !self.artists.is_empty()
            || !self.album_artist.is_empty()
            || !self.album_type.is_empty()
            || !self.label.is_empty()
            || !self.genres.is_empty()
            || self.explicit.is_some()
            || !self.copyright.is_empty()
            || !self.barcode.is_empty()
            || self.duration_seconds.is_some()
            || self.disc_count.is_some()
            || !self.release_date.is_empty()
            || !self.modified_date.is_empty()
            || !self.description.is_empty()
            || self.track_count.is_some()
    }
}

fn payload_text(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or_default()
        .to_owned()
}

fn payload_count(value: Option<&Value>) -> Option<u64> {
    value
        .and_then(Value::as_u64)
        .or_else(|| {
            value
                .and_then(Value::as_str)
                .and_then(|text| text.parse().ok())
        })
        .filter(|count| *count > 0)
}

fn capitalize_label(value: &str) -> String {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn album_type_label(album: &Value) -> String {
    let record = payload_text(
        album
            .get("record_type")
            .or_else(|| album.get("RECORD_TYPE")),
    );
    if !record.is_empty() {
        return match record.to_ascii_lowercase().as_str() {
            "compile" => "Compilation".to_owned(),
            other => capitalize_label(other),
        };
    }
    let type_value = album.get("TYPE").or_else(|| album.get("type"));
    let code = type_value.and_then(Value::as_u64).or_else(|| {
        type_value
            .and_then(Value::as_str)
            .and_then(|text| text.parse().ok())
    });
    match code {
        Some(0) => "Album".to_owned(),
        Some(1) => "Single".to_owned(),
        Some(2) => "Compilation".to_owned(),
        Some(3) => "EP".to_owned(),
        _ => {
            let type_text = payload_text(type_value);
            match type_text.to_ascii_lowercase().as_str() {
                "album" | "single" | "ep" => capitalize_label(&type_text),
                "compile" | "compilation" => "Compilation".to_owned(),
                _ => String::new(),
            }
        }
    }
}

fn album_explicit(album: &Value) -> Option<bool> {
    let value = album
        .get("explicit_lyrics")
        .or_else(|| album.get("EXPLICIT_LYRICS"));
    if let Some(explicit) = value.and_then(Value::as_bool) {
        return Some(explicit);
    }
    if let Some(flag) = value.and_then(Value::as_u64) {
        return Some(flag != 0);
    }
    let flag = payload_text(value);
    match flag.as_str() {
        "1" | "true" => return Some(true),
        "0" | "false" => return Some(false),
        _ => {}
    }
    let status = album
        .pointer("/EXPLICIT_ALBUM_CONTENT/EXPLICIT_LYRICS_STATUS")
        .and_then(Value::as_u64)
        .or_else(|| {
            album
                .pointer("/EXPLICIT_ALBUM_CONTENT/EXPLICIT_LYRICS_STATUS")
                .and_then(Value::as_str)
                .and_then(|text| text.parse().ok())
        });
    match status {
        Some(1) | Some(4) => Some(true),
        Some(0) => Some(false),
        _ => None,
    }
}

fn contributor_names(values: Option<&Value>) -> String {
    values
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let name = payload_text(item.get("ART_NAME").or_else(|| item.get("name")));
                    (!name.is_empty()).then_some(name)
                })
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

/// Parses a Deezer gw-light album.getData response into popover metadata.
/// REST-style lowercase keys are accepted too so a public album payload
/// still fills the same rows.
pub fn parse_deezer_album_info(album: &Value) -> AlbumInfo {
    let genres = album
        .pointer("/genres/data")
        .or_else(|| album.pointer("/GENRES/data"))
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .map(|entry| payload_text(entry.get("name").or(entry.get("NAME"))))
                .filter(|genre| !genre.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let mut artists = contributor_names(album.get("ARTISTS").or_else(|| album.get("contributors")));
    let album_artist = payload_text(
        album
            .get("ART_NAME")
            .or_else(|| album.pointer("/artist/name")),
    );
    if artists.is_empty() {
        artists = album_artist.clone();
    }
    AlbumInfo {
        title: payload_text(album.get("ALB_TITLE").or_else(|| album.get("title"))),
        subtitle: payload_text(
            album
                .get("ALB_SUBTITLE")
                .or_else(|| album.get("subtitle"))
                .or_else(|| album.get("VERSION"))
                .or_else(|| album.get("version")),
        ),
        artists,
        album_artist,
        album_type: album_type_label(album),
        label: payload_text(
            album
                .get("label")
                .or_else(|| album.get("LABEL"))
                .or_else(|| album.get("LABEL_NAME")),
        ),
        genres,
        explicit: album_explicit(album),
        copyright: payload_text(
            album
                .get("COPYRIGHT")
                .or_else(|| album.get("copyright"))
                .or_else(|| album.get("PRODUCER_LINE")),
        ),
        barcode: payload_text(album.get("UPC").or_else(|| album.get("upc"))),
        duration_seconds: payload_count(album.get("duration").or_else(|| album.get("DURATION"))),
        disc_count: payload_count(album.get("nb_disk").or_else(|| album.get("NB_DISK"))),
        release_date: normalized_release_date(album),
        modified_date: String::new(),
        description: String::new(),
        track_count: payload_count(
            album
                .get("NUMBER_TRACK")
                .or_else(|| album.get("nb_tracks"))
                .or_else(|| album.get("NB_TRACK")),
        ),
    }
}

/// Builds album popover metadata from a SoundCloud playlist payload.
pub fn soundcloud_album_info(playlist: &Value, description: &str) -> AlbumInfo {
    fn text(value: Option<&Value>) -> String {
        value
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .unwrap_or_default()
            .to_owned()
    }
    fn count(value: Option<&Value>) -> Option<u64> {
        value
            .and_then(Value::as_u64)
            .or_else(|| {
                value
                    .and_then(Value::as_str)
                    .and_then(|text| text.parse().ok())
            })
            .filter(|count| *count > 0)
    }
    fn duration_seconds(playlist: &Value) -> Option<u64> {
        let milliseconds_to_seconds = |value: Option<&Value>| {
            count(value)
                .and_then(|milliseconds| milliseconds.checked_div(1_000))
                .filter(|seconds| *seconds > 0)
        };
        milliseconds_to_seconds(playlist.get("duration"))
            .or_else(|| milliseconds_to_seconds(playlist.get("full_duration")))
            .or_else(|| milliseconds_to_seconds(playlist.get("fullDuration")))
    }
    AlbumInfo {
        title: text(playlist.get("title")),
        artists: text(
            playlist
                .pointer("/user/username")
                .or_else(|| playlist.pointer("/user/full_name")),
        ),
        genres: text(playlist.get("genre"))
            .split('/')
            .map(str::trim)
            .filter(|genre| !genre.is_empty())
            .map(str::to_owned)
            .collect(),
        duration_seconds: duration_seconds(playlist),
        release_date: text(
            playlist
                .get("release_date")
                .or_else(|| playlist.get("display_date"))
                .or_else(|| playlist.get("created_at")),
        ),
        description: description.to_owned(),
        track_count: count(playlist.get("track_count")),
        ..AlbumInfo::default()
    }
}

/// Parses a Deezer gw-light deezer.pagePlaylist response into popover metadata.
pub fn parse_deezer_playlist_info(playlist: &Value) -> AlbumInfo {
    fn text(value: Option<&Value>) -> String {
        value
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .unwrap_or_default()
            .to_owned()
    }
    fn count(value: Option<&Value>) -> Option<u64> {
        value.and_then(Value::as_u64).or_else(|| {
            value
                .and_then(Value::as_str)
                .and_then(|text| text.parse().ok())
        })
    }
    let data = playlist
        .pointer("/results/DATA")
        .or_else(|| playlist.pointer("/DATA"))
        .unwrap_or(playlist);
    let description = text(data.get("DESCRIPTION").or_else(|| data.get("description")));
    let release_date = text(
        data.get("DATE_ADD")
            .or_else(|| data.get("DATE_CREATE"))
            .or_else(|| data.get("date_add")),
    );
    let track_count = count(data.get("NB_SONG").or_else(|| data.get("nb_song")));
    let duration_seconds = count(data.get("DURATION").or_else(|| data.get("duration")));
    let modified_date = text(
        data.get("DATE_MOD")
            .or_else(|| data.get("date_mod"))
            .or_else(|| data.get("last_modified")),
    );
    AlbumInfo {
        title: text(data.get("TITLE").or_else(|| data.get("title"))),
        artists: text(
            data.get("PARENT_USERNAME")
                .or_else(|| data.pointer("/PARENT_USER/name"))
                .or_else(|| data.get("author")),
        ),
        duration_seconds,
        release_date,
        modified_date,
        description,
        track_count,
        ..AlbumInfo::default()
    }
}
