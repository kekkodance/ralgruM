use std::sync::Arc;

use gpui::{
    AnimationExt as _, Context, FontWeight, IntoElement, KeyDownEvent, Render, Window, div,
    prelude::*, px, rgb,
};
use gpui_component::WindowExt;
use tokio::runtime::Runtime;

use super::{
    Card, DeezerArl, Provider, SearchClient, SoundCloudToken,
    album_info_cache::AlbumInfoCacheHost,
    detail::{DetailPage, DetailRoute, format_release_date},
    models::ResultType,
};
use crate::{
    dialog_layout::{DialogCloseMotion, DialogCloseTarget, request_dialog_close},
    music_ui::ghost_close_button_with_icon_size,
    theme::{BORDER, FOREGROUND, MUTED},
};

pub(crate) use ralgrum_core::search_models::album_info::AlbumInfo;
#[cfg(test)]
use ralgrum_core::search_models::album_info::{
    parse_deezer_album_info, parse_deezer_playlist_info, soundcloud_album_info,
};

fn album_info_rows(info: &AlbumInfo, route: &DetailRoute) -> Vec<(&'static str, String)> {
    if route.kind == ResultType::Playlists {
        return playlist_rows(info, route);
    }
    album_rows(info, route)
}

fn playlist_rows(info: &AlbumInfo, route: &DetailRoute) -> Vec<(&'static str, String)> {
    let mut rows = Vec::new();
    let author = route.subtitle.trim();
    if !author.is_empty() {
        rows.push(("Author", author.to_owned()));
    }
    if !info.release_date.is_empty() {
        rows.push(("Created", format_release_date(&info.release_date)));
    }
    if !info.modified_date.is_empty() {
        rows.push(("Modified", format_release_date(&info.modified_date)));
    }
    if let Some(tracks) = info.track_count {
        rows.push(("Tracks", tracks.to_string()));
    }
    if let Some(duration) = info.duration_seconds.filter(|seconds| *seconds > 0) {
        rows.push(("Duration", format_duration(duration)));
    }
    rows
}

fn album_rows(info: &AlbumInfo, route: &DetailRoute) -> Vec<(&'static str, String)> {
    let mut rows = Vec::new();
    let artists = if info.artists.trim().is_empty() {
        route.subtitle.trim()
    } else {
        info.artists.trim()
    };
    if !artists.is_empty() {
        rows.push(("Artists", artists.to_owned()));
    }
    let title = if info.title.trim().is_empty() {
        route.title.trim()
    } else {
        info.title.trim()
    };
    if !title.is_empty() {
        rows.push(("Title", title.to_owned()));
    }
    push_text(&mut rows, "Subtitle", &info.subtitle);
    if !info.release_date.is_empty() {
        rows.push(("Release Date", format_release_date(&info.release_date)));
    }
    if !info.album_artist.trim().is_empty() && info.album_artist.trim() != artists {
        rows.push(("Album artist", info.album_artist.clone()));
    }
    push_text(&mut rows, "Album type", &info.album_type);
    if !info.genres.is_empty() {
        rows.push(("Genre", info.genres.join(", ")));
    }
    if let Some(explicit) = info.explicit {
        rows.push(("Explicit", if explicit { "Yes" } else { "No" }.to_owned()));
    }
    push_text(&mut rows, "Record Label", &info.label);
    push_text(&mut rows, "Copyright", &info.copyright);
    push_text(&mut rows, "Barcode", &info.barcode);
    if let Some(tracks) = info.track_count.filter(|count| *count > 0) {
        rows.push(("Total tracks", tracks.to_string()));
    }
    if let Some(discs) = info.disc_count.filter(|count| *count > 0) {
        rows.push(("Total discs", discs.to_string()));
    }
    if let Some(duration) = info.duration_seconds.filter(|seconds| *seconds > 0) {
        rows.push(("Duration", format_duration(duration)));
    }
    rows
}

