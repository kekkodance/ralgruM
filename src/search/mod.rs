mod album_info;
mod album_info_cache;
mod browser_link;
mod card_actions;
mod cards_view;
mod collection_actions;
mod detail;
mod detail_navigation;
mod detail_view;
mod discover;
mod discover_actions;
mod feed_states;
mod playlist_sync;
mod results_view;
mod rows_view;
mod search_state;
mod skeleton;
mod view;

pub(crate) use ralgrum_catalog::search::client;
pub(crate) use ralgrum_core::search_models::{credential, models, normalize, suggestions};

pub(crate) const SEARCH_PLACEHOLDER: &str = "Search songs, artists, or albums...";

pub(crate) use album_info::{
    AlbumInfo, open_card_info_dialog_with_prefetch, open_local_playlist_info_dialog,
};
pub(crate) use album_info_cache::{AlbumInfoCacheHost, AlbumInfoCacheKey, AlbumInfoPrefetch};
pub(crate) use client::{SOUNDCLOUD_CLIENT_ID, SearchClient};
pub(crate) use collection_actions::collection_routable;
pub(crate) use credential::{DeezerArl, DeezerCookieJar, SoundCloudToken};
pub(crate) use detail::{
    DetailPage, DetailRoute, artist_section_shows_action_for_counts,
    collection_subtitle_is_visible, detail_metadata, format_release_date,
};
#[cfg(test)]
pub(crate) use models::Track;
pub(crate) use models::{Card, Provider, ResultType, Source, TrackArtistRef};
pub(crate) use normalize::{format_number, release_date, soundcloud_service_url};
pub(crate) use suggestions::{SuggestionKind, SuggestionRow};
pub(crate) use view::SearchView;
