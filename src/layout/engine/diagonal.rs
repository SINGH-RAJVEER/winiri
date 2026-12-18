//! Explicit diagonal bindings run the ordinary workspace and column actions in order.
use super::*;
use crate::input::GridAction;

impl TilingEngine {
    pub fn pan_diagonally(&mut self, pan: crate::input::GridPan, backend: &BackendHandle) {
        self.scroll(
            if pan.right {
                ScrollDirection::Right
            } else {
                ScrollDirection::Left
            },
            backend,
        );
        self.focus_workspace_relative(
            if pan.down {
                WorkspaceDirection::Next
            } else {
                WorkspaceDirection::Previous
            },
            backend,
        );
    }
    pub fn apply_grid_action(&mut self, step: GridAction, backend: &BackendHandle) {
        if step.move_window {
            if let Some(window) = self.workspace_move_window_target(backend) {
                self.move_window_to_workspace_relative(Some(window), !step.up, true, backend);
            }
            self.move_column(
                if step.right {
                    crate::layout::ScrollDirection::Right
                } else {
                    crate::layout::ScrollDirection::Left
                },
                backend,
            );
            return;
        }
        self.focus_step(
            if step.up {
                focus_actions::FocusStep::UpOrWorkspace
            } else {
                focus_actions::FocusStep::DownOrWorkspace
            },
            backend,
        );
        self.focus_step(
            if step.right {
                focus_actions::FocusStep::Right
            } else {
                focus_actions::FocusStep::Left
            },
            backend,
        );
    }

    /// The window a window-moving action acts on: a floating one if it has the focus,
    /// else the focused tile.
    fn workspace_move_window_target(&self, _backend: &BackendHandle) -> Option<WindowId> {
        self.os_foreground
            .filter(|window| self.floating_windows.contains(window))
            .or_else(|| {
                self.monitors
                    .focused_id()
                    .and_then(|output| self.monitors.get(&output))
                    .and_then(|monitor| monitor.focus_window)
            })
    }
}
