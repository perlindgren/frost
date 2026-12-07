//! One palette, many skins: every colour this family draws with, named for
//! what it does.
//!
//! A census of every panel in the workspace — the rack, the eight plugins, and
//! nice-common's own widgets — found about forty distinct values and two
//! generations that had been drawing side by side for years: the house set the
//! knob published, and a darker generation that the rack's chrome, the tuner's
//! gauge and the dropdown had each grown on their own, under the same names
//! (`DIM`, `TRACK`, `MENU_BG`, `FG`) so that reading one file told you nothing
//! about the others. Where the two disagreed on a role, this table keeps the
//! value the majority of the screen shows, and this document records every
//! such ruling. The deltas are small on purpose; a palette rewrite that is
//! noticeable is a design change, and a design change gets its own commit.
//!
//! The naming rule is the one the knob already used: a colour is called after
//! the thing it is for, not the thing it is. `TEXT` is ink, `WIRE` is the grey
//! of cables and scale ticks, `CARD` is the plate a plugin sits on. The three
//! signal colours keep their colour-words, because a traffic light's names are
//! its purposes and everyone in the family has always known which is which.
//!
//! # The ramp
//!
//! Surfaces climb from the dark: `BACKDROP` is the rack's canvas, `STAGE` a
//! plugin's own ground, `CARD` a plate lifted off the canvas, `PANEL` the face
//! of every control, and each `*_HOVER` is one lift for the pointer. `BORE` is
//! the recess a control sits *in* — a knob's hole, a fader's groove, a meter's
//! rail — and shares `CARD`'s number in the dark skin: one is a hole punched
//! down into a face, the other a plate raised off the ground, and a light skin
//! may well want them apart. `FLOAT` is the layer above all of them — tooltips,
//! popups — and is allowed to be near-black because it covers the world to be
//! read.
//!
//! # Rulings this file made
//!
//! - The dropdown's greens and ambers (`74,222,128` / `232,163,61`) and the
//!   tuner's matching pair retire to the house `GREEN`/`AMBER`; the tuner's
//!   gauge is the one place the change is visible, and its own comment says it
//!   was always trying to be frost-style.
//! - Two off-whites (`230,230,234` beside `235,230,241`) become one `TEXT`,
//!   as do the rack's readout whites `226,232,240` and `220,215,232`; two
//!   recess near-blacks (`46,40,60` beside `42,36,61`) become one `BORE`; the
//!   caption greys `150,145,164`, `170,164,185` and `160,154,175` join
//!   `MUTED` and `CAPTION`, and the CPU label `190,185,204` joins `LIVE`.
//!   None of these is visible; they are listed because they were in the
//!   census.
//! - The settings page's popup ground (`45,39,59`) retires to `FLOAT`: the
//!   dropdown's own comment called the page-tint variant invisible, and every
//!   popup the operator actually opens was already near-black.
//! - The rack's second amber (`232,163,61` — status line, settings cog) joins
//!   `AMBER` where the plugins' news lines and cog hovers have lived all
//!   along; one voice, one colour.
//! - The cog's resting tint `180,174,193`, mixed by hand in seven crates and
//!   named in none, is finally named: `LIVE`, borrowing the history arrows'
//!   word for the same idea — ready, untouched.
//! - The art bucket, reviewed: the census first left twelve numbers with the
//!   crate that draws them. Asking each one question — *would this change
//!   under a light skin?* — found eleven that would (a paused plate, a dragged
//!   card, an expanded meter's rails, even the grey of an absent arrow), and
//!   they are roles now, each still drawn by exactly one crate but skinned
//!   with every other colour. A single-crate owner was never a reason for a
//!   colour to opt out of the theme. The twelfth answer is a glass tube; see
//!   *What stays home*.
//!
//! # What stays home
//!
//! Exactly one value declines a skin: the echo's magic-eye tube — its CRT
//! face and the phosphor glow computed from the drum's level. It is a picture
//! of a physical device, in the way a plugin's artwork is, and a light theme
//! that lightened the tube would be repainting an object rather than a
//! surface. Colours that *derive* from roles — a modal's veil, its button
//! faces scaled from `PANEL`, every translucent overlay — need no field of
//! their own either: they follow their role into every skin on their own,
//! which is the whole point of deriving.
use frost::Color;

