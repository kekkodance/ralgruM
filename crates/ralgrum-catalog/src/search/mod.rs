pub mod artist_client;
pub mod client;
pub mod deezer_ai;
pub mod detail_client;

pub use client::SearchClient;
pub use ralgrum_core::search_models::{
    AlbumInfo, ArtistPage, Card, DEEZER_USER_AGENT, DeezerArl, DeezerCookieJar, DetailPage,
    DetailRoute, Groups, Provider, ProviderError, RawResult, ResultType, SOUNDCLOUD_CLIENT_ID,
    SearchRequest, SoundCloudToken, Source, SuggestionKind, SuggestionRow, Track,
    TrackArtistCollector, TrackArtistRef, album_info, collection_subtitle_for_display,
    collection_subtitle_is_visible, credential, detail_meta as detail, detail_metadata,
    format_number, format_release_date, merge_cookie_parts, models, normalize,
    parse_deezer_album_info, parse_deezer_playlist_info, parse_release_date, release_date,
    soundcloud_album_info, soundcloud_artist_subtitle, soundcloud_metadata, soundcloud_service_url,
    suggestions, validate_id,
};
