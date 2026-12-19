//! Reusable immediate-mode dropdown selector, independent of audio settings.
use super::{DropdownLayout, menu_size};
use frost::{Color, Context};

pub enum Placement {
    Row([f32; 2], [f32; 2]),
    Centred([f32; 2]),
}

/// Half the height of every field, times `fit`.
pub const FIELD_HALF_HEIGHT: f32 = 12.0;
/// The caret's reach, per side of its centre, times `fit`.
pub const FIELD_CARET: f32 = 3.0;
/// From the caret's centre to the box's edge, times `fit`.
const FIELD_CARET_EDGE: f32 = 9.0;
/// From the widest ink a field can show to the box's edge, times `fit`: the
/// caret's [`FIELD_CARET_EDGE`] plus [`FIELD_CARET`] plus a gap between the
/// value and the caret, and the same ink margin on the side the caret is not.
const FIELD_PAD: f32 = 15.0;

/// The half-width of a field that holds every string in `strings` — usually a
/// dropdown's options, each with the size it is drawn at (already
/// `fit`-scaled). A field is never narrower than what it can be asked to
/// show, and never so wide that the caret wanders away from the value.
/// Measurement arrives as a function from a string and a size to a width:
/// the real face while drawing, a monospace estimate in a test with no
/// window — one walk, whichever way the widths are known.
pub fn field_half_width(
    measure: &mut dyn FnMut(&str, f32) -> f32,
    strings: &[(&str, f32)],
    fit: f32,
) -> f32 {
    let widest = strings
        .iter()
        .map(|(text, size)| measure(text, *size))
        .fold(0.0f32, f32::max);
    (widest / 2.0 + FIELD_PAD * fit).max((FIELD_CARET_EDGE + FIELD_CARET) * fit)
}

/// Draw one closed field: the family's face, its value centred, and the caret
/// at the edge — the same caret every field shows, because it is drawn here
/// once. The caption above the box stays the caller's, being the only text on
/// a header that says what the box *is*; the value inside it belongs here.
#[allow(clippy::too_many_arguments)]
pub fn draw_field(
    ctx: &mut Context,
    font: &std::sync::Arc<[u8]>,
    at: [f32; 2],
    half: [f32; 2],
    fit: f32,
    z: f32,
    value: String,
    size: f32,
) {
    ctx.rectangle(at[0], at[1], half[0], half[1], FIELD_FACE, z);
    ctx.text(at[0], at[1], font, value, size, 700.0, FIELD_TEXT, z + 0.1);
    let caret = at[0] + half[0] - FIELD_CARET_EDGE * fit;
    ctx.line(
        caret - FIELD_CARET * fit,
        at[1] + 2.0 * fit,
        caret,
        at[1] - 2.0 * fit,
        FIELD_MUTED,
        fit,
        z + 0.1,
    );
    ctx.line(
        caret,
        at[1] - 2.0 * fit,
        caret + FIELD_CARET * fit,
        at[1] + 2.0 * fit,
        FIELD_MUTED,
        fit,
        z + 0.1,
    );
}

#[derive(Default)]
pub struct DropdownResponse {
    pub picked: Option<usize>,
    pub consumed: bool,
}

