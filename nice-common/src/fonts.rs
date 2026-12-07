//! One icon font for the family, owned by the crate the family already shares.
//!
//! `FluentSystemIcons-Regular.ttf` lived in `nice-tuner/assets/fonts/` while six
//! plugins and the rack embedded it from beside their own icons, by a path no
//! manifest can call a dependency. `tools/gate-plan.py` grew a scan for
//! `include_bytes!` precisely because cargo cannot see such edges: before it, a
//! change to that one file planned as a tuner change left the seven suites that
//! bake the font in standing aside. Fira Code, the text font, has always come
//! from the shared `assets/fonts/` at the root; the icon font was the one asset
//! everybody used and one plugin owned.
//!
//! So the file, its MIT notice and its provenance README moved here, beside the
//! widgets that take a font as an argument, and the path no longer leaves the
//! package that embeds it. `cargo xtask bundle` reads the notice out of this
//! directory and writes it into every bundle the workspace builds.
//!
//! The glyphs the family draws are named here too, because a glyph is only a
//! number: the settings cog alone was written out as `U+F6AA` in eleven files, and
//! a number at an unrelated call site says neither what it is nor that a
//! neighbouring panel draws the same one.
use std::sync::{Arc, OnceLock};

/// The settings cogwheel: `ic_fluent_settings_24_regular`.
pub const ICON_SETTINGS: char = '\u{f6aa}';
/// Undo: `ic_fluent_arrow_undo_24_regular`, the glyph the rack draws beside its
/// cog and every plugin panel draws beside its own.
pub const ICON_UNDO: char = '\u{f19a}';
/// Load presets: `ic_fluent_folder_open_24_regular`.
pub const ICON_PRESET_LOAD: char = '\u{f42f}';
/// Save presets: `ic_fluent_save_24_regular`.
pub const ICON_PRESET_SAVE: char = '\u{f680}';
/// Redo: `ic_fluent_arrow_redo_24_regular`.
pub const ICON_REDO: char = '\u{f16f}';

/// Toolbar dimensions shared by Nice Rack and every plugin editor, in logical pixels.
pub const TOOLBAR_ICON_SIZE: f32 = 28.0;
pub const TOOLBAR_ICON_PITCH: f32 = 42.0;
pub const TOOLBAR_ICON_TOUCH: f32 = 18.0;

/// The family's icon font, embedded once: unmodified Fluent System Icons
/// Regular, shared as `Arc<[u8]>` so every editor hands the same bytes to the
/// renderer and the shapes behind them are shared too.
///
/// `assets/fonts/README.md` carries the upstream commit and the hash of these
/// exact bytes; `assets/fonts/LICENSE-FluentSystemIcons.txt` is the MIT notice
/// that has to travel with them.
pub fn icon_font() -> Arc<[u8]> {
    static BYTES: &[u8] = include_bytes!("../assets/fonts/FluentSystemIcons-Regular.ttf");
    static FONT: OnceLock<Arc<[u8]>> = OnceLock::new();
    FONT.get_or_init(|| Arc::from(BYTES)).clone()
}

#[cfg(test)]
mod tests {
    use super::{
        ICON_PRESET_LOAD, ICON_PRESET_SAVE, ICON_REDO, ICON_SETTINGS, ICON_UNDO, icon_font,
    };
    use std::sync::Arc;

    /// The name map that ships beside the font, read by the one test that needs
    /// it: a glyph constant is a number, and only this file says which glyph the
    /// number is.
    const NAMES: &str = include_str!("../assets/fonts/FluentSystemIcons-Regular.json");

    /// The four bytes of a table tag in an sfnt table directory.
    fn tag(font: &[u8], at: usize) -> [u8; 4] {
        font[at..at + 4].try_into().unwrap()
    }

    /// Walk the table directory of the bytes actually embedded, and return the
    /// tags it lists.
    ///
    /// A `font()` that hands back 2.9 MB of something else compiles, links, and
    /// shows squares. The README's SHA-256 is the authority on *which* font
    /// this is; this is the cheaper question — that the embedded bytes are a
    /// TrueType font with the tables a text run needs, read from the file this
    /// crate embeds rather than the one the prose describes.
    fn tables(font: &[u8]) -> Vec<[u8; 4]> {
        assert!(font.len() > 12, "the embedded icon font is truncated");
        assert_eq!(
            &font[0..4],
            &[0x00, 0x01, 0x00, 0x00],
            "the embedded icon font is not a TrueType font"
        );
        let count = u16::from_be_bytes([font[4], font[5]]) as usize;
        assert!(count > 0, "the embedded icon font declares no tables");
        (0..count).map(|i| tag(font, 12 + i * 16)).collect()
    }

    /// The code point the shipped name map gives a glyph name.
    ///
    /// Read by hand rather than with a JSON parser because the map is a flat
    /// object of `"name": number` pairs, and this is the only thing in the
    /// workspace that reads it.
    fn code_point(map: &str, name: &str) -> u32 {
        let key = format!("\"{name}\": ");
        let at = map
            .find(&key)
            .unwrap_or_else(|| panic!("the name map has no '{name}'"));
        map[at + key.len()..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse()
            .expect("the name map gives a code point as digits")
    }

    /// A constant naming the wrong glyph compiles, draws, and shows the operator
    /// an arrow they did not ask for. The name map is what the font's own upstream
    /// publishes, so it is the thing to check the constants against.
    #[test]
    fn the_named_glyphs_are_the_glyphs_the_font_carries() {
        for (name, glyph) in [
            ("ic_fluent_settings_24_regular", ICON_SETTINGS),
            ("ic_fluent_arrow_undo_24_regular", ICON_UNDO),
            ("ic_fluent_arrow_redo_24_regular", ICON_REDO),
            ("ic_fluent_folder_open_24_regular", ICON_PRESET_LOAD),
            ("ic_fluent_save_24_regular", ICON_PRESET_SAVE),
        ] {
            assert_eq!(
                glyph as u32,
                code_point(NAMES, name),
                "'{name}' is not the glyph this constant names"
            );
        }
    }

    #[test]
    fn the_embedded_font_is_a_font() {
        let font = icon_font();
        let listed = tables(&font);
        for want in [b"cmap", b"head", b"hhea", b"hmtx", b"glyf", b"OS/2"] {
            assert!(
                listed.iter().any(|t| t == want),
                "the embedded icon font has no '{}' table; its directory lists {}",
                std::str::from_utf8(want).unwrap(),
                listed.len()
            );
        }
    }

    /// `Arc::from` of the same static every time means one allocation shared by
    /// every panel, which is the reason the family calls this instead of
    /// embedding the file itself: the renderer keys its glyph shapes on the
    /// pointer.
    #[test]
    fn every_call_hands_back_the_same_bytes() {
        let first = icon_font();
        let second = icon_font();
        assert!(Arc::ptr_eq(&first, &second), "each call copied the font");
    }
}
