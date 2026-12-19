//! Where a window that opens goes, and whether it floats: one decision for every window.
//!
//! winiri learns of a new window from its creation, its first show, a title or size that
//! makes it tileable later, a restore, a foreground notice or the reconcile pass; and the
//! application may have been started from the Start menu, the taskbar, a shortcut, another
//! program or `spawn`.  None of that may change where the window opens.  Admission
//! ([`TilingEngine::add_window`] and its variants) and the placement preview that positions
//! a window before it is first shown both ask [`TilingEngine::decide_open`], and it looks
//! only at the window's rules and at what kind of window it is ([`OpenRole`]), never at its
//! class or process or at the place the application first drew it:
//!
//! 1. A caller that names a target (a workspace, a column, next to a window) has chosen.
//! 2. `open-on-output`, `open-on-workspace` and `open-in-workspace` rules come next.
//! 3. A dialog opens over the window it belongs to, wherever that is.
//! 4. Any other window opens on the focused monitor, in its active workspace, in a new
//!    column right after the focused one (niri's rule).  The frame the application chose
//!    for itself is not looked at: it depends on how the application was started and on
//!    where it last saved its position, and may be on another monitor or off screen.
//!    Windows that are already open when winiri starts are the exception: they are adopted
//!    on the monitor they are on, so that starting winiri does not move them around.
//!
//! Whether the window floats: an explicit `open-floating` rule decides; else a dialog
//! or fixed-size window floats. A fixed height alone floats only a borderless window.

use super::*;
use crate::window::{OpenRole, ResolvedWindowRules};

/// What [`TilingEngine::decide_open`] decided for a window that opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct OpenPlacement {
    /// The window opens floating.
    pub floating: bool,
    /// The monitor it opens on.
    pub output: OutputId,
    /// The workspace there; `None` is that monitor's active workspace.
    pub workspace: Option<i32>,
    /// The window a dialog belongs to (it is centred over it when it floats).
    pub dialog_owner: Option<WindowId>,
}

impl TilingEngine {
    /// The [`OpenRole`] of a window that is about to be admitted, from its native styles
    /// and whether the window that owns it is managed.
    pub(super) fn open_role_of(&self, hwnd: isize) -> OpenRole {
        #[cfg(test)]
        if let Some(role) = test_support::role(hwnd) {
            return role;
        }
        let owner = root_owner_of(hwnd);
        let owner_managed = owner != hwnd && self.tiled_windows.contains_key(&WindowId::new(owner));
        crate::window::open_role(
            &crate::window::gather_skip_facts(windows::Win32::Foundation::HWND(
                hwnd as *mut std::ffi::c_void,
            )),
            owner_managed,
        )
    }

    /// The monitor a window opens on when neither its caller nor its rules name one: the
    /// focused monitor, or, for a window that was already open when winiri started, the
    /// monitor it is on.
    pub(super) fn default_open_output(&self, window: &WindowInfo, at_startup: bool) -> OutputId {
        if at_startup {
            self.get_target_output(window)
        } else {
            self.focused_or_first_output()
        }
    }

    /// The focused monitor; the first one when none is focused.
    pub(super) fn focused_or_first_output(&self) -> OutputId {
        self.monitors.focused_id().unwrap_or_else(|| {
            self.monitors
                .keys()
                .next()
                .copied()
                .unwrap_or(OutputId::from_name("default"))
        })
    }

