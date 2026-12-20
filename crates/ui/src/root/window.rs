//! Opening and closing windows, and remembering their placement.

use application::{WindowId, WindowMode, WindowPlacement};
use gpui::{
    App, AppContext, Bounds, Context, Entity, Pixels, Size, WindowBounds, WindowOptions, point, px, size,
};

use super::RootView;
use crate::brand;
use crate::i18n::tn;
use crate::state::{AppState, NoticeLevel};

/// Default size of a new window.
const DEFAULT_WINDOW_SIZE: Size<Pixels> = size(px(1280.0), px(820.0));
/// Minimum size of a window.
const MIN_WINDOW_SIZE: Size<Pixels> = size(px(720.0), px(480.0));
/// Largest remembered window size accepted (logical pixels).
const MAX_WINDOW_EXTENT: f32 = 16_384.0;
/// Part of a restored window that must lie on a display so it can be
/// grabbed and moved.
const MIN_VISIBLE_PART: Size<Pixels> = size(px(120.0), px(60.0));

/// Opens a new window. Returns its identifier.
///
/// The first window takes the remembered placement when it is still sane;
/// other windows open centred.
pub fn open_window(state: Entity<AppState>, cx: &mut App) -> Option<WindowId> {
    let (window_id, remembered) = state.update(cx, |s, _| {
        let remembered = s.windows.is_empty().then(|| s.layout_prefs().window).flatten();
        (s.workspace.add_window(), remembered)
    });
    let displays: Vec<Bounds<Pixels>> = cx.displays().iter().map(|d| d.bounds()).collect();
    let window_bounds = remembered
        .and_then(|placement| restored_bounds(&placement, &displays))
        .unwrap_or_else(|| WindowBounds::Windowed(Bounds::centered(None, DEFAULT_WINDOW_SIZE, cx)));
    let handle = cx
        .open_window(
            WindowOptions {
                window_bounds: Some(window_bounds),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some(brand::PRODUCT.into()),
                    ..Default::default()
                }),
                window_min_size: Some(MIN_WINDOW_SIZE),
                app_id: Some(brand::APP_ID.into()),
                ..Default::default()
            },
            |window, cx| {
                let view = cx.new(|cx| {
                    let mut root = RootView::new(window_id, state.clone(), cx);
                    root.observe_window_layout(window, cx);
                    root
                });
                let close_state = state.clone();
                window.on_window_should_close(cx, move |window, cx| {
                    let placement = placement_of(window.window_bounds());
                    close_state.update(cx, |s, cx| {
                        s.remember_window(window_id, placement, cx);
                        should_close_window(s, window_id, cx)
                    })
                });
                view
            },
        )
        .ok()?;
    state.update(cx, |s, _| {
        s.windows.insert(window_id, handle.into());
    });
    Some(window_id)
}

/// Decides whether a window may close. Sessions shown by a closing window
/// are moved to the background list, never terminated implicitly. The last
/// window asks for explicit confirmation when sessions are open.
fn should_close_window(state: &mut AppState, window_id: WindowId, cx: &mut Context<AppState>) -> bool {
    let other_windows = state.windows.keys().filter(|w| **w != window_id).count();
    if other_windows == 0 && state.open_session_count() > 0 {
        // Show the quit confirmation in this window instead of closing.
        state.pending_quit_request = Some(window_id);
        cx.notify();
        return false;
    }
    let moved = state.workspace.close_window(window_id);
    state.windows.remove(&window_id);
    if !moved.is_empty() {
        state.notify_user(
            NoticeLevel::Info,
            tn(
                "{count} session moved to the background.",
                "{count} sessions moved to the background.",
                moved.len(),
                &[],
            ),
            cx,
        );
    }
    if state.windows.is_empty() {
        state.flush_prefs();
        cx.quit();
    }
    true
}

/// Remembered form of GPUI window bounds.
pub(super) fn placement_of(bounds: WindowBounds) -> WindowPlacement {
    let (rect, mode) = match bounds {
        WindowBounds::Windowed(rect) => (rect, WindowMode::Windowed),
        WindowBounds::Maximized(rect) => (rect, WindowMode::Maximized),
        WindowBounds::Fullscreen(rect) => (rect, WindowMode::FullScreen),
    };
    WindowPlacement {
        x: f32::from(rect.origin.x),
        y: f32::from(rect.origin.y),
        width: f32::from(rect.size.width),
        height: f32::from(rect.size.height),
        mode,
    }
}