/// The same eight-bit split every private helper carried, kept to one body.
const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a: 1.0,
    }
}

/// A complete set of the family's colour roles. A skin — tonight, the dark one
/// below — is exactly one value of this type; "a light theme" or "the host's
/// chrome" will be another value, not another sweep across ten crates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    // — ink, brightest to dimmest —
    /// What you are meant to read: values, names, titles.
    pub text: Color,
    /// Ready and untouched: the settings cog at rest, an undo arrow with
    /// something to undo. Hover promotes a control's ink to `AMBER`.
    pub live: Color,
    /// Small print: row captions, hints, a field's disabled value.
    pub caption: Color,
    /// Deliberately unemphasised: rail end-ticks, the inactive A/B name, a
    /// paused card's title.
    pub muted: Color,
    /// The grey of the machine's drawings, not of its words: cables, meter
    /// scale ticks, an idle scrollbar thumb.
    pub wire: Color,
    /// `WIRE` one lift for the pointer: the mark on a cable saying it takes
    /// clicks. Stays under `LIVE` — a hoverable wire never out-shines a cog
    /// waiting untouched.
    pub wire_hover: Color,
    /// Ink that cannot be used right now: a disabled button's label, a knob
    /// that only reports, an axis caption the ruler does not print.
    pub disabled: Color,
    /// Absence, not idleness: the arrow with nothing to undo, one shade under
    /// every ink that could pass for present. The light skin will lift it as
    /// surely as it lifts the rest.
    pub empty: Color,
    // — surfaces, dark to lifted —
    /// The rack's canvas and anything as deep: the ground everything else is
    /// placed on.
    pub backdrop: Color,
    /// A plugin's own window ground, one lift above the canvas it floats in.
    pub stage: Color,
    /// A plate lifted off the canvas: a plugin card, a selected row.
    pub card: Color,
    /// A paused plate's face: sunk under its own ground, so a stopped plugin
    /// reads as still placed but no longer playing.
    pub card_paused: Color,
    /// `CARD` one lift up, under the pointer.
    pub card_hover: Color,
    /// A plate in flight: a card the pointer has picked up, above every plate
    /// at rest and below the control face the pointer answers to.
    pub card_drag: Color,
    /// The recess a control sits in: a knob's bore, a fader's groove, a
    /// meter's rail, a scrollbar's track.
    pub bore: Color,
    /// The face of every control: knobs, buttons, fields, dialog boxes.
    pub panel: Color,
    /// `PANEL` one lift up, under the pointer or being dragged.
    pub panel_hover: Color,
    /// The layer that floats over everything to be read: tooltip boxes, popup
    /// menus. Near-black by choice.
    pub float: Color,
    /// A graph's floor: the analyser's pit, the expanded meter's track —
    /// whatever is drawn over it is meant to float.
    pub plot: Color,
    /// A plot's floor under the pointer.
    pub plot_hover: Color,
    /// The hairlines of a plot — dB lines, decade steps — dark enough to sit
    /// behind every trace drawn over them.
    pub grid: Color,
    // — signals —
    /// At rest, on track, at gate: a value's normal ink, a level bar, an
    /// in-tune needle.
    pub green: Color,
    /// Touched or worth a look: the grabbed control, the held peak, a bypassed
    /// block, a word from the machine.
    pub amber: Color,
    /// Over: true peak over full scale, a budget blown. Kept distinct from
    /// `AMBER` so "loud" never reads as "attention".
    pub red: Color,
    /// A meter's rail tinted while its level is clipping.
    pub clip_track: Color,
    /// `CLIP_TRACK` one lift up, under the pointer.
    pub clip_track_hover: Color,
    /// A held peak's marker turned hot while clipping.
    pub clip_marker: Color,
    /// A scale tick in the clipping red: ordinary ticks are `WIRE`, these are
    /// being crossed.
    pub tick_clip: Color,
    /// The held-peak line, dimmed so the trim line riding over it wins.
    pub peak_hold: Color,
    /// The gain/trim line riding the meter: the brightest pixel in that
    /// picture — which a light skin will surely not keep white.
    pub trim_line: Color,
    /// The red of a delete affordance: destructive without alarm, one glance
    /// softer than `RED`.
    pub delete_ink: Color,
}

