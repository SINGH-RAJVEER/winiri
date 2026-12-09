//! Engine-side cost of the layout hot path: animation frames and full passes.
//!
//! The `#[ignore]` measurement prints wall time per scalar camera frame and per full
//! `apply_all` on a populated mixed-DPI desktop (fabricated HWNDs, no Win32 windows).
//! It is information, not a gate: run it with
//! `cargo test --release --lib -- --ignored --nocapture frame_cost_measurement`.
//! The non-ignored tests pin the hot-path semantics the measurement exercises.

use super::*;
use crate::config::{AnimationsConfig, Config};
use crate::layout::animation::AnimationKind;
use crate::layout::Easing;
use std::time::Instant;

fn info(hwnd: isize) -> WindowInfo {
    WindowInfo {
        hwnd,
        title: format!("frame cost {hwnd}"),
        class_name: "frame-cost".into(),
        process_id: 0,
        bounds: Rect::new(10, 10, 640, 480),
        state: crate::backend::WindowState::Normal,
        is_visible: true,
    }
}

/// Two outputs (100% and 150%), `workspaces` workspaces each holding `per_workspace`
/// tiles, plus `floats` floating windows on the focused output's active workspace.
pub(super) fn populated(
    workspaces: i32,
    per_workspace: usize,
    floats: usize,
) -> (TilingEngine, Vec<OutputId>, BackendHandle) {
    let mut config = Config::default_config();
    config.animations = AnimationsConfig {
        enabled: true,
        default_kind: Some(AnimationKind::Easing {
            duration_ms: 250,
            curve: Easing::Linear,
        }),
        ..AnimationsConfig::default()
    };
    let mut engine = TilingEngine::new(LayoutConfig::from_config(&config));
    engine.set_full_config(config);
    let backend = BackendHandle::default_for_test();
    let outputs = [("frame-cost-a", 1.0), ("frame-cost-b", 1.5)];
    let mut ids = Vec::new();
    for (index, (name, scale)) in outputs.iter().enumerate() {
        let id = OutputId::from_name(name);
        let x = 1920 * index as i32;
        engine.register_monitor_with_scale(
            id,
            Rect::new(x, 0, 1920, 1080),
            Rect::new(x, 0, 1920, 1040),
            *scale,
        );
        ids.push(id);
    }
    // Fabricated handles stay below 0x10000: a zero uniqueness word never names a live
    // window, so no Win32 call made by a layout pass can reach a real desktop window.
    let mut next = 0x7000_isize;
    for &output in &ids {
        engine.monitors.set_focused(output);
        for ws in (0..workspaces).rev() {
            engine
                .monitors
                .get_mut(&output)
                .unwrap()
                .switch_workspace(ws);
            for _ in 0..per_workspace {
                engine.add_window(info(next), &backend);
                next += 1;
            }
        }
    }
    engine.monitors.set_focused(ids[0]);
    for _ in 0..floats {
        engine.add_window(info(next), &backend);
        engine.toggle_floating_for(WindowId::new(next), &backend);
        next += 1;
    }
    engine.apply_all(&backend);
    while engine.tick_animations_with_backend(60_000, &backend) {}
    (engine, ids, backend)
}

/// Drive the focused output's camera between its first and last column, `rounds`
/// times, one 16 ms frame at a time. Returns (frames, elapsed).
fn camera_frames(
    engine: &mut TilingEngine,
    output: OutputId,
    backend: &BackendHandle,
    rounds: usize,
) -> (usize, std::time::Duration) {
    let mut frames = 0;
    let started = Instant::now();
    for round in 0..rounds {
        let from = engine
            .monitors
            .get(&output)
            .and_then(|m| m.workspace())
            .map_or(0, |w| w.scroll_offset.x);
        let target = if round % 2 == 0 {
            from + 2400
        } else {
            from - 2400
        };
        engine.queue_view(output, from, target);
        while engine.tick_animations_with_backend(16, backend) {
            frames += 1;
        }
        frames += 1;
    }
    (frames, started.elapsed())
}

#[test]
#[ignore = "measurement: run with --ignored --nocapture"]
fn frame_cost_measurement() {
    for (workspaces, per_workspace, floats) in [(4, 6, 2), (8, 12, 4)] {
        let (mut engine, outputs, backend) = populated(workspaces, per_workspace, floats);
        let total = engine.tiled_windows.len();
        // Warm up allocator and caches.
        camera_frames(&mut engine, outputs[0], &backend, 2);
        let (frames, elapsed) = camera_frames(&mut engine, outputs[0], &backend, 40);
        let per_frame = elapsed.as_secs_f64() * 1e6 / frames as f64;

        let passes = 400;
        let started = Instant::now();
        for _ in 0..passes {
            engine.apply_all(&backend);
        }
        let per_pass = started.elapsed().as_secs_f64() * 1e6 / passes as f64;
        println!(
            "frame-cost: windows={total} workspaces={workspaces}x2 floats={floats} \
             camera_frame_us={per_frame:.1} ({frames} frames) apply_all_us={per_pass:.1}"
        );
    }
}

/// A camera frame must leave every inactive-workspace tile hidden and every active tile
/// visible, exactly as a full pass does.
#[test]
fn camera_frames_keep_inactive_workspaces_hidden() {
    let (mut engine, outputs, backend) = populated(3, 4, 1);
    camera_frames(&mut engine, outputs[0], &backend, 2);
    for &output in &outputs {
        let monitor = engine.monitors.get(&output).unwrap();
        for (&id, ws) in &monitor.workspaces {
            for column in &ws.columns {
                for tile in &column.tiles {
                    let visible = engine.applied_state.get(&tile.window_id).map(|s| s.visible);
                    if id == monitor.active_workspace {
                        assert_eq!(visible, Some(true), "{} on active {id}", tile.window_id);
                    } else {
                        assert_eq!(visible, Some(false), "{} on inactive {id}", tile.window_id);
                    }
                }
            }
        }
    }
}
