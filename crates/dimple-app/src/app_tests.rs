use std::cell::RefCell;
use std::ffi::OsString;
use std::fs;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use dimple_core::document::Document;
use dimple_core::{
    Annotation, AnnotationShape, AnnotationStyle, Bitmap, PointI, RectI, RichTextDoc, RichTextSpan,
    RichTextStyle, SizeU, sample_mosaic_blocks,
};
use dimple_render::overlay::LoupeColorFormat;
use dimple_render::{
    GpuContext, MAX_TEXT_PIN_CHARS, MAX_TEXT_PIN_LINES, OverlayRenderer, OverlayScene,
    measure_text, rasterize_annotations,
};
use dimple_win::app_ui::{
    HOME_RECENT_COUNT, MainAction, MainTab, RecentCopyKind, hotkey_layout, tab_bar_layout,
};
use dimple_win::hotkey::HotkeyBinding;
use dimple_win::monitor::MonitorInfo;
use dimple_win::os::ComApartment;
use dimple_win::toolbar::hsv_to_argb;
use dimple_win::update::ReleaseInfo;
use dimple_win::window::{
    KeyModifiers, Window, WindowConfig, WindowEvent, WindowEventKind, WindowKind,
};
use dimple_win::window_regions::{WindowRegion, WindowRegionKind};

use crate::AppContext;
use crate::config::DEFAULT_ANNOTATION_COLOR;

use super::features::capture::*;
use super::features::editor::*;
use super::features::history::*;
use super::features::history_persistence;
use super::features::pin::*;
use super::features::preferences::*;
use super::features::shell::*;
use super::features::update::{PreparedUpdate, UpdateOutcome};
use super::ui::toolbar::*;
use super::*;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