/// Tonight's skin, and every panel's default: the deep-indigo dark the family
/// grew up in.
pub const DARK: Palette = Palette {
    text: rgb(235, 230, 241),
    live: rgb(180, 174, 193),
    caption: rgb(170, 164, 183),
    muted: rgb(150, 142, 166),
    wire: rgb(107, 114, 128),
    wire_hover: rgb(163, 169, 182),
    disabled: rgb(112, 106, 128),
    empty: rgb(88, 84, 102),
    backdrop: rgb(23, 18, 38),
    stage: rgb(32, 28, 44),
    card: rgb(42, 36, 61),
    card_paused: rgb(26, 24, 33),
    card_hover: rgb(58, 51, 79),
    card_drag: rgb(75, 62, 100),
    bore: rgb(42, 36, 61),
    panel: rgb(65, 57, 82),
    panel_hover: rgb(83, 73, 106),
    float: rgb(13, 10, 22),
    plot: rgb(26, 22, 36),
    plot_hover: rgb(45, 38, 64),
    grid: rgb(40, 35, 52),
    green: rgb(103, 237, 175),
    amber: rgb(250, 190, 115),
    red: rgb(248, 81, 73),
    clip_track: rgb(78, 28, 36),
    clip_track_hover: rgb(97, 35, 45),
    clip_marker: rgb(255, 154, 146),
    tick_clip: rgb(188, 62, 56),
    peak_hold: rgb(148, 163, 184),
    trim_line: rgb(255, 255, 255),
    delete_ink: rgb(220, 160, 160),
};

// The roles as they will be called at the ten call sites this table replaces.
// Every drawing code lives in a `const` context today (a static table, a
// `const fn` builder), so the roles are published as consts bound to the dark
// skin; a runtime skin will thread a `Palette` value and these names will
// become its default *use*, not its definition.
pub const TEXT: Color = DARK.text;
pub const LIVE: Color = DARK.live;
pub const CAPTION: Color = DARK.caption;
pub const MUTED: Color = DARK.muted;
pub const WIRE: Color = DARK.wire;
pub const WIRE_HOVER: Color = DARK.wire_hover;
pub const DISABLED: Color = DARK.disabled;
pub const EMPTY: Color = DARK.empty;
pub const BACKDROP: Color = DARK.backdrop;
pub const STAGE: Color = DARK.stage;
pub const CARD: Color = DARK.card;
pub const CARD_PAUSED: Color = DARK.card_paused;
pub const CARD_HOVER: Color = DARK.card_hover;
pub const CARD_DRAG: Color = DARK.card_drag;
pub const BORE: Color = DARK.bore;
pub const PANEL: Color = DARK.panel;
pub const PANEL_HOVER: Color = DARK.panel_hover;
pub const FLOAT: Color = DARK.float;
pub const PLOT: Color = DARK.plot;
pub const PLOT_HOVER: Color = DARK.plot_hover;
pub const GRID: Color = DARK.grid;
pub const GREEN: Color = DARK.green;
pub const AMBER: Color = DARK.amber;
pub const RED: Color = DARK.red;
pub const CLIP_TRACK: Color = DARK.clip_track;
pub const CLIP_TRACK_HOVER: Color = DARK.clip_track_hover;
pub const CLIP_MARKER: Color = DARK.clip_marker;
pub const TICK_CLIP: Color = DARK.tick_clip;
pub const PEAK_HOLD: Color = DARK.peak_hold;
pub const TRIM_LINE: Color = DARK.trim_line;
pub const DELETE_INK: Color = DARK.delete_ink;

