//! Display brightness on the bar and in the display and battery panels.

use gpui::{div, prelude::*, AnyElement, App, SharedString};
use winiri_shell_core::providers::brightness::{BrightnessCommand, BrightnessState};

use crate::components::{slider, switch, ControlCounter, Controls};
use crate::icons;
use crate::services::Services;
use crate::theme::Theme;

/// The first display is the built-in panel when one is available.
pub fn module(theme: &Theme, state: &BrightnessState) -> AnyElement {
    let percent = state.displays.first().map(|display| display.percent);
    let glyph = percent.map_or(icons::BRIGHTNESS, icons::brightness);
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(theme.space_sm)
        .child(icons::icon(glyph, theme.icon_size))
        .when_some(percent, |element, percent| {
            element.child(SharedString::from(format!("{percent}%")))
        })
        .into_any_element()
}

pub fn panel_body(
    theme: &Theme,
    state: &BrightnessState,
    controls: &mut Controls,
    cx: &App,
) -> AnyElement {
    let mut controls = controls.counter();
    let sliders = brightness_rows(theme, state, &mut controls, cx).unwrap_or_else(|| {
        div()
            .text_color(theme.fg_muted)
            .child("No displays with adjustable brightness.")
            .into_any_element()
    });
    let night_light = match state.night_light {
        Some(on) => switch(
            theme,
            "night-light",
            &controls.next(cx),
            "Night light",
            on,
            |on, cx| {
                cx.global::<Services>()
                    .brightness
                    .read(cx)
                    .send(BrightnessCommand::SetNightLight(on));
            },
        )
        .into_any_element(),
        None => div()
            .text_color(theme.fg_muted)
            .child("Night light unavailable")
            .into_any_element(),
    };
    div()
        .flex()
        .flex_col()
        .gap(theme.panel_gap)
        .child(sliders)
        .child(night_light)
        .into_any_element()
}

/// One brightness slider per display, the built-in one first.
pub(super) fn brightness_rows(
    theme: &Theme,
    brightness: &BrightnessState,
    controls: &mut ControlCounter<'_>,
    cx: &App,
) -> Option<AnyElement> {
    if brightness.displays.is_empty() {
        return None;
    }
    let named = brightness.displays.len() > 1;
    let mut rows = div().flex().flex_col().gap(theme.space_sm);
    for (i, display) in brightness.displays.iter().enumerate() {
        let id = display.id.clone();
        rows = rows
            .when(named, |d| {
                d.child(
                    div()
                        .text_size(theme.text_size_small)
                        .text_color(theme.fg_muted)
                        .child(SharedString::from(display.name.clone())),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(theme.space_md)
                    .child(icons::icon(
                        icons::brightness(display.percent),
                        theme.icon_size_large,
                    ))
                    .child(slider(
                        theme,
                        ("brightness", i),
                        &controls.next(cx),
                        display.percent,
                        false,
                        move |percent, cx| {
                            cx.global::<Services>().brightness.read(cx).send(
                                BrightnessCommand::Set {
                                    id: id.clone(),
                                    percent,
                                },
                            )
                        },
                    )),
            );
    }
    Some(rows.into_any_element())
}
