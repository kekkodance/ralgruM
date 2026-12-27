use chrono::{Datelike, NaiveDate};

use super::{
    album_info::AlbumInfo,
    models::{ArtistPage, Card, Provider, ProviderError, ResultType, Track},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DetailRoute {
    pub provider: Provider,
    pub kind: ResultType,
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub artwork: String,
    pub release_date: String,
    /// Provider-supplied public web URL (SoundCloud permalink). Deezer links
    /// are derived from the numeric id instead.
    pub service_url: String,
}

impl DetailRoute {
    pub fn from_card(card: &Card) -> Option<Self> {
        if !matches!(
            card.kind,
            ResultType::Artists | ResultType::Albums | ResultType::Playlists
        ) {
            return None;
        }
        let id = validate_id(&card.id).ok()?;
        Some(Self {
            provider: card.source,
            kind: card.kind,
            id,
            title: card.title.clone(),
            subtitle: card.subtitle.clone(),
            artwork: card.artwork.clone(),
            release_date: card.release_date.clone(),
            service_url: card.service_url.clone(),
        })
    }
}

pub fn detail_metadata(route: &DetailRoute) -> String {
    if route.kind == ResultType::Albums {
        [
            collection_subtitle_for_display(&route.subtitle),
            format_release_date(&route.release_date),
        ]
        .into_iter()
        .filter(|value| !value.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" • ")
    } else {
        collection_subtitle_for_display(&route.subtitle)
    }
}

pub fn collection_subtitle_is_visible(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty()
        && !value.eq_ignore_ascii_case("soundcloud")
        && !value.eq_ignore_ascii_case("new!")
}

pub fn collection_subtitle_for_display(value: &str) -> String {
    if collection_subtitle_is_visible(value) {
        value.to_owned()
    } else {
        String::new()
    }
}

pub fn format_release_date(raw_date: &str) -> String {
    let value = raw_date.trim();
    let Some(date) = parse_release_date(value) else {
        return value.to_owned();
    };
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!(
        "{} {}, {}",
        MONTHS[date.month0() as usize],
        date.day(),
        date.year()
    )
}

pub fn parse_release_date(raw_date: &str) -> Option<NaiveDate> {
    let value = raw_date.trim();
    let date_text = value.get(..10)?;
    NaiveDate::parse_from_str(date_text, "%Y-%m-%d").ok()
}

pub fn validate_id(id: &str) -> Result<String, ProviderError> {
    let id = id.trim();
    if id.is_empty() || id.len() > 32 || !id.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ProviderError::new("A valid collection ID is required"));
    }
    Ok(id.to_owned())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DetailPage {
    pub route: DetailRoute,
    pub tracks: Vec<Track>,
    pub total: Option<usize>,
    pub raw_loaded_count: usize,
    pub normalized_count: usize,
    pub authoritative_total: Option<usize>,
    pub artist: Option<ArtistPage>,
    pub description: String,
    pub album_info: Option<AlbumInfo>,
}