/// Window bounds for a remembered placement, or `None` when it is not
/// sane: a size below the minimum or absurdly large, non-finite values, or
/// a window that would not be visible on any of `displays`.
fn restored_bounds(placement: &WindowPlacement, displays: &[Bounds<Pixels>]) -> Option<WindowBounds> {
    let values = [placement.x, placement.y, placement.width, placement.height];
    if values
        .iter()
        .any(|v| !v.is_finite() || v.abs() > MAX_WINDOW_EXTENT * 8.0)
    {
        return None;
    }
    let min_width = f32::from(MIN_WINDOW_SIZE.width);
    let min_height = f32::from(MIN_WINDOW_SIZE.height);
    if !(min_width..=MAX_WINDOW_EXTENT).contains(&placement.width)
        || !(min_height..=MAX_WINDOW_EXTENT).contains(&placement.height)
    {
        return None;
    }
    let rect = Bounds {
        origin: point(px(placement.x), px(placement.y)),
        size: size(px(placement.width), px(placement.height)),
    };
    let visible = displays.iter().any(|display| {
        let common = rect.intersect(display);
        common.size.width >= MIN_VISIBLE_PART.width && common.size.height >= MIN_VISIBLE_PART.height
    });
    if !visible {
        return None;
    }
    Some(match placement.mode {
        WindowMode::Windowed => WindowBounds::Windowed(rect),
        WindowMode::Maximized => WindowBounds::Maximized(rect),
        WindowMode::FullScreen => WindowBounds::Fullscreen(rect),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds {
            origin: point(px(x), px(y)),
            size: size(px(width), px(height)),
        }
    }

    fn placement(x: f32, y: f32, width: f32, height: f32, mode: WindowMode) -> WindowPlacement {
        WindowPlacement {
            x,
            y,
            width,
            height,
            mode,
        }
    }

    #[test]
    fn window_bounds_round_trip_through_placement() {
        let rect = display(100.0, 50.0, 1200.0, 800.0);
        for bounds in [
            WindowBounds::Windowed(rect),
            WindowBounds::Maximized(rect),
            WindowBounds::Fullscreen(rect),
        ] {
            let restored = restored_bounds(&placement_of(bounds), &[display(0.0, 0.0, 1920.0, 1080.0)]);
            assert_eq!(restored, Some(bounds));
        }
    }

    #[test]
    fn insane_placements_fall_back_to_the_default() {
        let screens = [
            display(0.0, 0.0, 1920.0, 1080.0),
            display(1920.0, 0.0, 1280.0, 1024.0),
        ];
        let ok = |p: WindowPlacement| restored_bounds(&p, &screens).is_some();
        // Sane, including on the second display.
        assert!(ok(placement(10.0, 10.0, 1280.0, 820.0, WindowMode::Windowed)));
        assert!(ok(placement(2000.0, 100.0, 900.0, 700.0, WindowMode::Maximized)));
        // Partly off screen but still reachable.
        assert!(ok(placement(-600.0, 900.0, 800.0, 600.0, WindowMode::Windowed)));
        // Below the minimum size, or absurdly large.
        assert!(!ok(placement(10.0, 10.0, 719.0, 600.0, WindowMode::Windowed)));
        assert!(!ok(placement(10.0, 10.0, 800.0, 479.0, WindowMode::Windowed)));
        assert!(!ok(placement(0.0, 0.0, 0.0, 0.0, WindowMode::Windowed)));
        assert!(!ok(placement(0.0, 0.0, 100_000.0, 800.0, WindowMode::Windowed)));
        // Non-finite values.
        assert!(!ok(placement(f32::NAN, 0.0, 800.0, 600.0, WindowMode::Windowed)));
        assert!(!ok(placement(
            0.0,
            0.0,
            f32::INFINITY,
            600.0,
            WindowMode::Windowed
        )));
        // On no display (unplugged monitor), or only a sliver visible.
        assert!(!ok(placement(5000.0, 100.0, 800.0, 600.0, WindowMode::Windowed)));
        assert!(!ok(placement(-790.0, 100.0, 800.0, 600.0, WindowMode::Windowed)));
        assert!(!ok(placement(100.0, 1060.0, 800.0, 600.0, WindowMode::Windowed)));
        // No display information: never trust the placement.
        assert!(restored_bounds(&placement(10.0, 10.0, 1280.0, 820.0, WindowMode::Windowed), &[]).is_none());
    }
}
