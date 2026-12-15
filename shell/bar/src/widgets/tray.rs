//! The system tray dropdown: a chevron on the bar, and a panel listing the
//! notification area icons. A left click on an icon does what clicking it on
//! the taskbar does; a right click opens its menu. Either closes the panel,
//! since the app's window or menu takes over.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use gpui::{div, img, prelude::*, AnyElement, App, MouseButton, RenderImage, SharedString};
use winiri_shell_core::apps::Icon;
use winiri_shell_core::config::BarPosition;
use winiri_shell_core::providers::tray::{TrayButton, TrayCommand, TrayIcon, TrayState};

use crate::components::{control, Controls};
use crate::icons;
use crate::panel;
use crate::services::Services;
use crate::theme::Theme;

thread_local! {
    /// Each icon's image by `icon_id`, so a redraw does not upload it again.
    static IMAGES: RefCell<HashMap<u64, Arc<RenderImage>>> = RefCell::new(HashMap::new());
}

/// The bar module: a chevron pointing the way the dropdown opens. `None`
/// while there is nothing in the tray.
pub fn module(theme: &Theme, state: &TrayState, edge: BarPosition) -> Option<AnyElement> {
    if state.icons.is_empty() {
        return None;
    }
    let glyph = match edge {
        BarPosition::Bottom => icons::CHEVRON_UP,
        _ => icons::CHEVRON_DOWN,
    };
    Some(icons::icon(glyph, theme.icon_size).into_any_element())
}

/// The panel: one row per icon, its image and tooltip.
pub fn panel_body(
    theme: &Theme,
    state: &TrayState,
    controls: &mut Controls,
    cx: &App,
) -> AnyElement {
    let mut ids = controls.counter();
    let mut body = div().flex().flex_col().gap(theme.space_sm);
    if state.icons.is_empty() {
        return body
            .child(
                div()
                    .px(theme.space_md)
                    .text_color(theme.fg_muted)
                    .child("No icons in the notification area"),
            )
            .into_any_element();
    }
    prune(state);
    for (index, icon) in state.icons.iter().enumerate() {
        let key = icon.key;
        let row = control(theme, ("tray-icon", index), &ids.next(cx))
            .child(image(theme, icon))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(SharedString::from(label(icon))),
            )
            .on_click(move |_, _, cx| click(cx, key, TrayButton::Left))
            .on_mouse_down(MouseButton::Right, move |_, _, cx| {
                cx.stop_propagation();
                click(cx, key, TrayButton::Right)
            });
        body = body.child(row);
    }
    body.into_any_element()
}

fn click(cx: &mut App, key: winiri_shell_core::providers::tray::TrayKey, button: TrayButton) {
    cx.global::<Services>()
        .tray
        .read(cx)
        .send(TrayCommand::Click { key, button });
    panel::close(cx);
}

fn label(icon: &TrayIcon) -> String {
    if icon.tooltip.is_empty() {
        "(no name)".to_string()
    } else {
        icon.tooltip.clone()
    }
}

fn image(theme: &Theme, icon: &TrayIcon) -> AnyElement {
    let size = theme.icon_size_large;
    let image = icon.icon.as_ref().and_then(|pixels| {
        IMAGES.with(|cache| {
            let mut cache = cache.borrow_mut();
            if let Some(image) = cache.get(&icon.icon_id) {
                return Some(image.clone());
            }
            let image = render_image(pixels)?;
            cache.insert(icon.icon_id, image.clone());
            Some(image)
        })
    });
    match image {
        Some(image) => img(image).size(size).flex_none().into_any_element(),
        None => div().size(size).flex_none().into_any_element(),
    }
}

/// Drop the images of icons that are gone.
fn prune(state: &TrayState) {
    IMAGES.with(|cache| {
        cache
            .borrow_mut()
            .retain(|id, _| state.icons.iter().any(|icon| icon.icon_id == *id));
    });
}

/// BGRA with straight alpha, as gpui takes it.
fn render_image(icon: &Icon) -> Option<Arc<RenderImage>> {
    let buffer = image::RgbaImage::from_raw(icon.width, icon.height, icon.bgra.clone())?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}
