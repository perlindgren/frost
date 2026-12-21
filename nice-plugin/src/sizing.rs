//! Aspect correction without turning an OS maximize into a larger window.

/// The aspect ratio the window must not leave, in the shape every platform
/// wants it: the width-over-height ratio and the integer pair the CLAP hint
/// was written with. `None` means the editor never asked for a lock and the
/// drag is free. All three native drag locks gate on this one answer — the
/// `WM_SIZING` edit (`window_position::lock_ratio`), AppKit's
/// `contentAspectRatio` (`macos_metal_view::set_drag_aspect`), and the X11
/// size hints of [`crate::PluginWindow::update_x11_drag_lock`].
pub(crate) fn locked_aspect(hint: nice_plug::editor::ResizeHint) -> Option<(f64, (u32, u32))> {
    (hint.preserve_aspect_ratio && hint.aspect_ratio_width > 0 && hint.aspect_ratio_height > 0)
        .then(|| {
            (
                f64::from(hint.aspect_ratio_width) / f64::from(hint.aspect_ratio_height),
                (hint.aspect_ratio_width, hint.aspect_ratio_height),
            )
        })
}

#[cfg(any(not(target_os = "macos"), test))]
pub(crate) fn aspect_size(
    requested: [f64; 2],
    previous: [f64; 2],
    minimum: [f64; 2],
    ratio: f64,
    screen: Option<([f64; 2], bool)>,
) -> Option<[f64; 2]> {
    if requested
        .iter()
        .any(|size| !size.is_finite() || *size <= 0.0)
        || !ratio.is_finite()
        || ratio <= 0.0
    {
        return None;
    }
    if screen.is_some_and(|(_, maximized)| maximized) {
        return None;
    }
    let width_changed = (requested[0] - previous[0]).abs() > 0.5;
    let width = if width_changed {
        requested[0]
    } else {
        requested[1] * ratio
    };
    let mut width = width.max(minimum[0]).max(minimum[1] * ratio);
    if let Some((bounds, _)) = screen {
        // Height-driven resizing must never push the other edge off screen.
        width = width.min(bounds[0]).min(bounds[1] * ratio);
    }
    let size = [width, width / ratio];
    ((requested[0] - size[0]).abs() > 1.0 || (requested[1] - size[1]).abs() > 1.0).then_some(size)
}

