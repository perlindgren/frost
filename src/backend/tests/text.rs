//! Text expansion: glyph sprites are spliced into the scene in place, off one shared atlas.

use super::super::*;
use super::*;
use crate::Canvas;
use crate::objects::*;
use crate::text;
use std::sync::Arc;

/// The font file used by the expand_text tests, loaded from the crate's
/// asset directory.
fn test_font() -> Arc<[u8]> {
    Arc::from(
        std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/assets/fonts/JameGem08_2026-Regular.ttf"
        ))
        .expect("test font should be readable"),
    )
}

#[test]
fn expand_text_splices_glyph_sprites_in_place() {
    // A text draw between two circle draws must be replaced by its
    // glyph sprites without disturbing the neighbours' positions: the
    // circles keep their slots and the sprites inherit the text's tint,
    // alpha and z.
    let font = test_font();
    let size = 48.0;
    let mut canvas = Canvas::new((800, 600), 1.0);
    let tint = Color {
        r: 1.0,
        g: 0.5,
        b: 0.25,
        a: 1.0,
    };
    canvas.draws = vec![
        Draw::Circle {
            clip: None,
            diagnostic: false,
            center: [-100.0, 0.0],
            radius: 10.0,
            inner: 0.0,
            color: black(),
            z: 0.0,
        },
        Draw::Text {
            clip: None,
            diagnostic: false,
            emission: black(),
            glow: None,
            world: Transform::identity(),
            font: font.clone(),
            text: "hi".to_string(),
            size,
            weight: 400.0,
            color: tint,
            alpha: 0.9,
            lit: 1.0,
            z: 1.0,

            lit_layers: LightLayers::default(),
        },
        Draw::Circle {
            clip: None,
            diagnostic: false,
            center: [100.0, 0.0],
            radius: 10.0,
            inner: 0.0,
            color: black(),
            z: 2.0,
        },
    ];
    let mut caches = text::Caches::default();
    canvas.expand_text(&mut caches);

    // The layout's glyph count is the source of truth for how many
    // sprites the text should produce (every glyph of "hi" has ink).
    let layout = text::layout(&font, "hi", size, 400.0).expect("the test font should shape 'hi'");
    assert_eq!(canvas.draws.len(), 2 + layout.glyphs.len());
    let [Draw::Circle { z: z0, .. }, .., Draw::Circle { z: z1, .. }] = &canvas.draws[..] else {
        panic!("the circles must keep their slots");
    };
    assert_eq!(*z0, 0.0);
    assert_eq!(*z1, 2.0);
    for draw in canvas.draws.iter().skip(1).take(layout.glyphs.len()) {
        let Draw::Sprite {
            size,
            texture_size,
            uv_rect,
            tint,
            alpha,
            lit,
            z,
            ..
        } = draw
        else {
            panic!("every spliced draw must be a sprite");
        };
        assert_eq!(
            *tint,
            Color {
                r: 1.0,
                g: 0.5,
                b: 0.25,
                a: 1.0
            }
        );
        assert_eq!(*alpha, 0.9);
        // The block's `lit` flag passes on to every glyph quad.
        assert_eq!(*lit, 1.0);
        assert_eq!(*z, 1.0);
        // Glyph quads are a sub-rectangle of the 512x512 atlas.
        assert_eq!(*texture_size, [512, 512]);
        assert!(size[0] > 0.0 && size[1] > 0.0);
        assert!(uv_rect[0] < uv_rect[2]);
        assert!(uv_rect[1] < uv_rect[3]);
    }
}

#[test]
fn expand_text_reuses_the_atlas_across_frames() {
    // A second frame with the same font, text and size must not
    // re-rasterize: the atlas data Arc stays the same pointer, so the
    // GPU texture is reused and no bytes are re-uploaded.
    let font = test_font();
    let size: f32 = 48.0;
    let mut caches = text::Caches::default();
    let key = (
        Arc::as_ptr(&font) as *const () as u64,
        size.to_bits(),
        400.0f32.to_bits(),
    );

    let mut frame = || {
        let mut canvas = Canvas::new((800, 600), 1.0);
        canvas.draws = vec![Draw::Text {
            clip: None,
            diagnostic: false,
            emission: black(),
            glow: None,
            world: Transform::identity(),
            font: font.clone(),
            text: "hello world".to_string(),
            size,
            weight: 400.0,
            color: Color {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 1.0,
            },
            alpha: 1.0,
            lit: 0.0,
            z: 0.0,

            lit_layers: LightLayers::default(),
        }];
        canvas.expand_text(&mut caches);
        let Draw::Sprite { data, .. } = &canvas.draws[0] else {
            panic!("the first glyph must be a sprite");
        };
        Arc::as_ptr(data)
    };
    let first = frame();
    let second = frame();
    assert_eq!(first, second, "frame two must reuse the atlas buffer");
    // The atlas was actually registered under its font key.
    assert!(caches.atlases.contains_key(&key));
}