fn push_text(rows: &mut Vec<(&'static str, String)>, label: &'static str, value: &str) {
    if !value.trim().is_empty() {
        rows.push((label, value.to_owned()));
    }
}

const INFO_DIALOG_WIDTH: f32 = 440.;
const INFO_DIALOG_BODY_PADDING: f32 = 18.;
const INFO_DIALOG_LABEL_WIDTH: f32 = 136.;
const INFO_DIALOG_DESCRIPTION_LINE_HEIGHT: f32 = 18.;

pub(crate) fn format_duration(total_seconds: u64) -> String {
    let hours = total_seconds / 3600;
    let minutes = (total_seconds % 3600) / 60;
    let seconds = total_seconds % 60;
    if hours > 0 {
        format!(
            "{hours}{} {minutes}{}",
            crate::i18n::text("h"),
            crate::i18n::text("m")
        )
    } else {
        format!(
            "{minutes}{} {seconds:02}{}",
            crate::i18n::text("m"),
            crate::i18n::text("s")
        )
    }
}

pub(crate) fn album_info_for_page(page: &DetailPage) -> Option<AlbumInfo> {
    if !matches!(page.route.kind, ResultType::Albums | ResultType::Playlists) {
        return None;
    }
    let info = page.album_info.as_ref()?;
    if !info.has_content() {
        return None;
    }
    Some(info.clone())
}

/// Opens the Info dialog, using prefetched about data when available so the
/// dialog renders fully populated. Falls back to the existing sparse then
/// fetch flow when prefetch has not completed. Fresh fetches are stored into
/// the caller about cache so later dialogs and prefetches avoid duplicate
/// network requests.
pub(crate) fn open_card_info_dialog_with_prefetch<T: AlbumInfoCacheHost + 'static>(
    card: Card,
    runtime: Arc<Runtime>,
    client: Option<SearchClient>,
    deezer_arl: Option<DeezerArl>,
    soundcloud_token: Option<SoundCloudToken>,
    prefetched: Option<(DetailRoute, AlbumInfo)>,
    window: &mut Window,
    cx: &mut Context<T>,
) {
    open_card_info_dialog_inner(
        card,
        runtime,
        client,
        deezer_arl,
        soundcloud_token,
        prefetched,
        window,
        cx,
    );
}

pub(crate) fn open_local_playlist_info_dialog<T: 'static>(
    title: String,
    description: String,
    track_count: usize,
    duration_seconds: u64,
    window: &mut Window,
    cx: &mut Context<T>,
) {
    let route = DetailRoute {
        provider: Provider::Deezer,
        kind: ResultType::Playlists,
        id: "local".into(),
        title: title.clone(),
        subtitle: String::new(),
        artwork: String::new(),
        release_date: String::new(),
        service_url: String::new(),
    };
    let info = AlbumInfo {
        title,
        description,
        track_count: Some(track_count as u64),
        duration_seconds: Some(duration_seconds),
        ..AlbumInfo::default()
    };
    let _ = open_album_info_dialog_entity(route, info, window, cx);
}

#[allow(clippy::too_many_arguments)]
fn open_card_info_dialog_inner<T: AlbumInfoCacheHost + 'static>(
    card: Card,
    runtime: Arc<Runtime>,
    client: Option<SearchClient>,
    deezer_arl: Option<DeezerArl>,
    soundcloud_token: Option<SoundCloudToken>,
    prefetched: Option<(DetailRoute, AlbumInfo)>,
    window: &mut Window,
    cx: &mut Context<T>,
) {
    let Some(route) = DetailRoute::from_card(&card) else {
        return;
    };
    if let Some((prefetched_route, prefetched_info)) = prefetched
        && prefetched_route.provider == route.provider
        && prefetched_route.kind == route.kind
        && prefetched_route.id == route.id
        && prefetched_info.has_content()
    {
        let _ = open_album_info_dialog_entity(prefetched_route, prefetched_info, window, cx);
        return;
    }
    // Seed the dialog with what the card already knows (artist and release
    // date, plus the playlist track count from the card badge). Rows for
    // fields that are still unknown stay hidden until the detail fetch below
    // resolves, so both entry points render the same filtered row set.
    let initial_info = AlbumInfo {
        title: card.title.clone(),
        artists: card.subtitle.clone(),
        release_date: card.release_date.clone(),
        track_count: (card.kind == ResultType::Playlists)
            .then(|| card.badge.trim().parse::<u64>().ok())
            .flatten(),
        ..AlbumInfo::default()
    };
    let Some(dialog) = open_album_info_dialog_entity(route.clone(), initial_info, window, cx)
    else {
        return;
    };
    let Some(client) = client else {
        return;
    };
    let cache_generation = cx.entity().read(cx).album_info_generation();
    let task =
        runtime.spawn(async move { client.detail(route, deezer_arl, soundcloud_token).await });
    cx.spawn_in(window, async move |this, cx| {
        let Ok(Ok(page)) = task.await else {
            return;
        };
        let Some(info) = album_info_for_page(&page) else {
            return;
        };
        let route = page.route.clone();
        let page_for_cache = page;
        let _ = this.update_in(cx, |view, window, cx| {
            if view.album_info_generation() != cache_generation {
                return;
            }
            view.store_album_info_page(&page_for_cache);
            if window.has_active_dialog(cx) {
                // Swap the content in place without a fade or height
                // animation so the dialog stays visually stable.
                dialog.update(cx, |dialog, cx| {
                    dialog.route = route;
                    dialog.info = info;
                    cx.notify();
                });
            }
        });
    })
    .detach();
}