    /// Where a window that opens goes and whether it floats.  `limits` are its size limits
    /// (native and rule limits merged); see the module documentation for the order.
    pub(super) fn decide_open(
        &self,
        window: &WindowInfo,
        role: OpenRole,
        rules: &ResolvedWindowRules,
        limits: rules::RuleLimits,
        target: &AddWindowTarget,
        at_startup: bool,
    ) -> OpenPlacement {
        // Fullscreen apps also drop their frame and maximize button. Keep them
        // in the strip so the regular fullscreen tracking can take over.
        let role = if role == OpenRole::FixedStyle
            && self.monitors.iter().any(|(_, monitor)| {
                crate::backend::hooks::covers_monitor(window.bounds, monitor.bounds)
            }) {
            OpenRole::Popup
        } else {
            role
        };
        let floating = native_bounds::open_floating(limits, rules.open_floating, rules.float, role);
        let dialog_owner = (role == OpenRole::Transient && rules.open_floating != Some(false))
            .then(|| WindowId::new(root_owner_of(window.hwnd)))
            .filter(|owner| owner.as_isize() != window.hwnd);

        let (mut output, mut workspace) = match target {
            AddWindowTarget::Auto => self.rule_placement(window, rules, at_startup),
            AddWindowTarget::Output(output) => (*output, None),
            AddWindowTarget::Workspace {
                output,
                workspace_id,
            }
            | AddWindowTarget::Column {
                output,
                workspace_id,
                ..
            } => (*output, Some(*workspace_id)),
            AddWindowTarget::NextTo(other) => self
                .locate_window(*other)
                .map(|(output, workspace, _)| (output, Some(workspace)))
                .unwrap_or_else(|| (self.default_open_output(window, at_startup), None)),
        };
        if matches!(target, AddWindowTarget::Auto)
            && rules.open_on_output.is_none()
            && rules.open_on_workspace.is_none()
            && rules.open_in_workspace.is_none()
        {
            if let Some((owner_output, owner_workspace)) = dialog_owner.and_then(|owner| {
                self.float_location(owner)
                    .or_else(|| self.locate_window(owner).map(|(o, w, _)| (o, w)))
            }) {
                output = owner_output;
                workspace = Some(owner_workspace);
            }
        }
        OpenPlacement {
            floating,
            output,
            workspace,
            dialog_owner,
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use crate::window::OpenRole;
    use std::cell::RefCell;
    use std::collections::HashMap;

    thread_local! {
        static ROLES: RefCell<HashMap<isize, OpenRole>> = RefCell::new(HashMap::new());
    }

    /// Make the test window `hwnd` (a made-up handle without native styles) open as `role`.
    pub(crate) fn set_role(hwnd: isize, role: OpenRole) {
        ROLES.with(|roles| roles.borrow_mut().insert(hwnd, role));
    }

    pub(super) fn role(hwnd: isize) -> Option<OpenRole> {
        ROLES.with(|roles| roles.borrow().get(&hwnd).copied())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{NativeBounds, NativeBoundsSample, WindowState};

    fn window(hwnd: isize, bounds: Rect) -> WindowInfo {
        WindowInfo {
            hwnd,
            title: format!("window {hwnd}"),
            class_name: "TestClass".into(),
            process_id: 4242,
            bounds,
            state: WindowState::Normal,
            is_visible: true,
        }
    }

    fn two_monitors() -> (TilingEngine, OutputId, OutputId) {
        let mut engine = TilingEngine::new(LayoutConfig::default());
        let left = OutputId::from_name("OpenPolicyLeft");
        let right = OutputId::from_name("OpenPolicyRight");
        engine.register_monitor(
            left,
            Rect::new(0, 0, 1920, 1080),
            Rect::new(0, 0, 1920, 1040),
        );
        engine.register_monitor(
            right,
            Rect::new(1920, 0, 1920, 1080),
            Rect::new(1920, 0, 1920, 1040),
        );
        engine.monitors.set_focused(left);
        (engine, left, right)
    }

    fn fixed_height(height: u32) -> NativeBoundsSample {
        NativeBoundsSample {
            bounds: NativeBounds {
                min_height: height,
                max_height: height,
                ..Default::default()
            },
            context: Default::default(),
        }
    }

    #[test]
    fn a_runtime_window_opens_on_the_focused_monitor_wherever_it_drew_itself() {
        let backend = BackendHandle::default_for_test();
        let (mut engine, left, right) = two_monitors();
        // The application remembered a position on the other monitor, one opened its
        // window far off screen, one at the minimized-window parking spot.
        let frames = [
            Rect::new(2400, 200, 800, 600),
            Rect::new(-24_000, -20_000, 800, 600),
            Rect::new(-32_000, -32_000, 160, 28),
        ];
        for (n, frame) in frames.into_iter().enumerate() {
            let hwnd = 9100 + n as isize;
            engine.add_window(window(hwnd, frame), &backend);
            let (output, workspace, _) = engine.locate_window(WindowId::new(hwnd)).unwrap();
            assert_eq!(output, left, "window {hwnd} opened on its own monitor");
            assert_eq!(
                workspace,
                engine.monitors.get(&left).unwrap().active_workspace
            );
        }
        assert!(engine
            .monitors
            .get(&right)
            .unwrap()
            .workspace()
            .unwrap()
            .columns
            .is_empty());
    }

    #[test]
    fn a_runtime_window_opens_right_after_the_focused_column() {
        let backend = BackendHandle::default_for_test();
        let (mut engine, left, _) = two_monitors();
        for hwnd in [9201, 9202, 9203] {
            engine.add_window(window(hwnd, Rect::new(100, 100, 800, 600)), &backend);
        }
        engine
            .monitors
            .get_mut(&left)
            .unwrap()
            .set_focus(WindowId::new(9201));
        engine.add_window(window(9204, Rect::new(2400, 100, 800, 600)), &backend);
        assert_eq!(
            engine.locate_window(WindowId::new(9204)),
            Some((left, 0, 1)),
            "the new column comes right after the focused one"
        );
    }

    #[test]
    fn a_window_open_at_startup_is_adopted_on_its_own_monitor() {
        let backend = BackendHandle::default_for_test();
        let (mut engine, _, right) = two_monitors();
        engine.add_window_at_startup(window(9301, Rect::new(2400, 100, 800, 600)), &backend);
        assert_eq!(
            engine.locate_window(WindowId::new(9301)).map(|(o, _, _)| o),
            Some(right)
        );
    }

    #[test]
    fn the_focused_monitor_follows_the_focus_not_the_new_window() {
        let backend = BackendHandle::default_for_test();
        let (mut engine, _, right) = two_monitors();
        engine.monitors.set_focused(right);
        engine.add_window(window(9401, Rect::new(100, 100, 800, 600)), &backend);
        assert_eq!(
            engine.locate_window(WindowId::new(9401)).map(|(o, _, _)| o),
            Some(right)
        );
    }

    #[test]
    fn an_application_window_with_a_fixed_height_tiles_and_keeps_its_height() {
        let backend = BackendHandle::default_for_test();
        let (mut engine, left, _) = two_monitors();
        let mut progress = window(9501, Rect::new(-24_000, -20_000, 500, 300));
        // Explorer's transfer window is no special case: it is an application window.
        progress.class_name = "OperationStatusWindow".into();
        test_support::set_role(9501, OpenRole::App);
        engine.add_window_with_native_bounds(progress, &backend, false, Some(fixed_height(300)));
        let id = WindowId::new(9501);
        assert!(!engine.is_floating(id));
        assert_eq!(engine.locate_window(id).map(|(o, _, _)| o), Some(left));
        assert_eq!(engine.effective_window_limits(id).max_height, 300);
    }

    #[test]
    fn fixed_windows_skip_full_width_preview_and_keep_their_size() {
        let backend = BackendHandle::default_for_test();
        for (hwnd, role) in [(9551, OpenRole::App), (9552, OpenRole::FixedStyle)] {
            let (mut engine, _, _) = two_monitors();
            engine.config.default_column_width =
                Some(Some(crate::config::types::SizeSpec::Proportion(1.0)));
            test_support::set_role(hwnd, role);
            let frame = Rect::new(20, 30, 210, 120);
            let app = window(hwnd, frame);
            let mut seed = fixed_height(120);
            if role == OpenRole::App {
                seed.bounds.min_width = 210;
                seed.bounds.max_width = 210;
            } else {
                seed.bounds = NativeBounds::default();
            }
            assert!(engine
                .preview_window_placement(&app, seed, &backend)
                .is_none());
            engine.add_window_with_native_bounds(app, &backend, false, Some(seed));
            assert_eq!(
                engine.float_rect_of(WindowId::new(hwnd)),
                Some(Rect::new(855, 460, 210, 120))
            );
        }
    }

    #[test]
    fn fixed_style_can_be_tiled_explicitly_and_does_not_capture_fullscreen_apps() {
        let (engine, _, _) = two_monitors();
        for (frame, explicit) in [
            (Rect::new(0, 0, 1920, 1080), None),
            (Rect::new(0, 0, 500, 300), Some(false)),
        ] {
            let rules = ResolvedWindowRules {
                open_floating: explicit,
                ..Default::default()
            };
            let open = engine.decide_open(
                &window(9553, frame),
                OpenRole::FixedStyle,
                &rules,
                rules::RuleLimits::default(),
                &AddWindowTarget::Auto,
                false,
            );
            assert!(!open.floating);
        }
    }

    #[test]
    fn a_fixed_height_window_without_a_title_bar_floats() {
        let backend = BackendHandle::default_for_test();
        let (mut engine, _, _) = two_monitors();
        test_support::set_role(9601, OpenRole::Popup);
        engine.add_window_with_native_bounds(
            window(9601, Rect::new(100, 100, 500, 300)),
            &backend,
            false,
            Some(fixed_height(300)),
        );
        assert!(engine.is_floating(WindowId::new(9601)));

        test_support::set_role(9602, OpenRole::Popup);
        engine.add_window(window(9602, Rect::new(100, 100, 500, 300)), &backend);
        assert!(
            !engine.is_floating(WindowId::new(9602)),
            "a borderless app tiles"
        );
    }

    #[test]
    fn an_explicit_rule_overrides_the_role() {
        let (engine, left, right) = two_monitors();
        let limits = rules::RuleLimits::default();
        let rules = ResolvedWindowRules {
            open_floating: Some(true),
            open_on_output: None,
            ..ResolvedWindowRules::default()
        };
        let placement = engine.decide_open(
            &window(9701, Rect::new(2400, 100, 800, 600)),
            OpenRole::App,
            &rules,
            limits,
            &AddWindowTarget::Auto,
            false,
        );
        assert!(placement.floating);
        assert_eq!(placement.output, left);

        let tiled = ResolvedWindowRules {
            open_floating: Some(false),
            ..ResolvedWindowRules::default()
        };
        assert!(
            !engine
                .decide_open(
                    &window(9702, Rect::new(100, 100, 800, 600)),
                    OpenRole::Transient,
                    &tiled,
                    limits,
                    &AddWindowTarget::Auto,
                    false,
                )
                .floating
        );
        let named = engine.decide_open(
            &window(9703, Rect::new(100, 100, 800, 600)),
            OpenRole::App,
            &ResolvedWindowRules::default(),
            limits,
            &AddWindowTarget::Output(right),
            false,
        );
        assert_eq!(named.output, right);
    }
}
