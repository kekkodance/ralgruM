pub mod album_info;
pub mod credential;
pub mod detail_meta;
pub mod models;
pub mod normalize;
pub mod soundcloud_metadata;
pub mod suggestions;

pub const SOUNDCLOUD_CLIENT_ID: &str = "mPlu6PcFn4MUnGqFmsvUDt4oEA1CeA72";

pub use album_info::{
    AlbumInfo, parse_deezer_album_info, parse_deezer_playlist_info, soundcloud_album_info,
};
pub use credential::{
    DEEZER_USER_AGENT, DeezerArl, DeezerCookieJar, SoundCloudToken, merge_cookie_parts,
};
pub use detail_meta::{
    DetailPage, DetailRoute, collection_subtitle_for_display, collection_subtitle_is_visible,
    detail_metadata, format_release_date, parse_release_date, validate_id,
};
pub use models::{
    ArtistPage, Card, Groups, Provider, ProviderError, RawResult, ResultType, SearchRequest,
    Source, Track, TrackArtistCollector, TrackArtistRef,
};
pub use normalize::{format_number, release_date, soundcloud_service_url};
pub use soundcloud_metadata::artist_subtitle as soundcloud_artist_subtitle;
pub use suggestions::{SuggestionKind, SuggestionRow};