fn open_album_info_dialog_entity<T: 'static>(
    route: DetailRoute,
    info: AlbumInfo,
    window: &mut Window,
    cx: &mut Context<T>,
) -> Option<gpui::Entity<AlbumInfoDialog>> {
    if window.has_active_dialog(cx) {
        return None;
    }
    let dialog = cx.new(|_| AlbumInfoDialog {
        route,
        info,
        close_motion: DialogCloseMotion::default(),
    });
    let dialog_content = dialog.clone();
    let viewport_height = f32::from(window.viewport_size().height);
    let centered_top = crate::dialog_layout::centered_margin_top(viewport_height, 320.);
    window.open_dialog(cx, move |dialog_view, _, cx| {
        let closing = dialog_content.read(cx).close_motion.closing();
        let close_epoch = dialog_content.read(cx).close_motion.epoch();
        let dialog_handle = dialog_content.clone();
        dialog_view
            .w(px(INFO_DIALOG_WIDTH))
            .max_w(px(560.))
            .margin_top(centered_top)
            .p_0()
            .gap_0()
            .bg(gpui::rgba(0x00000000))
            .border_0()
            .rounded(px(8.))
            .close_button(false)
            .overlay(true)
            .overlay_closable(true)
            .keyboard(false)
            .on_cancel(move |_, window, cx| {
                dialog_handle.update(cx, |this, cx| request_dialog_close(this, window, cx));
                false
            })
            .closing(closing, close_epoch)
            .child(dialog_content.clone())
    });
    Some(dialog)
}

struct AlbumInfoDialog {
    route: DetailRoute,
    info: AlbumInfo,
    close_motion: DialogCloseMotion,
}

impl DialogCloseTarget for AlbumInfoDialog {
    fn dialog_close_motion(&mut self) -> &mut DialogCloseMotion {
        &mut self.close_motion
    }
}