/// One deterministic negotiation pass. A hosted parent can deliver its resize
/// events after the child has already moved on; choosing an axis from that
/// child's previous size makes the same request produce different answers.
pub(crate) fn negotiate_size(
    hint: nice_plug::editor::ResizeHint,
    requested: nice_plug::editor::dpi::NativeSize<u32>,
    current: nice_plug::editor::dpi::NativeSize<u32>,
    scale_factor: f64,
    screen: Option<[f64; 2]>,
) -> nice_plug::editor::dpi::NativeSize<u32> {
    use nice_plug::editor::dpi::{LogicalSize, NativeSize};
    let adjusted = hint.adjust_size(requested, current, scale_factor);
    if !hint.preserve_aspect_ratio {
        return adjusted;
    }
    let Some(bounds) = screen else {
        return adjusted;
    };
    let logical = adjusted.cast::<f64>().to_logical(scale_factor);
    if logical.width <= bounds[0] && logical.height <= bounds[1] {
        return adjusted;
    }
    let ratio = hint.aspect_ratio_width as f64 / hint.aspect_ratio_height as f64;
    // Clamp only when necessary. Do not send an already-negotiated size back
    // through another aspect correction with different rounding.
    let height = bounds[1].min(bounds[0] / ratio).floor();
    NativeSize::from_size(
        LogicalSize::new((height * ratio).round(), height).into(),
        scale_factor,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn locked_aspect_answers_every_platform_from_one_hint() {
        use nice_plug::editor::ResizeHint;
        let pinned = ResizeHint {
            preserve_aspect_ratio: true,
            ..ResizeHint::resizable().with_aspect_ratio(620, 192)
        };
        let (ratio, pair) = locked_aspect(pinned).unwrap();
        assert_eq!(pair, (620, 192));
        assert!((ratio - 620.0 / 192.0).abs() < 1e-9);
        assert_eq!(
            locked_aspect(ResizeHint {
                preserve_aspect_ratio: false,
                ..pinned
            }),
            None
        );
        let unnamed = ResizeHint {
            preserve_aspect_ratio: true,
            aspect_ratio_width: 0,
            aspect_ratio_height: 0,
            ..ResizeHint::resizable()
        };
        assert_eq!(locked_aspect(unnamed), None);
    }
    #[test]
    fn hosted_negotiation_is_stable_with_delayed_parent_and_child_sizes() {
        use nice_plug::editor::{
            ResizeHint,
            dpi::{LogicalSize, NativeSize},
        };
        for height in [192, 264] {
            let hint = ResizeHint {
                preserve_aspect_ratio: true,
                ..ResizeHint::resizable()
                    .with_aspect_ratio(620, height)
                    .with_min_logical_size(LogicalSize::new(620.0, height as f32))
            };
            for scale in [1.0, 1.25, 1.5, 2.0] {
                for requested_height in 300..550 {
                    let requested = NativeSize::new(1000, requested_height);
                    let stale = NativeSize::new(900, 400);
                    let newer = NativeSize::new(1000, 430);
                    let answer =
                        negotiate_size(hint, requested, stale, scale, Some([1920.0, 1080.0]));
                    assert_eq!(
                        answer,
                        negotiate_size(hint, requested, newer, scale, Some([1920.0, 1080.0]))
                    );
                    assert_eq!(
                        answer,
                        negotiate_size(hint, answer, newer, scale, Some([1920.0, 1080.0]))
                    );
                }
            }
        }
    }

    #[test]
    fn hosted_clamping_is_stable_and_maximized_requests_are_unchanged() {
        use nice_plug::editor::{ResizeHint, dpi::NativeSize};
        let hint = ResizeHint {
            preserve_aspect_ratio: true,
            ..ResizeHint::resizable().with_aspect_ratio(620, 192)
        };
        let requested = NativeSize::new(1440, 850);
        let answer = negotiate_size(hint, requested, requested, 1.0, Some([1440.0, 850.0]));
        assert!(answer.width <= 1440 && answer.height <= 850);
        assert_eq!(
            answer,
            negotiate_size(hint, answer, requested, 1.0, Some([1440.0, 850.0]))
        );
        let maximized = ResizeHint {
            preserve_aspect_ratio: false,
            ..hint
        };
        assert_eq!(
            requested,
            negotiate_size(maximized, requested, answer, 1.0, Some([1440.0, 850.0]))
        );
    }

    #[test]
    fn maximized_rectangle_is_never_expanded_to_the_aspect_ratio() {
        for ratio in [620.0 / 264.0, 620.0 / 192.0] {
            assert_eq!(
                aspect_size(
                    [1440.0, 850.0],
                    [900.0, 400.0],
                    [620.0, 192.0],
                    ratio,
                    Some(([1440.0, 850.0], true))
                ),
                None
            );
            // If zoom has not been published yet, normal correction remains
            // aspect-locked, but is bounded by the screen in both dimensions.
            let size = aspect_size(
                [1440.0, 850.0],
                [900.0, 400.0],
                [620.0, 192.0],
                ratio,
                Some(([1440.0, 850.0], false)),
            )
            .unwrap();
            assert!(size[0] <= 1440.0 && size[1] <= 850.0);
            assert!((size[0] / size[1] - ratio).abs() < 1e-6);
        }
    }
    #[test]
    fn ordinary_width_and_height_drags_keep_the_ratio_and_fit_the_screen() {
        for ratio in [620.0 / 264.0, 620.0 / 192.0] {
            for requested in [[1000.0, 400.0], [900.0, 700.0], [900.0, 300.0]] {
                let size = aspect_size(
                    requested,
                    [900.0, 400.0],
                    [620.0, 192.0],
                    ratio,
                    Some(([1440.0, 850.0], false)),
                )
                .unwrap_or(requested);
                assert!((size[0] / size[1] - ratio).abs() < 0.01);
                assert!(size[0] <= 1440.0 && size[1] <= 850.0);
            }
        }
    }
    #[test]
    fn minimized_and_already_correct_windows_do_not_request_a_resize() {
        assert_eq!(
            aspect_size([0.0, 0.0], [900.0, 400.0], [620.0, 264.0], 2.0, None),
            None
        );
        assert_eq!(
            aspect_size([1000.0, 500.0], [900.0, 450.0], [620.0, 264.0], 2.0, None),
            None
        );
    }
}
