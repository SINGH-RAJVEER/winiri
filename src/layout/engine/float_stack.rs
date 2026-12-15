//! Keep visible managed floats above the normal z-order band of tiles.
//! Repairs only lower windows, so they work even while another app has focus
//! and a delayed request cannot promote a float above that app.

use std::collections::{HashMap, HashSet};

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    GetTopWindow, GetWindow, GetWindowLongPtrW, IsIconic, IsWindowVisible, SetWindowPos,
    GWL_EXSTYLE, GW_HWNDNEXT, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER,
    SWP_NOSIZE, WS_EX_TOPMOST,
};

use super::TilingEngine;
use crate::utils::{OutputId, WindowId};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StackRepair {
    window: WindowId,
    after: WindowId,
}

/// Each output supplies its floats in MRU order. Windows ranks the desktop as
/// one stack, so every tile goes below the lowest actual float across outputs.
fn stack_repairs<'a>(
    float_groups: impl IntoIterator<Item = &'a [WindowId]>,
    tiles: &[WindowId],
    order: &HashMap<WindowId, usize>,
) -> Vec<StackRepair> {
    let mut repairs = Vec::new();
    let mut lowest = None;
    for floats in float_groups {
        let mut previous = None;
        for &window in floats {
            let Some(&rank) = order.get(&window) else {
                continue;
            };
            if let Some((after, previous_rank)) = previous {
                if rank < previous_rank {
                    repairs.push(StackRepair { window, after });
                }
            }
            previous = Some((window, rank));
            if lowest.is_none_or(|(_, lowest_rank)| rank > lowest_rank) {
                lowest = Some((window, rank));
            }
        }
    }
    if let Some((after, rank)) = lowest {
        repairs.extend(tiles.iter().filter_map(|&window| {
            (order.get(&window)? < &rank).then_some(StackRepair { window, after })
        }));
    }
    repairs
}

fn hwnd(window: WindowId) -> HWND {
    HWND(window.as_isize() as *mut std::ffi::c_void)
}

fn can_restack(window: WindowId) -> bool {
    let hwnd = hwnd(window);
    unsafe {
        IsWindowVisible(hwnd).as_bool()
            && !IsIconic(hwnd).as_bool()
            && GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_TOPMOST.0 as isize == 0
            && !crate::backend::cloak::is_cloaked(window.as_isize())
    }
}

fn native_order(windows: &HashSet<WindowId>) -> HashMap<WindowId, usize> {
    let mut order = HashMap::new();
    let mut seen = HashSet::new();
    let mut next = unsafe { GetTopWindow(HWND::default()) };
    // USER can change the stack during the walk. Bound it and break on cycles.
    for rank in 0..4096 {
        let Ok(current) = next else { break };
        let window = WindowId::new(current.0 as isize);
        if current.0.is_null() || !seen.insert(window) {
            break;
        }
        if windows.contains(&window) {
            order.insert(window, rank);
            if order.len() == windows.len() {
                break;
            }
        }
        next = unsafe { GetWindow(current, GW_HWNDNEXT) };
    }
    order
}

