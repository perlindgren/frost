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
//!
//! # What stays home
//!
//! Colours that paint one crate's art are not palette roles and stay with the
//! art: the echo's CRT face and phosphor, the analyser grid, the rack's
//! expanded-meter track family and its dragged-card lift, a modal's veil. They
//! may *derive* from palette roles (a modal dims `PANEL`, an overlay dims
//! `BACKDROP`) — that is the arrangement this table exists to make possible.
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
    /// Ink that cannot be used right now: a disabled button's label, an axis
    /// caption the ruler does not print.
    pub disabled: Color,
    // — surfaces, dark to lifted —
    /// The rack's canvas and anything as deep: the ground everything else is
    /// placed on.
    pub backdrop: Color,
    /// A plugin's own window ground, one lift above the canvas it floats in.
    pub stage: Color,
    /// A plate lifted off the canvas: a plugin card, a selected row.
    pub card: Color,
    /// The recess a control sits in: a knob's bore, a fader's groove, a
    /// meter's rail, a scrollbar's track.
    pub bore: Color,
    /// `CARD` one lift up, under the pointer.
    pub card_hover: Color,
    /// The face of every control: knobs, buttons, fields, dialog boxes.
    pub panel: Color,
    /// `PANEL` one lift up, under the pointer or being dragged.
    pub panel_hover: Color,
    /// The layer that floats over everything to be read: tooltip boxes, popup
    /// menus. Near-black by choice.
    pub float: Color,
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
    /// A held peak's marker turned hot while clipping.
    pub clip_marker: Color,
}

/// Tonight's skin, and every panel's default: the deep-indigo dark the family
/// grew up in.
pub const DARK: Palette = Palette {
    text: rgb(235, 230, 241),
    live: rgb(180, 174, 193),
    caption: rgb(170, 164, 183),
    muted: rgb(150, 142, 166),
    wire: rgb(107, 114, 128),
    disabled: rgb(112, 106, 128),
    backdrop: rgb(23, 18, 38),
    stage: rgb(32, 28, 44),
    card: rgb(42, 36, 61),
    bore: rgb(42, 36, 61),
    card_hover: rgb(58, 51, 79),
    panel: rgb(65, 57, 82),
    panel_hover: rgb(83, 73, 106),
    float: rgb(13, 10, 22),
    green: rgb(103, 237, 175),
    amber: rgb(250, 190, 115),
    red: rgb(248, 81, 73),
    clip_track: rgb(78, 28, 36),
    clip_marker: rgb(255, 154, 146),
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
pub const DISABLED: Color = DARK.disabled;
pub const BACKDROP: Color = DARK.backdrop;
pub const STAGE: Color = DARK.stage;
pub const CARD: Color = DARK.card;
pub const BORE: Color = DARK.bore;
pub const CARD_HOVER: Color = DARK.card_hover;
pub const PANEL: Color = DARK.panel;
pub const PANEL_HOVER: Color = DARK.panel_hover;
pub const FLOAT: Color = DARK.float;
pub const GREEN: Color = DARK.green;
pub const AMBER: Color = DARK.amber;
pub const RED: Color = DARK.red;
pub const CLIP_TRACK: Color = DARK.clip_track;
pub const CLIP_MARKER: Color = DARK.clip_marker;

#[cfg(test)]
mod tests {
    use super::*;

    /// Rec. 709 luma — enough to rank an ink's brightness without pretending
    /// to be a colour-management system.
    fn luma(c: Color) -> f32 {
        c.r * 0.2126 + c.g * 0.7152 + c.b * 0.0722
    }

    #[test]
    fn the_ink_ranks_down_from_text_to_disabled() {
        let ramp = [TEXT, LIVE, CAPTION, MUTED, WIRE, DISABLED];
        for pair in ramp.windows(2) {
            assert!(
                luma(pair[0]) > luma(pair[1]),
                "an ink in the middle of the ramp out-shines the one above it: {pair:?}"
            );
        }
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
            DISABLED,
            BACKDROP,
            STAGE,
            CARD,
            BORE,
            CARD_HOVER,
            PANEL,
            PANEL_HOVER,
            FLOAT,
            GREEN,
            AMBER,
            RED,
            CLIP_TRACK,
            CLIP_MARKER,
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
            (DISABLED, DARK.disabled),
            (BACKDROP, DARK.backdrop),
            (STAGE, DARK.stage),
            (CARD, DARK.card),
            (BORE, DARK.bore),
            (CARD_HOVER, DARK.card_hover),
            (PANEL, DARK.panel),
            (PANEL_HOVER, DARK.panel_hover),
            (FLOAT, DARK.float),
            (GREEN, DARK.green),
            (AMBER, DARK.amber),
            (RED, DARK.red),
            (CLIP_TRACK, DARK.clip_track),
            (CLIP_MARKER, DARK.clip_marker),
        ];
        for (alias, field) in published {
            assert_eq!(alias, field);
        }
    }
}
