//! The vertical workspace slide moves the real windows, like a horizontal scroll does.
//!
//! The incoming workspace is laid out with the slide's offset (`WorkspaceX`), and the
//! outgoing one is kept shown and moved with the same offset, one work area away, so the
//! two travel together. The outgoing windows are hidden once the slide ends.
use super::*;
use crate::layout::AnimationTarget;

impl TilingEngine {
    /// The tiles of `output`'s active workspace that are on screen, with their layout
    /// rectangles: the ones a slide away from it moves out.
    pub(super) fn slide_out_tiles(&self, output: OutputId) -> Vec<(WindowId, Rect)> {
        let Some(monitor) = self.monitors.get(&output) else {
            return Vec::new();
        };
        monitor
            .workspace()
            .into_iter()
            .flat_map(|ws| &ws.columns)
            .flat_map(|column| {
                column
                    .visible_tile_indices()
                    .into_iter()
                    .map(|i| &column.tiles[i])
            })
            .filter(|tile| {
                let wid = tile.window_id;
                !self.sticky_windows.contains(&wid)
                    && !self.native_moves.contains_key(&wid)
                    && !self.floating_windows.contains(&wid)
                    && !self.effective_fullscreen(wid)
                    && self.applied_state.get(&wid).is_some_and(|s| s.visible)
            })
            .map(|tile| (tile.window_id, tile.cached_bounds))
            .filter(|(_, rect)| rect.size.w > 0 && rect.size.h > 0)
            .filter(|(_, rect)| rect.intersects(monitor.bounds))
            .collect()
    }

    /// `wid` belongs to the workspace a slide is moving out, so it stays shown.
    pub(super) fn sliding_out(&self, wid: WindowId) -> bool {
        self.workspace_slide_out
            .as_ref()
            .is_some_and(|out| out.windows.iter().any(|(w, _)| *w == wid))
    }

    /// Drop the outgoing windows of `output` once its slide is no longer playing, so the
    /// layout pass hides them with the rest of the inactive workspaces.
    pub(super) fn expire_slide_out(&mut self, output: OutputId, overview_active: bool) {
        let playing = !overview_active
            && self.gesture_workspace_offset.is_none()
            && self
                .animation
                .get_value(&AnimationTarget::WorkspaceX(output))
                .is_some();
        if !playing
            && self
                .workspace_slide_out
                .as_ref()
                .is_some_and(|out| out.output == output)
        {
            self.workspace_slide_out = None;
        }
    }

    /// Add the outgoing windows of `output` to a layout pass, one work area away from the
    /// incoming workspace on the side the slide leaves towards.
    pub(super) fn with_slide_out_positions(
        &self,
        output: OutputId,
        mut positions: Vec<(WindowId, Rect)>,
    ) -> Vec<(WindowId, Rect)> {
        let Some(out) = self
            .workspace_slide_out
            .as_ref()
            .filter(|out| out.output == output)
        else {
            return positions;
        };
        let offset = self.animation.workspace_slide_offset(output);
        let dy = (offset - out.from_offset).round() as i32;
        positions.extend(out.windows.iter().map(|&(wid, r)| {
            (
                wid,
                Rect::new(r.loc.x, r.loc.y.saturating_add(dy), r.size.w, r.size.h),
            )
        }));
        positions
    }
}
