//! The bell and the Windows notification centre flyout.

use gpui::{div, prelude::*, px, AnyElement, App, FontWeight, SharedString};
use winiri_shell_core::providers::notifications::{
    Access, NotificationsCommand, NotificationsState,
};

use crate::components::{control, Controls};
use crate::icons;
use crate::services::Services;
use crate::theme::Theme;

pub fn module(theme: &Theme, state: Option<&NotificationsState>) -> AnyElement {
    let count = state.map_or(0, |s| s.items.len());
    div()
        .flex()
        .items_center()
        .gap(theme.space_sm)
        .child(icons::icon(icons::NOTIFICATION, theme.icon_size))
        .when(count > 0, |d| {
            d.child(
                div()
                    .rounded_full()
                    .px(theme.space_sm)
                    .bg(theme.accent)
                    .text_color(theme.accent_fg)
                    .text_size(theme.text_size_small)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(SharedString::from(count.to_string())),
            )
        })
        .into_any_element()
}

fn send(cx: &App, command: NotificationsCommand) {
    cx.global::<Services>().notifications.read(cx).send(command);
}

pub fn panel_body(
    theme: &Theme,
    state: Option<&NotificationsState>,
    controls: &mut Controls,
    cx: &App,
) -> AnyElement {
    let message = |text: &'static str| {
        div()
            .px(theme.space_md)
            .text_color(theme.fg_muted)
            .child(text)
            .into_any_element()
    };
    let items = match state {
        Some(s) if s.access == Access::Denied => {
            return message("Allow notification access in Windows privacy settings.")
        }
        Some(s) if s.access == Access::Allowed => &s.items,
        _ => return message("Windows notifications are unavailable."),
    };
    if items.is_empty() {
        return message("No notifications");
    }

    let mut ids = controls.counter();
    let clear = control(theme, "clear-notifications", &ids.next(cx))
        .child("Clear all")
        .on_click(|_, _, cx| send(cx, NotificationsCommand::DismissAll));
    let mut list = div()
        .id("notification-list")
        .flex()
        .flex_col()
        .max_h(px(320.))
        .overflow_y_scroll();
    for note in items {
        let id = note.id;
        let dismiss = control(theme, ("dismiss", id as usize), &ids.next(cx))
            .text_size(theme.text_size_small)
            .child("Dismiss")
            .on_click(move |_, _, cx| send(cx, NotificationsCommand::Dismiss(id)));
        list = list.child(
            div()
                .flex_none()
                .flex()
                .flex_col()
                .gap(theme.space_sm)
                .p(theme.space_md)
                .border_t_1()
                .border_color(theme.panel_border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(theme.space_sm)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(theme.text_size_small)
                                .text_color(theme.fg_muted)
                                .child(SharedString::from(note.app_name.clone())),
                        )
                        .child(dismiss),
                )
                .when(!note.title.is_empty(), |d| {
                    d.child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .line_clamp(2)
                            .child(SharedString::from(note.title.clone())),
                    )
                })
                .when(!note.body.is_empty(), |d| {
                    d.child(
                        div()
                            .text_color(theme.fg_muted)
                            .line_clamp(4)
                            .child(SharedString::from(note.body.clone())),
                    )
                }),
        );
    }
    div()
        .flex()
        .flex_col()
        .gap(theme.space_sm)
        .child(div().flex().justify_end().child(clear))
        .child(list)
        .into_any_element()
}
