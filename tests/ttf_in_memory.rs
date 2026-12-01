//! wasm32 targets have no filesystem, so TrueType fonts must be passable as
//! bytes through CompileOptions::font_files, where outlines are compiled to
//! vector strokes without requiring a filesystem or browser font rasterizer.
#![cfg(feature = "render")]

use acadrust::entities::{EntityType, Text};
use acadrust::render::{compile, CompileOptions};
use acadrust::types::Vector3;
use acadrust::CadDocument;

const FONT: &[u8] = include_bytes!("data/acadrust-test.ttf");

fn doc_with_arial_text() -> CadDocument {
    let mut doc = CadDocument::new();
    doc.text_styles.get_mut("Standard").unwrap().font_file = "arial.ttf".to_string();
    let text = Text::with_value("AB", Vector3::new(5.0, 3.0, 0.0)).with_height(10.0);
    doc.add_entity(EntityType::Text(text)).unwrap();
    doc
}

#[test]
fn ttf_bytes_in_font_files_render_as_vector_outlines() {
    let options = CompileOptions {
        font_files: vec![("Arial.TTF".to_string(), FONT.to_vec())],
        ..CompileOptions::default()
    };
    let scene = compile(&doc_with_arial_text(), &options);
    assert!(!scene.strokes.is_empty(), "TrueType glyph outlines should compile to vector strokes");
    assert!(scene.glyphs.is_empty(), "the vector renderer must not defer text to a bitmap or browser font");
    assert!(scene.missing_fonts.is_empty(), "{:?}", scene.missing_fonts);
}

#[test]
fn a_font_found_nowhere_falls_back_to_strokes_and_is_reported() {
    let scene = compile(&doc_with_arial_text(), &CompileOptions::default());
    assert!(scene.glyphs.is_empty());
    assert!(!scene.strokes.is_empty());
    assert_eq!(scene.missing_fonts, vec!["arial.ttf".to_string()]);
}