impl Render for AlbumInfoDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = album_info_rows(&self.info, &self.route);
        let closing = self.close_motion.closing();
        let close_epoch = self.close_motion.epoch();
        let has_description = !self.info.description.trim().is_empty();
        let dialog_entity = cx.entity();

        let data = div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .when(!rows.is_empty(), |this| {
                this.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(7.))
                        .children(rows.into_iter().map(|(label, value)| {
                            let value = if label == "Explicit" {
                                crate::i18n::shared_text(value)
                            } else {
                                gpui::SharedString::from(value)
                            };
                            div()
                                .flex()
                                .gap(px(12.))
                                .child(
                                    div()
                                        .w(px(INFO_DIALOG_LABEL_WIDTH))
                                        .flex_none()
                                        .text_size(px(12.))
                                        .text_color(rgb(MUTED))
                                        .child(crate::i18n::text(label)),
                                )
                                .child(div().min_w_0().text_size(px(12.5)).child(value))
                        })),
                )
            })
            .when(has_description, |this| {
                this.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .child(crate::i18n::text("Description")),
                        )
                        .child(
                            div()
                                .min_h(px(INFO_DIALOG_DESCRIPTION_LINE_HEIGHT))
                                .text_size(px(12.5))
                                .line_height(px(INFO_DIALOG_DESCRIPTION_LINE_HEIGHT))
                                .text_color(rgb(MUTED))
                                .child(self.info.description.clone()),
                        ),
                )
            });
        let body = div()
            .id("album-info-body")
            .flex()
            .flex_col()
            .p(px(INFO_DIALOG_BODY_PADDING))
            .child(data);

        let dialog = div()
            .id("album-info-dialog")
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key.as_str() != "escape" {
                    return;
                }
                window.prevent_default();
                request_dialog_close(this, window, cx);
                cx.stop_propagation();
            }))
            .overflow_hidden()
            .rounded(px(8.))
            .border_1()
            .border_color(rgb(BORDER))
            .bg(rgb(crate::theme::BACKGROUND))
            .text_color(rgb(FOREGROUND))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pl(px(18.))
                    .pr(px(14.))
                    .py(px(14.))
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(
                        if self.route.kind == ResultType::Playlists {
                            crate::i18n::text("About this playlist")
                        } else {
                            crate::i18n::text("About this album")
                        },
                    ))
                    .child(ghost_close_button_with_icon_size(
                        "album-info-close",
                        10.,
                        move |_, window, cx| {
                            dialog_entity
                                .update(cx, |this, cx| request_dialog_close(this, window, cx));
                        },
                    )),
            )
            .child(body);

        if closing {
            dialog
                .with_animation(
                    ("album-info-dialog-close", close_epoch),
                    crate::motion::dialog_close(),
                    |this, delta| this.opacity(crate::motion::lerp(1.0, 0.0, delta)),
                )
                .into_any_element()
        } else {
            dialog.into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::models::Provider;
    use super::*;
    use serde_json::json;

    #[test]
    fn deezer_album_data_maps_every_supported_field() {
        let info = parse_deezer_album_info(&json!({
            "ALB_TITLE": "Discovery",
            "ALB_SUBTITLE": "Remastered",
            "ART_NAME": "Daft Punk",
            "ARTISTS": [{"ART_NAME": "Daft Punk"}, {"ART_NAME": "Guest"}],
            "TYPE": "0",
            "LABEL": "Some Label",
            "COPYRIGHT": "2001 Daft Life",
            "UPC": "724384960650",
            "NUMBER_TRACK": "14",
            "NB_DISK": "2",
            "DURATION": 3725,
            "EXPLICIT_LYRICS": "0",
            "GENRES": {"data": [{"name": "Pop"}, {"name": "Rock"}]},
            "DIGITAL_RELEASE_DATE": "2019-05-10"
        }));
        assert_eq!(info.title, "Discovery");
        assert_eq!(info.subtitle, "Remastered");
        assert_eq!(info.artists, "Daft Punk, Guest");
        assert_eq!(info.album_artist, "Daft Punk");
        assert_eq!(info.album_type, "Album");
        assert_eq!(info.label, "Some Label");
        assert_eq!(info.copyright, "2001 Daft Life");
        assert_eq!(info.barcode, "724384960650");
        assert_eq!(info.track_count, Some(14));
        assert_eq!(info.disc_count, Some(2));
        assert_eq!(info.duration_seconds, Some(3725));
        assert_eq!(info.explicit, Some(false));
        assert_eq!(info.genres, vec!["Pop".to_owned(), "Rock".to_owned()]);
        assert_eq!(info.release_date, "2019-05-10");
        assert!(info.has_content());
    }

    #[test]
    fn rest_album_payload_fills_the_same_album_rows() {
        let info = parse_deezer_album_info(&json!({
            "title": "Discovery",
            "upc": "724384960650",
            "label": "Daft Life Ltd./ADA France",
            "nb_tracks": 14,
            "duration": 3662,
            "release_date": "2001-03-07",
            "record_type": "album",
            "explicit_lyrics": false,
            "contributors": [{"name": "Daft Punk"}],
            "artist": {"name": "Daft Punk"},
            "genres": {"data": [{"name": "Electro"}]},
        }));
        assert_eq!(info.title, "Discovery");
        assert_eq!(info.artists, "Daft Punk");
        assert_eq!(info.album_type, "Album");
        assert_eq!(info.barcode, "724384960650");
        assert_eq!(info.track_count, Some(14));
        assert_eq!(info.explicit, Some(false));
        assert_eq!(info.genres, vec!["Electro".to_owned()]);
    }

    #[test]
    fn deezer_playlist_data_maps_description_created_modified_and_tracks() {
        let info = parse_deezer_playlist_info(&json!({
            "results": {
                "DATA": {
                    "TITLE": "Rock Hits",
                    "DESCRIPTION": "The best rock tracks",
                    "DATE_ADD": "2024-03-01 10:00:00",
                    "DATE_MOD": "2024-03-05 12:00:00",
                    "NB_SONG": 42,
                    "DURATION": 7200
                }
            }
        }));
        assert_eq!(info.description, "The best rock tracks");
        assert_eq!(info.release_date, "2024-03-01 10:00:00");
        assert_eq!(info.modified_date, "2024-03-05 12:00:00");
        assert_eq!(info.track_count, Some(42));
        assert_eq!(info.duration_seconds, Some(7200));

        let route = DetailRoute {
            provider: Provider::Deezer,
            kind: ResultType::Playlists,
            id: "123".into(),
            title: "Rock Hits".into(),
            subtitle: "Curator".into(),
            artwork: String::new(),
            release_date: String::new(),
            service_url: String::new(),
        };
        let rows = album_info_rows(&info, &route);
        assert_eq!(rows[0], ("Author", "Curator".into()));
        assert_eq!(
            rows[1],
            ("Created", format_release_date(&info.release_date))
        );
        assert_eq!(
            rows[2],
            ("Modified", format_release_date(&info.modified_date))
        );
        assert_eq!(rows[3], ("Tracks", "42".into()));
        assert_eq!(rows[4], ("Duration", "2h 0m".into()));
    }

    #[test]
    fn card_info_hides_unavailable_rows_until_details_load() {
        let route = DetailRoute {
            provider: Provider::Deezer,
            kind: ResultType::Playlists,
            id: "123".into(),
            title: "Rock Hits".into(),
            subtitle: "Curator".into(),
            artwork: String::new(),
            release_date: String::new(),
            service_url: String::new(),
        };
        // The right-click entry point seeds the dialog with card data only.
        // Rows without backing data stay hidden instead of rendering empty.
        assert_eq!(
            album_info_rows(&AlbumInfo::default(), &route),
            vec![("Author", "Curator".into())]
        );
    }

    #[test]
    fn card_info_rows_match_across_entry_points_once_details_load() {
        let route = DetailRoute {
            provider: Provider::Deezer,
            kind: ResultType::Albums,
            id: "42".into(),
            title: "Album".into(),
            subtitle: "Artist".into(),
            artwork: String::new(),
            release_date: "2019-05-10".into(),
            service_url: String::new(),
        };
        let info = AlbumInfo {
            title: "Album".into(),
            artists: "Artist".into(),
            album_type: "Album".into(),
            label: "Some Label".into(),
            genres: vec!["Pop".into(), "Rock".into()],
            explicit: Some(false),
            copyright: "2019 Label".into(),
            barcode: "123456".into(),
            duration_seconds: Some(3725),
            disc_count: Some(2),
            track_count: Some(10),
            release_date: "2019-05-10".into(),
            ..AlbumInfo::default()
        };
        // Both the heading button and the right-click menu render this same
        // filtered row set, so populated fields appear in both dialogs.
        let rows = album_info_rows(&info, &route);
        assert!(rows.contains(&("Artists", "Artist".into())));
        assert!(rows.contains(&("Title", "Album".into())));
        assert!(rows.contains(&("Release Date", "May 10, 2019".into())));
        assert!(rows.contains(&("Album type", "Album".into())));
        assert!(rows.contains(&("Genre", "Pop, Rock".into())));
        assert!(rows.contains(&("Explicit", "No".into())));
        assert!(rows.contains(&("Record Label", "Some Label".into())));
        assert!(rows.contains(&("Copyright", "2019 Label".into())));
        assert!(rows.contains(&("Barcode", "123456".into())));
        assert!(rows.contains(&("Total tracks", "10".into())));
        assert!(rows.contains(&("Total discs", "2".into())));
        assert!(rows.contains(&("Duration", "1h 2m".into())));

        let sparse = AlbumInfo {
            release_date: "2019-05-10".into(),
            ..AlbumInfo::default()
        };
        let sparse_rows = album_info_rows(&sparse, &route);
        assert_eq!(
            sparse_rows,
            vec![
                ("Artists", "Artist".into()),
                ("Title", "Album".into()),
                ("Release Date", "May 10, 2019".into()),
            ]
        );
    }

    #[test]
    fn deezer_playlist_data_accepts_the_unwrapped_gateway_result() {
        let info = parse_deezer_playlist_info(&json!({
            "DATA": {
                "DESCRIPTION": "The unwrapped playlist",
                "DATE_ADD": "2024-04-01",
                "DATE_MOD": "2024-04-02",
                "NB_SONG": "7",
                "DURATION": "900"
            }
        }));

        assert_eq!(info.description, "The unwrapped playlist");
        assert_eq!(info.release_date, "2024-04-01");
        assert_eq!(info.modified_date, "2024-04-02");
        assert_eq!(info.track_count, Some(7));
        assert_eq!(info.duration_seconds, Some(900));
        assert!(info.has_content());
    }

    #[test]
    fn deezer_release_date_matches_the_album_heading_for_all_sources() {
        let payloads = [
            (
                json!({
                    "ALB_ID": "42",
                    "ALB_TITLE": "Album",
                    "ART_NAME": "Artist",
                    "PHYSICAL_RELEASE_DATE": "2026-06-05",
                    "DIGITAL_RELEASE_DATE": "2025-01-01",
                    "ORIGINAL_RELEASE_DATE": "2024-01-01"
                }),
                "2026-06-05",
            ),
            (
                json!({
                    "ALB_ID": "42",
                    "ALB_TITLE": "Album",
                    "ART_NAME": "Artist",
                    "ORIGINAL_RELEASE_DATE": "2026-06-05"
                }),
                "2026-06-05",
            ),
            (
                json!({
                    "ALB_ID": "42",
                    "ALB_TITLE": "Album",
                    "ART_NAME": "Artist",
                    "original_release_date": "2026-06-05"
                }),
                "2026-06-05",
            ),
            (
                json!({
                    "ALB_ID": "42",
                    "ALB_TITLE": "Album",
                    "ART_NAME": "Artist",
                    "originalReleaseDate": "2026-06-05"
                }),
                "2026-06-05",
            ),
            (
                json!({
                    "ALB_ID": "42",
                    "ALB_TITLE": "Album",
                    "ART_NAME": "Artist",
                    "release_date": "2026-06-05",
                    "display_date": "2025-01-01"
                }),
                "2026-06-05",
            ),
        ];

        for (payload, expected_raw) in payloads {
            let card = super::super::normalize::normalize_card(
                super::super::models::Provider::Deezer,
                ResultType::Albums,
                &payload,
            );
            let route = DetailRoute::from_card(&card).expect("representative album card");
            let info = parse_deezer_album_info(&payload);
            let released = album_info_rows(&info, &route)
                .into_iter()
                .find(|(label, _)| *label == "Release Date")
                .map(|(_, value)| value);

            assert_eq!(route.release_date, expected_raw);
            assert_eq!(info.release_date, expected_raw);
            assert_eq!(
                super::super::detail::detail_metadata(&route),
                "Artist • Jun 5, 2026"
            );
            assert_eq!(released.as_deref(), Some("Jun 5, 2026"));
        }
    }

    #[test]
    fn empty_album_data_has_no_content() {
        assert!(!parse_deezer_album_info(&json!({})).has_content());
    }

    #[test]
    fn soundcloud_genre_slashes_split_into_genres() {
        let info =
            soundcloud_album_info(&json!({"genre": "Hip Hop / Rap", "duration": 600_000}), "");
        assert_eq!(info.genres, vec!["Hip Hop".to_owned(), "Rap".to_owned()]);
        assert_eq!(info.duration_seconds, Some(600));
    }

    #[test]
    fn soundcloud_duration_uses_full_duration_as_milliseconds_fallback() {
        let info = soundcloud_album_info(&json!({"full_duration": "125000"}), "");
        assert_eq!(info.duration_seconds, Some(125));

        let short_duration =
            soundcloud_album_info(&json!({"duration": 600, "full_duration": 125000}), "");
        assert_eq!(short_duration.duration_seconds, Some(125));

        let camel_case = soundcloud_album_info(&json!({"fullDuration": 3725000}), "");
        assert_eq!(camel_case.duration_seconds, Some(3725));
    }

    #[test]
    fn album_rows_format_release_dates_like_the_detail_heading() {
        let route = DetailRoute {
            provider: super::super::models::Provider::SoundCloud,
            kind: ResultType::Albums,
            id: "album-id".to_owned(),
            title: "Album".to_owned(),
            subtitle: "Artist".to_owned(),
            artwork: String::new(),
            release_date: String::new(),
            service_url: String::new(),
        };

        for (raw_date, expected) in [
            ("2026-06-05T00:00:00Z", "Jun 5, 2026"),
            ("2026-06-05", "Jun 5, 2026"),
            ("2026-06", "2026-06"),
            ("not-a-date", "not-a-date"),
        ] {
            let info = AlbumInfo {
                release_date: raw_date.to_owned(),
                ..AlbumInfo::default()
            };
            let released = album_info_rows(&info, &route)
                .into_iter()
                .find(|(label, _)| *label == "Release Date")
                .map(|(_, value)| value);
            assert_eq!(released.as_deref(), Some(expected));
        }
    }

    #[test]
    fn durations_render_as_hours_then_minutes() {
        assert_eq!(format_duration(3725), "1h 2m");
        assert_eq!(format_duration(125), "2m 05s");
    }
}