/// Draw an open selector. The caller owns its rows, selected value and open/close
/// state; scroll and scrollbar dragging persist between frames. A returned index
/// refers directly to `items`, so applications retain control of their values.
#[allow(clippy::too_many_arguments)]
pub fn draw_dropdown(
    ctx: &mut Context,
    font: &std::sync::Arc<[u8]>,
    window: [f32; 2],
    fit: f32,
    place: Placement,
    z: f32,
    clicked: bool,
    items: &[(String, String)],
    selected: usize,
    def_raw: &str,
    title: &str,
    preserve_suffix: bool,
    scroll: &mut f32,
    dragging: &mut bool,
) -> DropdownResponse {
    if items.is_empty() {
        return DropdownResponse::default();
    }
    let mouse = ctx.mouse_position();
    // A named popup gets a row for its name, so the box is measured one row
    // taller and every item shifts down by it.
    let header = matches!(place, Placement::Centred(_));
    let extra = header as usize;
    let mut layout = match place {
        Placement::Row(at, half) => DropdownLayout::new(window, at, half, fit, items.len() + extra),
        Placement::Centred(half) => DropdownLayout::centred(window, half, fit, items.len() + extra),
    };
    let visible_items = layout.visible.saturating_sub(extra).max(1);
    let max_scroll = items.len().saturating_sub(visible_items) as f32;
    *scroll = (*scroll + ctx.mouse_wheel() * 0.5).clamp(0.0, max_scroll);
    // The list keeps its own order: opening does not lift the current value to
    // the top, which read as a re-sort. The scroll is only nudged when the
    // selection would otherwise be off the visible rows, and then only as far
    // as bringing it in - never to the front.
    let sel_idx = selected;
    let shown_from = scroll.floor() as usize;
    if sel_idx < shown_from {
        *scroll = (sel_idx as f32).min(max_scroll);
    } else if sel_idx >= shown_from + visible_items {
        *scroll = ((sel_idx + 1 - visible_items) as f32).clamp(0.0, max_scroll);
    }
    if !ctx.mouse_button_down(frost::MouseButton::Left) {
        *dragging = false;
    }
    let scrollable = max_scroll > 0.0;
    // The menu speaks larger than the closed field that opened it, so the list
    // grows to the widest row it carries rather than clipping what it could
    // say: a caller hands over its field, and the popup answers for its own
    // text. `fit_to` does the growing, the window's ceiling on width, and the
    // slide back inside an edge — and anything drawn flush with the popup
    // measures its own strings the same way, so it lands on the box drawn.
    let menu_size = menu_size(&layout, fit);
    let widest = items
        .iter()
        .map(|(label, _)| ctx.text_width(font, label, menu_size, 700.0))
        .fold(0.0f32, f32::max);
    layout.fit_to(
        window,
        fit,
        widest,
        if scrollable { 10.0 * fit } else { 0.0 },
    );
    let thumb_half = if scrollable {
        (layout.track_half[1] * visible_items as f32 / items.len() as f32)
            .max(6.0 * fit)
            .min(layout.track_half[1])
    } else {
        0.0
    };
    let travel = (2.0 * (layout.track_half[1] - thumb_half)).max(0.0);
    let over_track = scrollable
        && point_in(
            mouse,
            layout.track_x,
            layout.center[1],
            layout.track_half[0],
            layout.track_half[1],
        );
    if clicked && over_track {
        *dragging = true;
    }
    if *dragging
        && scrollable
        && travel > 0.0
        && let Some([_, mouse_y]) = mouse
    {
        let fraction = ((layout.center[1] + layout.track_half[1] - thumb_half - mouse_y) / travel)
            .clamp(0.0, 1.0);
        *scroll = (fraction * max_scroll).round();
    }
    let skip = scroll.floor() as usize;
    let [px, py] = layout.center;
    let [pw, ph] = layout.half;
    ctx.rectangle(px, py, pw, ph, HOVER, z - 0.06);
    ctx.rectangle(
        px,
        py,
        (pw - layout.border).max(0.0),
        (ph - layout.border).max(0.0),
        MENU_BG,
        z - 0.055,
    );
    if scrollable {
        ctx.rectangle(
            layout.track_x,
            py,
            layout.track_half[0],
            layout.track_half[1],
            TRACK,
            z - 0.05,
        );
        let thumb_y = py + layout.track_half[1] - thumb_half - skip as f32 / max_scroll * travel;
        ctx.rectangle(
            layout.track_x,
            thumb_y,
            layout.track_half[0],
            thumb_half,
            if over_track || *dragging { AMBER } else { DIM },
            z - 0.04,
        );
    }
    let char_width = ctx.text_width(font, "0", menu_size, 700.0).max(fit);
    let max_chars = ((2.0 * layout.item_half[0] - 4.0 * fit) / char_width)
        .floor()
        .max(1.0) as usize;
    if header {
        let hy = layout.row_y(0);
        ctx.text(
            layout.item_x,
            hy,
            font,
            title,
            menu_size,
            700.0,
            DIM,
            z + 0.06,
        );
        // Half a step below the name is exactly midway to the first row.
        ctx.rectangle(
            layout.center[0],
            hy - (hy - layout.row_y(1)) / 2.0,
            layout.item_half[0],
            (1.0 * fit).max(0.5),
            Color { a: 0.5, ..TRACK },
            z + 0.06,
        );
    }
    for (slot, (idx, (label, raw))) in items
        .iter()
        .enumerate()
        .skip(skip)
        .take(visible_items)
        .enumerate()
    {
        let iy = layout.row_y(slot + extra);
        let ix = layout.item_x;
        let [iw, ih] = layout.item_half;
        let sel = selected == idx;
        let hov = point_in(mouse, ix, iy, iw, ih);
        ctx.rectangle(
            ix,
            iy,
            iw,
            ih,
            if hov {
                HOVER
            } else if sel {
                TRACK
            } else {
                Color {
                    a: 0.0,
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                }
            },
            z + 0.05,
        );
        ctx.text(
            ix,
            iy,
            font,
            if preserve_suffix {
                clip_port(label, max_chars)
            } else {
                clip(label, max_chars)
            },
            menu_size,
            if sel { 700.0 } else { 550.0 },
            if !def_raw.is_empty() && *raw == def_raw {
                GREEN
            } else if sel || hov {
                AMBER
            } else {
                FG
            },
            z + 0.06,
        );
        if clicked && hov {
            return DropdownResponse {
                picked: Some(idx),
                consumed: true,
            };
        }
    }
    if clicked && point_in(mouse, px, py, pw, ph) {
        return DropdownResponse {
            picked: None,
            consumed: true,
        };
    }
    DropdownResponse::default()
}