#[cfg(test)]
mod tests {
    use super::*;

    /// Rec. 709 luma — enough to rank an ink's brightness without pretending
    /// to be a colour-management system.
    fn luma(c: Color) -> f32 {
        c.r * 0.2126 + c.g * 0.7152 + c.b * 0.0722
    }

    #[test]
    fn the_ink_ranks_down_from_text_to_absence() {
        let ramp = [TEXT, LIVE, CAPTION, MUTED, WIRE, DISABLED, EMPTY];
        for pair in ramp.windows(2) {
            assert!(
                luma(pair[0]) > luma(pair[1]),
                "an ink in the middle of the ramp out-shines the one above it: {pair:?}"
            );
        }
    }

    #[test]
    fn a_wire_lifts_toward_live_but_never_outshines_it() {
        // The hoverable grey climbs toward the untouched-cog ink, so a wire
        // inviting a click reads as ready — but chrome never out-shines the
        // chrome that is ready untouched.
        assert!(luma(WIRE) < luma(WIRE_HOVER));
        assert!(luma(WIRE_HOVER) < luma(LIVE));
    }

    #[test]
    fn a_plot_floats_above_its_floor_and_its_grid() {
        // Whatever a graph draws sits over GRID over PLOT; the floor stays
        // under the surface it is cut into, too, or the cut is not a cut.
        assert!(luma(PLOT) < luma(PLOT_HOVER));
        assert!(luma(PLOT) < luma(GRID));
        assert!(luma(PLOT) < luma(STAGE));
    }

    #[test]
    fn a_dragged_plate_lifts_above_every_resting_one() {
        // A card in flight reads above the cards it passes and below the face
        // of the control the pointer actually answers to; and a paused plate
        // sinks the other way, under the ground it sits on.
        assert!(luma(CARD_HOVER) < luma(CARD_DRAG));
        assert!(luma(CARD_DRAG) < luma(PANEL_HOVER));
        assert!(luma(BACKDROP) < luma(CARD_PAUSED));
        assert!(luma(CARD_PAUSED) < luma(STAGE));
    }

    #[test]
    fn the_meter_reads_in_the_right_order() {
        // The trim line wins every argument on its track, the held peak hides
        // under it, and a clip state lifts but never out-shines the clip ink
        // itself.
        assert!(luma(PEAK_HOLD) < luma(TRIM_LINE));
        assert!(luma(TRIM_LINE) > luma(TEXT));
        assert!(luma(CLIP_TRACK) < luma(CLIP_TRACK_HOVER));
        assert!(luma(CLIP_TRACK_HOVER) < luma(TICK_CLIP));
    }

    #[test]
    fn the_surfaces_climb_from_backdrop_to_panel_hover() {
        let ramp = [BACKDROP, STAGE, CARD, CARD_HOVER, PANEL, PANEL_HOVER];
        for pair in ramp.windows(2) {
            assert!(
                luma(pair[0]) < luma(pair[1]),
                "a surface is not lighter than the one it is lifted from: {pair:?}"
            );
        }
    }

    #[test]
    fn the_float_is_the_darkest_thing_it_covers() {
        // A popup reads by covering the world; if a skin ever lifts FLOAT above
        // the surfaces it floats over, this says so before the operator does.
        assert!(luma(FLOAT) < luma(CARD));
        assert!(luma(FLOAT) < luma(BACKDROP));
    }