impl TilingEngine {
    /// Repair native stacking without activating any window or changing layout.
    pub fn reconcile_float_z_order(&self) {
        let mut floats: HashMap<OutputId, Vec<WindowId>> = HashMap::new();
        for (&window, home) in &self.float_homes {
            let shown_on_output = self.monitors.get(&home.output).is_some_and(|monitor| {
                home.workspace == monitor.active_workspace || self.sticky_windows.contains(&window)
            });
            if shown_on_output
                && !self.minimized.contains_key(&window)
                && !self.fullscreen_windows.contains(&window)
                && can_restack(window)
            {
                floats.entry(home.output).or_default().push(window);
            }
        }
        if floats.is_empty() {
            return;
        }
        for group in floats.values_mut() {
            group.sort_by_key(|window| {
                (
                    std::cmp::Reverse(self.float_homes[window].seq),
                    window.as_isize(),
                )
            });
        }

        let tiles: HashSet<_> = self
            .monitors
            .values()
            .filter_map(|monitor| monitor.workspace())
            .flat_map(|ws| &ws.columns)
            .flat_map(|col| &col.tiles)
            .map(|tile| tile.window_id)
            .chain(self.sticky_windows.iter().copied())
            .filter(|window| {
                !self.float_homes.contains_key(window)
                    && !self.minimized.contains_key(window)
                    && can_restack(*window)
            })
            .collect();
        let windows = tiles
            .iter()
            .chain(floats.values().flatten())
            .copied()
            .collect();
        let order = native_order(&windows);
        // Submit bottom-to-top so tiles keep their relative order when the
        // requests are processed in submission order.
        let mut tiles: Vec<_> = tiles
            .into_iter()
            .filter(|window| order.contains_key(window))
            .collect();
        tiles.sort_by_key(|window| std::cmp::Reverse(order[window]));
        for repair in stack_repairs(floats.values().map(Vec::as_slice), &tiles, &order) {
            // Recheck both windows to preserve explicit topmost state and avoid
            // using a hidden or minimized window as the anchor.
            if !can_restack(repair.window) || !can_restack(repair.after) {
                continue;
            }
            tracing::debug!(
                "Float stack: place {} below {}",
                repair.window,
                repair.after
            );
            unsafe {
                let _ = SetWindowPos(
                    hwnd(repair.window),
                    hwnd(repair.after),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE
                        | SWP_NOSIZE
                        | SWP_NOACTIVATE
                        | SWP_NOOWNERZORDER
                        | SWP_ASYNCWINDOWPOS,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(floats: &[isize], tiles: &[isize], order: &[isize]) -> Vec<StackRepair> {
        plan_outputs(&[floats], tiles, order)
    }

    fn plan_outputs(outputs: &[&[isize]], tiles: &[isize], order: &[isize]) -> Vec<StackRepair> {
        let floats: Vec<Vec<_>> = outputs
            .iter()
            .map(|group| group.iter().copied().map(WindowId::new).collect())
            .collect();
        let tiles: Vec<_> = tiles.iter().copied().map(WindowId::new).collect();
        let order: HashMap<_, _> = order.iter().copied().map(WindowId::new).zip(0..).collect();
        stack_repairs(floats.iter().map(Vec::as_slice), &tiles, &order)
    }
    fn movement(window: isize, after: isize) -> StackRepair {
        StackRepair {
            window: WindowId::new(window),
            after: WindowId::new(after),
        }
    }
    fn apply(order: &mut Vec<isize>, repair: StackRepair) {
        let window = repair.window.as_isize();
        order.retain(|w| *w != window);
        let index = order
            .iter()
            .position(|w| *w == repair.after.as_isize())
            .unwrap();
        order.insert(index + 1, window);
    }

    #[test]
    fn satisfied_layer_is_inert_even_with_unrelated_windows_above_it() {
        assert!(plan(&[1, 2], &[3, 4], &[90, 1, 91, 2, 3, 4]).is_empty());
    }
    #[test]
    fn delayed_tile_raise_lowers_only_the_offending_tile() {
        assert_eq!(plan(&[1, 2], &[3, 4], &[3, 1, 2, 4]), vec![movement(3, 2)]);
    }
    #[test]
    fn tile_between_floats_goes_below_the_actual_lowest_float() {
        assert_eq!(plan(&[1, 2], &[3], &[1, 3, 2]), vec![movement(3, 2)]);
    }
    #[test]
    fn asynchronous_float_order_is_repaired_with_relative_anchors() {
        assert_eq!(plan(&[1, 2], &[3], &[2, 1, 3]), vec![movement(2, 1)]);
    }
    #[test]
    fn no_floats_never_reorders_tiles() {
        assert!(plan(&[], &[3, 4], &[4, 3]).is_empty());
    }
    #[test]
    fn float_only_workspace_repairs_mru_without_a_tile() {
        assert_eq!(
            plan(&[1, 2, 3], &[], &[3, 2, 1]),
            vec![movement(2, 1), movement(3, 2)]
        );
    }
    #[test]
    fn unrelated_and_excluded_workspace_windows_are_never_moved() {
        assert_eq!(plan(&[1], &[3], &[99, 7, 3, 1]), vec![movement(3, 1)]);
    }
    #[test]
    fn tiles_go_below_floats_on_every_output_even_under_an_unmanaged_window() {
        assert_eq!(
            plan_outputs(&[&[1, 2], &[3, 4]], &[5], &[90, 3, 4, 5, 1, 2]),
            vec![movement(5, 2)]
        );
    }

    #[test]
    fn a_float_missing_from_the_native_snapshot_does_not_anchor_repairs() {
        assert_eq!(plan(&[1, 2], &[3], &[3, 1]), vec![movement(3, 1)]);
    }

    #[test]
    fn repaired_stack_produces_no_feedback_requests() {
        let mut order = vec![3, 1, 2, 4];
        for repair in plan(&[1, 2], &[3, 4], &order) {
            apply(&mut order, repair);
        }
        assert!(plan(&[1, 2], &[3, 4], &order).is_empty());
    }
    #[test]
    fn all_small_stacks_converge_for_either_async_completion_order() {
        fn permutations(values: &mut [isize], start: usize, out: &mut Vec<Vec<isize>>) {
            if start == values.len() {
                out.push(values.to_vec());
                return;
            }
            for i in start..values.len() {
                values.swap(start, i);
                permutations(values, start + 1, out);
                values.swap(start, i);
            }
        }
        let mut orders = Vec::new();
        permutations(&mut [1, 2, 3, 4, 5], 0, &mut orders);
        for original in orders {
            for reverse in [false, true] {
                let mut order = original.clone();
                for _ in 0..12 {
                    let mut repairs = plan(&[1, 2, 3], &[4, 5], &order);
                    if repairs.is_empty() {
                        break;
                    }
                    if reverse {
                        repairs.reverse();
                    }
                    for repair in repairs {
                        apply(&mut order, repair);
                    }
                }
                assert!(
                    plan(&[1, 2, 3], &[4, 5], &order).is_empty(),
                    "{original:?} -> {order:?}"
                );
                assert_eq!(&order[..3], &[1, 2, 3]);
            }
        }
    }
}
