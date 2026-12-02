//! Safe Windows window placement and sizing methods, available only with the
//! `unsafe` feature.
//!
//! Native handles are borrowed for one call and never cached or exposed as
//! integers. The feature permits unsafe code in this wrapper, not its caller.
//! The one retained native resource is the `WM_SIZING` subclass behind
//! `lock_ratio`; SAFETY.md covers its lifetime.
#![cfg_attr(not(feature = "unsafe"), forbid(unsafe_code))]
#![deny(
    unsafe_op_in_unsafe_fn,
    clippy::undocumented_unsafe_blocks,
    missing_docs
)]

#[cfg(all(windows, feature = "unsafe"))]
mod native;
#[cfg(all(windows, feature = "unsafe"))]
mod sizing;
#[cfg(all(windows, feature = "unsafe"))]
pub use native::{restore, top_left};
#[cfg(all(windows, feature = "unsafe"))]
pub use sizing::{lock_ratio, redraw_now, unlock};

#[cfg(any(test, all(windows, feature = "unsafe")))]
fn centered(work: [i32; 4], window: [i32; 4]) -> Option<(i32, i32)> {
    let [left, top, right, bottom] = work.map(i64::from);
    let [wl, wt, wr, wb] = window.map(i64::from);
    if right < left || bottom < top || wr < wl || wb < wt {
        return None;
    }
    Some((
        i32::try_from(left + (right - left - (wr - wl)) / 2).ok()?,
        i32::try_from(top + (bottom - top - (wb - wt)) / 2).ok()?,
    ))
}

#[cfg(any(test, all(windows, feature = "unsafe")))]
fn title_probe(saved: (i32, i32), window: [i32; 4]) -> Option<(i32, i32)> {
    let width = i64::from(window[2]) - i64::from(window[0]);
    if width < 0 {
        return None;
    }
    Some((
        i32::try_from(i64::from(saved.0) + width / 2).ok()?,
        saved.1.checked_add(16)?,
    ))
}

// Which border the user is dragging, per WM_SIZING's wParam.
#[cfg(any(test, all(windows, feature = "unsafe")))]
pub(crate) const WMSZ_LEFT: u32 = 1;
#[cfg(any(test, all(windows, feature = "unsafe")))]
pub(crate) const WMSZ_RIGHT: u32 = 2;
#[cfg(any(test, all(windows, feature = "unsafe")))]
pub(crate) const WMSZ_TOP: u32 = 3;
#[cfg(any(test, all(windows, feature = "unsafe")))]
pub(crate) const WMSZ_TOPLEFT: u32 = 4;
#[cfg(any(test, all(windows, feature = "unsafe")))]
pub(crate) const WMSZ_TOPRIGHT: u32 = 5;
#[cfg(any(test, all(windows, feature = "unsafe")))]
pub(crate) const WMSZ_BOTTOM: u32 = 6;
#[cfg(any(test, all(windows, feature = "unsafe")))]
pub(crate) const WMSZ_BOTTOMLEFT: u32 = 7;
#[cfg(any(test, all(windows, feature = "unsafe")))]
pub(crate) const WMSZ_BOTTOMRIGHT: u32 = 8;

