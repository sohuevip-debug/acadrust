//! Place SHX strokes for a single-line label.

use crate::types::{Matrix3, Vector2, Vector3};

use super::shx::ShapeFont;

pub(crate) struct GlyphLabel<'a> {
    pub text: &'a str,
    pub shape_number: Option<u16>,
    pub insertion: Vector3,
    pub alignment: Vector3,
    pub use_alignment: bool,
    pub height: f64,
    pub rotation: f64,
    pub width_factor: f64,
    pub oblique: f64,
    pub horizontal: u8,
    pub vertical: u8,
    pub normal: Vector3,
    pub backward: bool,
    pub upside_down: bool,
    /// True when the text style uses vertical glyph layout.
    pub vertical_text: bool,
}

pub(crate) fn place_label(font: &ShapeFont, label: &GlyphLabel<'_>) -> Vec<Vec<Vector3>> {
    place_label_with_glyph(
        label,
        font.above(),
        |ch| font.glyph_for_char_with_orientation(ch, label.vertical_text),
        |number| font.glyph_with_orientation(number, label.vertical_text),
    )
}

/// Place a label using the primary SHX for single-byte characters and the
/// configured Big Font for characters representable as a two-byte code.
pub(crate) fn place_label_with_big_font(
    primary: &ShapeFont,
    big: Option<&ShapeFont>,
    fallback: &ShapeFont,
    encoding: &'static encoding_rs::Encoding,
    label: &GlyphLabel<'_>,
) -> Vec<Vec<Vector3>> {
    let big_fonts: Vec<(ShapeFont, &'static encoding_rs::Encoding)> =
        big.into_iter().map(|font| (font.clone(), encoding)).collect();
    place_label_with_big_fonts(primary, &big_fonts, fallback, label)
}

/// Place a label using the primary SHX plus an ordered list of BIGFONT faces.
///
/// This follows MTextRenderer's loaded-BIGFONT lookup policy: use the
/// style-configured face first, then other loaded CJK BIGFONT faces. Each face
/// is encoded with its own code page and normalized to the primary face's
/// cap-height before placement.
pub(crate) fn place_label_with_big_fonts(
    primary: &ShapeFont,
    big_fonts: &[(ShapeFont, &'static encoding_rs::Encoding)],
    fallback: &ShapeFont,
    label: &GlyphLabel<'_>,
) -> Vec<Vec<Vector3>> {
    place_label_with_glyph(
        label,
        primary.above(),
        |ch| {
            if let Some(number) = primary.western_glyph_number(ch) {
                return primary.glyph_with_orientation(number, label.vertical_text);
            }
            let character = ch.to_string();
            for (font, encoding) in big_fonts {
                let (encoded, _, had_errors) = encoding.encode(&character);
                if !had_errors && encoded.len() == 2 {
                    let number = u16::from_be_bytes([encoded[0], encoded[1]]);
                    if font.contains_number(number) {
                        return normalized_glyph(font, number, primary.above(), label.vertical_text);
                    }
                }
            }
            // Keep unsupported text visible using the conventional SHX '?'.
            normalized_glyph(fallback, b'?' as u16, primary.above(), label.vertical_text)
        },
        |number| primary.glyph_with_orientation(number, label.vertical_text),
    )
}

fn normalized_glyph(
    font: &ShapeFont,
    number: u16,
    target_above: f64,
    vertical_text: bool,
) -> (Vec<Vec<Vector2>>, f64) {
    let (mut strokes, advance) = font.glyph_with_orientation(number, vertical_text);

    // BIGFONT interpreters may already expand the 0x8E/0x8F cell routines
    // into near-em-sized stroke coordinates, while the header's "above"
    // metric remains the native 64-unit cell height. Scaling those strokes
    // by target_above / font.above() a second time collapses CJK glyphs into
    // tiny dots. Normalize visible ink by its measured height instead.
    let (min_y, max_y) = strokes
        .iter()
        .flatten()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(min_y, max_y), point| {
            (min_y.min(point.y), max_y.max(point.y))
        });
    let ink_height = max_y - min_y;
    let stroke_scale = if ink_height.is_finite() && ink_height > 1e-9 {
        target_above / ink_height
    } else {
        target_above / font.above().max(1e-9)
    };
    for stroke in &mut strokes {
        for point in stroke {
            *point = *point * stroke_scale;
        }
    }

    // The pen advance is still expressed in the font's native cell units;
    // unlike the already-expanded stroke geometry, it must use header metrics.
    let advance_scale = target_above / font.above().max(1e-9);
    (strokes, advance * advance_scale)
}

fn place_label_with_glyph(
    label: &GlyphLabel<'_>,
    above: f64,
    mut glyph: impl FnMut(char) -> (Vec<Vec<Vector2>>, f64),
    mut shape_glyph: impl FnMut(u16) -> (Vec<Vec<Vector2>>, f64),
) -> Vec<Vec<Vector3>> {
    let width_factor = if label.width_factor == 0.0 {
        1.0
    } else {
        label.width_factor
    };
    let unit = if label.height > 0.0 {
        label.height / above.max(1e-9)
    } else {
        1.0
    };
    let mut cursor = 0.0;
    let mut vertical_cursor = 0.0;
    let mut local = Vec::new();
    if let Some(number) = label.shape_number {
        let (strokes, advance) = shape_glyph(number);
        push_strokes(
            &mut local,
            &strokes,
            if label.vertical_text { 0.0 } else { cursor },
            if label.vertical_text { 0.0 } else { vertical_cursor },
            width_factor,
        );
        if label.vertical_text {
            vertical_cursor += above;
        } else {
            cursor += advance * width_factor;
        }
    } else {
        for ch in label.text.chars() {
            if ch == '\r' {
                continue;
            }
            let (strokes, advance) = glyph(ch);
            push_strokes(
                &mut local,
                &strokes,
                if label.vertical_text { 0.0 } else { cursor },
                if label.vertical_text { -vertical_cursor } else { 0.0 },
                width_factor,
            );
            if label.vertical_text {
                vertical_cursor += above;
            } else {
                cursor += advance * width_factor;
            }
        }
    }
    let mut shift_x = match label.horizontal {
        1 | 4 => -cursor * 0.5,
        2 => -cursor,
        _ => 0.0,
    };
    let mut shift_y = if label.vertical_text {
        match label.vertical {
            2 => vertical_cursor * 0.5,
            3 => vertical_cursor,
            _ => 0.0,
        }
    } else {
        match label.vertical {
            2 => -above * 0.5,
            3 => -above,
            _ => 0.0,
        }
    };
    if label.horizontal == 4 {
        shift_x = -cursor * 0.5;
        shift_y = if label.vertical_text {
            vertical_cursor * 0.5
        } else {
            -above * 0.5
        };
    }
    if label.backward {
        shift_x = -shift_x;
    }
    let anchor = if label.use_alignment {
        label.alignment
    } else {
        label.insertion
    };
    let basis = Matrix3::arbitrary_axis(label.normal);
    let rotation = Matrix3::rotation_z(label.rotation);
    let oblique = label.oblique.tan();
    local
        .into_iter()
        .map(|stroke| {
            stroke
                .into_iter()
                .map(|point| {
                    let mut x = point.x + shift_x;
                    let mut y = point.y + shift_y;
                    if label.backward {
                        x = -x;
                    }
                    if label.upside_down {
                        y = -y;
                    }
                    x += y * oblique;
                    anchor + basis * (rotation * Vector3::new(x * unit, y * unit, 0.0))
                })
                .collect()
        })
        .collect()
}

fn push_strokes(
    out: &mut Vec<Vec<Vector2>>,
    strokes: &[Vec<Vector2>],
    cursor_x: f64,
    cursor_y: f64,
    width_factor: f64,
) {
    for stroke in strokes {
        out.push(
            stroke
                .iter()
                .map(|point| {
                    Vector2::new(
                        point.x * width_factor + cursor_x,
                        point.y + cursor_y,
                    )
                })
                .collect(),
        );
    }
}

#[cfg(test)]
mod big_font_tests {
    use super::*;

    fn shape_font(source: &str) -> ShapeFont {
        ShapeFont::load_bytes(source.as_bytes()).expect("valid test SHP font")
    }

    fn label(text: &str) -> GlyphLabel<'_> {
        GlyphLabel {
            text,
            shape_number: None,
            insertion: Vector3::ZERO,
            alignment: Vector3::ZERO,
            use_alignment: false,
            height: 1.0,
            rotation: 0.0,
            width_factor: 1.0,
            oblique: 0.0,
            horizontal: 0,
            vertical: 0,
            normal: Vector3::UNIT_Z,
            backward: false,
            upside_down: false,
            vertical_text: false,
        }
    }

    #[test]
    fn vertical_style_stacks_shx_glyphs_down_the_column() {
        let font = shape_font(
            r#"*0,4,TEST
6,2,0,0
*65,4,A
1,8,(1,0),0
*66,4,B
1,8,(1,0),0
"#,
        );
        let mut vertical = label("AB");
        vertical.vertical_text = true;
        let strokes = place_label(&font, &vertical);
        assert_eq!(strokes.len(), 2);
        assert!((strokes[0][0].y - 0.0).abs() < 1e-6);
        assert!((strokes[1][0].y + 1.0).abs() < 1e-6);
        assert!((strokes[0][0].x - strokes[1][0].x).abs() < 1e-6);
    }

    #[test]
    fn western_missing_from_primary_uses_simplex_fallback() {
        let primary = shape_font(r#"*0,4,PRIMARY
6,2,0,0
"#);
        let simplex = shape_font(
            r#"*0,4,SIMPLEX
6,2,0,0
*66,12,B
1,8,(4,6),8,(4,-6),2,8,(2,0),0
"#,
        );
        let strokes = place_label_with_big_font(
            &primary,
            None,
            &simplex,
            encoding_rs::GBK,
            &label("B"),
        );
        assert!(!strokes.is_empty(), "missing Western glyph should use simplex");
    }

    #[test]
    fn chinese_glyph_uses_gbk_big_font() {
        // GBK("中") is D6 D0, stored as the Big Font shape number 0xD6D0.
        let primary = shape_font(r#"*0,4,PRIMARY
6,2,0,0
"#);
        let big = shape_font(
            r#"*0,4,BIG
6,2,0,0
*54992,12,CJK
1,8,(4,6),8,(4,-6),2,8,(2,0),0
"#,
        );
        let simplex = shape_font(r#"*0,4,SIMPLEX
6,2,0,0
"#);
        let strokes = place_label_with_big_font(
            &primary,
            Some(&big),
            &simplex,
            encoding_rs::GBK,
            &label("中"),
        );
        assert!(!strokes.is_empty(), "Chinese glyph should come from Big Font");
    }

    #[test]
    fn chinese_glyph_searches_later_bigfont_faces_before_question_mark_fallback() {
        let primary = shape_font(r#"*0,4,PRIMARY
6,2,0,0
"#);
        let first_big = shape_font(r#"*0,4,FIRST
6,2,0,0
*1234,12,OTHER
1,8,(4,6),8,(4,-6),2,8,(2,0),0
"#);
        // GBK("中") = D6 D0 = 54992. This face is second in the fallback chain.
        let second_big = shape_font(
            r#"*0,4,SECOND
6,2,0,0
*54992,12,CJK
1,8,(4,6),8,(4,-6),2,8,(2,0),0
"#,
        );
        let fallback = shape_font(r#"*0,4,SIMPLEX
6,2,0,0
"#);
        let big_fonts = vec![
            (first_big, encoding_rs::GBK),
            (second_big, encoding_rs::GBK),
        ];
        let strokes = place_label_with_big_fonts(
            &primary,
            &big_fonts,
            &fallback,
            &label("中"),
        );
        assert!(!strokes.is_empty(), "later BIGFONT face should supply the glyph");
    }

    #[test]
    fn missing_chinese_big_font_glyph_uses_visible_vector_question_mark() {
        let primary = shape_font(r#"*0,4,PRIMARY
6,2,0,0
"#);
        let simplex = shape_font(
            r#"*0,4,SIMPLEX
6,2,0,0
*63,12,QUESTION
1,8,(4,6),8,(4,-6),2,8,(2,0),0
"#,
        );
        let strokes = place_label_with_big_font(
            &primary,
            None,
            &simplex,
            encoding_rs::GBK,
            &label("中"),
        );
        assert!(!strokes.is_empty(), "missing Chinese glyph should remain visible as SHX '?' strokes");
    }
    #[test]
    fn western_extended_latin_uses_primary_shx_single_byte_shapes() {
        let primary = shape_font(
            r#"*0,4,PRIMARY
6,2,0,0
*233,12,E_ACUTE
1,8,(4,6),8,(4,-6),2,8,(2,0),0
*128,12,EURO
1,8,(4,6),8,(4,-6),2,8,(2,0),0
"#,
        );
        let simplex = shape_font(r#"*0,4,SIMPLEX
6,2,0,0
*63,12,QUESTION
1,8,(1,0),0
"#);
        let big_fonts = Vec::new();
        for value in ["é", "€"] {
            let strokes = place_label_with_big_fonts(
                &primary,
                &big_fonts,
                &simplex,
                &label(value),
            );
            assert!(!strokes.is_empty(), "primary SHX should render {value}");
            assert!(
                (strokes[0][1].x - 4.0).abs() < 1e-6
                    && (strokes[0][1].y - 6.0).abs() < 1e-6,
                "the primary Western glyph should be selected instead of '?'"
            );
        }
    }

}
