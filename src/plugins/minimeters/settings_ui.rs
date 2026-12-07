use super::settings::Settings;
use crate::{
    app_button::secondary_dialog_button_with_disabled,
    assets::{LocalIcon, local_icon},
    dialog_layout::{DialogCloseMotion, DialogCloseTarget, request_dialog_close},
    music_ui::ghost_close_button_with_icon_size,
    settings::settings_switch,
    theme::{BACKGROUND, BORDER, DANGER, FOREGROUND, MUTED},
};
use gpui::{
    AnimationExt, App, Context, Entity, FontWeight, IntoElement, KeyDownEvent, Render,
    SharedString, Window, div, prelude::*, px, relative, rgb, rgba,
};
use gpui_component::WindowExt;

const DIALOG_HEIGHT: f32 = 240.;

struct MiniMetersSettingsDialog {
    settings: Settings,
    error: Option<SharedString>,
    close_motion: DialogCloseMotion,
}

pub(super) fn open(window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) {
        return;
    }
    let task = cx
        .background_executor()
        .spawn(async { Settings::load_or_create() });
    window
        .spawn(cx, async move |cx| {
            let result = task.await;
            let _ = cx.update(|window, cx| match result {
                Ok(settings) => open_loaded(settings, window, cx),
                Err(error) => crate::toast::push_global(
                    cx,
                    crate::toast::ToastKind::Error,
                    "MiniMeters settings could not be opened",
                    Some(error.into()),
                ),
            });
        })
        .detach();
}

fn open_loaded(settings: Settings, window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) {
        return;
    }
    let dialog = cx.new(|_| MiniMetersSettingsDialog {
        settings,
        error: None,
        close_motion: DialogCloseMotion::default(),
    });
    let content = dialog.clone();
    let centered_top = crate::dialog_layout::centered_margin_top(
        crate::music_ui::window_content_size(window).1,
        DIALOG_HEIGHT,
    );
    window.open_dialog(cx, move |dialog_view, _, cx| {
        let closing = content.read(cx).close_motion.closing();
        let close_epoch = content.read(cx).close_motion.epoch();
        let cancel = content.clone();
        dialog_view
            .w(px(470.))
            .max_w(px(520.))
            .margin_top(centered_top)
            .p_0()
            .gap_0()
            .bg(rgba(0x00000000))
            .border_0()
            .rounded(px(8.))
            .close_button(false)
            .overlay(true)
            .overlay_closable(true)
            .keyboard(false)
            .on_cancel(move |_, window, cx| {
                cancel.update(cx, |this, cx| request_dialog_close(this, window, cx));
                false
            })
            .closing(closing, close_epoch)
            .child(content.clone())
    });
}

impl MiniMetersSettingsDialog {
    fn set_open_on_startup(&mut self, checked: bool, cx: &mut Context<Self>) {
        if self.settings.open_on_startup == checked {
            return;
        }
        self.settings.open_on_startup = checked;
        self.persist(cx);
        cx.notify();
    }

    fn persist(&mut self, cx: &mut Context<Self>) {
        let settings = self.settings.clone();
        let revision = settings.begin_background_persist();
        self.error = None;
        let task = cx
            .background_executor()
            .spawn(async move { settings.persist_revision(revision) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if !Settings::revision_is_current(revision) {
                    return;
                }
                if let Err(error) = result {
                    this.error = Some(error.into());
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

impl DialogCloseTarget for MiniMetersSettingsDialog {
    fn dialog_close_motion(&mut self) -> &mut DialogCloseMotion {
        &mut self.close_motion
    }
}

impl Render for MiniMetersSettingsDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let closing = self.close_motion.closing();
        let close_epoch = self.close_motion.epoch();
        let dialog_entity = cx.entity();
        let checked = self.settings.open_on_startup;
        let error = self.error.clone();
        let dialog = div()
            .id("minimeters-settings-dialog")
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
            .bg(rgb(BACKGROUND))
            .text_color(rgb(FOREGROUND))
            .child(dialog_header(dialog_entity))
            .child(
                div()
                    .p(px(18.))
                    .bg(rgb(BACKGROUND))
                    .child(startup_card(
                        checked,
                        cx.listener(|this, checked: &bool, _, cx| {
                            this.set_open_on_startup(*checked, cx);
                        }),
                    ))
                    .when_some(error, |this, error| {
                        this.child(
                            div()
                                .pt(px(10.))
                                .text_size(px(11.5))
                                .line_height(relative(1.45))
                                .text_color(rgb(DANGER))
                                .child(crate::i18n::shared_text(error)),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .px(px(18.))
                    .py(px(14.))
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(BACKGROUND))
                    .child(secondary_dialog_button_with_disabled(
                        "close-minimeters-settings",
                        None,
                        "Close",
                        false,
                        cx.listener(|this, _, window, cx| request_dialog_close(this, window, cx)),
                    )),
            );

        if closing {
            dialog
                .with_animation(
                    ("minimeters-settings-close", close_epoch),
                    crate::motion::dialog_close(),
                    |this, delta| this.opacity(crate::motion::lerp(1.0, 0.0, delta)),
                )
                .into_any_element()
        } else {
            dialog.into_any_element()
        }
    }
}

fn dialog_header(dialog_entity: Entity<MiniMetersSettingsDialog>) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .px(px(18.))
        .py(px(16.))
        .border_b_1()
        .border_color(rgb(BORDER))
        .bg(rgb(BACKGROUND))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(local_icon(LocalIcon::WaveSquare, FOREGROUND).size_4())
                .child(crate::i18n::text("MiniMeters Integration")),
        )
        .child(ghost_close_button_with_icon_size(
            "minimeters-settings-close",
            10.,
            move |_, window, cx| {
                dialog_entity.update(cx, |this, cx| request_dialog_close(this, window, cx));
            },
        ))
}

fn startup_card(
    checked: bool,
    on_click: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .p(px(14.))
        .rounded(px(8.))
        .border_1()
        .border_color(rgb(BORDER))
        .bg(rgba(0x18181bb8))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(16.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .child(crate::i18n::text("Open MiniMeters on startup")),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .line_height(relative(1.45))
                                .text_color(rgb(MUTED))
                                .child(crate::i18n::text(
                                    "Launch MiniMeters automatically when ralgruM starts.",
                                )),
                        ),
                )
                .child(settings_switch(
                    "minimeters-open-on-startup",
                    checked,
                    on_click,
                )),
        )
}