/// The window rectangle a border drag may apply, edited to the client area's
/// aspect ratio: `proposed` is the rect the sizing loop is about to set and
/// `frame` the non-client border, both in physical pixels; `ratio` is client
/// width over height and `minimum` the client floor already in physical
/// pixels. The opposite border and corner stay anchored, and a top or bottom
/// drag keeps the horizontal center, as AppKit's ratio-locked windows do.
/// `None` means leave the proposed rect alone.
#[cfg(any(test, all(windows, feature = "unsafe")))]
pub(crate) fn sizing_drag_rect(
    edge: u32,
    proposed: [i32; 4],
    frame: [i32; 2],
    ratio: f64,
    minimum: [f64; 2],
) -> Option<[i32; 4]> {
    if !matches!(
        edge,
        WMSZ_LEFT
            | WMSZ_RIGHT
            | WMSZ_TOP
            | WMSZ_TOPLEFT
            | WMSZ_TOPRIGHT
            | WMSZ_BOTTOM
            | WMSZ_BOTTOMLEFT
            | WMSZ_BOTTOMRIGHT
    ) || !ratio.is_finite()
        || ratio <= 0.0
    {
        return None;
    }
    // On-screen rects and frame borders are far below 2^53, so these
    // widening casts are exact.
    let frame_w = i64::from(frame[0]).max(0) as f64;
    let frame_h = i64::from(frame[1]).max(0) as f64;
    let (min_w, min_h) = (minimum[0].max(0.0), minimum[1].max(0.0));
    let client_w = (i64::from(proposed[2]) - i64::from(proposed[0]) - i64::from(frame[0]).max(0))
        .max(0) as f64;
    let client_h = (i64::from(proposed[3]) - i64::from(proposed[1]) - i64::from(frame[1]).max(0))
        .max(0) as f64;
    // Corners follow the width, the same dominant axis the editor's own
    // correction picks when both borders move.
    let (client_w, client_h) = if matches!(edge, WMSZ_TOP | WMSZ_BOTTOM) {
        let height = client_h.max(min_h).max(min_w / ratio);
        (height * ratio, height)
    } else {
        let width = client_w.max(min_w).max(min_h * ratio);
        (width, width / ratio)
    };
    // The inputs are on-screen sizes, so the saturating casts cannot bite.
    let width = (client_w + frame_w).round() as i64;
    let height = (client_h + frame_h).round() as i64;
    let [left, top, right, bottom] = proposed.map(i64::from);
    let (mut left, mut top, mut right, mut bottom) = (left, top, right, bottom);
    match edge {
        WMSZ_LEFT => {
            left = right.checked_sub(width)?;
            bottom = top.checked_add(height)?;
        }
        WMSZ_RIGHT => {
            right = left.checked_add(width)?;
            bottom = top.checked_add(height)?;
        }
        WMSZ_TOP => {
            top = bottom.checked_sub(height)?;
            let center = left.checked_add(right)?;
            left = (center - width) / 2;
            right = left.checked_add(width)?;
        }
        WMSZ_BOTTOM => {
            bottom = top.checked_add(height)?;
            let center = left.checked_add(right)?;
            left = (center - width) / 2;
            right = left.checked_add(width)?;
        }
        WMSZ_TOPLEFT => {
            left = right.checked_sub(width)?;
            top = bottom.checked_sub(height)?;
        }
        WMSZ_TOPRIGHT => {
            right = left.checked_add(width)?;
            top = bottom.checked_sub(height)?;
        }
        WMSZ_BOTTOMLEFT => {
            left = right.checked_sub(width)?;
            bottom = top.checked_add(height)?;
        }
        _ => {
            right = left.checked_add(width)?;
            bottom = top.checked_add(height)?;
        }
    }
    Some([
        i32::try_from(left).ok()?,
        i32::try_from(top).ok()?,
        i32::try_from(right).ok()?,
        i32::try_from(bottom).ok()?,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centers_in_work_area_with_negative_monitor_coordinates() {
        assert_eq!(
            centered([-1920, 40, 0, 1080], [0, 0, 640, 400]),
            Some((-1280, 360))
        );
    }

    #[test]
    fn large_windows_and_coordinates_do_not_overflow() {
        assert_eq!(
            centered([0, 0, 100, 100], [0, 0, 200, 200]),
            Some((-50, -50))
        );
        assert_eq!(
            centered([i32::MIN, 0, i32::MAX, 100], [0, 0, 1, 1]),
            Some((-1, 49))
        );
        assert_eq!(title_probe((i32::MAX, 0), [0, 0, 100, 100]), None);
        assert_eq!(title_probe((0, i32::MAX), [0, 0, 100, 100]), None);
    }

    #[test]
    fn malformed_rectangles_are_rejected() {
        assert_eq!(centered([20, 0, 10, 100], [0, 0, 10, 10]), None);
        assert_eq!(centered([0, 0, 100, 100], [20, 0, 10, 10]), None);
    }

    #[test]
    fn probe_checks_the_saved_title_bar_center() {
        assert_eq!(
            title_probe((-800, 100), [50, 50, 690, 450]),
            Some((-480, 116))
        );
    }

    #[test]
    fn a_side_drag_sets_the_other_dimension_from_the_ratio() {
        // 2:1 ratio, a 20x40 non-client frame, and a 900x500 client proposed
        // by a right-edge drag: height follows the width, top stays put.
        assert_eq!(
            sizing_drag_rect(WMSZ_RIGHT, [100, 100, 1020, 640], [20, 40], 2.0, [0.0, 0.0]),
            Some([100, 100, 1020, 590])
        );
        assert_eq!(
            sizing_drag_rect(WMSZ_LEFT, [100, 100, 300, 640], [20, 40], 2.0, [0.0, 0.0]),
            Some([100, 100, 300, 230]) // right edge stays anchored
        );
    }

    #[test]
    fn a_top_or_bottom_drag_follows_the_height_and_keeps_the_center() {
        // A 900x500 client (20x40 frame) at 2:1: width follows the height,
        // the anchored border stays, and the horizontal center (560) holds.
        assert_eq!(
            sizing_drag_rect(
                WMSZ_BOTTOM,
                [100, 100, 1020, 640],
                [20, 40],
                2.0,
                [0.0, 0.0]
            ),
            Some([50, 100, 1070, 640])
        );
        assert_eq!(
            sizing_drag_rect(WMSZ_TOP, [100, 100, 1020, 640], [20, 40], 2.0, [0.0, 0.0]),
            Some([50, 100, 1070, 640]) // this proposed height already fits
        );
    }

    #[test]
    fn a_corner_drag_follows_the_width_and_anchors_the_far_corner() {
        assert_eq!(
            sizing_drag_rect(WMSZ_BOTTOMRIGHT, [0, 0, 640, 640], [0, 0], 4.0, [0.0, 0.0]),
            Some([0, 0, 640, 160])
        );
        assert_eq!(
            sizing_drag_rect(WMSZ_TOPLEFT, [0, 0, 640, 640], [0, 0], 4.0, [0.0, 0.0]),
            Some([0, 480, 640, 640])
        );
    }

    #[test]
    fn the_client_minimum_survives_a_shrinking_drag() {
        // 640x300 window minus a 20x40 frame is a 620x260 client, below the
        // editor minimum of 620x264, so the minimum (and its ratio) wins.
        assert_eq!(
            sizing_drag_rect(
                WMSZ_BOTTOMRIGHT,
                [0, 0, 640, 300],
                [20, 40],
                620.0 / 264.0,
                [620.0, 264.0],
            ),
            Some([0, 0, 640, 304])
        );
    }

    #[test]
    fn unknown_edges_bad_ratios_and_overflowing_rects_are_rejected() {
        assert_eq!(
            sizing_drag_rect(9, [0, 0, 100, 100], [0, 0], 2.0, [0.0, 0.0]),
            None
        );
        assert_eq!(
            sizing_drag_rect(WMSZ_RIGHT, [0, 0, 100, 100], [0, 0], 0.0, [0.0, 0.0]),
            None
        );
        assert_eq!(
            sizing_drag_rect(WMSZ_RIGHT, [0, 0, 100, 100], [0, 0], f64::NAN, [0.0, 0.0],),
            None
        );
        assert_eq!(
            sizing_drag_rect(
                WMSZ_LEFT,
                [i32::MIN, 0, i32::MAX, 100],
                [0, 0],
                2.0,
                [0.0, 0.0],
            ),
            None
        );
    }
}