#[test]
fn expand_text_packs_glyphs_first_seen_on_a_later_frame() {
    // The atlas key (font, size, weight) is registered on the first frame; a later
    // frame whose text introduces new glyphs must rasterize them into the
    // same persistent atlas and draw them. The diagnostics readout relies
    // on this: its "FPS" line's glyphs never appear in its "size" line's
    // first-frame text.
    let font = test_font();
    let size = 48.0;
    let mut caches = text::Caches::default();

    let mut frame = |text: &str| -> usize {
        let mut canvas = Canvas::new((800, 600), 1.0);
        canvas.draws = vec![Draw::Text {
            clip: None,
            diagnostic: false,
            emission: black(),
            glow: None,
            world: Transform::identity(),
            font: font.clone(),
            text: text.to_string(),
            size,
            weight: 400.0,
            color: Color {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 1.0,
            },
            alpha: 1.0,
            lit: 0.0,
            z: 0.0,

            lit_layers: LightLayers::default(),
        }];
        canvas.expand_text(&mut caches);
        canvas.draws.len()
    };

    // The first frame seeds the atlas with its seven inked glyphs.
    assert_eq!(frame("800x600"), 7);
    // The second frame's "F", "P", "S" and "5" have never been packed
    // before: all five inked glyphs must be drawn ("8" was packed by the
    // first text; the space has no ink and gets no quad).
    assert_eq!(
        frame("FPS 58"),
        5,
        "glyphs first seen on a later frame must be packed and drawn"
    );
}

#[test]
fn expand_text_at_density_2_bakes_at_the_physical_size_and_lays_out_logically() {
    // The same 24 pt text on a scale-1 and a scale-2 canvas: two atlases
    // keyed by their raster sizes (24 and 48) so each density gets glyphs
    // baked at its own resolution, while the layout stays in logical
    // units: the local quad sizes match between the two runs (up to the
    // raster rounding of each glyph's cell), and every quad's world
    // transform carries the density — twice the scales, and a pixel-space
    // center at twice the place, since the 800x600 user space rasterizes
    // onto a 1600x1200 panel.
    let font = test_font();
    let size = 24.0;
    let white = Color {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 1.0,
    };
    let mut caches = text::Caches::default();
    let mut quads = |scale: f32| -> Vec<([f32; 2], [f32; 2], [f32; 2])> {
        let mut canvas = Canvas::new((800, 600), scale);
        canvas.draws = vec![Draw::Text {
            clip: None,
            diagnostic: false,
            emission: black(),
            glow: None,
            world: Transform::identity(),
            font: font.clone(),
            text: "hi".to_string(),
            size,
            weight: 400.0,
            color: white,
            alpha: 1.0,
            lit: 0.0,
            z: 0.0,

            lit_layers: LightLayers::default(),
        }];
        canvas.expand_text(&mut caches);
        canvas
            .draws
            .iter()
            .map(|draw| match draw {
                Draw::Sprite { world, size, .. } => (*size, world.scales(), world.t),
                other => panic!("expected a glyph sprite, got {other:?}"),
            })
            .collect()
    };
    let one = quads(1.0);
    let two = quads(2.0);
    assert!(!one.is_empty(), "\"hi\" must produce glyph quads");
    assert_eq!(one.len(), two.len());
    // The two densities keep two atlases, each keyed by its raster size:
    // neither can stretch the other's glyphs.
    let base = Arc::as_ptr(&font) as *const () as u64;
    assert!(
        caches
            .atlases
            .contains_key(&(base, 24.0f32.to_bits(), 400.0f32.to_bits()))
    );
    assert!(
        caches
            .atlases
            .contains_key(&(base, 48.0f32.to_bits(), 400.0f32.to_bits()))
    );
    for (a, b) in one.iter().zip(&two) {
        // The logical layout matches within a glyph cell's rounding.
        for axis in 0..2 {
            assert!(
                (a.0[axis] - b.0[axis]).abs() <= 1.0,
                "logical quad size {a:?} vs {b:?}"
            );
            assert!((b.1[axis] - 2.0 * a.1[axis]).abs() <= f32::EPSILON);
            assert!(
                (b.2[axis] - 2.0 * a.2[axis]).abs() <= 2.0,
                "pixel center {a:?} vs {b:?}"
            );
        }
    }
}

#[test]
fn expand_text_big_letters_keep_every_glyph() {
    // Splash-sized text in a display font: Barrfont masks ~1 em tall
    // while its own metrics claim 0.4 em, so the atlas budget must
    // come from the em, not the metrics. At the earlier 2.5-em side
    // the last letter of "EXCELLENT" and "SUPER" fell off the final
    // shelf and was dropped; the 4-em side holds this word with room
    // to spare.
    let font: Arc<[u8]> = Arc::from(
        std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            // The engine's own copy of the pathological font: this is
            // a metrics fixture, and a test of the atlas budget cannot
            // live at the mercy of a game package's asset tree. The
            // game keeps its copy where the game keeps its ink.
            "/assets/fonts/Barrfont-Regular.ttf"
        ))
        .expect("splash font should be readable"),
    );
    let size = 400.0;
    let word = "EXCELLENTSUPERPERFECT";
    let layout = text::layout(&font, word, size, 400.0).expect("splash font should lay out");
    let mut canvas = Canvas::new((800, 600), 1.0);
    canvas.draws = vec![Draw::Text {
        clip: None,
        diagnostic: false,
        emission: black(),
        glow: None,
        world: Transform::identity(),
        font: font.clone(),
        text: word.to_string(),
        size,
        weight: 400.0,
        color: black(),
        alpha: 1.0,
        lit: 1.0,
        z: 0.0,

        lit_layers: LightLayers::default(),
    }];
    let mut caches = text::Caches::default();
    canvas.expand_text(&mut caches);
    let sprites = canvas
        .draws
        .iter()
        .filter(|d| matches!(d, Draw::Sprite { .. }))
        .count();
    assert_eq!(
        sprites,
        layout.glyphs.len(),
        "every glyph of the word should get an atlas cell"
    );
    let atlas = caches
        .atlases
        .values()
        .next()
        .expect("the word packs one atlas");
    assert!(
        atlas.width > 1024,
        "big text should outgrow the side that dropped letters, got {}",
        atlas.width
    );
}