fn test_dir(name: &str) -> PathBuf {
    let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::var_os("CARGO_TARGET_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join("..")
                .join("target")
                .join("test-tmp")
        });
    let path = root.join(format!(
        "dimple-save-test-{}-{id}-{name}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).expect("create save test directory");
    path
}

fn region(left: i32, top: i32, right: i32, bottom: i32) -> WindowRegion {
    WindowRegion {
        bounds: RectI::new(left, top, right, bottom),
        kind: WindowRegionKind::Candidate,
        window: 1,
    }
}

fn blocker(left: i32, top: i32, right: i32, bottom: i32) -> WindowRegion {
    WindowRegion {
        bounds: RectI::new(left, top, right, bottom),
        kind: WindowRegionKind::Blocker,
        window: 0,
    }
}

fn ignored(left: i32, top: i32, right: i32, bottom: i32) -> WindowRegion {
    WindowRegion {
        bounds: RectI::new(left, top, right, bottom),
        kind: WindowRegionKind::Ignored,
        window: 0,
    }
}

fn preview_rect_at(regions: &[WindowRegion], monitor: RectI, pointer: PointI) -> Option<RectI> {
    let window = window_region_at(regions, monitor, pointer)?;
    refined_preview_rect(&window, None, monitor, pointer)
}

#[test]
fn hover_region_picks_the_topmost_window_under_the_pointer() {
    let monitor = RectI::new(0, 0, 100, 100);
    let regions = [region(10, 10, 80, 80), region(20, 20, 60, 60)];

    assert_eq!(
        preview_rect_at(&regions, monitor, PointI::new(30, 30)),
        Some(RectI::new(10, 10, 80, 80))
    );
    assert_eq!(
        preview_rect_at(&regions, monitor, PointI::new(70, 70)),
        Some(RectI::new(10, 10, 80, 80))
    );
    assert_eq!(
        preview_rect_at(&regions, monitor, PointI::new(90, 90)),
        None
    );
}

#[test]
fn hover_region_skips_ignored_surfaces_but_respects_blockers() {
    let monitor = RectI::new(0, 0, 100, 100);
    let ignored_overlay = ignored(0, 0, 100, 100);
    let candidate = region(10, 10, 50, 50);
    let blocker = blocker(0, 0, 100, 100);

    assert_eq!(
        preview_rect_at(&[ignored_overlay, candidate], monitor, PointI::new(20, 20)),
        Some(RectI::new(10, 10, 50, 50))
    );
    assert_eq!(
        preview_rect_at(&[blocker, candidate], monitor, PointI::new(20, 20)),
        None
    );
    assert_eq!(
        preview_rect_at(
            &[ignored_overlay, candidate, blocker],
            monitor,
            PointI::new(20, 20)
        ),
        Some(RectI::new(10, 10, 50, 50))
    );
}

#[test]
fn hover_region_clips_to_the_monitor_and_converts_to_local_pixels() {
    let monitor = RectI::new(100, 200, 300, 400);
    let regions = [region(80, 180, 350, 450)];

    assert_eq!(
        preview_rect_at(&regions, monitor, PointI::new(150, 250)),
        Some(RectI::new(0, 0, 200, 200))
    );
}

#[test]
fn hover_region_handles_negative_monitor_origins_and_outside_points() {
    let monitor = RectI::new(-1920, 0, 0, 1080);
    let regions = [region(-1900, 100, -100, 500)];

    assert_eq!(
        preview_rect_at(&regions, monitor, PointI::new(-1800, 200)),
        Some(RectI::new(20, 100, 1820, 500))
    );
    assert_eq!(
        preview_rect_at(&regions, monitor, PointI::new(10, 200)),
        None
    );
}

#[test]
fn refined_preview_selects_the_smallest_subregion_under_the_pointer() {
    let monitor = RectI::new(0, 0, 1000, 800);
    let window = region(100, 100, 900, 700);
    let refinement = WindowRefinement::Ready(vec![
        RectI::new(100, 100, 400, 700),
        RectI::new(400, 100, 900, 500),
        RectI::new(420, 120, 600, 300),
    ]);

    // Sidebar region.
    assert_eq!(
        refined_preview_rect(&window, Some(&refinement), monitor, PointI::new(200, 400)),
        Some(RectI::new(100, 100, 400, 700))
    );
    // Editor region outside the inner group.
    assert_eq!(
        refined_preview_rect(&window, Some(&refinement), monitor, PointI::new(700, 400)),
        Some(RectI::new(400, 100, 900, 500))
    );
    // Nested group wins over the larger editor region.
    assert_eq!(
        refined_preview_rect(&window, Some(&refinement), monitor, PointI::new(500, 200)),
        Some(RectI::new(420, 120, 600, 300))
    );
    // Gaps inside the window fall back to the whole window.
    assert_eq!(
        refined_preview_rect(&window, Some(&refinement), monitor, PointI::new(700, 600)),
        Some(RectI::new(100, 100, 900, 700))
    );
}

#[test]
fn refined_preview_falls_back_while_pending_unavailable_or_without_hit() {
    let monitor = RectI::new(0, 0, 1000, 800);
    let window = region(100, 100, 900, 700);
    let pointer = PointI::new(200, 200);

    assert_eq!(
        refined_preview_rect(&window, Some(&WindowRefinement::Pending), monitor, pointer),
        Some(RectI::new(100, 100, 900, 700))
    );
    assert_eq!(
        refined_preview_rect(
            &window,
            Some(&WindowRefinement::Unavailable),
            monitor,
            pointer
        ),
        Some(RectI::new(100, 100, 900, 700))
    );
    let empty = WindowRefinement::Ready(Vec::new());
    assert_eq!(
        refined_preview_rect(&window, Some(&empty), monitor, pointer),
        Some(RectI::new(100, 100, 900, 700))
    );
}

#[test]
fn refined_preview_clips_subregions_to_the_monitor_and_window() {
    let monitor = RectI::new(100, 200, 300, 400);
    let window = region(80, 180, 350, 450);
    // A stale/oversized subregion is clipped to both the window and monitor.
    let refinement = WindowRefinement::Ready(vec![RectI::new(0, 0, 400, 500)]);

    assert_eq!(
        refined_preview_rect(&window, Some(&refinement), monitor, PointI::new(150, 250)),
        Some(RectI::new(0, 0, 200, 200))
    );
    // A subregion outside the monitor never becomes a preview.
    let off_monitor = WindowRefinement::Ready(vec![RectI::new(250, 300, 340, 440)]);
    assert_eq!(
        refined_preview_rect(&window, Some(&off_monitor), monitor, PointI::new(150, 250)),
        Some(RectI::new(0, 0, 200, 200))
    );
}

#[test]
fn drag_threshold_requires_movement_in_either_axis() {
    let threshold = PointI::new(4, 4);
    let anchor = PointI::new(10, 10);

    assert!(!drag_threshold_crossed(
        anchor,
        PointI::new(13, 13),
        threshold
    ));
    assert!(drag_threshold_crossed(
        anchor,
        PointI::new(14, 10),
        threshold
    ));
    assert!(drag_threshold_crossed(
        anchor,
        PointI::new(10, 14),
        threshold
    ));
    assert!(drag_threshold_crossed(
        anchor,
        PointI::new(5, 10),
        threshold
    ));
}

#[test]
fn selection_hint_shows_dimensions_and_save_action() {
    assert_eq!(selection_hint(None), DEFAULT_OVERLAY_HINT);
    assert_eq!(
        selection_hint(Some(RectI::new(10, 20, 110, 70))),
        "100×50 · 拖动调整选区，工具栏选择工具标注 · Enter/Ctrl+C 复制 · Ctrl+S 保存 · Esc 取消"
    );
}

#[test]
fn framing_hint_shows_live_dimensions_while_dragging() {
    assert_eq!(framing_hint(None), DEFAULT_OVERLAY_HINT);
    assert_eq!(
        framing_hint(Some(RectI::new(10, 20, 110, 70))),
        "100×50 · 松开完成选区 · Esc 取消"
    );
}

#[test]
fn selection_handles_are_hit_by_the_nearest_center() {
    let selection = RectI::new(10, 10, 50, 40);

    assert_eq!(
        hit_test_selection_handle(selection, PointI::new(49, 39), 6),
        Some(SelectionHandle::BottomRight)
    );
    assert_eq!(
        hit_test_selection_handle(selection, PointI::new(52, 42), 6),
        Some(SelectionHandle::BottomRight)
    );
    assert_eq!(
        hit_test_selection_handle(selection, PointI::new(29, 8), 6),
        Some(SelectionHandle::Top)
    );
    // A corner point near both the corner and the top edge picks the
    // nearer center (and corners win ties).
    assert_eq!(
        hit_test_selection_handle(selection, PointI::new(13, 10), 6),
        Some(SelectionHandle::TopLeft)
    );
    assert_eq!(
        hit_test_selection_handle(selection, PointI::new(30, 25), 6),
        None
    );
    assert_eq!(
        hit_test_selection_handle(selection, PointI::new(49, 39), 2),
        Some(SelectionHandle::BottomRight)
    );
    assert_eq!(
        hit_test_selection_handle(selection, PointI::new(45, 35), 2),
        None
    );

    // Degenerate selections resolve overlapping centers to a corner.
    let tiny = RectI::new(0, 0, 2, 2);
    assert_eq!(
        hit_test_selection_handle(tiny, PointI::new(0, 0), 8),
        Some(SelectionHandle::TopLeft)
    );
}

#[test]
fn adjust_selection_rect_moves_within_the_canvas() {
    let canvas = RectI::new(0, 0, 100, 80);
    let start = RectI::new(10, 10, 50, 40);

    assert_eq!(
        adjust_selection_rect(start, AdjustKind::Move, PointI::new(5, -3), canvas),
        RectI::new(15, 7, 55, 37)
    );
    assert_eq!(
        adjust_selection_rect(start, AdjustKind::Move, PointI::new(-100, -100), canvas),
        RectI::new(0, 0, 40, 30)
    );
    assert_eq!(
        adjust_selection_rect(start, AdjustKind::Move, PointI::new(100, 100), canvas),
        RectI::new(60, 50, 100, 80)
    );
}

#[test]
fn selection_resize_endpoint_locks_corners_and_follows_dragged_edges() {
    // Half-open selection [20, 120) x [40, 100): the last included pixel
    // is (119, 99).
    let selection = RectI::new(20, 40, 120, 100);

    // Corner handles ignore the grab offset inside the handle.
    assert_eq!(
        selection_resize_endpoint(
            selection,
            SelectionHandle::TopLeft,
            PointI::new(26, 46),
            false,
            false
        ),
        PointI::new(20, 40)
    );
    assert_eq!(
        selection_resize_endpoint(
            selection,
            SelectionHandle::TopRight,
            PointI::new(113, 44),
            false,
            false
        ),
        PointI::new(119, 40)
    );
    assert_eq!(
        selection_resize_endpoint(
            selection,
            SelectionHandle::BottomRight,
            PointI::new(113, 95),
            false,
            false
        ),
        PointI::new(119, 99)
    );
    assert_eq!(
        selection_resize_endpoint(
            selection,
            SelectionHandle::BottomLeft,
            PointI::new(24, 95),
            false,
            false
        ),
        PointI::new(20, 99)
    );

    // Edge handles slide along the dragged axis and clamp to the range.
    assert_eq!(
        selection_resize_endpoint(
            selection,
            SelectionHandle::Top,
            PointI::new(77, 44),
            false,
            false
        ),
        PointI::new(77, 40)
    );
    assert_eq!(
        selection_resize_endpoint(
            selection,
            SelectionHandle::Top,
            PointI::new(150, 44),
            false,
            false
        ),
        PointI::new(119, 40)
    );
    assert_eq!(
        selection_resize_endpoint(
            selection,
            SelectionHandle::Bottom,
            PointI::new(77, 96),
            false,
            false
        ),
        PointI::new(77, 99)
    );
    assert_eq!(
        selection_resize_endpoint(
            selection,
            SelectionHandle::Left,
            PointI::new(24, 70),
            false,
            false
        ),
        PointI::new(20, 70)
    );
    assert_eq!(
        selection_resize_endpoint(
            selection,
            SelectionHandle::Left,
            PointI::new(24, 120),
            false,
            false
        ),
        PointI::new(20, 99)
    );
    assert_eq!(
        selection_resize_endpoint(
            selection,
            SelectionHandle::Right,
            PointI::new(113, 70),
            false,
            false
        ),
        PointI::new(119, 70)
    );

    assert_eq!(
        selection_resize_endpoint(
            RectI::new(0, 0, 0, 0),
            SelectionHandle::BottomRight,
            PointI::new(5, 6),
            false,
            false
        ),
        PointI::new(5, 6)
    );
}

#[test]
fn selection_resize_endpoint_follows_flipped_drag_edges() {
    let start = RectI::new(20, 40, 120, 100);

    // Right edge flipped left of the anchor: the moving included pixel is
    // the new left boundary.
    let flipped_right = adjust_selection_rect(
        start,
        AdjustKind::Resize(SelectionHandle::Right),
        PointI::new(-101, -10),
        RectI::new(0, 0, 200, 150),
    );
    assert_eq!(flipped_right, RectI::new(19, 40, 20, 100));
    assert_eq!(
        pointer_assist_position(
            Phase::Editing,
            Some(0),
            Some(PointI::new(19, 70)),
            Some((SelectionHandle::Right, start)),
            Some(flipped_right),
            0
        ),
        Some(PointI::new(19, 70))
    );

    // Left edge flipped right: the moving included pixel is right - 1.
    let flipped_left = adjust_selection_rect(
        start,
        AdjustKind::Resize(SelectionHandle::Left),
        PointI::new(101, 10),
        RectI::new(0, 0, 200, 150),
    );
    assert_eq!(flipped_left, RectI::new(120, 40, 121, 100));
    assert_eq!(
        pointer_assist_position(
            Phase::Editing,
            Some(0),
            Some(PointI::new(121, 70)),
            Some((SelectionHandle::Left, start)),
            Some(flipped_left),
            0
        ),
        Some(PointI::new(120, 70))
    );

    // Bottom-right corner flipped on both axes locks onto the new top-left
    // included pixel; only the flipped axis changes sides.
    let flipped_both = adjust_selection_rect(
        start,
        AdjustKind::Resize(SelectionHandle::BottomRight),
        PointI::new(-101, -61),
        RectI::new(0, 0, 200, 150),
    );
    assert_eq!(flipped_both, RectI::new(19, 39, 20, 40));
    assert_eq!(
        pointer_assist_position(
            Phase::Editing,
            Some(0),
            Some(PointI::new(19, 39)),
            Some((SelectionHandle::BottomRight, start)),
            Some(flipped_both),
            0
        ),
        Some(PointI::new(19, 39))
    );

    let flipped_one_axis = adjust_selection_rect(
        start,
        AdjustKind::Resize(SelectionHandle::BottomRight),
        PointI::new(-101, 5),
        RectI::new(0, 0, 200, 150),
    );
    assert_eq!(flipped_one_axis, RectI::new(19, 40, 20, 105));
    assert_eq!(
        pointer_assist_position(
            Phase::Editing,
            Some(0),
            Some(PointI::new(19, 105)),
            Some((SelectionHandle::BottomRight, start)),
            Some(flipped_one_axis),
            0
        ),
        Some(PointI::new(19, 104))
    );
}

#[test]
fn pointer_assist_locks_onto_the_resize_endpoint_only_on_its_monitor() {
    let selection = RectI::new(100, 200, 300, 260);
    let cursor = PointI::new(106, 206);

    // Selecting: follows the raw cursor on its own monitor.
    assert_eq!(
        pointer_assist_position(Phase::Selecting, Some(1), Some(cursor), None, None, 1),
        Some(cursor)
    );
    assert_eq!(
        pointer_assist_position(Phase::Selecting, Some(1), Some(cursor), None, None, 0),
        None
    );

    // Editing with a resize gesture: locks onto the handle's endpoint
    // even though the cursor sits inside the handle.
    assert_eq!(
        pointer_assist_position(
            Phase::Editing,
            Some(0),
            Some(cursor),
            Some((SelectionHandle::TopLeft, selection)),
            Some(selection),
            0
        ),
        Some(PointI::new(100, 200))
    );
    assert_eq!(
        pointer_assist_position(
            Phase::Editing,
            Some(0),
            Some(cursor),
            Some((SelectionHandle::BottomRight, selection)),
            Some(selection),
            0
        ),
        Some(PointI::new(299, 259))
    );

    // Editing without resizing the selection (move gesture / no gesture)
    // hides the magnifier.
    assert_eq!(
        pointer_assist_position(
            Phase::Editing,
            Some(0),
            Some(cursor),
            None,
            Some(selection),
            0
        ),
        None
    );

    // Other phases never show it.
    assert_eq!(
        pointer_assist_position(
            Phase::Copying,
            Some(0),
            Some(cursor),
            Some((SelectionHandle::TopLeft, selection)),
            Some(selection),
            0
        ),
        None
    );
}

#[test]
fn adjust_selection_rect_resizes_each_edge_with_a_minimum_size() {
    let canvas = RectI::new(0, 0, 100, 80);
    let start = RectI::new(20, 20, 60, 50);

    assert_eq!(
        adjust_selection_rect(
            start,
            AdjustKind::Resize(SelectionHandle::TopLeft),
            PointI::new(10, 5),
            canvas
        ),
        RectI::new(30, 25, 60, 50)
    );
    assert_eq!(
        adjust_selection_rect(
            start,
            AdjustKind::Resize(SelectionHandle::BottomRight),
            PointI::new(100, 100),
            canvas
        ),
        RectI::new(20, 20, 100, 80)
    );
    assert_eq!(
        adjust_selection_rect(
            start,
            AdjustKind::Resize(SelectionHandle::Left),
            PointI::new(-100, 0),
            canvas
        ),
        RectI::new(0, 20, 60, 50)
    );
    assert_eq!(
        adjust_selection_rect(
            start,
            AdjustKind::Resize(SelectionHandle::Top),
            PointI::new(0, -1000),
            canvas
        ),
        RectI::new(20, 0, 60, 50)
    );
    // The gesture is recomputed from the snapshot, so it recovers after
    // overshooting.
    assert_eq!(
        adjust_selection_rect(
            start,
            AdjustKind::Resize(SelectionHandle::Right),
            PointI::new(5, 0),
            canvas
        ),
        RectI::new(20, 20, 65, 50)
    );
}

#[test]
fn adjust_selection_rect_flips_across_opposite_edges_and_recovers() {
    let canvas = RectI::new(0, 0, 100, 80);
    let start = RectI::new(20, 20, 60, 50);

    // Reaching the opposite edge keeps a 1px-wide rect on the original side.
    assert_eq!(
        adjust_selection_rect(
            start,
            AdjustKind::Resize(SelectionHandle::Right),
            PointI::new(-40, 0),
            canvas
        ),
        RectI::new(20, 20, 21, 50)
    );
    // Crossing it flips the dragged right edge to the other side.
    assert_eq!(
        adjust_selection_rect(
            start,
            AdjustKind::Resize(SelectionHandle::Right),
            PointI::new(-41, 0),
            canvas
        ),
        RectI::new(19, 20, 20, 50)
    );
    assert_eq!(
        adjust_selection_rect(
            start,
            AdjustKind::Resize(SelectionHandle::Right),
            PointI::new(-1000, 0),
            canvas
        ),
        RectI::new(0, 20, 20, 50)
    );

    // The other three edges flip the same way.
    assert_eq!(
        adjust_selection_rect(
            start,
            AdjustKind::Resize(SelectionHandle::Left),
            PointI::new(41, 0),
            canvas
        ),
        RectI::new(60, 20, 61, 50)
    );
    assert_eq!(
        adjust_selection_rect(
            start,
            AdjustKind::Resize(SelectionHandle::Left),
            PointI::new(1000, 0),
            canvas
        ),
        RectI::new(60, 20, 100, 50)
    );
    assert_eq!(
        adjust_selection_rect(
            start,
            AdjustKind::Resize(SelectionHandle::Top),
            PointI::new(0, 31),
            canvas
        ),
        RectI::new(20, 50, 60, 51)
    );
    assert_eq!(
        adjust_selection_rect(
            start,
            AdjustKind::Resize(SelectionHandle::Bottom),
            PointI::new(0, -31),
            canvas
        ),
        RectI::new(20, 19, 60, 20)
    );

    // Corners flip each axis independently.
    assert_eq!(
        adjust_selection_rect(
            start,
            AdjustKind::Resize(SelectionHandle::BottomRight),
            PointI::new(-41, -31),
            canvas
        ),
        RectI::new(19, 19, 20, 20)
    );
    assert_eq!(
        adjust_selection_rect(
            start,
            AdjustKind::Resize(SelectionHandle::BottomRight),
            PointI::new(-41, 5),
            canvas
        ),
        RectI::new(19, 20, 20, 55)
    );
    // Dragging back on the snapshot restores the original side without drift.
    assert_eq!(
        adjust_selection_rect(
            start,
            AdjustKind::Resize(SelectionHandle::Right),
            PointI::new(5, 0),
            canvas
        ),
        RectI::new(20, 20, 65, 50)
    );
}

#[test]
fn adjust_selection_rect_flip_clamps_at_canvas_edges() {
    let canvas = RectI::new(0, 0, 100, 80);

    // Anchor already at the canvas boundary leaves no room to flip, so the
    // rect stays 1px wide on the anchor's inner side.
    assert_eq!(
        adjust_selection_rect(
            RectI::new(60, 20, 100, 50),
            AdjustKind::Resize(SelectionHandle::Left),
            PointI::new(50, 0),
            canvas
        ),
        RectI::new(99, 20, 100, 50)
    );
    assert_eq!(
        adjust_selection_rect(
            RectI::new(0, 20, 40, 50),
            AdjustKind::Resize(SelectionHandle::Right),
            PointI::new(-50, 0),
            canvas
        ),
        RectI::new(0, 20, 1, 50)
    );
    assert_eq!(
        adjust_selection_rect(
            RectI::new(20, 60, 60, 80),
            AdjustKind::Resize(SelectionHandle::Top),
            PointI::new(0, 30),
            canvas
        ),
        RectI::new(20, 79, 60, 80)
    );
    assert_eq!(
        adjust_selection_rect(
            RectI::new(20, 0, 60, 20),
            AdjustKind::Resize(SelectionHandle::Bottom),
            PointI::new(0, -30),
            canvas
        ),
        RectI::new(20, 0, 60, 1)
    );
}

#[test]
fn adjust_annotation_bounds_keeps_clamping_instead_of_flipping() {
    let canvas = RectI::new(0, 0, 100, 80);
    let start = RectI::new(20, 20, 60, 50);

    assert_eq!(
        adjust_annotation_bounds(
            start,
            AdjustKind::Resize(SelectionHandle::Right),
            PointI::new(-1000, 0),
            canvas
        ),
        RectI::new(20, 20, 21, 50)
    );
    assert_eq!(
        adjust_annotation_bounds(
            start,
            AdjustKind::Resize(SelectionHandle::Top),
            PointI::new(0, 1000),
            canvas
        ),
        RectI::new(20, 49, 60, 50)
    );
}

#[test]
fn tool_toggle_returns_to_adjust_mode() {
    assert_eq!(
        next_annotation_tool(None, AnnotationTool::Rectangle),
        Some(AnnotationTool::Rectangle)
    );
    assert_eq!(
        next_annotation_tool(Some(AnnotationTool::Rectangle), AnnotationTool::Rectangle),
        None
    );
    assert_eq!(
        next_annotation_tool(Some(AnnotationTool::Rectangle), AnnotationTool::Ellipse),
        Some(AnnotationTool::Ellipse)
    );
}

#[test]
fn save_destination_requires_a_png_extension() {
    let dir = PathBuf::from(r"C:\screenshots");

    assert_eq!(
        normalize_png_destination(dir.join("shot.png")).expect("png path"),
        dir.join("shot.png")
    );
    assert_eq!(
        normalize_png_destination(dir.join("shot.PNG")).expect("uppercase png path"),
        dir.join("shot.PNG")
    );
    assert_eq!(
        normalize_png_destination(dir.join("shot")).expect("extensionless path"),
        dir.join("shot.png")
    );
    assert!(normalize_png_destination(dir.join("shot.jpg")).is_err());
    assert!(normalize_png_destination(PathBuf::from(r"C:\")).is_err());
}

#[test]
fn save_worker_writes_a_png_temporary_file() {
    let dir = test_dir("worker-success");
    let destination = dir.join("shot.png");
    let image = Bitmap::from_bgra8(2, 2, vec![255; 16]).expect("test image");

    let temporary = save_image_to_temp(&image, &destination).expect("write temporary png");
    let temp_name = temporary
        .file_name()
        .and_then(|name| name.to_str())
        .expect("temporary file name")
        .to_owned();
    assert!(temp_name.starts_with("shot.png."));
    assert!(temp_name.ends_with(".tmp"));
    assert!(is_managed_temp_path(&temporary));
    let root = test_pending_save_root();
    assert!(pending_save_marker_path(&root, &temporary).exists());
    let bytes = fs::read(&temporary).expect("read temporary png");
    assert!(bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));
    assert!(!destination.exists());
    clear_pending_save_marker(&root, &temporary);
    assert!(!pending_save_marker_path(&root, &temporary).exists());
    fs::remove_dir_all(dir).expect("remove save test directory");
}

#[test]
fn history_save_worker_preserves_original_png_bytes() {
    let dir = test_dir("history-save-worker");
    let destination = dir.join("clipboard.png");
    let original = b"\x89PNG\r\n\x1a\nhistory-original-compressed-bytes";
    let root = test_pending_save_root();

    let temporary = save_png_bytes_to_temp_with_cancel(original, &destination, None, Some(&root))
        .expect("write original history PNG bytes");
    assert!(temporary.exists());
    assert!(!destination.exists());
    assert_eq!(fs::read(&temporary).expect("read temporary PNG"), original);
    assert!(pending_save_marker_path(&root, &temporary).exists());

    clear_pending_save_marker(&root, &temporary);
    assert!(!pending_save_marker_path(&root, &temporary).exists());
    fs::remove_file(&temporary).expect("remove temporary PNG");
    fs::remove_dir_all(dir).expect("remove history save test directory");
}

#[test]
fn toolbar_layout_lists_all_actions_and_tracks_history_enablement() {
    let (buttons, width, height) = toolbar_buttons(false, false, false, 96);
    assert_eq!(buttons.len(), 18);
    assert_eq!(width, 662);
    assert_eq!(height, 44);
    assert_eq!(
        buttons.first().map(|button| button.command),
        Some(ToolbarCommand::Selection)
    );
    assert_eq!(
        buttons.last().map(|button| button.command),
        Some(ToolbarCommand::Cancel)
    );
    assert!(
        buttons
            .iter()
            .any(|button| button.command == ToolbarCommand::Tool(AnnotationTool::Text))
    );
    assert!(
        buttons
            .iter()
            .any(|button| button.command == ToolbarCommand::Tool(AnnotationTool::Highlighter))
    );
    assert!(
        buttons
            .iter()
            .any(|button| button.command == ToolbarCommand::Tool(AnnotationTool::Mosaic))
    );
    assert!(buttons.iter().any(
        |button| button.command == ToolbarCommand::ToggleStylePanel(StylePanelKind::Color)
    ));
    assert!(buttons.iter().any(|button| {
        button.command == ToolbarCommand::ToggleStylePanel(StylePanelKind::StrokeWidth)
    }));
    let delete = buttons
        .iter()
        .find(|button| button.command == ToolbarCommand::Delete)
        .expect("delete button");
    assert_eq!(delete.label, "删除");
    assert!(!delete.enabled);
    assert!(!delete.starts_group);
    let copy = buttons
        .iter()
        .find(|button| button.command == ToolbarCommand::Copy)
        .expect("copy button");
    assert!(!copy.primary);
    assert!(!copy.show_label);
    assert_eq!(copy.label, "复制");
    assert_eq!(
        buttons.iter().filter(|button| button.starts_group).count(),
        4
    );
    assert_eq!(buttons[0].bounds, RectI::new(6, 6, 38, 38));
    assert_eq!(buttons[8].bounds, RectI::new(286, 6, 318, 38));
    assert_eq!(buttons[13].bounds, RectI::new(480, 6, 512, 38));
    assert_eq!(buttons[14].command, ToolbarCommand::Save);
    assert_eq!(buttons[14].bounds, RectI::new(522, 6, 554, 38));
    assert_eq!(buttons[15].command, ToolbarCommand::Pin);
    assert_eq!(buttons[15].bounds, RectI::new(556, 6, 588, 38));
    assert_eq!(buttons[16].command, ToolbarCommand::Copy);
    assert_eq!(buttons[16].bounds, RectI::new(590, 6, 622, 38));
    assert_eq!(buttons[17].bounds, RectI::new(624, 6, 656, 38));
    let pin = buttons
        .iter()
        .find(|button| button.command == ToolbarCommand::Pin)
        .expect("pin button");
    assert!(!pin.primary);
    assert!(!pin.show_label);
    assert_eq!(pin.label, "贴图");

    let undo = buttons
        .iter()
        .find(|button| button.command == ToolbarCommand::Undo)
        .expect("undo button");
    let redo = buttons
        .iter()
        .find(|button| button.command == ToolbarCommand::Redo)
        .expect("redo button");
    assert!(!undo.enabled);
    assert!(!redo.enabled);

    let (buttons, width, height) = toolbar_buttons(true, true, true, 192);
    assert_eq!(width, 1324);
    assert_eq!(height, 88);
    assert!(
        buttons
            .iter()
            .find(|button| button.command == ToolbarCommand::Undo)
            .is_some_and(|button| button.enabled)
    );
    assert!(
        buttons
            .iter()
            .find(|button| button.command == ToolbarCommand::Redo)
            .is_some_and(|button| button.enabled)
    );
    assert!(
        buttons
            .iter()
            .find(|button| button.command == ToolbarCommand::Delete)
            .is_some_and(|button| button.enabled)
    );
    assert!(buttons.iter().all(|button| !button.bounds.is_empty()));
}

#[test]
fn style_panel_layout_lists_presets_picker_and_stroke_options() {
    let color_panel = build_panel_layout(StylePanelKind::Color, 96);
    assert_eq!(color_panel.title, "颜色");
    assert_eq!(color_panel.width, 300);
    assert_eq!(color_panel.height, 214);
    assert_eq!(color_panel.items.len(), 5);
    assert!(color_panel.slider.is_none());
    assert_eq!(color_panel.items.len(), ANNOTATION_PRESET_COLORS.len());
    for (index, item) in color_panel.items.iter().enumerate() {
        let color = ANNOTATION_PRESET_COLORS[index];
        assert_eq!(item.command, ToolbarCommand::SelectColor(color));
        assert_eq!(item.entry, ToolbarPanelEntryLayout::Swatch(color));
        let left = 10 + index as i32 * 32;
        assert_eq!(item.bounds, RectI::new(left, 28, left + 26, 54));
    }
    let picker = color_panel.color_picker.expect("color picker");
    assert_eq!(picker.area, RectI::new(10, 64, 290, 184));
    assert_eq!(picker.hue, RectI::new(10, 192, 290, 206));
    assert_eq!(picker.hue_hit, RectI::new(10, 185, 290, 213));

    let stroke_panel = build_panel_layout(StylePanelKind::StrokeWidth, 96);
    assert_eq!(stroke_panel.title, "线条粗细");
    assert_eq!(stroke_panel.width, 300);
    assert_eq!(stroke_panel.height, 104);
    assert!(stroke_panel.color_picker.is_none());
    assert_eq!(
        stroke_panel.items.len(),
        ANNOTATION_STROKE_WIDTH_PRESETS_DIP.len()
    );
    for (index, item) in stroke_panel.items.iter().enumerate() {
        let width_dip = ANNOTATION_STROKE_WIDTH_PRESETS_DIP[index];
        assert_eq!(item.command, ToolbarCommand::SelectStrokeWidth(width_dip));
        assert_eq!(item.entry, ToolbarPanelEntryLayout::Stroke(width_dip));
        let left = 10 + index as i32 * 72;
        assert_eq!(item.bounds, RectI::new(left, 28, left + 64, 56));
    }
    let slider = stroke_panel.slider.expect("stroke slider");
    assert_eq!(slider.track, RectI::new(19, 68, 281, 96));
    assert_eq!(slider.min_dip, 1);
    assert_eq!(slider.max_dip, 24);
}

#[test]
fn hsv_conversion_and_picker_mapping_stay_clamped() {
    let (hue, saturation, value) = argb_to_hsv(DEFAULT_ANNOTATION_COLOR);
    assert!((hue - 3.188).abs() < 0.01, "hue = {hue}");
    assert!((saturation - 207.0 / 255.0).abs() < 0.001);
    assert!((value - 1.0).abs() < 0.001);
    assert_eq!(
        hsv_to_argb(hue, saturation, value),
        DEFAULT_ANNOTATION_COLOR
    );
    assert_eq!(argb_to_hsv(0xFFFF0000), (0.0, 1.0, 1.0));
    assert_eq!(argb_to_hsv(0xFF00FF00), (120.0, 1.0, 1.0));
    assert_eq!(argb_to_hsv(0xFF0000FF), (240.0, 1.0, 1.0));
    let (gray_hue, gray_saturation, gray_value) = argb_to_hsv(0xFF808080);
    assert_eq!(gray_hue, 0.0);
    assert_eq!(gray_saturation, 0.0);
    assert!((gray_value - 128.0 / 255.0).abs() < 0.001);
    assert_eq!(argb_to_hsv(0xFF000000), (0.0, 0.0, 0.0));

    let panel = build_panel_layout(StylePanelKind::Color, 96);
    let picker = panel.color_picker.expect("color picker");
    assert_eq!(
        color_picker_sv(picker.area, PointI::new(picker.area.left, picker.area.top)),
        (0.0, 1.0)
    );
    assert_eq!(
        color_picker_sv(
            picker.area,
            PointI::new(picker.area.right, picker.area.bottom)
        ),
        (1.0, 0.0)
    );
    assert_eq!(
        color_picker_sv(
            picker.area,
            PointI::new(picker.area.left - 50, picker.area.top - 50)
        ),
        (0.0, 1.0)
    );
    assert_eq!(
        color_picker_sv(
            picker.area,
            PointI::new(picker.area.right + 50, picker.area.bottom + 50)
        ),
        (1.0, 0.0)
    );
    let center = PointI::new(
        picker.area.left + picker.area.width() / 2,
        picker.area.top + picker.area.height() / 2,
    );
    let (mid_saturation, mid_value) = color_picker_sv(picker.area, center);
    assert!((mid_saturation - 0.5).abs() < 0.001);
    assert!((mid_value - 0.5).abs() < 0.001);

    assert_eq!(
        color_picker_hue(picker.hue, PointI::new(picker.hue.left, 0)),
        0.0
    );
    assert_eq!(
        color_picker_hue(picker.hue, PointI::new(picker.hue.right, 0)),
        360.0
    );
    let hue_mid = picker.hue.left + picker.hue.width() / 2;
    assert!((color_picker_hue(picker.hue, PointI::new(hue_mid, 0)) - 180.0).abs() < 0.001);
    assert_eq!(
        color_picker_hue(picker.hue, PointI::new(picker.hue.left - 50, 0)),
        0.0
    );
    assert_eq!(
        color_picker_hue(picker.hue, PointI::new(picker.hue.right + 50, 0)),
        360.0
    );
}

#[test]
fn stroke_slider_maps_pointer_x_to_a_clamped_width() {
    let panel = build_panel_layout(StylePanelKind::StrokeWidth, 96);
    let slider = panel.slider.expect("stroke slider");
    let y = slider.track.top + 2;
    assert_eq!(
        stroke_slider_width(&slider, PointI::new(slider.track.left, y)),
        1
    );
    assert_eq!(
        stroke_slider_width(&slider, PointI::new(slider.track.right, y)),
        24
    );
    assert_eq!(
        stroke_slider_width(&slider, PointI::new(slider.track.left - 40, y)),
        1
    );
    assert_eq!(
        stroke_slider_width(&slider, PointI::new(slider.track.right + 40, y)),
        24
    );
    let midpoint = slider.track.left + (slider.track.right - slider.track.left) / 2;
    let mid_width = stroke_slider_width(&slider, PointI::new(midpoint, y));
    assert!((12..=13).contains(&mid_width), "mid width = {mid_width}");
    assert_eq!(stroke_slider_fraction(&slider, 1), 0.0);
    assert_eq!(stroke_slider_fraction(&slider, 24), 1.0);
    assert!((stroke_slider_fraction(&slider, 12) - 11.0 / 23.0).abs() < 0.001);
}

#[test]
fn toolbar_layout_expands_style_panels_within_the_work_area() {
    let work = RectI::new(0, 0, 1000, 800);
    let selection = RectI::new(100, 100, 300, 200);

    let without_panel = build_toolbar_layout(false, false, false, None, &[], selection, work, 96);
    assert!(without_panel.panel.is_none());
    assert_eq!(without_panel.width, 662);
    assert_eq!(without_panel.height, 44);
    assert_eq!(without_panel.bounds, RectI::new(100, 208, 762, 252));
    assert_eq!(without_panel.row_bounds, RectI::new(0, 0, 662, 44));
    assert_eq!(without_panel.buttons[0].bounds, RectI::new(6, 6, 38, 38));

    let with_panel = build_toolbar_layout(
        false,
        false,
        false,
        Some(StylePanelKind::Color),
        &[],
        selection,
        work,
        96,
    );
    let panel = with_panel.panel.as_ref().expect("color panel");
    assert_eq!(with_panel.width, 662);
    assert_eq!(with_panel.height, 264);
    assert_eq!(with_panel.bounds, RectI::new(100, 208, 762, 472));
    assert_eq!(with_panel.row_bounds, RectI::new(0, 0, 662, 44));
    assert_eq!(panel.kind, StylePanelKind::Color);
    assert_eq!(panel.title, "颜色");
    assert_eq!(panel.bounds, RectI::new(195, 50, 495, 264));
    assert_eq!(panel.items[0].bounds, RectI::new(205, 78, 231, 104));
    let picker = panel.color_picker.as_ref().expect("color picker");
    assert_eq!(picker.area, RectI::new(205, 114, 485, 234));
    assert_eq!(picker.hue, RectI::new(205, 242, 485, 256));
    assert_eq!(picker.hue_hit, RectI::new(205, 235, 485, 263));
    assert_eq!(with_panel.buttons[0].bounds, RectI::new(6, 6, 38, 38));

    let low_selection = RectI::new(100, 740, 300, 790);
    let above = build_toolbar_layout(
        false,
        false,
        false,
        Some(StylePanelKind::StrokeWidth),
        &[],
        low_selection,
        work,
        96,
    );
    let panel = above.panel.as_ref().expect("stroke panel");
    assert_eq!(above.height, 154);
    assert_eq!(above.bounds, RectI::new(100, 578, 762, 732));
    assert_eq!(above.row_bounds, RectI::new(0, 110, 662, 154));
    assert_eq!(above.buttons[0].bounds, RectI::new(6, 116, 38, 148));
    assert_eq!(panel.bounds, RectI::new(233, 0, 533, 104));
    assert_eq!(
        panel.slider.as_ref().expect("slider").track,
        RectI::new(252, 68, 514, 96)
    );
}

#[test]
fn toolbar_color_panel_shows_recent_picks_in_a_second_row() {
    let work = RectI::new(0, 0, 1000, 800);
    let selection = RectI::new(100, 100, 300, 200);
    let recent = [0xFF123456, 0xFFABCDEF];
    let layout = build_toolbar_layout(
        false,
        false,
        false,
        Some(StylePanelKind::Color),
        &recent,
        selection,
        work,
        96,
    );
    let panel = layout.panel.as_ref().expect("color panel");
    assert_eq!(panel.items.len(), 7);
    assert_eq!(panel.bounds, RectI::new(195, 50, 495, 296));
    assert_eq!(panel.items[5].bounds, RectI::new(205, 110, 231, 136));
    assert_eq!(panel.items[6].bounds, RectI::new(237, 110, 263, 136));
    assert_eq!(
        panel.items[5].command,
        ToolbarCommand::SelectColor(0xFF123456)
    );
    assert_eq!(panel.bounds.height(), 246);
    assert_eq!(layout.height, 296);
    let picker = panel.color_picker.as_ref().expect("color picker");
    assert_eq!(picker.area, RectI::new(205, 146, 485, 266));
    assert_eq!(picker.hue, RectI::new(205, 274, 485, 288));
    let item_point = PointI::new(
        panel.items[5].bounds.left + 1,
        panel.items[5].bounds.top + 1,
    );
    assert_eq!(
        hit_test_toolbar_controls(&layout.buttons, layout.panel.as_ref(), item_point),
        Some(ToolbarHit::Panel(5))
    );
}

#[test]
fn toolbar_hit_testing_respects_enablement_and_panel_bounds() {
    let (buttons, _, _) = toolbar_buttons(false, false, false, 96);
    assert_eq!(
        hit_test_toolbar_controls(&buttons, None, PointI::new(6, 6)),
        Some(ToolbarHit::Main(0))
    );
    // A point past the last button hits nothing, and a disabled button is
    // never actionable (layout-independent checks).
    let past_end = buttons
        .last()
        .map(|button| button.bounds.right + 5)
        .unwrap_or(0);
    assert_eq!(
        hit_test_toolbar_controls(&buttons, None, PointI::new(past_end, 10)),
        None
    );
    let disabled = buttons
        .iter()
        .position(|button| !button.enabled)
        .expect("a disabled button");
    let bounds = buttons[disabled].bounds;
    assert_eq!(
        hit_test_toolbar_controls(&buttons, None, PointI::new(bounds.left + 2, bounds.top + 2)),
        None
    );

    let work = RectI::new(0, 0, 1000, 800);
    let selection = RectI::new(100, 100, 300, 200);
    let layout = build_toolbar_layout(
        false,
        false,
        false,
        Some(StylePanelKind::Color),
        &[],
        selection,
        work,
        96,
    );
    let panel = layout.panel.as_ref().expect("panel");
    let item_point = PointI::new(
        panel.items[2].bounds.left + 1,
        panel.items[2].bounds.top + 1,
    );
    assert_eq!(
        hit_test_toolbar_controls(&layout.buttons, layout.panel.as_ref(), item_point),
        Some(ToolbarHit::Panel(2))
    );
    let picker = panel.color_picker.as_ref().expect("color picker");
    assert_eq!(
        hit_test_toolbar_controls(
            &layout.buttons,
            layout.panel.as_ref(),
            PointI::new(picker.area.left + 5, picker.area.top + 5)
        ),
        Some(ToolbarHit::ColorArea)
    );
    assert_eq!(
        hit_test_toolbar_controls(
            &layout.buttons,
            layout.panel.as_ref(),
            PointI::new(picker.hue.left + 5, picker.hue.top + 2)
        ),
        Some(ToolbarHit::HueBar)
    );
    assert_eq!(
        hit_test_toolbar_controls(
            &layout.buttons,
            layout.panel.as_ref(),
            PointI::new(picker.hue.left + 5, picker.hue.top - 3)
        ),
        Some(ToolbarHit::HueBar)
    );
    assert_eq!(
        hit_test_toolbar_controls(
            &layout.buttons,
            layout.panel.as_ref(),
            PointI::new(panel.bounds.left + 1, panel.bounds.top + 1)
        ),
        None
    );
    assert_eq!(
        hit_test_toolbar_controls(&layout.buttons, layout.panel.as_ref(), PointI::new(7, 7)),
        Some(ToolbarHit::Main(0))
    );
    assert_eq!(
        hit_test_toolbar_controls(&layout.buttons, layout.panel.as_ref(), PointI::new(300, 47)),
        None
    );

    let stroke = build_toolbar_layout(
        false,
        false,
        false,
        Some(StylePanelKind::StrokeWidth),
        &[],
        selection,
        work,
        96,
    );
    let stroke_panel = stroke.panel.as_ref().expect("stroke panel");
    let option_point = PointI::new(
        stroke_panel.items[0].bounds.left + 2,
        stroke_panel.items[0].bounds.top + 2,
    );
    assert_eq!(
        hit_test_toolbar_controls(&stroke.buttons, stroke.panel.as_ref(), option_point),
        Some(ToolbarHit::Panel(0))
    );
    let track = stroke_panel.slider.as_ref().expect("slider").track;
    assert_eq!(
        hit_test_toolbar_controls(
            &stroke.buttons,
            stroke.panel.as_ref(),
            PointI::new(track.left + 10, track.top + 2)
        ),
        Some(ToolbarHit::Slider)
    );
    assert_eq!(
        hit_test_toolbar_controls(
            &stroke.buttons,
            stroke.panel.as_ref(),
            PointI::new(track.left - 2, track.top + 2)
        ),
        Some(ToolbarHit::Slider)
    );
    assert_eq!(
        hit_test_toolbar_controls(
            &stroke.buttons,
            stroke.panel.as_ref(),
            PointI::new(stroke_panel.bounds.left + 1, stroke_panel.bounds.top + 1)
        ),
        None
    );
}

#[test]
fn toolbar_prefers_below_then_above_and_stays_in_the_work_area() {
    let work = RectI::new(0, 0, 1000, 800);
    let selection = RectI::new(100, 100, 300, 200);
    assert_eq!(
        toolbar_position(selection, work, 200, 40, 96),
        RectI::new(100, 208, 300, 248)
    );

    let low_selection = RectI::new(100, 740, 300, 790);
    assert_eq!(
        toolbar_position(low_selection, work, 200, 40, 96),
        RectI::new(100, 692, 300, 732)
    );

    let full_selection = RectI::new(0, 0, 1000, 800);
    assert_eq!(
        toolbar_position(full_selection, work, 200, 40, 96),
        RectI::new(8, 752, 208, 792)
    );
}

#[test]
fn annotation_style_scales_stroke_and_drafts_clamp_to_the_selection() {
    let red = DEFAULT_ANNOTATION_COLOR;
    assert_eq!(
        annotation_style(AnnotationTool::Rectangle, red, 3, 96).stroke_width,
        3
    );
    assert_eq!(
        annotation_style(AnnotationTool::Rectangle, red, 3, 192).stroke_width,
        6
    );
    let highlight = annotation_style(AnnotationTool::Highlighter, red, 3, 96);
    assert_eq!(highlight.stroke_width, 12);
    assert_eq!(highlight.color, 0x66FF3B30);
    assert_eq!(mosaic_block_size(96), 12);
    assert_eq!(mosaic_block_size(192), 24);

    let selection = RectI::new(0, 0, 50, 40);
    assert_eq!(
        clamp_point(PointI::new(-5, 100), selection),
        PointI::new(0, 39)
    );

    let mut draft = Annotation::rectangle(
        RectI::new(0, 0, 0, 0),
        annotation_style(AnnotationTool::Rectangle, red, 3, 96),
    );
    update_draft_shape(
        &mut draft,
        PointI::new(5, 5),
        PointI::new(60, 60),
        selection,
        None,
        false,
        &mut None,
    );
    assert_eq!(
        draft.shape,
        AnnotationShape::Rectangle {
            bounds: RectI::new(5, 5, 50, 40)
        }
    );

    let source = Bitmap::from_bgra8(4, 4, vec![255; 64]).expect("mosaic source");
    let mut mosaic = Annotation::mosaic(RectI::new(0, 0, 2, 2), 2, vec![0xFF000000]);
    update_draft_shape(
        &mut mosaic,
        PointI::new(1, 1),
        PointI::new(3, 3),
        selection,
        Some(&source),
        false,
        &mut None,
    );
    assert_eq!(
        mosaic.shape,
        AnnotationShape::Mosaic {
            bounds: RectI::new(1, 1, 4, 4),
            block_size: 2,
            blocks: vec![0xFFFFFFFF, 0xFFFFFFFF, 0xFFFFFFFF, 0xFFFFFFFF],
        }
    );
}

#[test]
fn shift_constrains_selection_drag_to_a_square() {
    let canvas = RectI::new(0, 0, 100, 80);

    let square = selection_endpoint(PointI::new(10, 10), PointI::new(40, 25), canvas, true);
    assert_eq!(square, PointI::new(40, 40));
    assert_eq!(
        RectI::from_inclusive_points(PointI::new(10, 10), square, canvas),
        Some(RectI::new(10, 10, 41, 41))
    );

    let clamped = selection_endpoint(PointI::new(70, 10), PointI::new(90, 60), canvas, true);
    assert_eq!(clamped, PointI::new(99, 39));
    assert_eq!(
        RectI::from_inclusive_points(PointI::new(70, 10), clamped, canvas),
        Some(RectI::new(70, 10, 100, 40))
    );

    let free = selection_endpoint(PointI::new(10, 10), PointI::new(40, 25), canvas, false);
    assert_eq!(free, PointI::new(40, 25));
}

#[test]
fn shift_constrains_rectangles_and_ellipses_to_squares() {
    let style = annotation_style(AnnotationTool::Rectangle, DEFAULT_ANNOTATION_COLOR, 3, 96);
    let bounds = RectI::new(0, 0, 100, 80);

    let mut rectangle = Annotation::rectangle(RectI::new(10, 10, 10, 10), style);
    update_draft_shape(
        &mut rectangle,
        PointI::new(10, 10),
        PointI::new(40, 25),
        bounds,
        None,
        true,
        &mut None,
    );
    assert_eq!(
        rectangle.shape,
        AnnotationShape::Rectangle {
            bounds: RectI::new(10, 10, 41, 41)
        }
    );

    let mut ellipse = Annotation::ellipse(RectI::new(10, 10, 10, 10), style);
    update_draft_shape(
        &mut ellipse,
        PointI::new(80, 60),
        PointI::new(30, 45),
        bounds,
        None,
        true,
        &mut None,
    );
    assert_eq!(
        ellipse.shape,
        AnnotationShape::Ellipse {
            bounds: RectI::new(30, 10, 81, 61)
        }
    );

    let mut clamped = Annotation::rectangle(RectI::new(5, 5, 5, 5), style);
    update_draft_shape(
        &mut clamped,
        PointI::new(5, 5),
        PointI::new(45, 35),
        RectI::new(0, 0, 50, 40),
        None,
        true,
        &mut None,
    );
    assert_eq!(
        clamped.shape,
        AnnotationShape::Rectangle {
            bounds: RectI::new(5, 5, 40, 40)
        }
    );
}

#[test]
fn shift_locks_the_current_line_angle_instead_of_snapping() {
    let style = annotation_style(AnnotationTool::Line, DEFAULT_ANNOTATION_COLOR, 3, 96);
    let bounds = RectI::new(0, 0, 200, 200);
    let anchor = PointI::new(50, 40);

    let mut lock = None;
    let mut line = Annotation::line(anchor, anchor, style);
    update_draft_shape(
        &mut line,
        anchor,
        PointI::new(62, 56),
        bounds,
        None,
        false,
        &mut lock,
    );
    assert_eq!(
        line.shape,
        AnnotationShape::Line {
            start: anchor,
            end: PointI::new(62, 56)
        }
    );
    assert!(lock.is_none());

    update_draft_shape(
        &mut line,
        anchor,
        PointI::new(90, 80),
        bounds,
        None,
        true,
        &mut lock,
    );
    assert_eq!(
        line.shape,
        AnnotationShape::Line {
            start: anchor,
            end: PointI::new(84, 85)
        }
    );

    update_draft_shape(
        &mut line,
        anchor,
        PointI::new(60, 90),
        bounds,
        None,
        true,
        &mut lock,
    );
    assert_eq!(
        line.shape,
        AnnotationShape::Line {
            start: anchor,
            end: PointI::new(78, 77)
        }
    );

    update_draft_shape(
        &mut line,
        anchor,
        PointI::new(70, 50),
        bounds,
        None,
        false,
        &mut lock,
    );
    assert!(lock.is_none());
    assert_eq!(
        line.shape,
        AnnotationShape::Line {
            start: anchor,
            end: PointI::new(70, 50)
        }
    );

    let mut arrow = Annotation::arrow(anchor, anchor, style);
    let mut arrow_lock = None;
    update_draft_shape(
        &mut arrow,
        anchor,
        PointI::new(62, 56),
        bounds,
        None,
        false,
        &mut arrow_lock,
    );
    update_draft_shape(
        &mut arrow,
        anchor,
        PointI::new(90, 80),
        bounds,
        None,
        true,
        &mut arrow_lock,
    );
    assert_eq!(
        arrow.shape,
        AnnotationShape::Arrow {
            start: anchor,
            end: PointI::new(84, 85)
        }
    );

    let clamp_bounds = RectI::new(0, 0, 100, 80);
    let mut clamped = Annotation::arrow(anchor, anchor, style);
    let mut clamped_lock = None;
    update_draft_shape(
        &mut clamped,
        anchor,
        PointI::new(62, 56),
        clamp_bounds,
        None,
        false,
        &mut clamped_lock,
    );
    update_draft_shape(
        &mut clamped,
        anchor,
        PointI::new(99, 79),
        clamp_bounds,
        None,
        true,
        &mut clamped_lock,
    );
    assert_eq!(
        clamped.shape,
        AnnotationShape::Arrow {
            start: anchor,
            end: PointI::new(79, 79)
        }
    );

    let mut fresh = Annotation::line(anchor, anchor, style);
    let mut fresh_lock = None;
    update_draft_shape(
        &mut fresh,
        anchor,
        PointI::new(80, 80),
        bounds,
        None,
        true,
        &mut fresh_lock,
    );
    assert_eq!(
        fresh.shape,
        AnnotationShape::Line {
            start: anchor,
            end: PointI::new(80, 80)
        }
    );
    update_draft_shape(
        &mut fresh,
        anchor,
        PointI::new(50, 79),
        bounds,
        None,
        true,
        &mut fresh_lock,
    );
    assert_eq!(
        fresh.shape,
        AnnotationShape::Line {
            start: anchor,
            end: PointI::new(69, 65)
        }
    );
}

#[test]
fn shift_turns_pen_and_highlighter_strokes_into_straight_lines() {
    let style = annotation_style(AnnotationTool::Pen, DEFAULT_ANNOTATION_COLOR, 3, 96);
    let bounds = RectI::new(0, 0, 100, 80);
    let anchor = PointI::new(10, 10);

    let mut pen = Annotation::pen(vec![anchor], style);
    let mut lock = None;
    update_draft_shape(
        &mut pen,
        anchor,
        PointI::new(20, 15),
        bounds,
        None,
        false,
        &mut lock,
    );
    update_draft_shape(
        &mut pen,
        anchor,
        PointI::new(30, 18),
        bounds,
        None,
        false,
        &mut lock,
    );
    assert_eq!(
        pen.shape,
        AnnotationShape::Pen {
            points: vec![anchor, PointI::new(20, 15), PointI::new(30, 18)]
        }
    );

    update_draft_shape(
        &mut pen,
        anchor,
        PointI::new(60, 40),
        bounds,
        None,
        true,
        &mut lock,
    );
    assert_eq!(
        pen.shape,
        AnnotationShape::Pen {
            points: vec![anchor, PointI::new(60, 40)]
        }
    );

    update_draft_shape(
        &mut pen,
        anchor,
        PointI::new(70, 45),
        bounds,
        None,
        true,
        &mut lock,
    );
    assert_eq!(
        pen.shape,
        AnnotationShape::Pen {
            points: vec![anchor, PointI::new(70, 45)]
        }
    );

    let mut highlight = Annotation::highlight(vec![anchor, PointI::new(15, 12)], style);
    update_draft_shape(
        &mut highlight,
        anchor,
        PointI::new(50, 30),
        bounds,
        None,
        true,
        &mut lock,
    );
    assert_eq!(
        highlight.shape,
        AnnotationShape::Highlight {
            points: vec![anchor, PointI::new(50, 30)]
        }
    );
}

#[test]
fn save_worker_failure_leaves_no_temporary_file() {
    let dir = test_dir("worker-failure");
    let destination = dir.join("missing").join("shot.png");
    let image = Bitmap::from_bgra8(1, 1, vec![255; 4]).expect("test image");

    let failure = save_image_to_temp(&image, &destination).expect_err("write should fail");
    assert_eq!(failure.summary, "目标文件夹不存在");
    let leftovers: Vec<_> = fs::read_dir(&dir)
        .expect("check dir")
        .flatten()
        .filter(|entry| is_managed_temp_path(&entry.path()))
        .collect();
    assert!(leftovers.is_empty());
    fs::remove_dir_all(dir).expect("remove save test directory");
}

#[test]
fn stale_pending_save_files_are_cleaned_without_touching_unrelated_files() {
    let data_dir = test_dir("stale-pending-save");
    let temp = data_dir.join("shot.png.123.7.tmp");
    fs::write(&temp, b"partial png").expect("write stale temp");
    register_pending_save(&data_dir, &temp).expect("register marker");
    let unrelated = data_dir.join("unrelated.tmp");
    fs::write(&unrelated, b"not ours").expect("write unrelated file");
    let fake_marker = pending_save_marker_dir(&data_dir).join("0000000000000001.marker");
    fs::write(&fake_marker, encode_path_bytes(&unrelated)).expect("write fake marker");

    let cleaned = cleanup_stale_pending_saves(&data_dir);
    assert_eq!(cleaned, 1);
    assert!(!temp.exists(), "managed temp file should be removed");
    assert!(unrelated.exists(), "unrelated temp-like file must remain");
    assert!(
        !pending_save_marker_dir(&data_dir)
            .join("0000000000000001.marker")
            .exists()
    );
    assert!(!pending_save_marker_path(&data_dir, &temp).exists());
    assert_eq!(cleanup_stale_pending_saves(&data_dir), 0);
    fs::remove_dir_all(data_dir).expect("remove stale test dir");
}

#[test]
fn pending_save_markers_round_trip_non_unicode_windows_paths() {
    let mut units: Vec<u16> = "C:\\shots\\截图".encode_utf16().collect();
    units.push(0xD800);
    units.extend(".png.4242.7.tmp".encode_utf16());
    let path = PathBuf::from(OsString::from_wide(&units));

    let encoded = encode_path_bytes(&path);
    assert_eq!(decode_path_bytes(&encoded), Some(path.clone()));
    assert!(is_managed_temp_path(&path));
    assert_eq!(decode_path_bytes(&encoded[..encoded.len() - 1]), None);
}

#[test]
fn stale_pending_save_cleanup_removes_non_unicode_temp_files() {
    let data_dir = test_dir("stale-pending-save-non-unicode");
    let mut units: Vec<u16> = "shot".encode_utf16().collect();
    units.push(0xD800);
    units.extend("é.png.4242.9.tmp".encode_utf16());
    let temp = data_dir.join(OsString::from_wide(&units));
    fs::write(&temp, b"partial png").expect("write non-unicode stale temp");
    register_pending_save(&data_dir, &temp).expect("register marker");

    assert_eq!(cleanup_stale_pending_saves(&data_dir), 1);
    assert!(!temp.exists(), "non-Unicode temp file should be removed");
    fs::remove_dir_all(data_dir).expect("remove stale test dir");
}

#[test]
fn stale_pending_save_cleanup_still_accepts_legacy_utf8_markers() {
    let data_dir = test_dir("stale-pending-save-legacy");
    let temp = data_dir.join("legacy.png.4242.9.tmp");
    fs::write(&temp, b"partial png").expect("write legacy stale temp");
    let legacy_content = temp.to_string_lossy().as_bytes().to_vec();
    let marker_dir = pending_save_marker_dir(&data_dir);
    fs::create_dir_all(&marker_dir).expect("create marker directory");
    let marker = marker_dir.join(format!("{:016x}.marker", fnv1a64(&legacy_content)));
    fs::write(&marker, &legacy_content).expect("write legacy marker");

    assert_eq!(cleanup_stale_pending_saves(&data_dir), 1);
    assert!(!temp.exists(), "legacy temp file should still be removed");
    assert!(!marker.exists(), "legacy marker should be consumed");
    fs::remove_dir_all(data_dir).expect("remove stale test dir");
}

#[test]
fn selected_annotation_pointer_action_prefers_handles_then_body() {
    let style = annotation_style(AnnotationTool::Rectangle, DEFAULT_ANNOTATION_COLOR, 3, 96);
    let rect = Annotation::rectangle(RectI::new(10, 10, 60, 60), style);
    let handle_size = 8;
    assert_eq!(
        selected_annotation_pointer_action(&rect, PointI::new(10, 10), 96, handle_size),
        Some(AnnotationAdjustKind::Resize(AnnotationHandle::Box(
            SelectionHandle::TopLeft
        )))
    );
    assert_eq!(
        selected_annotation_pointer_action(&rect, PointI::new(59, 34), 96, handle_size),
        Some(AnnotationAdjustKind::Resize(AnnotationHandle::Box(
            SelectionHandle::Right
        )))
    );
    // Hollow rectangle interior stays drawable; its stroke moves it.
    assert_eq!(
        selected_annotation_pointer_action(&rect, PointI::new(35, 35), 96, handle_size),
        None
    );
    assert_eq!(
        selected_annotation_pointer_action(&rect, PointI::new(22, 10), 96, handle_size),
        Some(AnnotationAdjustKind::Move)
    );
    let line_style = annotation_style(AnnotationTool::Line, DEFAULT_ANNOTATION_COLOR, 3, 96);
    let line = Annotation::line(PointI::new(5, 5), PointI::new(40, 25), line_style);
    assert_eq!(
        selected_annotation_pointer_action(&line, PointI::new(40, 25), 96, handle_size),
        Some(AnnotationAdjustKind::Resize(AnnotationHandle::LineEnd))
    );
    assert_eq!(
        selected_annotation_pointer_action(&line, PointI::new(22, 15), 96, handle_size),
        Some(AnnotationAdjustKind::Move)
    );
    assert_eq!(
        annotation_handle_cursor_shape(AnnotationHandle::Box(SelectionHandle::Right)),
        dimple_win::window::CursorShape::SizeWe
    );
    assert_eq!(
        annotation_handle_cursor_shape(AnnotationHandle::LineEnd),
        dimple_win::window::CursorShape::Move
    );
}

#[test]
fn annotation_handles_and_hit_testing_follow_z_order_and_line_endpoints() {
    let style = annotation_style(AnnotationTool::Rectangle, DEFAULT_ANNOTATION_COLOR, 3, 96);
    let rect = Annotation::rectangle(RectI::new(10, 10, 30, 30), style);
    let handles = annotation_handle_rects(&rect, 8);
    assert_eq!(handles.len(), 8);
    assert_eq!(handles[0], point_handle_rect(PointI::new(10, 10), 8));
    assert_eq!(
        hit_test_annotation_handle(&rect, PointI::new(10, 10), 8),
        Some(AnnotationHandle::Box(SelectionHandle::TopLeft))
    );
    assert_eq!(
        hit_test_annotation_handle(&rect, PointI::new(30, 30), 8),
        Some(AnnotationHandle::Box(SelectionHandle::BottomRight))
    );
    assert_eq!(
        hit_test_annotation_handle(&rect, PointI::new(20, 20), 8),
        None
    );

    let line = Annotation::line(PointI::new(1, 2), PointI::new(20, 30), style);
    assert_eq!(
        annotation_handle_rects(&line, 8),
        vec![
            point_handle_rect(PointI::new(1, 2), 8),
            point_handle_rect(PointI::new(20, 30), 8)
        ]
    );
    assert_eq!(
        hit_test_annotation_handle(&line, PointI::new(2, 1), 8),
        Some(AnnotationHandle::LineStart)
    );
    assert_eq!(
        hit_test_annotation_handle(&line, PointI::new(21, 29), 8),
        Some(AnnotationHandle::LineEnd)
    );
    assert_eq!(
        hit_test_annotation_handle(&line, PointI::new(10, 16), 8),
        None
    );

    assert_eq!(
        annotation_tool_for_shape(&line.shape),
        Some(AnnotationTool::Line)
    );
    assert_eq!(
        annotation_tool_for_shape(&rect.shape),
        Some(AnnotationTool::Rectangle)
    );

    let lower = Annotation::rectangle(RectI::new(0, 0, 8, 8), style);
    let upper = Annotation::rectangle(RectI::new(10, 10, 30, 45), style);
    let overlay_line = Annotation::line(PointI::new(15, 15), PointI::new(35, 15), style);
    let annotations = vec![lower, upper, overlay_line];
    assert_eq!(
        hit_test_annotation(&annotations, PointI::new(4, 4), 96),
        Some(0)
    );
    // Hollow rectangle interiors do not block shapes above or below them.
    assert_eq!(
        hit_test_annotation(&annotations, PointI::new(20, 35), 96),
        None
    );
    assert_eq!(
        hit_test_annotation(&annotations, PointI::new(20, 15), 96),
        Some(2)
    );
    assert_eq!(
        hit_test_annotation(&annotations, PointI::new(10, 30), 96),
        Some(1)
    );
    assert_eq!(
        hit_test_annotation(&annotations, PointI::new(60, 60), 96),
        None
    );

    let nested = vec![
        Annotation::rectangle(RectI::new(10, 10, 60, 60), style),
        Annotation::text(
            PointI::new(20, 20),
            "inside".to_owned(),
            18,
            dimple_core::TextExtent::new(50, 20),
            style,
        ),
    ];
    assert_eq!(
        hit_test_annotation(&nested, PointI::new(30, 30), 96),
        Some(1)
    );
    assert_eq!(hit_test_annotation(&nested, PointI::new(50, 50), 96), None);

    let far_line = vec![Annotation::line(
        PointI::new(15, 60),
        PointI::new(35, 60),
        style,
    )];
    assert_eq!(
        hit_test_annotation(&far_line, PointI::new(20, 64), 96),
        Some(0)
    );
    assert_eq!(
        hit_test_annotation(&far_line, PointI::new(20, 67), 96),
        None
    );
}

#[test]
fn annotation_adjust_clamps_moves_resizes_shapes_and_mosaics() {
    let style = annotation_style(AnnotationTool::Rectangle, DEFAULT_ANNOTATION_COLOR, 3, 96);
    let canvas = RectI::new(0, 0, 100, 80);
    let rect = Annotation::rectangle(RectI::new(10, 10, 30, 30), style);

    let moved = adjust_annotation(
        &rect,
        AnnotationAdjustKind::Move,
        PointI::new(200, 200),
        canvas,
        None,
    );
    assert_eq!(
        moved.shape,
        AnnotationShape::Rectangle {
            bounds: RectI::new(80, 60, 100, 80)
        }
    );
    let moved_back = adjust_annotation(
        &moved,
        AnnotationAdjustKind::Move,
        PointI::new(-500, 0),
        canvas,
        None,
    );
    assert_eq!(
        moved_back.shape,
        AnnotationShape::Rectangle {
            bounds: RectI::new(0, 60, 20, 80)
        }
    );

    let oversized = Annotation::rectangle(RectI::new(0, 0, 120, 100), style);
    assert_eq!(
        adjust_annotation(
            &oversized,
            AnnotationAdjustKind::Move,
            PointI::new(30, 30),
            canvas,
            None
        ),
        oversized
    );

    let expanded = adjust_annotation(
        &rect,
        AnnotationAdjustKind::Resize(AnnotationHandle::Box(SelectionHandle::BottomRight)),
        PointI::new(200, 200),
        canvas,
        None,
    );
    assert_eq!(
        expanded.shape,
        AnnotationShape::Rectangle {
            bounds: RectI::new(10, 10, 100, 80)
        }
    );
    let collapsed = adjust_annotation(
        &rect,
        AnnotationAdjustKind::Resize(AnnotationHandle::Box(SelectionHandle::Left)),
        PointI::new(50, 0),
        canvas,
        None,
    );
    assert_eq!(
        collapsed.shape,
        AnnotationShape::Rectangle {
            bounds: RectI::new(29, 10, 30, 30)
        }
    );

    let ellipse = Annotation::ellipse(RectI::new(10, 10, 30, 30), style);
    let clipped_ellipse = adjust_annotation(
        &ellipse,
        AnnotationAdjustKind::Resize(AnnotationHandle::Box(SelectionHandle::Top)),
        PointI::new(0, 25),
        canvas,
        None,
    );
    assert_eq!(
        clipped_ellipse.shape,
        AnnotationShape::Ellipse {
            bounds: RectI::new(10, 29, 30, 30)
        }
    );

    let line = Annotation::line(PointI::new(5, 5), PointI::new(40, 40), style);
    let moved_line = adjust_annotation(
        &line,
        AnnotationAdjustKind::Move,
        PointI::new(-20, 30),
        canvas,
        None,
    );
    assert_eq!(
        moved_line.shape,
        AnnotationShape::Line {
            start: PointI::new(0, 35),
            end: PointI::new(35, 70)
        }
    );
    let start_line = adjust_annotation(
        &line,
        AnnotationAdjustKind::Resize(AnnotationHandle::LineStart),
        PointI::new(-100, -100),
        canvas,
        None,
    );
    assert_eq!(
        start_line.shape,
        AnnotationShape::Line {
            start: PointI::new(0, 0),
            end: PointI::new(40, 40)
        }
    );
    let arrow = Annotation::arrow(PointI::new(5, 5), PointI::new(40, 40), style);
    let end_arrow = adjust_annotation(
        &arrow,
        AnnotationAdjustKind::Resize(AnnotationHandle::LineEnd),
        PointI::new(100, 100),
        canvas,
        None,
    );
    assert_eq!(
        end_arrow.shape,
        AnnotationShape::Arrow {
            start: PointI::new(5, 5),
            end: PointI::new(99, 79)
        }
    );

    let pen = Annotation::pen(
        vec![
            PointI::new(10, 10),
            PointI::new(20, 10),
            PointI::new(30, 30),
        ],
        style,
    );
    let scaled_pen = adjust_annotation(
        &pen,
        AnnotationAdjustKind::Resize(AnnotationHandle::Box(SelectionHandle::BottomRight)),
        PointI::new(21, 21),
        canvas,
        None,
    );
    assert_eq!(
        scaled_pen.shape,
        AnnotationShape::Pen {
            points: vec![
                PointI::new(10, 10),
                PointI::new(31, 10),
                PointI::new(51, 51)
            ]
        }
    );

    let vertical = Annotation::pen(vec![PointI::new(10, 10), PointI::new(10, 30)], style);
    let translated_vertical = adjust_annotation(
        &vertical,
        AnnotationAdjustKind::Resize(AnnotationHandle::Box(SelectionHandle::TopLeft)),
        PointI::new(-5, -5),
        canvas,
        None,
    );
    assert_eq!(
        translated_vertical.shape,
        AnnotationShape::Pen {
            points: vec![PointI::new(5, 5), PointI::new(5, 30)]
        }
    );

    let mut source = Bitmap::new(4, 4).expect("mosaic source");
    for (index, pixel) in source
        .data_mut()
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .enumerate()
    {
        let x = index % 4;
        if x < 2 {
            pixel.copy_from_slice(&[0, 0, 200, 255]);
        } else {
            pixel.copy_from_slice(&[200, 0, 0, 255]);
        }
    }
    let mosaic_canvas = RectI::new(0, 0, 4, 4);
    let mosaic = Annotation::mosaic(RectI::new(0, 0, 2, 2), 2, vec![0xFF000000]);
    let moved_mosaic = adjust_annotation(
        &mosaic,
        AnnotationAdjustKind::Move,
        PointI::new(3, 0),
        mosaic_canvas,
        Some(&source),
    );
    assert_eq!(
        moved_mosaic.shape,
        AnnotationShape::Mosaic {
            bounds: RectI::new(2, 0, 4, 2),
            block_size: 2,
            blocks: vec![0xFF0000C8]
        }
    );
    let resized_mosaic = adjust_annotation(
        &mosaic,
        AnnotationAdjustKind::Resize(AnnotationHandle::Box(SelectionHandle::BottomRight)),
        PointI::new(2, 2),
        mosaic_canvas,
        Some(&source),
    );
    assert_eq!(
        resized_mosaic.shape,
        AnnotationShape::Mosaic {
            bounds: RectI::new(0, 0, 4, 4),
            block_size: 2,
            blocks: vec![0xFFC80000, 0xFF0000C8, 0xFFC80000, 0xFF0000C8]
        }
    );
    let moved_without_source = adjust_annotation(
        &mosaic,
        AnnotationAdjustKind::Move,
        PointI::new(2, 0),
        mosaic_canvas,
        None,
    );
    assert_eq!(
        moved_without_source.shape,
        AnnotationShape::Mosaic {
            bounds: RectI::new(2, 0, 4, 2),
            block_size: 2,
            blocks: vec![0xFF000000]
        }
    );
}

#[test]
fn style_reedit_helpers_preserve_highlight_and_merge_continuous_edits() {
    let base = DEFAULT_ANNOTATION_COLOR;
    let highlight = annotation_style(AnnotationTool::Highlighter, base, 4, 96);
    assert_eq!(
        highlight.color,
        (HIGHLIGHTER_ALPHA << 24) | (base & 0x00FF_FFFF)
    );
    assert_eq!(highlight.stroke_width, 16);
    assert_eq!(opaque_annotation_color(highlight.color), base);
    assert_eq!(
        style_width_dip_from_stroke(AnnotationTool::Highlighter, 16, 96),
        4
    );
    assert_eq!(
        style_width_dip_from_stroke(AnnotationTool::Highlighter, 32, 192),
        4
    );
    assert_eq!(
        style_width_dip_from_stroke(AnnotationTool::Rectangle, 6, 192),
        3
    );
    assert_eq!(
        style_width_dip_from_stroke(AnnotationTool::Rectangle, 100, 96),
        ANNOTATION_STROKE_WIDTH_MAX_DIP
    );
    let updated_highlight = annotation_style(AnnotationTool::Highlighter, 0xFF00FF00, 5, 96);
    assert_eq!(updated_highlight.color, 0x6600FF00);
    assert_eq!(updated_highlight.stroke_width, 20);

    let before = Annotation::rectangle(
        RectI::new(0, 0, 10, 10),
        annotation_style(AnnotationTool::Rectangle, base, 3, 96),
    );
    let mut annotations = vec![before.clone()];
    let origin = StyleEditOrigin {
        index: 0,
        before: before.clone(),
    };
    annotations[0].style = annotation_style(AnnotationTool::Rectangle, 0xFF00FF00, 3, 96);
    annotations[0].style = annotation_style(AnnotationTool::Rectangle, 0xFF00FF00, 5, 96);
    let edit = style_edit_from_origin(origin, &annotations).expect("style replace");
    assert_eq!(edit, (0, before, annotations[0].clone()));

    let unchanged_origin = StyleEditOrigin {
        index: 0,
        before: annotations[0].clone(),
    };
    assert_eq!(style_edit_from_origin(unchanged_origin, &annotations), None);
    let stale_origin = StyleEditOrigin {
        index: 9,
        before: annotations[0].clone(),
    };
    assert_eq!(style_edit_from_origin(stale_origin, &annotations), None);
}

#[test]
fn editing_hint_reflects_annotation_selection() {
    let selection = Some(RectI::new(0, 0, 20, 10));
    assert_eq!(editing_hint(selection, false), selection_hint(selection));
    let selected = editing_hint(selection, true);
    assert!(selected.contains("Delete"));
    assert!(selected.contains("取消选中"));
    assert_eq!(editing_hint(None, true), DEFAULT_OVERLAY_HINT);
}

#[test]
fn pin_helpers_clamp_dimensions_fit_and_requested_zoom() {
    let source = Bitmap::from_bgra8(200, 100, vec![0; 200 * 100 * 4]).expect("bitmap");
    assert_eq!(
        pin_display_dimensions(&source, 100).expect("100%"),
        (200, 100)
    );
    assert_eq!(
        pin_display_dimensions(&source, 150).expect("150%"),
        (300, 150)
    );
    assert_eq!(
        pin_display_dimensions(&source, PIN_ZOOM_MIN).expect("minimum zoom"),
        (50, 25)
    );
    assert_eq!(
        pin_display_dimensions(&source, PIN_ZOOM_MAX).expect("800%"),
        (1600, 800)
    );
    // Shrunk pins keep a visible floor; at 100% the mapping stays 1:1.
    let tiny = Bitmap::from_bgra8(4, 4, vec![0; 64]).expect("tiny");
    assert_eq!(pin_display_dimensions(&tiny, PIN_ZOOM_MIN).unwrap(), (8, 8));
    assert_eq!(pin_display_dimensions(&tiny, 100).unwrap(), (4, 4));
    let huge = Bitmap::from_bgra8(4096, 4096, vec![0; 4096 * 4096 * 4]).expect("huge");
    assert!(pin_display_dimensions(&huge, PIN_ZOOM_MAX).is_err());

    let work = RectI::new(0, 0, 1200, 800);
    assert_eq!(pin_auto_fit_zoom(&source, work), 100);
    let large = Bitmap::from_bgra8(2400, 1600, vec![0; 2400 * 1600 * 4]).expect("large");
    assert_eq!(pin_auto_fit_zoom(&large, work), 50);
    let tall = Bitmap::from_bgra8(100, 3200, vec![0; 100 * 3200 * 4]).expect("tall");
    assert_eq!(pin_auto_fit_zoom(&tall, work), 25);
}

#[test]
fn anchored_zoom_keeps_the_cursor_point_fixed_and_off_screen_parts_out() {
    // The pin was moved so its left half sits off-screen (negative x).
    let position = PointI::new(-300, 100);
    let cursor = PointI::new(50, 200); // over the visible right half
    let rel = PointI::new(cursor.x - position.x, cursor.y - position.y); // (350, 100)

    // Zoom in: the image point under the cursor must not move.
    let zoomed = anchored_zoom_position(position, cursor, 100, 200);
    assert_eq!(
        PointI::new(zoomed.x + rel.x * 2, zoomed.y + rel.y * 2),
        cursor,
        "anchor point drifted"
    );
    // Off-screen content stays off-screen instead of snapping back.
    assert!(zoomed.x < 0);

    // Zoom out keeps the anchor too, and never flips the sign toward
    // pulling the pin fully on-screen.
    let shrunk = anchored_zoom_position(position, cursor, 100, 50);
    assert_eq!(
        PointI::new(shrunk.x + rel.x / 2, shrunk.y + rel.y / 2),
        cursor,
        "anchor point drifted on zoom out"
    );
    assert!(shrunk.x < 0);

    // On-screen pin stays on-screen when anchored (cursor on-screen).
    let inside = anchored_zoom_position(PointI::new(100, 100), PointI::new(150, 150), 100, 300);
    assert!(inside.x <= 150 && inside.y <= 150);
}

#[test]
fn pin_zoom_target_carries_over_a_drag_started_meanwhile() {
    // The frame was requested from (100, 100); the user dragged the pin by
    // (+40, -15) while it rendered. The zoom result must not snap it back.
    let target = PointI::new(80, 90);
    let moved = pin_zoom_position_with_drift(target, PointI::new(100, 100), PointI::new(140, 85));
    assert_eq!(moved, PointI::new(120, 75));

    // No drag: the request-time position applies unchanged.
    let unchanged =
        pin_zoom_position_with_drift(target, PointI::new(100, 100), PointI::new(100, 100));
    assert_eq!(unchanged, target);

    // Extreme coordinates saturate instead of overflowing.
    let extreme = pin_zoom_position_with_drift(
        PointI::new(0, 0),
        PointI::new(i32::MAX, i32::MAX),
        PointI::new(i32::MIN, i32::MIN),
    );
    assert_eq!(extreme, PointI::new(i32::MIN, i32::MIN));
}

#[test]
fn pin_wheel_steps_stay_within_bounds() {
    // Zoom: 25%–800%, one notch is 10 points; both directions clamp.
    assert_eq!(
        stepped_pin_value(100, 1, PIN_ZOOM_STEP, PIN_ZOOM_MIN, PIN_ZOOM_MAX),
        110
    );
    assert_eq!(
        stepped_pin_value(100, -1, PIN_ZOOM_STEP, PIN_ZOOM_MIN, PIN_ZOOM_MAX),
        90
    );
    assert_eq!(
        stepped_pin_value(30, -1, PIN_ZOOM_STEP, PIN_ZOOM_MIN, PIN_ZOOM_MAX),
        PIN_ZOOM_MIN
    );
    assert_eq!(
        stepped_pin_value(795, 1, PIN_ZOOM_STEP, PIN_ZOOM_MIN, PIN_ZOOM_MAX),
        PIN_ZOOM_MAX
    );
    // Opacity: 20%–100%; the pin can never become invisible.
    assert_eq!(
        stepped_pin_value(100, -1, PIN_OPACITY_STEP, PIN_OPACITY_MIN, PIN_OPACITY_MAX),
        90
    );
    assert_eq!(
        stepped_pin_value(25, -3, PIN_OPACITY_STEP, PIN_OPACITY_MIN, PIN_OPACITY_MAX),
        PIN_OPACITY_MIN
    );
    assert_eq!(
        stepped_pin_value(95, 5, PIN_OPACITY_STEP, PIN_OPACITY_MIN, PIN_OPACITY_MAX),
        PIN_OPACITY_MAX
    );
    // Constant alpha mirrors the percentage onto 0–255.
    assert_eq!(pin_constant_alpha(crate::config::DEFAULT_PIN_OPACITY), 255);
    assert_eq!(pin_constant_alpha(PIN_OPACITY_MIN), 51);
    assert_eq!(pin_constant_alpha(50), 128);
}

#[test]
fn pin_source_deduplication_matches_identical_pixels() {
    let source = Arc::new(Bitmap::from_bgra8(2, 1, vec![1, 2, 3, 4, 5, 6, 7, 8]).expect("bitmap"));
    let same = Arc::new((*source).clone());
    let different =
        Arc::new(Bitmap::from_bgra8(2, 1, vec![1, 2, 3, 4, 5, 6, 7, 9]).expect("bitmap"));
    let pins = [(7, &source)];
    let existing = || pins.iter().map(|(id, source)| (*id, *source));
    assert_eq!(find_pin_with_source(existing(), &same), Some(7));
    assert_eq!(find_pin_with_source(existing(), &different), None);
}

fn history_image(first: u64, bytes: usize) -> CopyHistoryEntry {
    CopyHistoryEntry::Image {
        png: HistoryPng::from_bytes(Arc::new(vec![0u8; bytes])),
        fingerprint: ImageFingerprint {
            width: 2,
            height: 2,
            first,
            second: 0,
        },
        meta: HistoryMeta::default(),
    }
}

fn history_text(text: &str) -> CopyHistoryEntry {
    CopyHistoryEntry::text(text.to_owned(), None)
}

fn history_image_at(first: u64, bytes: usize, captured_at: u64) -> CopyHistoryEntry {
    let mut entry = history_image(first, bytes);
    entry.set_captured_at(captured_at);
    entry
}

fn history_text_at(text: &str, captured_at: u64) -> CopyHistoryEntry {
    let mut entry = history_text(text);
    entry.set_captured_at(captured_at);
    entry
}

fn history_text_key(text: &str) -> HistoryKey {
    HistoryKey::Text(text_fingerprint(text))
}

fn history_text_payload(entry: &CopyHistoryEntry) -> Arc<TextPayload> {
    match entry {
        CopyHistoryEntry::Text { text, .. } => text.load().expect("load text payload"),
        CopyHistoryEntry::Image { .. } => panic!("expected a text history entry"),
    }
}

#[test]
fn persisted_history_round_trips_rich_text_and_images() {
    let dir = test_dir("persist-roundtrip");
    let mut history = CopyHistory::default();
    history.record(history_image(11, 123));
    let rich_doc = RichTextDoc {
        plain: "styled".to_owned(),
        spans: vec![RichTextSpan {
            text: "styled".to_owned(),
            style: RichTextStyle {
                bold: true,
                ..RichTextStyle::default()
            },
        }],
        foreground: None,
        background: None,
        font_family: Some("Consolas".to_owned()),
        font_size_px: Some(14),
        html_fragment: Some("<span style=\"font-weight:bold\">styled</span>".to_owned()),
    };
    history.record(CopyHistoryEntry::from_text_payload(TextPayload {
        text: Arc::new("styled".to_owned()),
        rich: Some(Arc::new(rich_doc.clone())),
    }));
    history.record(history_text("plain"));

    history_persistence::save_history(&dir, &mut history).expect("persist history");
    let images = dir.join("history").join("images");
    let texts = dir.join("history").join("text");
    assert_eq!(
        fs::read_dir(&images).expect("history images").count(),
        1,
        "one image file should be written"
    );
    assert_eq!(
        fs::read_dir(&texts).expect("history text files").count(),
        2,
        "one payload file per text entry should be written"
    );
    assert!(history.entries.iter().all(|entry| match entry {
        CopyHistoryEntry::Text { text, .. } => text.is_file(),
        CopyHistoryEntry::Image { png, .. } => png.is_file(),
    }));
    let manifest = fs::read(dir.join("history").join("history.json")).expect("read v2 manifest");
    assert!(
        manifest.len() < 4096,
        "metadata-only manifest should not inline payloads: {} bytes",
        manifest.len()
    );
    let loaded = history_persistence::load_history(&dir).expect("load history");
    assert_eq!(loaded.len(), 3);
    assert_eq!(loaded.bytes, history.bytes);
    match loaded.get(0).expect("newest text") {
        CopyHistoryEntry::Text { text, .. } => {
            assert_eq!(text.summary(), "plain");
            assert_eq!(text.load().expect("load plain").text.as_str(), "plain");
            assert!(text.load().expect("load plain").rich.is_none());
        }
        CopyHistoryEntry::Image { .. } => panic!("expected plain text entry"),
    }
    match loaded.get(1).expect("rich text") {
        CopyHistoryEntry::Text { text, .. } => {
            let payload = text.load().expect("load rich text");
            assert_eq!(payload.text.as_str(), "styled");
            assert_eq!(payload.rich.as_deref(), Some(&rich_doc));
        }
        CopyHistoryEntry::Image { .. } => panic!("expected rich text entry"),
    }
    match (history.get(2), loaded.get(2)) {
        (
            Some(CopyHistoryEntry::Image {
                png: original,
                fingerprint: original_fingerprint,
                ..
            }),
            Some(CopyHistoryEntry::Image {
                png, fingerprint, ..
            }),
        ) => {
            assert_eq!(
                png.load().expect("load restored image"),
                original.load().expect("load original image")
            );
            assert_eq!(fingerprint, original_fingerprint);
        }
        _ => panic!("expected persisted image entry"),
    }
    history_persistence::clear_history(&dir).expect("clear persisted history");
    assert!(!dir.join("history").exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn persisted_history_skips_missing_images_and_rejects_corrupt_manifests() {
    let dir = test_dir("persist-missing");
    let mut history = CopyHistory::default();
    history.record(history_image(21, 64));
    history.record(history_text("survives"));
    history_persistence::save_history(&dir, &mut history).expect("persist history");
    let images = dir.join("history").join("images");
    let image_path = fs::read_dir(&images)
        .expect("history images")
        .next()
        .expect("image entry")
        .expect("dir entry")
        .path();
    fs::remove_file(&image_path).expect("remove persisted image");

    let loaded = history_persistence::load_history(&dir).expect("load history without image");
    assert_eq!(loaded.len(), 1);
    assert!(matches!(loaded.get(0), Some(CopyHistoryEntry::Text { .. })));

    fs::write(dir.join("history").join("history.json"), b"{not-json")
        .expect("write corrupt manifest");
    assert!(history_persistence::load_history(&dir).is_err());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn persisted_history_loads_on_app_creation_and_obeys_record_setting() {
    let dir = test_dir("persist-app-lifecycle");
    let context = |config: crate::AppConfig| AppContext {
        paths: crate::AppPaths {
            data_dir: dir.clone(),
            settings_file: dir.join("settings.json"),
            logs_dir: dir.join("logs"),
            log_file: dir.join("logs").join("dimple.log"),
        },
        config,
        config_source: crate::ConfigSource::Defaults,
        logging_error: None,
        update_failure: None,
        _com: ComApartment::initialize().expect("initialize COM"),
    };

    let mut first = App::new(context(crate::AppConfig::default())).expect("create first app");
    first.record_copy_history(history_text("persisted across restart"));
    assert!(dir.join("history").join("history.json").is_file());
    drop(first);

    let second = App::new(context(crate::AppConfig::default())).expect("create second app");
    assert_eq!(second.history.store.len(), 1);
    assert!(second.history.store.get(0).is_some_and(|entry| {
        history_text_payload(entry).text.as_str() == "persisted across restart"
    }));
    drop(second);

    let disabled = crate::AppConfig {
        record_copy_history: false,
        ..crate::AppConfig::default()
    };
    let third = App::new(context(disabled)).expect("create app with recording disabled");
    assert!(third.history.store.is_empty());
    assert!(!dir.join("history").exists());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn persisted_history_v1_migrates_to_lazy_v2() {
    let dir = test_dir("persist-v1-migration");
    let history_dir = dir.join("history");
    fs::create_dir_all(history_dir.join("images")).expect("create history dirs");
    fs::write(
        history_dir
            .join("images")
            .join(format!("{:016x}-{:016x}-{}x{}.png", 42, 0, 2, 2)),
        b"legacy-png-bytes",
    )
    .expect("write legacy image");
    let legacy = r#"{"version":1,"entries":[{"kind":"text","text":"legacy note","rich":null},{"kind":"image","width":2,"height":2,"first":42,"second":0}]}"#;
    fs::write(history_dir.join("history.json"), legacy).expect("write v1 manifest");

    let mut history = history_persistence::load_history(&dir).expect("load v1 history");
    assert_eq!(history.len(), 2);
    assert!(matches!(
        history.get(0),
        Some(CopyHistoryEntry::Text { text, .. }) if !text.is_file()
    ));
    assert!(matches!(
        history.get(0),
        Some(CopyHistoryEntry::Text { text, .. })
            if text.load().is_ok_and(|payload| payload.text.as_str() == "legacy note")
    ));
    assert!(matches!(
        history.get(1),
        Some(CopyHistoryEntry::Image { png, .. })
            if !png.is_file() && png.load().is_ok_and(|bytes| bytes.as_slice() == b"legacy-png-bytes")
    ));

    history_persistence::save_history(&dir, &mut history).expect("save migrated v2");
    let manifest = fs::read_to_string(history_dir.join("history.json")).expect("read v2 manifest");
    assert!(manifest.contains("\"version\":2"));
    assert!(
        !manifest.contains("\"text\":"),
        "v2 index must not inline full text payload"
    );
    assert_eq!(
        fs::read_dir(history_dir.join("text"))
            .expect("text payload dir")
            .count(),
        1
    );
    let loaded = history_persistence::load_history(&dir).expect("load migrated history");
    assert_eq!(loaded.len(), 2);
    assert!(matches!(
        loaded.get(0),
        Some(CopyHistoryEntry::Text { text, .. })
            if text.is_file()
                && text
                    .load()
                    .is_ok_and(|payload| payload.text.as_str() == "legacy note")
    ));
    assert!(matches!(
        loaded.get(1),
        Some(CopyHistoryEntry::Image { png, .. })
            if png.is_file()
                && png.load().is_ok_and(|bytes| bytes.as_slice() == b"legacy-png-bytes")
    ));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn persisted_history_keeps_oversized_text_in_session_only() {
    let dir = test_dir("persist-transient-text");
    let mut history = CopyHistory::default();
    history.record(CopyHistoryEntry::text(
        "x".repeat(HISTORY_SINGLE_TEXT_MAX_BYTES + 1),
        None,
    ));
    history.record(history_text("kept"));
    history_persistence::save_history(&dir, &mut history).expect("persist history");
    assert!(matches!(
        history.get(0),
        Some(CopyHistoryEntry::Text { text, .. }) if text.is_file()
    ));
    assert!(matches!(
        history.get(1),
        Some(CopyHistoryEntry::Text { text, .. }) if !text.is_file()
    ));
    let loaded = history_persistence::load_history(&dir).expect("load history");
    assert_eq!(loaded.len(), 1);
    assert!(matches!(
        loaded.get(0),
        Some(CopyHistoryEntry::Text { text, .. })
            if text.load().is_ok_and(|payload| payload.text.as_str() == "kept")
    ));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn persisted_history_keeps_pinned_flag_and_age_across_roundtrip() {
    let dir = test_dir("persist-pinned");
    let mut history = CopyHistory::default();
    let mut pinned = history_image_at(1, 16, 42);
    pinned.set_pinned(true);
    history.record(pinned);
    history.record(history_text_at("auto", 43));
    history_persistence::save_history(&dir, &mut history).expect("persist history");
    let mut loaded = history_persistence::load_history(&dir).expect("load history");
    assert_eq!(loaded.len(), 2);
    assert!(matches!(
        loaded.get(1),
        Some(CopyHistoryEntry::Image { meta, .. })
            if meta.pinned && meta.captured_at == 42
    ));
    let policy = HistoryRetention {
        storage_bytes: 1024 * 1024,
        pinned_bytes: 1024 * 1024,
        retention_secs: 10,
        transient_bytes: HISTORY_TRANSIENT_MAX_BYTES,
    };
    assert!(loaded.apply_retention(&policy, 1000));
    assert_eq!(loaded.len(), 1);
    assert!(loaded.get(0).is_some_and(CopyHistoryEntry::is_pinned));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn history_monitor_prefers_cursor_then_primary() {
    let monitor = |name: &str, bounds: RectI, dpi: u32, is_primary: bool| MonitorInfo {
        device_name: name.to_owned(),
        bounds,
        work_area: bounds,
        dpi,
        is_primary,
    };
    let left = monitor("left", RectI::new(-1920, 0, 0, 1080), 96, false);
    let primary = monitor("primary", RectI::new(0, 0, 1920, 1080), 96, true);
    let right = monitor("right", RectI::new(1920, 0, 3840, 1440), 144, false);
    let monitors = vec![left, primary, right];

    let picked = |point: Option<PointI>| {
        preferred_history_monitor(&monitors, point).map(|monitor| monitor.device_name.as_str())
    };
    assert_eq!(picked(Some(PointI::new(2000, 100))), Some("right"));
    assert_eq!(picked(Some(PointI::new(-400, 100))), Some("left"));
    assert_eq!(picked(Some(PointI::new(5000, 5000))), Some("primary"));
    assert_eq!(picked(None), Some("primary"));
    assert_eq!(
        preferred_history_monitor(&[], Some(PointI::new(0, 0))),
        None
    );
}

#[test]
fn history_pin_toggle_protects_entry_and_persists_state() {
    let (mut app, dir) = app_for_update_test("history-pin-toggle");
    let now = now_unix_seconds();
    app.history
        .store
        .record(history_text_at("old auto", now - 40 * 80_000));
    app.history
        .store
        .record(history_text_at("pinned text", now - 40 * 80_000));
    let pinned_key = history_text_key("pinned text");
    let pinned_index = app
        .history
        .store
        .index_of(&pinned_key)
        .expect("pinned index");
    app.history
        .store
        .get_mut(pinned_index)
        .expect("pinned entry")
        .set_pinned(true);
    app.history.store.record(history_text_at("fresh", now));
    let fresh_key = history_text_key("fresh");
    assert!(app.apply_copy_history_retention(now));
    assert_eq!(app.history.store.len(), 2);
    assert_eq!(app.history.store.index_of(&pinned_key), Some(1));
    assert!(
        app.history
            .store
            .get(1)
            .is_some_and(CopyHistoryEntry::is_pinned)
    );

    app.history.visible = true;
    app.history.selected = Some(fresh_key.clone());
    app.toggle_history_pinned();
    assert_eq!(app.history.status, "已固定到复制历史。");
    assert_eq!(app.history.store.index_of(&fresh_key), Some(0));
    assert!(
        app.history
            .store
            .get(0)
            .is_some_and(CopyHistoryEntry::is_pinned)
    );
    let persisted = history_persistence::load_history(&dir).expect("load persisted history");
    assert_eq!(persisted.len(), 2);
    assert!(persisted.entries.iter().all(CopyHistoryEntry::is_pinned));

    app.history.selected = Some(fresh_key);
    app.toggle_history_pinned();
    assert_eq!(app.history.status, "已取消固定。");
    assert!(
        app.history
            .store
            .get(0)
            .is_some_and(|entry| !entry.is_pinned())
    );
    let persisted = history_persistence::load_history(&dir).expect("load persisted history");
    assert!(persisted.get(0).is_some_and(|entry| !entry.is_pinned()));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn history_image_edit_commit_replaces_merges_and_preserves_pin() {
    let (mut app, dir) = app_for_update_test("history-image-edit-commit");
    let mut original = history_image(1, 32);
    original.set_pinned(true);
    let old_key = original.key();
    app.history.store.record(original);
    let edited = Bitmap::from_bgra8(
        2,
        2,
        vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
    )
    .expect("edited bitmap");
    let new_fingerprint = bitmap_fingerprint(&edited);
    let state = HistoryImageEditState { key: old_key };
    app.commit_history_image_edit(&state, edited.clone())
        .expect("commit history image edit");
    assert_eq!(app.history.store.len(), 1);
    assert_eq!(
        app.history.selected,
        Some(HistoryKey::Image(new_fingerprint))
    );
    assert!(matches!(
        app.history.store.get(0),
        Some(CopyHistoryEntry::Image {
            fingerprint,
            meta,
            ..
        }) if *fingerprint == new_fingerprint && meta.pinned
    ));

    let other = history_image(2, 32);
    let other_key = other.key();
    app.history.store.record(other);
    app.commit_history_image_edit(&HistoryImageEditState { key: other_key }, edited)
        .expect("merge identical edited image");
    assert_eq!(app.history.store.len(), 1);
    assert_eq!(
        app.history.selected,
        Some(HistoryKey::Image(new_fingerprint))
    );
    assert!(
        app.history
            .store
            .get(0)
            .is_some_and(CopyHistoryEntry::is_pinned)
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn history_delete_and_clear_cancel_pending_image_edit() {
    let (mut app, dir) = app_for_update_test("history-delete-clear-pending-edit");
    app.history.store.record(history_text("first"));
    app.history.store.record(history_text("second"));
    let first_key = history_text_key("first");
    app.history.selected = Some(first_key.clone());
    app.history.pending_image_edit = Some(first_key.clone());
    app.history.status = "正在准备图片编辑…".to_owned();
    app.delete_history_selected();
    assert!(app.history.pending_image_edit.is_none());
    assert!(app.history.status.is_empty());
    assert_eq!(app.history.store.len(), 1);

    let remaining_key = app.history.store.key_at(0).expect("remaining key");
    app.history.selected = Some(remaining_key.clone());
    app.history.pending_image_edit = Some(remaining_key);
    app.history.status = "正在准备图片编辑…".to_owned();
    app.on_history_clear_action();
    app.on_history_clear_action();
    assert!(app.history.store.is_empty());
    assert!(app.history.pending_image_edit.is_none());
    assert!(app.history.status.is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn history_retention_cancels_pending_copy_and_edit_for_removed_entry() {
    let (mut app, dir) = app_for_update_test("history-retention-pending-copy");
    let now = now_unix_seconds();
    let old_key = history_text_key("old");
    app.history
        .store
        .record(history_text_at("old", now - 40 * 80_000));
    app.history.pending_image_edit = Some(old_key.clone());
    app.history.status = "正在准备图片编辑…".to_owned();
    let (_sender, receiver) = std::sync::mpsc::channel();
    let job = crate::jobs::spawn_cpu(|_| {}).expect("spawn dummy copy job");
    app.history.pending_copy = Some(PendingHistoryCopy {
        receiver,
        job,
        key: old_key,
        sequence: 1,
    });
    assert!(app.apply_copy_history_retention(now));
    assert!(app.history.store.is_empty());
    assert!(app.history.pending_copy.is_none());
    assert!(!app.history.close_after_copy);
    assert!(app.history.pending_image_edit.is_none());
    assert!(app.history.status.is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn history_copy_result_is_rejected_after_target_entry_is_removed() {
    let (mut app, dir) = app_for_update_test("history-copy-removed");
    let (sender, receiver) = std::sync::mpsc::channel();
    sender
        .send(Ok((Vec::new(), Arc::new(Vec::new()))))
        .expect("queue copy result");
    let job = crate::jobs::spawn_cpu(|_| {}).expect("spawn dummy copy job");
    app.history.pending_copy = Some(PendingHistoryCopy {
        receiver,
        job,
        key: history_text_key("gone"),
        sequence: 1,
    });
    app.history.close_after_copy = true;
    app.on_history_copy_ready();
    assert!(app.history.pending_copy.is_none());
    assert!(!app.history.close_after_copy);
    assert_eq!(app.history.status, "该历史内容已移除，未复制。");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pending_save_ownership_handshake_assigns_cleanup_to_one_side() {
    let ownership = PendingSaveOwnership::new();
    assert!(ownership.worker_accepted());
    assert!(
        ownership.abandon(),
        "UI must drain a result accepted by worker"
    );

    let ownership = PendingSaveOwnership::new();
    assert!(
        !ownership.abandon(),
        "worker must clean up an abandoned result"
    );
    assert!(!ownership.worker_accepted());
}

#[test]
fn history_storage_and_retention_options_default_and_step() {
    use crate::config::{
        DEFAULT_HISTORY_RETENTION_DAYS, DEFAULT_HISTORY_STORAGE_MB, HISTORY_RETENTION_OPTIONS_DAYS,
        HISTORY_STORAGE_OPTIONS_MB, normalize_history_retention_days, normalize_history_storage_mb,
        stepped_history_retention_days, stepped_history_storage_mb,
    };
    let config = crate::AppConfig::default();
    assert_eq!(config.history_storage_mb, DEFAULT_HISTORY_STORAGE_MB);
    assert_eq!(
        config.history_retention_days,
        DEFAULT_HISTORY_RETENTION_DAYS
    );
    assert_eq!(HISTORY_STORAGE_OPTIONS_MB, [50, 100, 200, 500]);
    assert_eq!(HISTORY_RETENTION_OPTIONS_DAYS, [7, 30, 90]);
    assert_eq!(stepped_history_storage_mb(50, -1), 50);
    assert_eq!(stepped_history_storage_mb(50, 1), 100);
    assert_eq!(stepped_history_storage_mb(500, 1), 500);
    assert_eq!(stepped_history_retention_days(7, -1), 7);
    assert_eq!(stepped_history_retention_days(7, 1), 30);
    assert_eq!(stepped_history_retention_days(90, 1), 90);
    assert_eq!(
        normalize_history_storage_mb(123),
        DEFAULT_HISTORY_STORAGE_MB
    );
    assert_eq!(
        normalize_history_retention_days(31),
        DEFAULT_HISTORY_RETENTION_DAYS
    );
    let mut changed = crate::AppConfig {
        history_storage_mb: 500,
        history_retention_days: 90,
        ..crate::AppConfig::default()
    };
    changed.reset_settings_defaults();
    assert_eq!(changed.history_storage_mb, DEFAULT_HISTORY_STORAGE_MB);
    assert_eq!(
        changed.history_retention_days,
        DEFAULT_HISTORY_RETENTION_DAYS
    );
}

#[test]
fn home_recent_views_show_text_summary_and_thumbnail_for_newest_three_entries() {
    let (mut app, dir) = app_for_update_test("home-recent-views");
    app.history.store.record(history_image(1, 10));
    app.history.store.record(history_text("secret words"));
    app.history.store.record(history_image(2, 10));
    app.history.store.record(history_text("last"));

    let views = app.home_recent_views(HOME_RECENT_COUNT);
    assert_eq!(views.len(), 3);
    assert_eq!(views[0].kind, RecentCopyKind::Text);
    assert_eq!(views[0].title, "last");
    assert_eq!(views[0].subtitle, "文字 · 4 字 · 1 行");
    assert!(views[0].thumbnail.is_none());
    assert_eq!(views[1].kind, RecentCopyKind::Image);
    assert_eq!(views[1].title, "图片 · 2 × 2");
    assert_eq!(views[1].subtitle, "PNG · 10 B");
    assert!(views[1].thumbnail.is_none());
    assert_eq!(views[2].kind, RecentCopyKind::Text);
    assert_eq!(views[2].title, "secret words");
    assert_eq!(views[2].subtitle, "文字 · 12 字 · 1 行");
    assert!(app.home_recent_views(0).is_empty());

    let image_key = match app.history.store.get(1) {
        Some(CopyHistoryEntry::Image { fingerprint, .. }) => *fingerprint,
        _ => panic!("second entry is the image"),
    };
    let thumbnail = Bitmap::from_bgra8(2, 2, [0, 255, 0, 255].repeat(4)).expect("thumbnail");
    app.history.home_thumbnails.push(HomeRecentThumbnailEntry {
        key: image_key,
        status: HomeRecentThumbnailStatus::Ready(Arc::new(thumbnail.clone())),
    });
    let with_thumbnail = app.home_recent_views(HOME_RECENT_COUNT);
    assert_eq!(
        with_thumbnail[1].thumbnail.as_deref(),
        Some(&thumbnail),
        "ready home thumbnail is exposed by the image view"
    );
    assert!(with_thumbnail[0].thumbnail.is_none());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn home_recent_action_selects_the_clicked_history_entry_and_ignores_invalid_indices() {
    let (mut app, dir) = app_for_update_test("home-recent-open");
    app.history.store.record(history_image(1, 10));
    app.history.store.record(history_text("first"));
    app.history.store.record(history_text("second"));
    let target = app.history.store.key_at(2).expect("third history entry");

    app.invoke_main_action(MainAction::OpenRecent(2));
    assert_eq!(app.history.selected.as_ref(), Some(&target));
    assert_eq!(app.history.scroll, 2);

    app.invoke_main_action(MainAction::OpenRecent(9));
    assert_eq!(app.history.selected.as_ref(), Some(&target));
    assert_eq!(app.history.scroll, 2);

    app.history.selected = None;
    app.history.scroll = 0;
    app.phase = Phase::Editing;
    app.invoke_main_action(MainAction::OpenRecent(0));
    assert!(app.history.selected.is_none());
    assert_eq!(app.history.scroll, 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn bitmap_fingerprint_tracks_dimensions_and_pixels() {
    let image = Bitmap::from_bgra8(2, 1, vec![1, 2, 3, 4, 5, 6, 7, 8]).expect("valid bitmap");
    let same = image.clone();
    let changed = Bitmap::from_bgra8(2, 1, vec![1, 2, 3, 4, 5, 6, 7, 9]).expect("valid bitmap");
    let resized = Bitmap::from_bgra8(1, 2, vec![1, 2, 3, 4, 5, 6, 7, 8]).expect("valid bitmap");
    assert_eq!(bitmap_fingerprint(&image), bitmap_fingerprint(&same));
    assert_ne!(bitmap_fingerprint(&image), bitmap_fingerprint(&changed));
    assert_ne!(bitmap_fingerprint(&image), bitmap_fingerprint(&resized));
}

#[test]
fn copy_history_deduplicates_moves_to_front_and_keeps_types_apart() {
    let mut history = CopyHistory::default();
    history.record(history_image(1, 10));
    history.record(history_text("hello"));
    history.record(history_image(2, 20));
    assert_eq!(history.entries.len(), 3);

    // Re-copying existing content refreshes it to the front without
    // duplicating and releases the old payload size.
    history.record(history_image(1, 30));
    assert_eq!(history.entries.len(), 3);
    assert!(
        history.entries[0].matches_key(&HistoryKey::Image(ImageFingerprint {
            width: 2,
            height: 2,
            first: 1,
            second: 0,
        }))
    );
    assert_eq!(history.bytes, 30 + "hello".len() + 20);

    history.record(history_text("hello"));
    assert_eq!(history.entries.len(), 3);
    assert_eq!(history.bytes, 30 + "hello".len() + 20);
    assert!(matches!(history.entries[0], CopyHistoryEntry::Text { .. }));
    // Text and image fingerprints never collide in the same namespace.
    assert!(
        history
            .entries
            .iter()
            .filter(|entry| matches!(entry, CopyHistoryEntry::Image { .. }))
            .count()
            == 2
    );
}

#[test]
fn copy_history_has_no_entry_count_limit() {
    let mut history = CopyHistory::default();
    for index in 0..40 {
        history.record(history_image_at(index, 8, 100));
    }
    assert_eq!(history.entries.len(), 40);
}

#[test]
fn copy_history_retention_evicts_old_auto_entries_and_protects_pinned() {
    let now = 1_000_000;
    let policy = HistoryRetention {
        storage_bytes: 45,
        pinned_bytes: 30,
        retention_secs: 100,
        transient_bytes: HISTORY_TRANSIENT_MAX_BYTES,
    };
    let mut history = CopyHistory::default();
    let mut pinned = history_image_at(1, 20, now - 1000);
    pinned.set_pinned(true);
    history.record(pinned);
    history.record(history_image_at(2, 20, now - 50));
    history.record(history_image_at(3, 25, now - 10));
    history.record(history_text_at("expired", now - 101));

    assert!(history.apply_retention(&policy, now));
    assert_eq!(history.entries.len(), 2);
    assert!(
        history.entries[0].matches_key(&HistoryKey::Image(ImageFingerprint {
            width: 2,
            height: 2,
            first: 3,
            second: 0,
        }))
    );
    assert!(history.entries[1].is_pinned());
    assert!(history.has_entry_other_than(&history.entries[0].key()));
    assert_eq!(history.bytes, 45);
}

#[test]
fn copy_history_oversized_items_are_transient_and_limited_to_hot_budget() {
    let now = 1_000_000;
    let policy = HistoryRetention {
        storage_bytes: 200 * 1024 * 1024,
        pinned_bytes: 100 * 1024 * 1024,
        retention_secs: 30 * 24 * 60 * 60,
        transient_bytes: HISTORY_TRANSIENT_MAX_BYTES,
    };
    let mut history = CopyHistory::default();
    history.record(history_image_at(1, 9 * 1024 * 1024, now));
    history.record(history_image_at(2, 9 * 1024 * 1024, now));
    assert!(history.entries.iter().all(|entry| !entry.is_persistable()));
    assert!(history.apply_retention(&policy, now));
    assert_eq!(history.entries.len(), 1);
    assert!(
        history.entries[0].matches_key(&HistoryKey::Image(ImageFingerprint {
            width: 2,
            height: 2,
            first: 2,
            second: 0,
        }))
    );
}

#[test]
fn copy_history_next_unpinned_skips_tried_and_pinned_entries() {
    let mut history = CopyHistory::default();
    history.record(history_image(1, 4));
    history.record(history_image(2, 4));
    history.record(history_image(3, 4));
    // Newest first: 3, 2, 1.
    let key2 = HistoryKey::Image(ImageFingerprint {
        width: 2,
        height: 2,
        first: 2,
        second: 0,
    });
    let key1 = HistoryKey::Image(ImageFingerprint {
        width: 2,
        height: 2,
        first: 1,
        second: 0,
    });
    let next = history
        .next_unpinned(
            &[HistoryKey::Image(ImageFingerprint {
                width: 2,
                height: 2,
                first: 3,
                second: 0,
            })],
            |entry| entry.matches_key(&key2),
        )
        .expect("older unpinned entry");
    assert!(next.matches_key(&key1));
    assert!(history.has_entry_other_than(&key2));
    assert!(
        history
            .next_unpinned(&[], |entry| entry.matches_key(&key1)
                || entry.matches_key(&key2)
                || entry.matches_key(&HistoryKey::Image(ImageFingerprint {
                    width: 2,
                    height: 2,
                    first: 3,
                    second: 0,
                })))
            .is_none()
    );
    let single = history_text_key("x");
    history.clear();
    history.record(history_text("x"));
    assert!(!history.has_entry_other_than(&single));
}

#[test]
fn copy_history_remove_updates_bytes_and_index_lookup() {
    let mut history = CopyHistory::default();
    history.record(history_image(1, 10));
    history.record(history_text("hello"));
    history.record(history_image(2, 20));
    assert_eq!(history.len(), 3);
    assert_eq!(history.get(1).map(CopyHistoryEntry::key), history.key_at(1));
    let text_key = history.key_at(1).expect("text key");
    assert_eq!(history.index_of(&text_key), Some(1));
    let bytes_before = history.bytes;
    let removed = history.remove(1).expect("removed entry");
    assert!(matches!(removed, CopyHistoryEntry::Text { .. }));
    assert_eq!(history.len(), 2);
    assert_eq!(history.bytes, bytes_before - "hello".len());
    assert_eq!(history.index_of(&text_key), None);
    assert_eq!(
        history.key_at(1),
        Some(HistoryKey::Image(ImageFingerprint {
            width: 2,
            height: 2,
            first: 1,
            second: 0,
        }))
    );
    assert!(history.remove(9).is_none());
    assert_eq!(history.len(), 2);
    assert_eq!(
        history.remove(0).map(|entry| entry.key()),
        Some(HistoryKey::Image(ImageFingerprint {
            width: 2,
            height: 2,
            first: 2,
            second: 0,
        }))
    );
    history.clear();
    assert!(history.is_empty());
    assert_eq!(history.len(), 0);
    assert_eq!(history.bytes, 0);
    assert_eq!(history.key_at(0), None);
}

#[test]
fn history_text_helpers_summarize_and_truncate() {
    assert_eq!(format_history_bytes(512), "512 B");
    assert_eq!(format_history_bytes(1536), "1.5 KB");
    assert_eq!(format_history_bytes(2 * 1024 * 1024), "2.0 MB");
    let meta = |text: &str| {
        HistoryText::from_payload(TextPayload {
            text: Arc::new(text.to_owned()),
            rich: None,
        })
        .meta()
    };
    assert_eq!(meta(""), "0 字 · 1 行");
    assert_eq!(meta("abc"), "3 字 · 1 行");
    assert_eq!(meta("a\nb\nc"), "5 字 · 3 行");
    assert_eq!(history_text_summary("  hello \n world ", 80), "hello world");
    assert_eq!(history_text_summary(" \t\n ", 80), "（空白文字）");
    assert_eq!(history_text_summary("abcdef", 4), "abcd…");
    assert_eq!(history_text_summary("ab cd", 3), "ab…");
    let long = "字".repeat(HISTORY_PREVIEW_TEXT_MAX_CHARS + 10);
    let preview = history_preview_text(&long);
    assert_eq!(preview.chars().count(), HISTORY_PREVIEW_TEXT_MAX_CHARS + 1);
    assert!(preview.ends_with('…'));
    let short = "短文字";
    assert_eq!(history_preview_text(short), short);
}

#[test]
fn history_selection_and_stale_preview_results_are_bounded() {
    assert_eq!(history_next_selection(2, 0), None);
    assert_eq!(history_next_selection(0, 2), Some(0));
    assert_eq!(history_next_selection(2, 2), Some(1));
    assert_eq!(history_next_selection(9, 3), Some(2));

    let selected = history_text_key("selected");
    let stale = history_text_key("stale");
    assert!(history_preview_result_applies(
        true,
        Some(&selected),
        Some(&selected),
        &selected
    ));
    assert!(!history_preview_result_applies(
        false,
        Some(&selected),
        Some(&selected),
        &selected
    ));
    assert!(!history_preview_result_applies(
        true,
        Some(&selected),
        Some(&selected),
        &stale
    ));
    assert!(!history_preview_result_applies(
        true,
        Some(&stale),
        Some(&selected),
        &selected
    ));
    assert!(!history_preview_result_applies(
        true,
        None,
        Some(&selected),
        &selected
    ));
}

#[test]
fn history_reopen_keeps_selection_unless_new_record_arrives() {
    let (mut app, dir) = app_for_update_test("history-selection-memory");
    for text in ["first", "second", "third", "fourth"] {
        app.record_copy_history(history_text(text));
    }
    // Newest order is fourth, third, second, first. Remembering the third
    // visible row must survive closing/reopening without new records.
    // The first open consumes the records queued while hidden, then the user
    // closes on the third row.
    app.prepare_history_selection_for_open();
    let remembered = app.history.store.key_at(2).expect("remembered key");
    app.history.selected = Some(remembered.clone());
    app.history.scroll = 2;
    app.history.visible = false;
    app.prepare_history_selection_for_open();
    assert_eq!(app.history.selected.as_ref(), Some(&remembered));
    assert_eq!(app.history.scroll, 2);

    // A record that arrives while the panel is visible does not mark the next
    // open as "select latest"; the user can still close on a chosen entry.
    app.history.visible = true;
    app.record_copy_history(history_text("visible-new"));
    assert!(!app.history.select_latest_on_open);
    app.history.visible = false;
    app.prepare_history_selection_for_open();
    assert_eq!(app.history.selected.as_ref(), Some(&remembered));

    // A record that arrives while hidden selects the newest entry next time.
    app.history.scroll = 4;
    app.record_copy_history(history_text("hidden-new"));
    assert!(app.history.select_latest_on_open);
    app.prepare_history_selection_for_open();
    assert_eq!(app.history.selected, Some(history_text_key("hidden-new")));
    assert_eq!(
        app.history.store.key_at(0),
        Some(history_text_key("hidden-new"))
    );
    assert_eq!(app.history.scroll, 0);
    assert!(!app.history.select_latest_on_open);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn history_search_filters_rows_actions_and_live_updates() {
    let (mut app, dir) = app_for_update_test("history-search");
    app.record_copy_history(history_text("Alpha Report"));
    app.record_copy_history(history_text("beta notes"));
    app.record_copy_history(history_image_at(7, 1234, now_unix_seconds()));
    app.history.visible = true;

    app.apply_history_search_query("report".to_owned());
    assert!(app.history_searching());
    assert_eq!(app.history_visible_len(), 1);
    assert_eq!(app.history_selected_index(), Some(2));
    assert_eq!(
        app.history.store.key_at(2),
        Some(history_text_key("Alpha Report"))
    );

    // Full text beyond the 120-character row summary is searchable too.
    let long_text = format!("{}needle-at-end", "a".repeat(150));
    app.record_copy_history(history_text(&long_text));
    app.apply_history_search_query("needle-at-end".to_owned());
    assert_eq!(app.history_visible_len(), 1);
    assert_eq!(app.history_selected_index(), Some(0));

    app.apply_history_search_query("zzz".to_owned());
    assert_eq!(app.history_visible_len(), 0);
    assert_eq!(app.history_selected_index(), None);

    app.apply_history_search_query("2 × 2".to_owned());
    assert_eq!(app.history_visible_len(), 1);
    assert_eq!(app.history_selected_index(), Some(1));

    // Whitespace clears the filter and restores every row.
    app.apply_history_search_query("   ".to_owned());
    assert!(!app.history_searching());
    assert_eq!(app.history_visible_len(), 4);

    // Records arriving during an active search rebuild the index mapping
    // while keeping the current filter and visible selection.
    app.apply_history_search_query("notes".to_owned());
    assert_eq!(app.history_selected_index(), Some(2));
    app.record_copy_history(history_text("fresh notes"));
    assert_eq!(app.history_visible_len(), 2);
    assert_eq!(app.history_selected_index(), Some(3));

    // Deleting a filtered selection advances within the filtered rows.
    app.delete_history_selected();
    assert_eq!(app.history_visible_len(), 1);
    assert_eq!(app.history_selected_index(), Some(0));
    assert_eq!(
        app.history.store.key_at(0),
        Some(history_text_key("fresh notes"))
    );

    // Clearing history keeps the query active with a no-match state.
    app.on_history_clear_action();
    assert!(app.history.clear_confirm);
    app.on_history_clear_action();
    assert!(app.history_searching());
    assert_eq!(app.history_visible_len(), 0);
    app.apply_history_search_query(String::new());
    assert!(!app.history_searching());
    assert_eq!(app.history_visible_len(), 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn stale_history_thumbnail_results_are_filtered() {
    let key = ImageFingerprint {
        width: 2,
        height: 2,
        first: 1,
        second: 2,
    };
    let other = ImageFingerprint {
        width: 2,
        height: 2,
        first: 3,
        second: 4,
    };
    let mut history = CopyHistory::default();
    history.record(CopyHistoryEntry::image(Arc::new(vec![1]), key));
    assert!(history_thumbnail_result_applies(true, &history, &key));
    assert!(!history_thumbnail_result_applies(false, &history, &key));
    assert!(!history_thumbnail_result_applies(true, &history, &other));
    history.clear();
    assert!(!history_thumbnail_result_applies(true, &history, &key));
}

#[test]
fn visible_thumbnail_indices_follow_history_row_order_not_image_order() {
    let entries = std::collections::VecDeque::from(vec![
        history_text("first"),
        history_image(1, 1),
        history_text("middle"),
        history_image(2, 1),
        history_image(3, 1),
    ]);
    assert_eq!(
        App::visible_history_thumbnail_indices(&entries, 0, 1),
        Vec::<usize>::new()
    );
    assert_eq!(
        App::visible_history_thumbnail_indices(&entries, 0, 2),
        vec![1]
    );
    assert_eq!(
        App::visible_history_thumbnail_indices(&entries, 2, 2),
        vec![3]
    );
    assert_eq!(
        App::visible_history_thumbnail_indices(&entries, 2, 3),
        vec![3, 4]
    );
    assert_eq!(
        App::visible_history_thumbnail_indices(&entries, 3, 10),
        vec![3, 4]
    );
    assert_eq!(
        App::visible_history_thumbnail_indices(&entries, 9, 3),
        Vec::<usize>::new()
    );
}

#[test]
fn history_preview_zoom_and_decode_dimensions_are_bounded() {
    assert_eq!(history_preview_decode_dimension(0, 0), 1);
    assert_eq!(history_preview_decode_dimension(1920, 1080), 1920);
    assert_eq!(history_preview_decode_dimension(8000, 100), 4096);
    assert_eq!(history_preview_decode_dimension(100, 8000), 4096);

    assert!((history_preview_zoom_after_steps(1.0, 0) - 1.0).abs() < 1e-6);
    assert!((history_preview_zoom_after_steps(1.0, 1) - 1.25).abs() < 1e-6);
    assert!((history_preview_zoom_after_steps(1.25, -1) - 1.0).abs() < 1e-4);
    assert!((history_preview_zoom_after_steps(1.0, -5) - 1.0).abs() < 1e-6);
    assert!((history_preview_zoom_after_steps(8.0, 5) - 8.0).abs() < 1e-6);
    assert!((history_preview_zoom_after_steps(f32::NAN, 1) - 1.25).abs() < 1e-6);
    assert_eq!(dimple_win::app_ui::history_preview_zoom_percent(1.25), 125);
}

#[test]
fn pin_hotkey_pins_selection_while_editing_and_clipboard_when_idle() {
    assert_eq!(
        pin_hotkey_action(Phase::Idle, false),
        PinHotkeyAction::PinClipboard
    );
    assert_eq!(
        pin_hotkey_action(Phase::Editing, false),
        PinHotkeyAction::PinCapture
    );
    assert_eq!(
        pin_hotkey_action(Phase::Editing, true),
        PinHotkeyAction::Ignore
    );
    assert_eq!(
        pin_hotkey_action(Phase::Capturing, false),
        PinHotkeyAction::Ignore
    );
    assert_eq!(
        pin_hotkey_action(Phase::Selecting, false),
        PinHotkeyAction::Ignore
    );
    assert_eq!(
        pin_hotkey_action(Phase::Selecting, true),
        PinHotkeyAction::PinLiveSelection
    );
    assert_eq!(
        pin_hotkey_action(Phase::Copying, false),
        PinHotkeyAction::Ignore
    );
    assert_eq!(
        pin_hotkey_action(Phase::Saving, false),
        PinHotkeyAction::Ignore
    );
}

#[test]
fn pin_edit_canvas_fits_without_upscaling() {
    assert_eq!(fit_pin_edit_dimensions(800, 600, 1920, 1080), (800, 600));
    assert_eq!(
        fit_pin_edit_dimensions(3840, 2160, 1920, 1080),
        (1920, 1080)
    );
    let (width, height) = fit_pin_edit_dimensions(4000, 2000, 1920, 1080);
    assert_eq!(width, 1920);
    assert_eq!(height, 960);
    assert_eq!(fit_pin_edit_dimensions(1, 1, 0, 0), (1, 1));
}

#[test]
fn pin_edge_hit_test_prioritizes_corners_and_clamps_small_bands() {
    let rect = RectI::new(100, 100, 300, 220);
    assert_eq!(
        hit_test_pin_resize(rect, PointI::new(102, 110), 6),
        Some(SelectionHandle::Left)
    );
    assert_eq!(
        hit_test_pin_resize(rect, PointI::new(102, 102), 6),
        Some(SelectionHandle::TopLeft)
    );
    assert_eq!(
        hit_test_pin_resize(rect, PointI::new(298, 218), 6),
        Some(SelectionHandle::BottomRight)
    );
    assert_eq!(
        hit_test_pin_resize(rect, PointI::new(200, 103), 6),
        Some(SelectionHandle::Top)
    );
    assert_eq!(hit_test_pin_resize(rect, PointI::new(200, 160), 6), None);
    assert_eq!(pin_resize_band(96, RectI::new(0, 0, 8, 8)), 2);
    assert_eq!(hit_test_pin_resize(rect, PointI::new(99, 100), 6), None);
}

#[test]
fn pin_edge_resize_preserves_aspect_anchor_and_bounds() {
    let rect = RectI::new(100, 100, 300, 200);
    let resize = |handle| PinResize {
        handle,
        anchor: pin_resize_anchor(rect, handle),
        start_zoom: 100,
        start_rect: rect,
    };
    assert_eq!(
        pin_resize_target_zoom(resize(SelectionHandle::BottomRight), PointI::new(400, 300)),
        200
    );
    assert_eq!(
        pin_resize_target_zoom(resize(SelectionHandle::BottomRight), PointI::new(400, 250)),
        150
    );
    assert_eq!(
        pin_resize_target_zoom(resize(SelectionHandle::Left), PointI::new(50, 160)),
        125
    );
    assert_eq!(
        pin_resize_target_zoom(
            resize(SelectionHandle::BottomRight),
            PointI::new(1000, 1000)
        ),
        PIN_ZOOM_MAX
    );
    assert_eq!(
        pin_resize_target_zoom(resize(SelectionHandle::BottomRight), PointI::new(100, 100)),
        PIN_ZOOM_MIN
    );
    assert_eq!(
        pin_resize_anchor(rect, SelectionHandle::TopLeft),
        PointI::new(300, 200)
    );
    assert_eq!(
        pin_resize_anchor(rect, SelectionHandle::Right),
        PointI::new(100, 150)
    );
}

#[test]
fn pin_positions_clamp_frame_bounds_and_work_area_selection() {
    let work = RectI::new(100, 50, 900, 650);
    let size = SizeU::new(300, 200);
    assert_eq!(
        clamp_pin_position(PointI::new(0, 0), size, work),
        PointI::new(100, 50)
    );
    assert_eq!(
        clamp_pin_position(PointI::new(1000, 1000), size, work),
        PointI::new(600, 450)
    );
    assert_eq!(
        clamp_pin_position(PointI::new(400, 300), size, work),
        PointI::new(400, 300)
    );
    assert_eq!(
        pin_frame_bounds(PointI::new(400, 300), size, 12),
        RectI::new(388, 288, 712, 512)
    );
    assert_eq!(pin_shadow_padding(96), 12);
    assert_eq!(pin_shadow_padding(144), 18);

    let monitors = vec![
        MonitorInfo {
            device_name: "A".to_owned(),
            bounds: RectI::new(0, 0, 1920, 1080),
            work_area: RectI::new(0, 0, 1920, 1040),
            dpi: 96,
            is_primary: true,
        },
        MonitorInfo {
            device_name: "B".to_owned(),
            bounds: RectI::new(1920, 0, 3840, 1080),
            work_area: RectI::new(1920, 0, 3840, 1040),
            dpi: 144,
            is_primary: false,
        },
    ];
    assert_eq!(
        nearest_pin_work_area(PointI::new(1950, 100), size, &monitors),
        Some(RectI::new(1920, 0, 3840, 1040))
    );
    assert_eq!(
        nearest_pin_work_area(PointI::new(100, 100000), size, &monitors),
        Some(RectI::new(0, 0, 1920, 1040))
    );
    assert_eq!(
        pin_monitor_at(PointI::new(2000, 100), &monitors).map(|monitor| monitor.dpi),
        Some(144)
    );
}

#[test]
fn text_pin_limits_reject_only_overlong_content() {
    assert!(text_pin_limit_error(&"x".repeat(MAX_TEXT_PIN_CHARS)).is_none());
    assert!(text_pin_limit_error(&"x".repeat(MAX_TEXT_PIN_CHARS + 1)).is_some());
    assert!(text_pin_limit_error(&"x\n".repeat(MAX_TEXT_PIN_LINES)).is_none());
    assert!(text_pin_limit_error(&"x\n".repeat(MAX_TEXT_PIN_LINES + 1)).is_some());
    // A tab expands to four display characters, so limits use the same
    // normalized text that the renderer sees.
    assert!(text_pin_limit_error(&"\t".repeat(MAX_TEXT_PIN_CHARS / 4)).is_none());
    assert!(text_pin_limit_error(&"\t".repeat(MAX_TEXT_PIN_CHARS / 4 + 1)).is_some());
}

#[test]
fn tray_tooltip_mentions_pin_hotkey_only_when_configured() {
    assert_eq!(tray_tooltip("Alt+D", None), "Dimple ·Alt+D 截图");
    assert_eq!(
        tray_tooltip("Alt+D", Some("Alt+P")),
        "Dimple ·Alt+D 截图，Alt+P 贴图"
    );
}

#[test]
fn pending_hotkey_conflicts_allow_swapping_before_save() {
    let capture = HotkeyBinding::parse("Alt+D").expect("capture hotkey");
    let pin = HotkeyBinding::parse("Alt+P").expect("pin hotkey");
    let history = HotkeyBinding::parse("Alt+H").expect("history hotkey");
    let pending = |capture: HotkeyBinding,
                   pin: Option<HotkeyBinding>,
                   history: Option<HotkeyBinding>,
                   toggle_main: Option<HotkeyBinding>,
                   close_pins: Option<HotkeyBinding>| {
        [Some(capture), pin, history, toggle_main, close_pins, None]
    };
    let mut pending_capture = capture;
    let mut pending_pin = Some(pin);
    let mut pending_history = Some(history);
    let pending_toggle_main = None;
    let pending_close_pins = None;

    assert!(pending_hotkey_conflict(
        HotkeyField::Capture,
        pin,
        pending(
            pending_capture,
            pending_pin,
            pending_history,
            pending_toggle_main,
            pending_close_pins
        )
    ));
    assert!(pending_hotkey_conflict(
        HotkeyField::Capture,
        history,
        pending(
            pending_capture,
            pending_pin,
            pending_history,
            pending_toggle_main,
            pending_close_pins
        )
    ));
    assert!(pending_hotkey_conflict(
        HotkeyField::Pin,
        history,
        pending(
            pending_capture,
            pending_pin,
            pending_history,
            pending_toggle_main,
            pending_close_pins
        )
    ));
    pending_capture = pin;
    assert!(!pending_hotkey_conflict(
        HotkeyField::Pin,
        capture,
        pending(
            pending_capture,
            pending_pin,
            pending_history,
            pending_toggle_main,
            pending_close_pins
        )
    ));
    pending_pin = Some(capture);

    assert_eq!(pending_capture, pin);
    assert_eq!(pending_pin, Some(capture));
    assert!(!pending_hotkey_conflict(
        HotkeyField::Capture,
        pending_capture,
        pending(
            pending_capture,
            pending_pin,
            pending_history,
            pending_toggle_main,
            pending_close_pins
        )
    ));
    assert!(!pending_hotkey_conflict(
        HotkeyField::Pin,
        capture,
        pending(
            pending_capture,
            pending_pin,
            pending_history,
            pending_toggle_main,
            pending_close_pins
        )
    ));
    assert!(pending_hotkey_conflict(
        HotkeyField::Pin,
        pin,
        pending(
            pending_capture,
            pending_pin,
            pending_history,
            pending_toggle_main,
            pending_close_pins
        )
    ));

    // Rotating all hotkeys must be accepted in any order.
    assert!(pending_hotkey_conflict(
        HotkeyField::History,
        capture,
        pending(
            pending_capture,
            pending_pin,
            pending_history,
            pending_toggle_main,
            pending_close_pins
        )
    ));
    pending_capture = history;
    assert!(!pending_hotkey_conflict(
        HotkeyField::History,
        pin,
        pending(
            pending_capture,
            pending_pin,
            pending_history,
            pending_toggle_main,
            pending_close_pins
        )
    ));
    let toggle_main = HotkeyBinding::parse("Alt+W").expect("toggle-main hotkey");
    let close_pins = HotkeyBinding::parse("Alt+X").expect("close-pins hotkey");
    pending_history = Some(pin);
    assert!(pending_hotkey_conflict(
        HotkeyField::ToggleMain,
        pin,
        pending(
            pending_capture,
            pending_pin,
            pending_history,
            Some(toggle_main),
            Some(close_pins)
        )
    ));
    assert!(pending_hotkey_conflict(
        HotkeyField::ClosePins,
        toggle_main,
        pending(
            pending_capture,
            pending_pin,
            pending_history,
            Some(toggle_main),
            Some(close_pins)
        )
    ));
    assert!(!pending_hotkey_conflict(
        HotkeyField::ClosePins,
        close_pins,
        pending(
            pending_capture,
            pending_pin,
            pending_history,
            Some(toggle_main),
            Some(close_pins)
        )
    ));
    assert_eq!(pending_capture, history);
    assert_eq!(pending_pin, Some(capture));
    assert_eq!(pending_history, Some(pin));
}

#[test]
fn record_copy_history_switch_and_annotation_defaults_follow_config() {
    let dir = test_dir("adr-0053-config-behavior");
    let mut config = crate::AppConfig::default();
    config.record_copy_history = false;
    config.annotation_color = crate::config::ANNOTATION_COLOR_PRESETS[2];
    config.annotation_width = 7;
    let paths = crate::AppPaths {
        data_dir: dir.clone(),
        settings_file: dir.join("settings.json"),
        logs_dir: dir.join("logs"),
        log_file: dir.join("logs").join("dimple.log"),
    };
    let context = AppContext {
        paths,
        config,
        config_source: crate::ConfigSource::Defaults,
        logging_error: None,
        update_failure: None,
        _com: ComApartment::initialize().expect("initialize COM"),
    };
    let mut app = App::new(context).expect("create app");
    assert_eq!(
        app.annotation_color,
        crate::config::ANNOTATION_COLOR_PRESETS[2]
    );
    assert_eq!(app.annotation_width_dip, 7);
    app.record_copy_history(CopyHistoryEntry::text("hello".to_owned(), None));
    assert_eq!(app.history.store.len(), 0);
    app.context.config.record_copy_history = true;
    app.record_copy_history(CopyHistoryEntry::text("hello".to_owned(), None));
    assert_eq!(app.history.store.len(), 1);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn hotkey_conflict_marker_persists_and_reminds_once() {
    let dir = test_dir("adr-0055-hotkey-conflict");
    let paths = crate::AppPaths {
        data_dir: dir.clone(),
        settings_file: dir.join("settings.json"),
        logs_dir: dir.join("logs"),
        log_file: dir.join("logs").join("dimple.log"),
    };
    let context = AppContext {
        paths,
        config: crate::AppConfig::default(),
        config_source: crate::ConfigSource::Defaults,
        logging_error: None,
        update_failure: None,
        _com: ComApartment::initialize().expect("initialize COM"),
    };
    let mut app = App::new(context).expect("create app");
    let binding = HotkeyBinding::parse("Alt+Q").expect("parse hotkey");
    app.record_registration_conflict(
        HotkeyField::History,
        binding,
        "与“截图热键”相同".to_owned(),
        false,
    );
    assert!(app.hotkey_conflict(HotkeyField::History).is_some());
    app.warn_pending_hotkey_conflicts();
    assert!(
        app.hotkey_conflict(HotkeyField::History)
            .is_some_and(|conflict| conflict.reminded)
    );
    let effects = app.take_effects();
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::Alert { title, .. } if title.contains("冲突")))
    );
    app.warn_pending_hotkey_conflicts();
    assert!(app.take_effects().is_empty());
    assert!(app.hotkey_conflict(HotkeyField::History).is_some());
    app.set_hotkey_conflict(HotkeyField::History, None);
    assert!(app.hotkey_conflict(HotkeyField::History).is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "requires an interactive Windows desktop session"]
fn immediate_hotkey_recording_applies_and_defers_conflict_reminder() {
    let dir = test_dir("hotkey-immediate-ui");
    let mut config = crate::AppConfig::default();
    config.hotkeys.capture = "Ctrl+Alt+Shift+F9".to_owned();
    config.hotkeys.pin_clipboard = Some("Ctrl+Alt+Shift+F10".to_owned());
    config.hotkeys.history = Some("Ctrl+Alt+Shift+F11".to_owned());
    config.hotkeys.toggle_main = Some("Ctrl+Alt+Shift+F12".to_owned());
    config.hotkeys.close_pins = None;
    config.check_updates_on_start = false;
    let paths = crate::AppPaths {
        data_dir: dir.clone(),
        settings_file: dir.join("settings.json"),
        logs_dir: dir.join("logs"),
        log_file: dir.join("logs").join("dimple.log"),
    };
    let context = AppContext {
        paths,
        config,
        config_source: crate::ConfigSource::Defaults,
        logging_error: None,
        update_failure: None,
        _com: ComApartment::initialize().expect("initialize COM"),
    };
    let app = Rc::new(RefCell::new(App::new(context).expect("create app")));
    {
        let mut state = app.borrow_mut();
        state.this = Rc::downgrade(&app);
    }
    app.borrow_mut().create_ui(false).expect("create ui");
    let handle = app.borrow().shell.main_handle.expect("main handle");
    let size = handle.client_size().expect("client size");
    let dpi = handle.dpi();
    let _old_capture = app.borrow().hotkeys.capture;
    let new_capture = HotkeyBinding::parse("Ctrl+Alt+Shift+F8").expect("new capture hotkey");
    let old_history = app
        .borrow()
        .hotkeys
        .history
        .expect("initial history hotkey");

    let click = |rect: RectI| {
        let x = rect.left + rect.width() / 2;
        let y = rect.top + rect.height() / 2;
        let mut state = app.borrow_mut();
        for kind in [
            WindowEventKind::MouseDown {
                x,
                y,
                modifiers: KeyModifiers::default(),
            },
            WindowEventKind::MouseUp {
                x,
                y,
                modifiers: KeyModifiers::default(),
            },
        ] {
            state.on_main_event(WindowEvent { handle, kind });
        }
    };
    let press_hotkey = |binding: HotkeyBinding| {
        let modifiers = KeyModifiers {
            control: binding.modifiers() & 0x0002 != 0,
            alt: binding.modifiers() & 0x0001 != 0,
            shift: binding.modifiers() & 0x0004 != 0,
            win: binding.modifiers() & 0x0008 != 0,
        };
        app.borrow_mut().on_main_event(WindowEvent {
            handle,
            kind: WindowEventKind::KeyDown {
                virtual_key: binding.virtual_key(),
                modifiers,
            },
        });
    };

    click(tab_bar_layout(size.width, dpi).hotkey);
    assert_eq!(app.borrow().shell.active_tab, MainTab::Hotkey);
    let layout = hotkey_layout(size.width, size.height, dpi);
    click(layout.hotkey);
    assert!(
        app.borrow()
            .shell
            .settings
            .as_ref()
            .is_some_and(|s| s.recording)
    );
    press_hotkey(new_capture);
    {
        let state = app.borrow();
        let settings = state.shell.settings.as_ref().expect("settings");
        assert!(!settings.recording);
        assert!(state.hotkeys.conflicts.iter().all(Option::is_none));
        assert_eq!(state.hotkeys.capture, new_capture);
        assert!(state.hotkeys.capture_id.is_some());
    }
    let loaded = crate::AppConfig::load(&dir.join("settings.json")).expect("load saved config");
    assert_eq!(loaded.config.hotkeys.capture, "Ctrl+Alt+Shift+F8");

    // Recording a chord already used by another action does not change the
    // active binding; the conflict is reminded once when leaving the page and
    // stays visible while the conflict persists (ADR-0055).
    click(layout.history_hotkey);
    press_hotkey(new_capture);
    {
        let mut state = app.borrow_mut();
        assert!(state.take_effects().is_empty());
        let settings = state.shell.settings.as_ref().expect("settings");
        assert!(!settings.recording);
        assert!(state.hotkey_conflict(HotkeyField::History).is_some());
        assert_eq!(state.hotkeys.history, Some(old_history));
        assert_eq!(state.hotkeys.capture, new_capture);
    }
    click(tab_bar_layout(size.width, dpi).home);
    {
        let mut state = app.borrow_mut();
        assert_eq!(state.shell.active_tab, MainTab::Home);
        assert!(state.hotkey_conflict(HotkeyField::History).is_some());
        let effects = state.take_effects();
        assert!(
            effects.iter().any(
                |effect| matches!(effect, Effect::Alert { title, .. } if title.contains("冲突"))
            )
        );
        // The marker stays and the same reminder is not repeated on every leave.
        state.hotkeys.conflicts.iter().for_each(|conflict| {
            if let Some(conflict) = conflict {
                assert!(conflict.reminded);
            }
        });
    }
    click(tab_bar_layout(size.width, dpi).hotkey);
    {
        let state = app.borrow();
        assert!(state.hotkey_conflict(HotkeyField::History).is_some());
    }
    let loaded = crate::AppConfig::load(&dir.join("settings.json")).expect("load saved config");
    assert_eq!(loaded.config.hotkeys.capture, "Ctrl+Alt+Shift+F8");
    assert_eq!(
        loaded.config.hotkeys.history.as_deref(),
        Some("Ctrl+Alt+Shift+F11")
    );
    app.borrow_mut().shutdown();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "requires an interactive Windows desktop session"]
fn hotkey_conflict_clears_and_rebinds_after_activation_when_chord_is_released() {
    let dir = test_dir("hotkey-conflict-clear");
    let capture_chord = "Ctrl+Alt+Shift+F5";
    let capture = HotkeyBinding::parse(capture_chord).expect("parse capture chord");
    let blocker = Window::create(
        &WindowConfig {
            title: "Dimple hotkey conflict probe",
            bounds: RectI::from_xywh(0, 0, 1, 1),
            kind: WindowKind::Overlay,
            visible: false,
        },
        |_| {},
    )
    .expect("create blocker window");
    capture
        .register(blocker.handle(), 1)
        .expect("blocker should own the chord before startup");

    let mut config = crate::AppConfig::default();
    config.hotkeys.capture = capture_chord.to_owned();
    config.hotkeys.pin_clipboard = Some("Ctrl+Alt+Shift+F6".to_owned());
    config.hotkeys.history = Some("Ctrl+Alt+Shift+F7".to_owned());
    config.hotkeys.toggle_main = Some("Ctrl+Alt+Shift+F8".to_owned());
    config.hotkeys.close_pins = Some("Ctrl+Alt+Shift+F9".to_owned());
    config.hotkeys.open_settings = Some("Ctrl+Alt+Shift+F10".to_owned());
    config.check_updates_on_start = false;
    let paths = crate::AppPaths {
        data_dir: dir.clone(),
        settings_file: dir.join("settings.json"),
        logs_dir: dir.join("logs"),
        log_file: dir.join("logs").join("dimple.log"),
    };
    let context = AppContext {
        paths,
        config,
        config_source: crate::ConfigSource::Defaults,
        logging_error: None,
        update_failure: None,
        _com: ComApartment::initialize().expect("initialize COM"),
    };
    let app = Rc::new(RefCell::new(App::new(context).expect("create app")));
    {
        let mut state = app.borrow_mut();
        state.this = Rc::downgrade(&app);
    }
    app.borrow_mut().create_ui(false).expect("create ui");
    let handle = app.borrow().shell.main_handle.expect("main handle");
    {
        let mut state = app.borrow_mut();
        let conflict = state
            .hotkey_conflict(HotkeyField::Capture)
            .expect("startup should record the capture conflict");
        assert_eq!(conflict.attempted, capture);
        assert!(conflict.reminded);
        assert!(state.hotkeys.capture_id.is_none());
        assert!(
            state
                .hotkey_ids()
                .iter()
                .enumerate()
                .all(|(index, id)| index == HotkeyField::Capture.index() || id.is_some())
        );
        let _ = state.take_effects();
    }

    dimple_win::hotkey::unregister(blocker.handle(), 1).expect("release the external chord");
    {
        let mut state = app.borrow_mut();
        // The main window activation handler re-probes persistent conflicts.
        state.on_main_event(WindowEvent {
            handle,
            kind: WindowEventKind::Activated { active: true },
        });
        assert!(
            state.hotkey_conflict(HotkeyField::Capture).is_none(),
            "conflict marker should clear after the chord is released"
        );
        assert!(
            state.hotkeys.capture_id.is_some(),
            "released chord should be registered again"
        );
        let _ = state.take_effects();
    }
    assert!(
        capture.register(blocker.handle(), 2).is_err(),
        "the rebound chord must now be owned by the app"
    );
    app.borrow_mut().shutdown();
    drop(app);
    drop(blocker);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn copy_history_replace_updates_bytes_and_key() {
    let mut history = CopyHistory::default();
    history.record(CopyHistoryEntry::text("first".to_owned(), None));
    history.record(CopyHistoryEntry::text("second".to_owned(), None));
    assert_eq!(history.entries.len(), 2);
    let old_bytes = history.entries[0].stored_bytes();
    let replacement = CopyHistoryEntry::text("edited second text".to_owned(), None);
    let new_bytes = replacement.stored_bytes();
    let before = history.bytes;
    assert!(history.replace(0, replacement));
    assert_eq!(history.entries.len(), 2);
    assert_eq!(history.bytes, before - old_bytes + new_bytes);
    assert_eq!(
        history.entries[0].key(),
        history_text_key("edited second text")
    );

    assert!(!history.replace(9, CopyHistoryEntry::text("x".to_owned(), None)));
}

#[test]
fn history_save_as_menu_is_available_only_for_images() {
    let (mut app, dir) = app_for_update_test("history-save-as-menu");
    app.history.visible = true;
    let text = CopyHistoryEntry::text("plain".to_owned(), None);
    let text_key = text.key();
    app.history.store.record(text);
    let image = history_image(1, 1);
    let image_key = image.key();
    app.history.store.record(image);

    let image_availability = app
        .history_menu_state(&image_key)
        .expect("image menu availability");
    assert!(image_availability.is_image);
    assert!(image_availability.allow_save_as);
    let text_availability = app
        .history_menu_state(&text_key)
        .expect("text menu availability");
    assert!(!text_availability.is_image);
    assert!(!text_availability.allow_save_as);

    app.queue_history_save_dialog(text_key);
    assert!(app.take_effects().is_empty());
    app.queue_history_save_dialog(image_key.clone());
    assert!(matches!(
        app.take_effects().as_slice(),
        [Effect::HistorySaveDialog { key }] if *key == image_key
    ));
    app.history.visible = false;
    app.queue_history_save_dialog(image_key);
    assert!(app.take_effects().is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tray_click_toggles_main_popup_and_suppresses_dismiss_click_reopen() {
    let now = std::time::Instant::now();
    let recently = now
        .checked_sub(std::time::Duration::from_millis(100))
        .expect("recent instant");
    let long_ago = now
        .checked_sub(std::time::Duration::from_millis(500))
        .expect("earlier instant");
    assert_eq!(
        tray_main_action(now, None, false, None),
        TrayMainAction::Show
    );
    assert_eq!(
        tray_main_action(now, None, true, None),
        TrayMainAction::Hide
    );
    // Repeated Shell_NotifyIcon flavors for one physical click are collapsed.
    assert_eq!(
        tray_main_action(now, Some(recently), false, None),
        TrayMainAction::IgnoreDebounce
    );
    // Clicking the tray while open dismisses the popup first; the immediately
    // following tray callback must keep it closed instead of reopening it.
    assert_eq!(
        tray_main_action(now, None, false, Some(recently)),
        TrayMainAction::SuppressDismiss
    );
    assert_eq!(
        tray_main_action(now, Some(long_ago), false, Some(long_ago)),
        TrayMainAction::Show
    );
}

#[test]
fn main_popup_hides_on_real_deactivation_but_not_initial_inactive() {
    let (mut app, dir) = app_for_update_test("main-popup-deactivation");
    app.shell.main_visible = true;
    app.shell.main_activated = false;
    app.on_main_deactivated();
    assert!(app.shell.main_visible);
    assert!(app.shell.main_dismissed_at.is_none());

    app.shell.main_activated = true;
    app.on_main_deactivated();
    assert!(!app.shell.main_visible);
    assert!(!app.shell.main_activated);
    assert!(app.shell.main_dismissed_at.is_some());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn compact_clipboard_hides_on_deactivation_but_full_overlay_stays() {
    let (mut app, dir) = app_for_update_test("compact-deactivation-hide");
    app.history.visible = true;
    app.history.compact = true;

    // The initial inactive activation while showing a window is not a dismiss.
    app.on_history_deactivated();
    assert!(app.history.visible);
    assert!(app.history.compact);

    app.history.activated = true;
    app.history.clear_confirm = true;
    app.on_history_deactivated();
    assert!(!app.history.visible);
    assert!(!app.history.activated);
    assert!(!app.history.clear_confirm);

    app.history.visible = true;
    app.history.compact = false;
    app.history.activated = true;
    app.history.clear_confirm = true;
    app.on_history_deactivated();
    assert!(app.history.visible);
    assert!(!app.history.activated);
    assert!(!app.history.clear_confirm);

    let _ = fs::remove_dir_all(&dir);
}

fn app_for_update_test(name: &str) -> (App, PathBuf) {
    let dir = test_dir(name);
    let paths = crate::AppPaths {
        data_dir: dir.clone(),
        settings_file: dir.join("settings.json"),
        logs_dir: dir.join("logs"),
        log_file: dir.join("logs").join("dimple.log"),
    };
    let context = AppContext {
        paths,
        config: crate::AppConfig::default(),
        config_source: crate::ConfigSource::Defaults,
        logging_error: None,
        update_failure: None,
        _com: ComApartment::initialize().expect("initialize COM"),
    };
    (App::new(context).expect("create app"), dir)
}

fn release_info(version: &str) -> ReleaseInfo {
    ReleaseInfo {
        version: version.to_owned(),
        zip_url: "https://example.test/dimple.zip".to_owned(),
        sha256_url: "https://example.test/dimple.zip.sha256".to_owned(),
    }
}

#[test]
fn grouped_app_state_starts_with_the_documented_defaults() {
    let (app, dir) = app_for_update_test("substate-defaults");

    assert_eq!(app.shell.active_tab, MainTab::Home);
    assert!(!app.shell.main_visible);
    assert!(app.shell.settings.is_none());
    assert_eq!(app.hotkeys.capture, HotkeyBinding::default());
    assert!(app.hotkeys.conflicts.iter().all(Option::is_none));
    assert!(!app.update.busy);
    assert!(app.update.available.is_none());
    assert!(app.update.prepared.is_none());
    assert!(app.pin_ui.pins.is_empty());
    assert_eq!(app.pin_ui.next_id, 1);
    assert!(app.history.store.is_empty());
    assert_eq!(app.history.preview_zoom, 1.0);
    assert!(!app.history.visible);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn update_action_label_reports_progress_and_short_install_texts() {
    let (mut app, dir) = app_for_update_test("update-label-states");
    assert_eq!(app.update_action_label(), "检查更新");

    app.update.available = Some(release_info("0.2.0"));
    assert_eq!(app.update_action_label(), "下载 v0.2.0");

    app.update.busy = true;
    app.update.downloading = true;
    assert_eq!(app.update_action_label(), "下载中…");
    app.update.downloaded = 32;
    app.update.download_total = Some(64);
    assert_eq!(app.update_action_label(), "下载 50%");
    app.update.downloaded = 65;
    assert_eq!(app.update_action_label(), "下载 100%");

    app.update.downloading = false;
    assert_eq!(app.update_action_label(), "检查中…");
    app.update.busy = false;
    app.update.prepared = Some(PreparedUpdate {
        version: "0.2.0".to_owned(),
        zip: dir.join("dimple-0.2.0-windows-x64.zip"),
        sha256_file: dir.join("dimple-0.2.0-windows-x64.zip.sha256"),
    });
    assert_eq!(app.update_action_label(), "安装 v0.2.0");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn update_progress_updates_label_and_keeps_the_task_in_flight() {
    let (mut app, dir) = app_for_update_test("update-progress");
    app.update.available = Some(release_info("0.2.0"));
    app.update.busy = true;
    app.update.downloading = true;
    app.shell.settings = Some(app.build_settings_ui());
    let (sender, receiver) = std::sync::mpsc::channel();
    app.update.pending = Some(receiver);

    sender
        .send(UpdateOutcome::DownloadProgress {
            downloaded: 50,
            total: Some(200),
        })
        .expect("queue update progress");
    app.on_update_ready();
    assert!(app.update.busy);
    assert!(app.update.downloading);
    assert!(app.update.pending.is_some());
    assert_eq!(app.update.downloaded, 50);
    assert_eq!(app.update.download_total, Some(200));
    assert_eq!(app.update_action_label(), "下载 25%");
    assert_eq!(
        app.shell
            .settings
            .as_ref()
            .expect("settings ui")
            .update_label,
        "下载 25%"
    );
    assert!(app.take_effects().is_empty());

    sender
        .send(UpdateOutcome::DownloadProgress {
            downloaded: 0,
            total: None,
        })
        .expect("queue unknown-length progress");
    app.on_update_ready();
    assert_eq!(app.update_action_label(), "下载中…");
    assert_eq!(app.update.downloaded, 0);
    assert_eq!(app.update.download_total, None);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn idle_update_download_asks_for_confirmation_instead_of_installing() {
    let (mut app, dir) = app_for_update_test("update-confirm");
    app.update.available = Some(release_info("0.2.0"));
    app.update.busy = true;
    app.update.downloading = true;
    app.update.downloaded = 200;
    app.update.download_total = Some(200);
    app.shell.settings = Some(app.build_settings_ui());
    let (sender, receiver) = std::sync::mpsc::channel();
    sender
        .send(UpdateOutcome::Download(Ok((
            dir.join("dimple-0.2.0-windows-x64.zip"),
            dir.join("dimple-0.2.0-windows-x64.zip.sha256"),
        ))))
        .expect("queue completed download");
    app.update.pending = Some(receiver);

    app.on_update_ready();

    assert!(!app.exiting, "download completion must not exit the app");
    assert!(!app.update.busy);
    assert!(!app.update.downloading);
    assert!(app.update.prepared.is_some());
    assert_eq!(app.context.config.pending_update, None);
    assert_eq!(app.update_action_label(), "安装 v0.2.0");
    assert_eq!(
        app.shell
            .settings
            .as_ref()
            .expect("settings ui")
            .update_label,
        "安装 v0.2.0"
    );
    let effects = app.take_effects();
    assert!(effects.iter().any(
        |effect| matches!(effect, Effect::ConfirmUpdateInstall { version } if version == "0.2.0")
    ));
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Alert { .. }))
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn stale_or_non_idle_update_confirmation_never_starts_installation() {
    let (mut app, dir) = app_for_update_test("update-confirm-guard");
    app.update.prepared = Some(PreparedUpdate {
        version: "0.2.0".to_owned(),
        zip: dir.join("dimple-0.2.0-windows-x64.zip"),
        sha256_file: dir.join("dimple-0.2.0-windows-x64.zip.sha256"),
    });

    app.accept_update_install("0.2.1");
    assert!(app.update.prepared.is_some());
    assert!(!app.exiting);
    assert!(app.take_effects().is_empty());

    app.phase = Phase::Editing;
    app.accept_update_install("0.2.0");
    assert!(app.update.prepared.is_some());
    assert!(!app.exiting);
    let effects = app.take_effects();
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::Alert { message, .. }
            if message.contains("请先结束当前截图")))
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn update_download_while_editing_defers_install_and_keeps_prepared() {
    let (mut app, dir) = app_for_update_test("update-deferred");
    app.phase = Phase::Editing;
    app.update.available = Some(release_info("0.2.0"));
    app.update.busy = true;
    app.shell.settings = Some(app.build_settings_ui());
    let (sender, receiver) = std::sync::mpsc::channel();
    sender
        .send(UpdateOutcome::Download(Ok((
            PathBuf::from("dimple.zip"),
            PathBuf::from("dimple.zip.sha256"),
        ))))
        .expect("queue download outcome");
    app.update.pending = Some(receiver);

    app.on_update_ready();
    assert!(!app.exiting);
    assert_eq!(app.phase, Phase::Editing);
    assert!(!app.update.busy);
    assert!(
        app.update
            .prepared
            .as_ref()
            .is_some_and(|prepared| prepared.version == "0.2.0")
    );
    assert_eq!(app.update_action_label(), "安装 v0.2.0");
    assert_eq!(
        app.shell
            .settings
            .as_ref()
            .expect("settings ui")
            .update_label,
        "安装 v0.2.0"
    );
    let effects = app.take_effects();
    assert!(effects.iter().any(
        |effect| matches!(effect, Effect::Alert { title, message, .. }
            if title == "Dimple 更新" && message.contains("已下载"))
    ));
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::ConfirmUpdateInstall { .. }))
    );

    // Triggering the install action during a session keeps the prepared update.
    app.on_update_action();
    assert!(!app.exiting);
    assert!(app.update.prepared.is_some());
    let effects = app.take_effects();
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::Alert { message, .. }
            if message.contains("请先结束当前截图")))
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn background_task_completion_is_consumed_while_modal_scope_is_active() {
    let (mut app, dir) = app_for_update_test("modal-completion");
    app.message_token = 0x0BAD_CAFE;
    app.phase = Phase::Editing;
    app.update.available = Some(release_info("0.2.0"));
    app.update.busy = true;
    app.shell.settings = Some(app.build_settings_ui());
    let (sender, receiver) = std::sync::mpsc::channel();
    sender
        .send(UpdateOutcome::Download(Ok((
            PathBuf::from("dimple.zip"),
            PathBuf::from("dimple.zip.sha256"),
        ))))
        .expect("queue download outcome");
    app.update.pending = Some(receiver);

    let _modal = dimple_win::window::ModalScope::enter();
    app.on_app_message(MSG_UPDATE_READY, app.message_token, 0);

    assert!(
        app.update.pending.is_none(),
        "completion should be consumed"
    );
    assert!(!app.update.busy, "button must not stay in the busy state");
    assert_eq!(app.phase, Phase::Editing);
    assert!(
        app.update
            .prepared
            .as_ref()
            .is_some_and(|prepared| prepared.version == "0.2.0")
    );
    assert_eq!(app.update_action_label(), "安装 v0.2.0");
    assert_eq!(
        app.shell
            .settings
            .as_ref()
            .expect("settings ui")
            .update_label,
        "安装 v0.2.0"
    );
    let effects = app.take_effects();
    assert!(effects.iter().any(
        |effect| matches!(effect, Effect::Alert { title, message, .. }
            if title == "Dimple 更新" && message.contains("已下载"))
    ));
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::ConfirmUpdateInstall { .. }))
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn update_spawn_failure_rolls_back_pending_state() {
    let (mut app, dir) = app_for_update_test("update-spawn-failure");
    let prepared = PreparedUpdate {
        version: "0.2.0".to_owned(),
        zip: dir.join("dimple-0.2.0-windows-x64.zip"),
        sha256_file: dir.join("dimple-0.2.0-windows-x64.zip.sha256"),
    };
    app.install_prepared_update_with(prepared, |_, _, _, _| {
        Err("injected spawn failure".to_owned())
    });
    assert!(!app.exiting);
    assert!(
        app.update
            .prepared
            .as_ref()
            .is_some_and(|prepared| prepared.version == "0.2.0")
    );
    assert_eq!(app.context.config.pending_update, None);
    let loaded = crate::AppConfig::load(&dir.join("settings.json")).expect("load settings");
    assert_eq!(loaded.config.pending_update, None);
    let effects = app.take_effects();
    assert!(effects.iter().any(
        |effect| matches!(effect, Effect::Alert { title, message, .. }
            if title == "Dimple 更新" && message.contains("injected spawn failure"))
    ));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn update_download_failure_reports_and_clears_busy() {
    let (mut app, dir) = app_for_update_test("update-download-fail");
    app.phase = Phase::Editing;
    app.update.available = Some(release_info("0.2.0"));
    app.update.busy = true;
    app.update.downloading = true;
    app.update.downloaded = 128;
    app.update.download_total = Some(200);
    let (sender, receiver) = std::sync::mpsc::channel();
    sender
        .send(UpdateOutcome::Download(Err("网络中断".to_owned())))
        .expect("queue failed download outcome");
    app.update.pending = Some(receiver);
    app.on_update_ready();
    assert!(!app.exiting);
    assert_eq!(app.phase, Phase::Editing);
    assert!(!app.update.busy);
    assert!(!app.update.downloading);
    assert_eq!(app.update.downloaded, 0);
    assert_eq!(app.update.download_total, None);
    assert_eq!(app.update_action_label(), "下载 v0.2.0");
    assert!(app.update.prepared.is_none());
    assert!(app.update.available.is_some());
    let effects = app.take_effects();
    assert!(effects.iter().any(
        |effect| matches!(effect, Effect::Alert { title, message, .. }
            if title == "Dimple 更新" && message.contains("下载更新失败") && message.contains("网络中断"))
    ));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn invalid_wake_token_does_not_mutate_pending_tasks() {
    let (mut app, dir) = app_for_update_test("wake-token");
    app.message_token = 0x1234_5678;
    app.update.busy = true;
    app.update.downloading = true;
    app.update.downloaded = 50;
    app.update.download_total = Some(100);
    let (_update_sender, update_receiver) = std::sync::mpsc::channel();
    app.update.pending = Some(update_receiver);
    app.phase = Phase::Copying;
    let (_copy_sender, copy_receiver) = std::sync::mpsc::channel();
    app.pending_copy = Some(copy_receiver);

    app.on_app_message(MSG_UPDATE_READY, 0xDEAD_BEEF, 0);
    app.on_app_message(MSG_COPY_READY, 0xDEAD_BEEF, 0);
    app.on_app_message(0x8000 + 999, 0, 0);
    assert!(app.update.pending.is_some());
    assert!(app.update.busy);
    assert!(app.update.downloading);
    assert_eq!(app.update.downloaded, 50);
    assert_eq!(app.update.download_total, Some(100));
    assert!(app.pending_copy.is_some());
    assert_eq!(app.phase, Phase::Copying);
    assert!(app.take_effects().is_empty());

    // Sentinel: an unknown forwarded command is ignored without touching state.
    app.on_forwarded_command(999);
    assert_eq!(app.phase, Phase::Copying);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn central_worker_message_decoder_validates_every_token_shape() {
    let token = 0x1234_5678usize;
    let wparam_messages = [
        MSG_CAPTURE_READY,
        MSG_COPY_READY,
        MSG_SAVE_READY,
        MSG_PIN_CLIPBOARD_READY,
        MSG_PIN_COPY_READY,
        MSG_PIN_SAVE_READY,
        MSG_UPDATE_READY,
        MSG_WINDOW_REFINED,
        MSG_HISTORY_PREVIEW_READY,
        MSG_HISTORY_THUMBNAIL_READY,
        MSG_HISTORY_BACKDROP_READY,
        MSG_PIN_ZOOM_READY,
        MSG_HISTORY_COPY_READY,
        MSG_CLIPBOARD_HISTORY_READY,
        MSG_HISTORY_ANCHOR_READY,
    ];
    for message in wparam_messages {
        assert!(decode_app_message(message, token, 0, token).is_ok());
        assert!(decode_app_message(message, token.wrapping_add(1), 0, token).is_err());
    }
    for message in [
        dimple_win::text_input::MSG_TEXT_COMMIT,
        dimple_win::text_input::MSG_TEXT_CANCEL,
    ] {
        assert!(decode_app_message(message, 0, token as isize, token).is_ok());
        assert!(decode_app_message(message, 0, token as isize + 1, token).is_err());
    }

    let moved_wparam = (token << 32) | 42usize;
    assert_eq!(
        decode_app_message(
            dimple_win::text_input::MSG_TEXT_MOVED,
            moved_wparam,
            -7,
            token
        ),
        Ok(Some(AppMessage::TextMoved { x: 42, y: -7 }))
    );
    assert!(
        decode_app_message(
            dimple_win::text_input::MSG_TEXT_MOVED,
            ((token.wrapping_add(1)) << 32) | 42usize,
            -7,
            token
        )
        .is_err()
    );
    assert_eq!(decode_app_message(0x8000 + 999, 0, 0, token), Ok(None));
}

#[test]
fn update_worker_spawn_failure_clears_busy_state_and_reports() {
    let (mut app, dir) = app_for_update_test("update-spawn-failure");
    app.update.available = Some(release_info("0.2.0"));
    app.update.busy = true;
    app.shell.settings = Some(app.build_settings_ui());
    let (_sender, receiver) = std::sync::mpsc::channel();
    app.update.pending = Some(receiver);

    app.fail_update_spawn("检查更新", "无法创建工作线程".to_owned());

    assert!(!app.update.busy);
    assert!(app.update.pending.is_none());
    assert_eq!(app.update_action_label(), "下载 v0.2.0");
    assert_eq!(
        app.shell
            .settings
            .as_ref()
            .expect("settings ui")
            .update_label,
        "下载 v0.2.0"
    );
    let effects = app.take_effects();
    assert!(effects.iter().any(
        |effect| matches!(effect, Effect::Alert { title, message, .. }
            if title == "Dimple 更新"
                && message.contains("检查更新失败")
                && message.contains("无法创建工作线程"))
    ));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn update_check_hides_previously_installed_version() {
    let (mut app, dir) = app_for_update_test("update-confirmed");
    app.context.config.updated_to = Some("0.2.0".to_owned());
    app.update.busy = true;
    let (sender, receiver) = std::sync::mpsc::channel();
    sender
        .send(UpdateOutcome::Check(Ok(Some(release_info("0.2.0")))))
        .expect("queue check outcome");
    app.update.pending = Some(receiver);
    app.on_update_ready();
    assert!(app.update.available.is_none());
    assert!(!app.update.busy);
    let effects = app.take_effects();
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::Alert { message, .. }
            if message.contains("已是最新版本")))
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn overlay_paint_recovery_policy_retries_once_then_fails() {
    assert_eq!(
        overlay_paint_action(true, 0),
        OverlayPaintAction::RetryAfterRebuild
    );
    assert_eq!(
        overlay_paint_action(true, 1),
        OverlayPaintAction::FailDeviceLost
    );
    assert_eq!(overlay_paint_action(false, 0), OverlayPaintAction::ShowHint);
}

#[test]
fn rebuild_gpu_after_loss_replaces_device_context_and_failure_reports() {
    let (mut app, dir) = app_for_update_test("gpu-rebuild");
    app.gpu = None;
    app.capture = None;
    app.rebuild_gpu_after_loss()
        .expect("rebuild GPU context after device loss");
    assert!(app.gpu.is_some());
    app.gpu = None;

    app.fail_capture_for_graphics_loss("injected device loss");
    assert_eq!(app.phase, Phase::Idle);
    assert!(app.capture.is_none());
    let effects = app.take_effects();
    assert!(effects.iter().any(
        |effect| matches!(effect, Effect::Alert { title, message, .. }
            if title == "Dimple 截图" && message.contains("图形设备丢失且无法恢复"))
    ));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn startup_notices_surface_config_degradation_and_update_failure() {
    let dir = test_dir("startup-notices");
    let paths = crate::AppPaths {
        data_dir: dir.clone(),
        settings_file: dir.join("settings.json"),
        logs_dir: dir.join("logs"),
        log_file: dir.join("logs").join("dimple.log"),
    };
    let context = AppContext {
        paths,
        config: crate::AppConfig::default(),
        config_source: crate::ConfigSource::Unsupported { found: 7 },
        logging_error: None,
        update_failure: Some("上次更新未完成（拒绝访问）；当前仍运行 v0.1.9。".to_owned()),
        _com: ComApartment::initialize().expect("initialize COM"),
    };
    let notices = startup_notices(&context);
    assert_eq!(notices.len(), 2);
    assert!(notices[0].contains("schema_version 7"));
    assert!(notices[1].contains("上次更新未完成"));

    let quiet = AppContext {
        paths: crate::AppPaths {
            data_dir: dir.clone(),
            settings_file: dir.join("settings.json"),
            logs_dir: dir.join("logs"),
            log_file: dir.join("logs").join("dimple.log"),
        },
        config: crate::AppConfig::default(),
        config_source: crate::ConfigSource::Loaded,
        logging_error: None,
        update_failure: None,
        _com: ComApartment::initialize().expect("initialize COM"),
    };
    assert!(startup_notices(&quiet).is_empty());
    let _ = fs::remove_dir_all(&dir);
}

/// Builds an App with one hidden real overlay window, a CPU frame and a GPU
/// context for desktop-dependent recovery and topology tests.
fn app_with_hidden_overlay(name: &str, phase: Phase) -> (App, PathBuf) {
    let (mut app, dir) = app_for_update_test(name);
    let bounds = RectI::from_xywh(0, 0, 64, 64);
    let frame = Bitmap::new(64, 64).expect("test frame");
    let window = Window::create(
        &WindowConfig {
            title: "Dimple test overlay",
            bounds,
            kind: WindowKind::Overlay,
            visible: false,
        },
        |_| {},
    )
    .expect("create hidden overlay window");
    let handle = window.handle();
    let slot = OverlaySlot {
        _window: window,
        handle,
        bounds,
        work_area: bounds,
        dpi: 96,
        frame,
        renderer: None,
    };
    app.capture = Some(CaptureState {
        toolbar: None,
        capture_id: 1,
        slots: vec![slot],
        selection: Some(RectI::new(0, 0, 32, 32)),
        anchor: None,
        active_monitor: Some(0),
        windows: Vec::new(),
        refinements: std::collections::HashMap::new(),
        preview: None,
        preview_monitor: None,
        press_region: None,
        drag_started: false,
        selection_gesture_cancelled: false,
        drag_threshold: PointI::new(4, 4),
        cursor: None,
        cursor_monitor: None,
        loupe_color_format: LoupeColorFormat::Rgb,
        loupe_zoom: 8.0,
        loupe_offset: PointI::new(0, 0),
        hint: String::new(),
        document: Document::default(),
        mosaics_revision: 0,
        selected_annotation: None,
        annotation_adjust: None,
        style_edit_origin: None,
        draft: None,
        shape_anchor: None,
        line_angle_lock: None,
        mosaic_source: None,
        adjust: None,
        style_panel: None,
    });
    app.phase = phase;
    app.gpu = Some(GpuContext::new().expect("create GPU context"));
    (app, dir)
}

#[test]
#[ignore = "requires an interactive Windows desktop and D3D11/DXGI"]
fn overlay_rebuild_discards_renderers_and_repaints_from_cpu_frame() {
    let (mut app, dir) = app_with_hidden_overlay("overlay-gpu-rebuild", Phase::Selecting);
    app.paint_overlay_with_recovery(0);
    assert!(
        app.capture
            .as_ref()
            .and_then(|capture| capture.slots[0].renderer.as_ref())
            .is_some(),
        "first paint should create an overlay renderer"
    );

    app.rebuild_gpu_after_loss().expect("rebuild GPU context");
    assert!(
        app.capture
            .as_ref()
            .and_then(|capture| capture.slots[0].renderer.as_ref())
            .is_none(),
        "rebuild must drop renderers tied to the lost device"
    );

    app.paint_overlay_with_recovery(0);
    assert!(
        app.capture
            .as_ref()
            .and_then(|capture| capture.slots[0].renderer.as_ref())
            .is_some(),
        "repaint after rebuild should recreate the renderer lazily"
    );
    assert_eq!(app.phase, Phase::Selecting);
    app.finish_capture("测试结束");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "requires an interactive Windows desktop session"]
fn display_or_dpi_change_during_copy_or_save_clears_real_capture() {
    for (phase, kind) in [
        (Phase::Copying, WindowEventKind::DisplayChanged),
        (Phase::Saving, WindowEventKind::DisplayChanged),
        (Phase::Saving, WindowEventKind::DpiChanged { dpi: 120 }),
    ] {
        let (mut app, dir) = app_with_hidden_overlay("overlay-topology", phase);
        let handle = app.capture.as_ref().expect("capture").slots[0].handle;
        app.on_overlay_event(WindowEvent { handle, kind });
        assert_eq!(app.phase, Phase::Idle);
        assert!(app.capture.is_none());
        app.on_save_ready();
        app.return_to_editing();
        app.on_copy_ready();
        assert_eq!(
            app.phase,
            Phase::Idle,
            "late completions must not revive editing"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
#[ignore = "requires an interactive Windows desktop and D3D11/DXGI"]
fn mosaic_sync_never_bakes_upper_layers_and_refreshes_on_lower_edits() {
    let (mut app, dir) = app_with_hidden_overlay("mosaic-sync", Phase::Editing);
    let white = || Bitmap::from_bgra8(16, 16, [255u8; 4].repeat(256)).expect("white base");
    let bounds = RectI::new(0, 0, 16, 16);
    {
        let capture = app.capture.as_mut().expect("capture");
        capture.slots[0].frame = white();
        capture.selection = Some(bounds);
        capture.active_monitor = Some(0);
    }

    let highlight = Annotation::highlight(
        vec![PointI::new(0, 4), PointI::new(16, 4)],
        AnnotationStyle::new(0x8000_FF00, 8),
    );
    let mut document = Document::default();
    document.commit(Annotation::mosaic(bounds, 8, vec![0; 4]));
    document.commit(highlight.clone());
    app.capture.as_mut().expect("capture").document = document;
    app.sync_mosaics().expect("sync initial mosaic");
    let blocks = match &app.capture.as_ref().expect("capture").document.items[0].shape {
        AnnotationShape::Mosaic { blocks, .. } => blocks.clone(),
        other => panic!("expected mosaic, got {other:?}"),
    };
    assert_eq!(
        blocks,
        vec![0xFFFF_FFFF; 4],
        "mosaic samples lower base only"
    );

    let with_upper = app.final_image().expect("final with upper highlight");
    let gpu = app.gpu.as_ref().expect("gpu");
    let reference_upper =
        rasterize_annotations(gpu, &white(), std::slice::from_ref(&highlight)).expect("ref upper");
    assert_eq!(with_upper.rgb(8, 4), reference_upper.rgb(8, 4));

    // Removing the upper highlight must not leave its color baked in the mosaic.
    app.capture
        .as_mut()
        .expect("capture")
        .document
        .remove(1)
        .expect("remove upper");
    app.sync_mosaics().expect("sync after upper removal");
    let removed = app.final_image().expect("final after removal");
    assert_eq!(removed.rgb(8, 4), Some([255, 255, 255]));

    // Undo restores the exact previous composite.
    app.capture.as_mut().expect("capture").document.undo();
    app.sync_mosaics().expect("sync after undo");
    let restored = app.final_image().expect("final after undo");
    assert_eq!(restored.rgb(8, 4), with_upper.rgb(8, 4));

    // Moving the upper highlight moves its color without changing the mosaic.
    let moved = Annotation::highlight(
        vec![PointI::new(0, 12), PointI::new(16, 12)],
        AnnotationStyle::new(0x8000_FF00, 8),
    );
    app.capture
        .as_mut()
        .expect("capture")
        .document
        .replace(1, moved);
    app.sync_mosaics().expect("sync after upper move");
    let moved_image = app.final_image().expect("final after upper move");
    assert_eq!(moved_image.rgb(8, 4), Some([255, 255, 255]));
    assert_ne!(moved_image.rgb(8, 12), Some([255, 255, 255]));

    // Editing a lower layer invalidates and refreshes the mosaic above it.
    let red = Annotation::highlight(
        vec![PointI::new(0, 4), PointI::new(16, 4)],
        AnnotationStyle::new(0x80FF_0000, 8),
    );
    let green = Annotation::highlight(
        vec![PointI::new(0, 4), PointI::new(16, 4)],
        AnnotationStyle::new(0x8000_FF00, 8),
    );
    let mut lower_document = Document::default();
    lower_document.commit(red.clone());
    lower_document.commit(Annotation::mosaic(bounds, 8, vec![0xFFFF_FFFF; 4]));
    {
        let capture = app.capture.as_mut().expect("capture");
        capture.document = lower_document;
        capture.mosaics_revision = 0;
    }
    app.sync_mosaics().expect("sync lower red");
    let red_final = app.final_image().expect("final lower red");
    let red_reference = {
        let gpu = app.gpu.as_ref().expect("gpu");
        rasterize_annotations(gpu, &white(), std::slice::from_ref(&red)).expect("ref red")
    };
    assert_eq!(red_final.rgb(8, 4), red_reference.rgb(8, 4));

    app.capture
        .as_mut()
        .expect("capture")
        .document
        .replace(0, green.clone());
    app.sync_mosaics().expect("sync lower green");
    let green_final = app.final_image().expect("final lower green");
    let green_reference = {
        let gpu = app.gpu.as_ref().expect("gpu");
        rasterize_annotations(gpu, &white(), std::slice::from_ref(&green)).expect("ref green")
    };
    assert_eq!(green_final.rgb(8, 4), green_reference.rgb(8, 4));
    assert_ne!(red_final.rgb(8, 4), green_final.rgb(8, 4));

    // The mosaic blocks themselves now match the resampled lower layer.
    let sampled_green = sample_mosaic_blocks(&green_reference, bounds, 8);
    let blocks = match &app.capture.as_ref().expect("capture").document.items[1].shape {
        AnnotationShape::Mosaic { blocks, .. } => blocks.clone(),
        other => panic!("expected mosaic, got {other:?}"),
    };
    assert_eq!(blocks, sampled_green);

    app.finish_capture("测试结束");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn display_change_cancels_copying_and_saving_without_returning_to_editing() {
    for phase in [
        Phase::Selecting,
        Phase::Editing,
        Phase::Copying,
        Phase::Saving,
    ] {
        let (mut app, dir) = app_for_update_test("display-change");
        app.phase = phase;
        app.on_session_display_changed();
        assert_eq!(app.phase, Phase::Idle);
        assert!(app.capture.is_none());
        assert!(app.pending_save.is_none());
        assert!(app.pending_copy.is_none());
        // Late task completions after the topology change must not revive editing.
        app.on_save_ready();
        app.return_to_editing();
        app.on_copy_ready();
        assert_eq!(app.phase, Phase::Idle);
        let _ = fs::remove_dir_all(&dir);
    }

    let (mut app, dir) = app_for_update_test("display-change-idle");
    app.phase = Phase::Idle;
    app.on_session_display_changed();
    assert_eq!(app.phase, Phase::Idle);
    assert!(app.take_effects().is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "requires an interactive Windows desktop and D3D11/DXGI"]
fn overlay_draw_error_closes_draw_scope_and_keeps_renderer_usable() {
    let (mut app, dir) = app_with_hidden_overlay("overlay-draw-error", Phase::Selecting);
    let broken = Annotation::text(
        PointI::new(0, 0),
        "W".repeat(2000),
        18,
        dimple_core::TextExtent::new(10, 10),
        AnnotationStyle::new(0xFF00_0000, 1),
    );
    app.capture
        .as_mut()
        .expect("capture")
        .document
        .commit(broken);
    app.paint_overlay_with_recovery(0);
    assert_eq!(app.phase, Phase::Selecting);
    let capture = app.capture.as_ref().expect("capture");
    assert!(
        capture.slots[0].renderer.is_some(),
        "renderer should remain created after a draw error"
    );
    assert!(
        capture.hint.contains("遮罩绘制失败"),
        "unexpected hint: {}",
        capture.hint
    );

    app.capture.as_mut().expect("capture").document = Document::default();
    app.paint_overlay_with_recovery(0);
    assert_eq!(app.phase, Phase::Selecting);
    assert!(
        app.capture.as_ref().expect("capture").slots[0]
            .renderer
            .is_some()
    );
    let effects = app.take_effects();
    assert!(!effects.iter().any(
        |effect| matches!(effect, Effect::Alert { message, .. } if message.contains("图形设备丢失"))
    ));
    app.finish_capture("测试结束");
    let _ = fs::remove_dir_all(&dir);
}

fn run_overlay_interaction_frame_benchmark(
    width: u32,
    height: u32,
    scale: i32,
    text_repeat: usize,
    uncapped: bool,
) -> (f64, f64, usize) {
    let window = Window::create(
        &WindowConfig {
            title: "Dimple frame benchmark",
            bounds: RectI::from_xywh(0, 0, width as i32, height as i32),
            kind: WindowKind::Overlay,
            visible: false,
        },
        |_| {},
    )
    .expect("create hidden benchmark window");
    let gpu = GpuContext::new().expect("GPU context");
    let mut renderer = OverlayRenderer::new(&gpu, window.handle().raw_handle(), width, height)
        .expect("overlay renderer");
    let frame = Bitmap::from_bgra8(
        width,
        height,
        [96u8, 100, 110, 255].repeat((width * height) as usize),
    )
    .expect("benchmark frame");
    renderer.set_frame(&frame).expect("upload benchmark frame");

    let mut annotations = Vec::new();
    for index in 0..19i32 {
        let x = 40 * scale + (index % 5) * 360 * scale;
        let y = 40 * scale + (index / 5) * 190 * scale;
        let style = AnnotationStyle::new(0xFFFF_3B30, 4 * scale);
        let annotation = match index % 5 {
            0 => Annotation::rectangle(RectI::new(x, y, x + 240 * scale, y + 110 * scale), style),
            1 => Annotation::ellipse(RectI::new(x, y, x + 240 * scale, y + 110 * scale), style),
            2 => Annotation::line(
                PointI::new(x, y),
                PointI::new(x + 240 * scale, y + 110 * scale),
                style,
            ),
            3 => Annotation::pen(
                (0..16)
                    .map(|step| PointI::new(x + step * 15 * scale, y + (step % 4) * 24 * scale))
                    .collect(),
                style,
            ),
            _ => Annotation::highlight(
                vec![
                    PointI::new(x, y + 55 * scale),
                    PointI::new(x + 240 * scale, y + 55 * scale),
                ],
                AnnotationStyle::new(0x66FF_EE00, 14 * scale),
            ),
        };
        annotations.push(annotation);
    }
    let long_text =
        "长文本交互帧基准：这是一段用于测试重绘耗时的中文与 English 混合文本，".repeat(text_repeat);
    let (extent_width, extent_height) =
        measure_text(&long_text, 18 * scale).expect("measure long text");
    annotations.push(Annotation::text(
        PointI::new(80 * scale, 840 * scale),
        long_text,
        18 * scale,
        dimple_core::TextExtent::new(extent_width, extent_height),
        AnnotationStyle::new(0xFFFF_FFFF, 1),
    ));

    let selection = RectI::new(
        20 * scale,
        20 * scale,
        width as i32 - 20 * scale,
        height as i32 - 20 * scale,
    );
    let handles = [
        RectI::new(10 * scale, 10 * scale, 22 * scale, 22 * scale),
        RectI::new(100 * scale, 100 * scale, 112 * scale, 112 * scale),
    ];
    let scene = || OverlayScene {
        selection: Some(selection),
        preview: None,
        annotations: &annotations,
        draft: None,
        handles: &handles,
        selected_outline: None,
        pointer: None,
        toolbar: None,
    };
    for _ in 0..10 {
        if uncapped {
            renderer
                .render_annotated_uncapped(scene())
                .expect("warmup frame");
        } else {
            renderer.render_annotated(scene()).expect("warmup frame");
        }
    }
    let mut samples = Vec::with_capacity(120);
    for _ in 0..120 {
        let start = std::time::Instant::now();
        if uncapped {
            renderer
                .render_annotated_uncapped(scene())
                .expect("benchmark frame");
        } else {
            renderer.render_annotated(scene()).expect("benchmark frame");
        }
        samples.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    samples.sort_by(|left, right| left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal));
    let p50 = samples[samples.len() / 2];
    let p95 = samples[(samples.len() * 95 / 100).min(samples.len() - 1)];
    (p50, p95, samples.len())
}

#[test]
#[ignore = "requires an interactive Windows desktop and D3D11/DXGI; interaction frame benchmark"]
fn overlay_interaction_frame_benchmark_with_20_annotations_and_long_text() {
    let (p50, p95, count) = run_overlay_interaction_frame_benchmark(1920, 1080, 1, 4, false);
    eprintln!(
        "interaction frame benchmark 1920x1080 20 annotations + long text: P50 {p50:.2} ms, P95 {p95:.2} ms (n={count})"
    );
    assert!(p50.is_finite() && p95.is_finite());
}

#[test]
#[ignore = "requires an interactive Windows desktop and D3D11/DXGI; 4K interaction frame benchmark"]
fn overlay_interaction_frame_benchmark_4k_20_annotations_and_long_text() {
    let (p50, p95, count) = run_overlay_interaction_frame_benchmark(3840, 2160, 2, 8, false);
    eprintln!(
        "interaction frame benchmark 3840x2160 20 annotations + long text: P50 {p50:.2} ms, P95 {p95:.2} ms (n={count})"
    );
    assert!(p50.is_finite() && p95.is_finite());
}

#[test]
#[ignore = "requires an interactive Windows desktop and D3D11/DXGI; uncapped interaction frame benchmark"]
fn overlay_interaction_frame_benchmark_without_vsync_1080p_and_4k() {
    for (width, height, scale, text_repeat) in [(1920, 1080, 1, 4), (3840, 2160, 2, 8)] {
        let (p50, p95, count) =
            run_overlay_interaction_frame_benchmark(width, height, scale, text_repeat, true);
        eprintln!(
            "uncapped interaction frame benchmark {width}x{height} 20 annotations + long text: P50 {p50:.2} ms, P95 {p95:.2} ms (n={count})"
        );
        assert!(p50.is_finite() && p95.is_finite());
    }
}

#[test]
#[ignore = "requires an interactive Windows desktop session"]
fn oversized_text_commit_keeps_native_editor_open() {
    let (mut app, dir) = app_with_hidden_overlay("text-commit-limit", Phase::Editing);
    let overlay_handle = app.capture.as_ref().expect("capture").slots[0].handle;
    app.shell.main_handle = Some(overlay_handle);
    app.begin_text_edit(
        PointI::new(4, 4),
        18,
        AnnotationStyle::new(0xFFFF_0000, 3),
        String::new(),
        None,
        None,
    );
    assert!(app.text_edit.is_some(), "native text editor should open");
    app.text_edit
        .as_ref()
        .expect("text edit")
        .input
        .set_text(&"W".repeat(2000))
        .expect("fill oversized text");
    app.commit_text_edit();
    assert!(
        app.text_edit.is_some(),
        "oversized commit must keep the editor"
    );
    assert!(
        app.capture
            .as_ref()
            .expect("capture")
            .document
            .items
            .is_empty(),
        "oversized text must not become a primitive"
    );
    assert!(
        app.capture
            .as_ref()
            .expect("capture")
            .hint
            .contains("文本过大"),
        "unexpected hint: {}",
        app.capture.as_ref().expect("capture").hint
    );

    app.text_edit
        .as_ref()
        .expect("text edit")
        .input
        .set_text("hello")
        .expect("fill valid text");
    app.commit_text_edit();
    assert!(app.text_edit.is_none());
    assert_eq!(
        app.capture.as_ref().expect("capture").document.items.len(),
        1
    );
    app.finish_capture("测试结束");
    app.shell.main_handle = None;
    let _ = fs::remove_dir_all(&dir);
}
