//! The battery module (icon and percent on the bar) and its panel (display
//! brightness, charge, a level bar, charging state, time left, energy saver and Caffeine).
//! Data: the power provider's [`PowerState`], and the brightness provider's
//! [`BrightnessState`] for the sliders (the panel keeps that provider running
//! while it is open). Hidden when there is no battery.

use gpui::{div, prelude::*, px, AnyElement, App, FontWeight, SharedString};
use winiri_shell_core::providers::brightness::BrightnessState;
use winiri_shell_core::providers::power::{Battery, PowerState};

use super::{brightness::brightness_rows, level_bar, row};
use crate::caffeine::{Action, Caffeine, Status};
use crate::components::{control, switch, ControlCounter, Controls};
use crate::icons;
use crate::services::Services;
use crate::theme::Theme;

/// What the bar draws: the battery glyph and the percent. `None` without a
/// battery.
pub fn module(theme: &Theme, state: &PowerState) -> Option<AnyElement> {
    let battery = state.battery.as_ref()?;
    Some(
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(theme.space_sm)
            .child(icons::icon(
                icons::battery(battery.percent, battery.charging, state.saver),
                theme.icon_size,
            ))
            .child(SharedString::from(format!("{}%", battery.percent)))
            .into_any_element(),
    )
}

/// The panel's content.
pub fn panel_body(
    theme: &Theme,
    state: &PowerState,
    brightness: Option<&BrightnessState>,
    controls: &mut Controls,
    cx: &App,
) -> AnyElement {
    let Some(battery) = &state.battery else {
        return div().into_any_element();
    };
    let mut controls = controls.counter();
    let sliders = brightness.and_then(|b| brightness_rows(theme, b, &mut controls, cx));
    let headline = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(theme.space_md)
        .child(icons::icon(
            icons::battery(battery.percent, battery.charging, state.saver),
            theme.icon_size_large,
        ))
        .child(
            div()
                .text_size(theme.text_size_large)
                .font_weight(FontWeight::SEMIBOLD)
                .child(SharedString::from(format!("{}%", battery.percent))),
        )
        .child(
            div()
                .flex_1()
                .flex()
                .justify_end()
                .text_color(theme.fg_muted)
                .child(status(battery, state.on_ac)),
        );

    let mut body = div()
        .flex()
        .flex_col()
        .gap(theme.panel_gap)
        .children(sliders)
        .child(headline)
        .child(level_bar(theme, battery.percent, theme.level_fill));
    if let Some(minutes) = battery.minutes_left {
        body = body.child(row(
            theme,
            "Time left",
            SharedString::from(time_left(minutes)),
        ));
    }
    let saver = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(theme.space_sm)
        .when(state.saver, |d| {
            d.child(icons::icon(icons::LEAF, theme.icon_size).text_color(theme.accent))
        })
        .child(if state.saver { "On" } else { "Off" });
    body.child(row(theme, "Energy saver", saver))
        .child(div().h(px(1.)).bg(theme.panel_border))
        .child(caffeine_controls(theme, &mut controls, cx))
        .into_any_element()
}