fn point_in(p: Option<[f32; 2]>, cx: f32, cy: f32, hw: f32, hh: f32) -> bool {
    p.is_some_and(|[x, y]| (x - cx).abs() <= hw && (y - cy).abs() <= hh)
}

fn clip_port(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= n {
        return s.to_owned();
    }
    // Keep the channel/port suffix visible, where JACK names usually differ.
    let head = n / 3;
    let tail = n.saturating_sub(head + 1);
    format!(
        "{}…{}",
        chars[..head].iter().collect::<String>(),
        chars[chars.len() - tail..].iter().collect::<String>()
    )
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_owned()
    } else {
        format!("{}…", s.chars().take(n - 1).collect::<String>())
    }
}

// The dropdown drew a generation of its own under the house names; each line
// below says which palette role it turns out to have been doing. The two
// re-tinted signals and the second off-white retire to the house values —
// the rulings, with their witnesses, are recorded in `style`.
/// The closed field's face, value and caret — the panel, text and muted tones
/// every plugin's header draws, kept here so a field looks the same wherever
/// one opens.
const FIELD_FACE: Color = crate::style::PANEL;
const FIELD_TEXT: Color = crate::style::TEXT;
const FIELD_MUTED: Color = crate::style::MUTED;

const AMBER: Color = crate::style::AMBER;
const GREEN: Color = crate::style::GREEN;
const DIM: Color = crate::style::WIRE;
const TRACK: Color = crate::style::BORE;
/// Dropdown well: distinctly darker than the page so the open list reads as
/// a cut-in surface; a near-page tint was invisible against the background.
const MENU_BG: Color = crate::style::FLOAT;
const HOVER: Color = crate::style::CARD_HOVER;
const FG: Color = crate::style::TEXT;

#[cfg(test)]
mod tests {
    use super::*;

    /// The face's advance, as the panel's own tests estimate it: the shipped
    /// face is monospace at six-tenths em.
    fn estimate(text: &str, size: f32) -> f32 {
        0.6 * size * text.chars().count() as f32
    }

    /// The law every plugin's dropdown field now wears: the box holds its
    /// widest option with the value centred, and the value never touches the
    /// caret — whatever the field's strings and size, the widest centred word
    /// and the caret's reach stay apart inside the box.
    #[test]
    fn a_field_holds_every_option_and_still_clears_its_caret() {
        for fit in [0.45f32, 1.0, 2.0] {
            for (options, size) in [
                (vec!["BS808", "BS9", "SH-1", "OH-1", "CAT", "Clone"], 14.0),
                (vec!["Off", "2×", "4×", "8×"], 13.0),
                (vec![""], 16.0),
                (vec!["a very much longer option than its siblings"], 9.0),
            ] {
                let words: Vec<(&str, f32)> =
                    options.iter().map(|word| (*word, size * fit)).collect();
                let mut measure = estimate;
                let half = field_half_width(&mut measure, &words, fit);
                let widest = words
                    .iter()
                    .map(|(word, word_size)| estimate(word, *word_size))
                    .fold(0.0f32, f32::max);
                // The centred value fits…
                assert!(
                    widest / 2.0 <= half,
                    "a field of half-width {half} cannot hold {} of word at fit {fit}",
                    widest / 2.0
                );
                // …and the field's law leaves it the caret's own gap: between
                // the widest word's edge and the caret's inner point there is
                // always the pad minus the caret's total reach.
                let gap = half - widest / 2.0 - (FIELD_CARET_EDGE + FIELD_CARET) * fit;
                assert!(
                    gap > 0.0,
                    "the caret sits on the word at fit {fit}: {gap} of room between them"
                );
            }
        }
    }
}