    #[test]
    fn the_signals_cannot_be_confused_for_each_other() {
        let trio = [GREEN, AMBER, RED];
        for a in &trio {
            for b in &trio {
                let d = (a.r - b.r).powi(2) + (a.g - b.g).powi(2) + (a.b - b.b).powi(2);
                assert!(
                    a == b || d > 0.16,
                    "two signals are one glance apart: {a:?} {b:?}"
                );
            }
        }
        assert!(luma(AMBER) < luma(TEXT)); // a held peak must not read as ink
        assert!(clip_track_is_darker_than_its_signal());
    }

    /// A clip's rail tints its `BORE` red; it must stay behind the red it
    /// warns about.
    fn clip_track_is_darker_than_its_signal() -> bool {
        luma(CLIP_TRACK) < luma(RED)
    }

    #[test]
    fn the_dark_skin_pitches_bore_and_card_as_one_number() {
        // Deliberate, and pinned: in the dark skin the hole a control sits in
        // and the plate it stands on are the same recess-dark violet. A skin
        // that separates them is fine — but it will do so on purpose, and this
        // test will make it say so in the diff.
        assert_eq!(DARK.bore, DARK.card);
    }

    #[test]
    fn every_role_ships_opaque() {
        // Alpha belongs to the drawing, not to the palette: a role that ships
        // translucent would surprise every widget that overlays it with its
        // own alpha.
        let roles = [
            TEXT,
            LIVE,
            CAPTION,
            MUTED,
            WIRE,
            WIRE_HOVER,
            DISABLED,
            EMPTY,
            BACKDROP,
            STAGE,
            CARD,
            CARD_PAUSED,
            BORE,
            CARD_HOVER,
            CARD_DRAG,
            PANEL,
            PANEL_HOVER,
            FLOAT,
            PLOT,
            PLOT_HOVER,
            GRID,
            GREEN,
            AMBER,
            RED,
            CLIP_TRACK,
            CLIP_TRACK_HOVER,
            CLIP_MARKER,
            TICK_CLIP,
            PEAK_HOLD,
            TRIM_LINE,
            DELETE_INK,
        ];
        for c in roles {
            assert_eq!(c.a, 1.0, "a role shipped translucent: {c:?}");
        }
    }

    #[test]
    fn the_names_answer_to_the_dark_skin() {
        // The consts are spelled out beside the struct rather than generated
        // from it; if one drifts off DARK, the call sites and the skins part
        // ways, and that must not happen quietly.
        let published = [
            (TEXT, DARK.text),
            (LIVE, DARK.live),
            (CAPTION, DARK.caption),
            (MUTED, DARK.muted),
            (WIRE, DARK.wire),
            (WIRE_HOVER, DARK.wire_hover),
            (DISABLED, DARK.disabled),
            (EMPTY, DARK.empty),
            (BACKDROP, DARK.backdrop),
            (STAGE, DARK.stage),
            (CARD, DARK.card),
            (CARD_PAUSED, DARK.card_paused),
            (CARD_HOVER, DARK.card_hover),
            (CARD_DRAG, DARK.card_drag),
            (BORE, DARK.bore),
            (PANEL, DARK.panel),
            (PANEL_HOVER, DARK.panel_hover),
            (FLOAT, DARK.float),
            (PLOT, DARK.plot),
            (PLOT_HOVER, DARK.plot_hover),
            (GRID, DARK.grid),
            (GREEN, DARK.green),
            (AMBER, DARK.amber),
            (RED, DARK.red),
            (CLIP_TRACK, DARK.clip_track),
            (CLIP_TRACK_HOVER, DARK.clip_track_hover),
            (CLIP_MARKER, DARK.clip_marker),
            (TICK_CLIP, DARK.tick_clip),
            (PEAK_HOLD, DARK.peak_hold),
            (TRIM_LINE, DARK.trim_line),
            (DELETE_INK, DARK.delete_ink),
        ];
        for (alias, field) in published {
            assert_eq!(alias, field);
        }
    }
}