/// Caffeine: a switch (on keeps the PC and display awake for the last picked
/// duration), one status line, and while on, the durations to pick from.
fn caffeine_controls(
    theme: &Theme,
    controls: &mut ControlCounter<'_>,
    cx: &App,
) -> impl IntoElement {
    let caffeine = cx.global::<Services>().caffeine.read(cx);
    let status = caffeine.status();
    let running = caffeine.running();
    let last = caffeine.last();
    let apply = |action: Action, cx: &mut App| {
        let caffeine = cx.global::<Services>().caffeine.clone();
        caffeine.update(cx, |caffeine, cx| caffeine.apply(action, cx));
    };

    let toggle = switch(
        theme,
        "caffeine",
        &controls.next(cx),
        "Caffeine",
        running.is_some(),
        move |on, cx| apply(if on { Action::On(last) } else { Action::Off }, cx),
    )
    // Flush with the panel's other rows.
    .mx(-theme.space_md);
    let line = div()
        .text_size(theme.text_size_small)
        .text_color(if matches!(status, Status::Unavailable) {
            theme.warning
        } else {
            theme.fg_muted
        })
        .child(caffeine_status(status));

    let mut section = div()
        .flex()
        .flex_col()
        .gap(theme.space_sm)
        .child(toggle)
        .child(line);
    if let Some(running) = running {
        let mut chips = div().flex().flex_row().gap(theme.space_sm);
        for minutes in Caffeine::DURATIONS {
            let id = ("caffeine-for", usize::from(minutes.unwrap_or(0)));
            let label = duration_label(minutes);
            let chip = control(theme, id, &controls.next(cx))
                .flex_1()
                .justify_center()
                .text_size(theme.text_size_small)
                .on_click(move |_, _, cx| apply(Action::On(minutes), cx));
            chips = chips.child(if minutes == running {
                // The accent fills an inner box: the control's hover
                // background would replace it and leave the accent text
                // unreadable under the pointer.
                chip.p_0().child(
                    div()
                        .w_full()
                        .flex()
                        .justify_center()
                        .py(theme.space_sm)
                        .rounded(theme.radius_md)
                        .bg(theme.accent)
                        .text_color(theme.accent_fg)
                        .child(label),
                )
            } else {
                chip.px(theme.space_sm).bg(theme.level_track).child(label)
            });
        }
        section = section.child(chips);
    }
    section
}

/// The line under the Caffeine switch.
pub fn caffeine_status(status: Status) -> SharedString {
    match status {
        Status::Off => "Keeps the PC and display awake".into(),
        Status::Indefinite => "On until turned off".into(),
        Status::Countdown(seconds) => {
            let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
            if h > 0 {
                format!("Turns off in {h}:{m:02}:{s:02}").into()
            } else {
                format!("Turns off in {m}:{s:02}").into()
            }
        }
        Status::Unavailable => "Could not prevent sleep".into(),
    }
}

/// A duration chip's label: `None` → "Always", `30` → "30 min", `120` → "2 h".
pub fn duration_label(minutes: Option<u16>) -> SharedString {
    match minutes {
        None => "Always".into(),
        Some(m) if m >= 60 && m % 60 == 0 => format!("{} h", m / 60).into(),
        Some(m) => format!("{m} min").into(),
    }
}

/// Charging, plugged in (on AC, not charging: full or held at a limit), or
/// on battery.
pub fn status(battery: &Battery, on_ac: bool) -> &'static str {
    if battery.charging {
        "Charging"
    } else if on_ac {
        "Plugged in"
    } else {
        "On battery"
    }
}

/// `95` → "1 h 35 min", `120` → "2 h", `7` → "7 min".
pub fn time_left(minutes: u32) -> String {
    let (h, m) = (minutes / 60, minutes % 60);
    match (h, m) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn battery(charging: bool) -> Battery {
        Battery {
            percent: 50,
            charging,
            minutes_left: None,
        }
    }

    #[test]
    fn status_text() {
        assert_eq!(status(&battery(true), true), "Charging");
        assert_eq!(status(&battery(false), true), "Plugged in");
        assert_eq!(status(&battery(false), false), "On battery");
    }

    #[test]
    fn time_left_formatting() {
        assert_eq!(time_left(0), "0 min");
        assert_eq!(time_left(7), "7 min");
        assert_eq!(time_left(60), "1 h");
        assert_eq!(time_left(95), "1 h 35 min");
        assert_eq!(time_left(600), "10 h");
    }

    #[test]
    fn caffeine_text() {
        assert_eq!(caffeine_status(Status::Countdown(65)), "Turns off in 1:05");
        assert_eq!(
            caffeine_status(Status::Countdown(3600)),
            "Turns off in 1:00:00"
        );
        assert_eq!(caffeine_status(Status::Indefinite), "On until turned off");
        assert_eq!(duration_label(None), "Always");
        assert_eq!(duration_label(Some(30)), "30 min");
        assert_eq!(duration_label(Some(120)), "2 h");
        assert_eq!(duration_label(Some(90)), "90 min");
    }

    #[test]
    fn no_battery_no_module() {
        let theme = Theme::dark();
        assert!(module(&theme, &PowerState::default()).is_none());
        let state = PowerState {
            battery: Some(battery(false)),
            on_ac: false,
            saver: false,
        };
        assert!(module(&theme, &state).is_some());
    }
}
