//! SHX and SHP shape fonts.
//!
//! These are the stroke fonts TEXT, SHAPE, and complex linetypes reference.
//! A missing text file is drawn with [`super::stroke_font`] by the compiler.
//! This module does not synthesize glyphs of its own, and a missing shape
//! file stays missing so linetype shapes are not replaced with letters.

use std::collections::HashMap;
use std::path::Path;

use crate::types::Vector2;

#[derive(Clone, Debug)]
pub(crate) struct ShapeFont {
    /// SHX shape #0 cap-height (baseUp), not the first byte of its info string.
    above: f64,
    base_down: f64,
    shapes: HashMap<u16, ShapeDef>,
    names: HashMap<String, u16>,
    bigfont: Option<BigFontMetrics>,
    /// Font-wide median CJK body-glyph ink height after BigFont cell routines run.
    /// Unlike per-glyph bounds, this preserves punctuation and narrow glyph proportions.
    ink_em_height: f64,
    /// Native-unit baseline ink padding detected from representative BIGFONT glyphs.
    baseline_ink_padding: f64,
    /// UNIFONT stores top-origin glyphs unless its metadata/drawing uses baseline origin.
    unifont: bool,
    unifont_baseline_origin: bool,
    /// Unicode SHX uses 16-bit shape numbers for subshape references.
    unicode: bool,
}

#[derive(Clone, Copy, Debug)]
struct BigFontMetrics {
    height: f64,
    width: f64,
    base_up: f64,
    base_down: f64,
    extended: bool,
    vertical: bool,
    vertical_dual: bool,
}

#[derive(Clone, Debug)]
struct ShapeDef {
    codes: Vec<i16>,
}

#[derive(Clone, Copy)]
struct Pen {
    x: f64,
    y: f64,
    down: bool,
    scale: f64,
}

/// Inspect a SHX/SHP resource and count encoded sample glyphs it contains.
/// Returns (shape count, sample glyph hits); None means the resource cannot be parsed.
pub(crate) fn inspect_shape_font(
    bytes: &[u8],
    encoding_label: &str,
    sample_text: &str,
) -> Option<(usize, usize)> {
    let font = ShapeFont::load_bytes(bytes)?;
    let encoding = encoding_rs::Encoding::for_label(encoding_label.as_bytes())
        .unwrap_or(encoding_rs::GBK);
    let hits = sample_text.chars().filter(|character| {
        if let Some(number) = font.western_glyph_number(*character) {
            return font.contains_number(number);
        }
        let text = character.to_string();
        let (encoded, _, had_errors) = encoding.encode(&text);
        !had_errors && encoded.len() == 2 && font.contains_number(u16::from_be_bytes([encoded[0], encoded[1]]))
    }).count();
    Some((font.shapes.len(), hits))
}

impl ShapeFont {
    pub(crate) fn load(path: &Path) -> Option<Self> {
        let bytes = std::fs::read(path).ok()?;
        Self::load_bytes(&bytes)
    }

    pub(crate) fn load_bytes(bytes: &[u8]) -> Option<Self> {
        if let Some(font) = parse_shx(&bytes) {
            return Some(font);
        }
        let text = String::from_utf8(bytes.to_vec()).ok()?;
        parse_shp(&text)
    }

    pub(crate) fn above(&self) -> f64 {
        if self.above > 0.0 { self.above } else { 1.0 }
    }

    /// Shared ink-height reference for BigFont strokes; regular SHX uses its
    /// own cap-height. The reference is font-wide, never measured per glyph.
    pub(crate) fn ink_em_height(&self) -> f64 {
        if self.ink_em_height.is_finite() && self.ink_em_height > 1e-9 {
            self.ink_em_height
        } else {
            self.above()
        }
    }

    /// Strokes in font units, and the pen advance.
    pub(crate) fn contains_number(&self, number: u16) -> bool {
        self.shapes.contains_key(&number)
    }

    /// Resolve a Unicode character to a single-byte Western SHX shape.
    ///
    /// DXF strings are Unicode by the time they reach the renderer, but
    /// legacy SHX directories still use the drawing's one-byte code page.
    /// Try the Unicode value when it is already in the SHX range, then the
    /// Windows-1252 byte used by common Western CAD drawings.
    pub(crate) fn western_glyph_number(&self, ch: char) -> Option<u16> {
        let scalar = ch as u32;
        if scalar <= u16::MAX as u32 && self.contains_number(scalar as u16) {
            return Some(scalar as u16);
        }
        let character = ch.to_string();
        let (encoded, _, had_errors) = encoding_rs::WINDOWS_1252.encode(&character);
        if !had_errors && encoded.len() == 1 {
            let number = encoded[0] as u16;
            if self.contains_number(number) {
                return Some(number);
            }
        }
        None
    }

    pub(crate) fn glyph(&self, number: u16) -> (Vec<Vec<Vector2>>, f64) {
        self.glyph_with_orientation(number, false)
    }

    pub(crate) fn glyph_with_orientation(
        &self,
        number: u16,
        vertical_text: bool,
    ) -> (Vec<Vec<Vector2>>, f64) {
        let Some(shape) = self.shapes.get(&number) else {
            return (Vec::new(), self.above() * 0.6);
        };
        let (mut strokes, pen_advance) = interpret(self, &shape.codes, 0, vertical_text);
        let min_y = strokes.iter().flatten().map(|point| point.y)
            .fold(f64::INFINITY, f64::min);
        let unifont_shift = self.unifont && !self.unifont_baseline_origin;
        let shapes_top_origin = !self.unifont
            && self.bigfont.is_none()
            && self.shapes.contains_key(&0)
            && min_y < -(self.base_down + self.above * 0.2);
        let baseline_shift = if unifont_shift || shapes_top_origin { self.above } else { 0.0 };
        for point in strokes.iter_mut().flatten() {
            point.y += baseline_shift - self.baseline_ink_padding;
        }
        // BigFont CJK cells are fixed-width. Its shared 0x8E/0x8F prologue
        // and epilogue deliberately return the pen to the cell origin after
        // drawing; using that final x as the text advance would make every
        // Chinese character overlap. The font record carries the cell width.
        // Extended/third-party BigFonts may report a zero cell width.
        // Treat that as missing metrics and retain the glyph's measured pen
        // advance; otherwise every character would be placed at the same X.
        let advance = self
            .bigfont
            .map(|metrics| metrics.width)
            .filter(|width| width.is_finite() && *width > 1e-9)
            .unwrap_or(pen_advance);
        (strokes, advance)
    }

    pub(crate) fn glyph_for_char(&self, ch: char) -> (Vec<Vec<Vector2>>, f64) {
        self.glyph_for_char_with_orientation(ch, false)
    }

    pub(crate) fn glyph_for_char_with_orientation(
        &self,
        ch: char,
        vertical_text: bool,
    ) -> (Vec<Vec<Vector2>>, f64) {
        self.glyph_with_orientation(ch as u16, vertical_text)
    }

    pub(crate) fn glyph_by_name(&self, name: &str) -> Option<(Vec<Vec<Vector2>>, f64)> {
        let number = self.names.get(&name.to_ascii_uppercase()).copied()?;
        Some(self.glyph(number))
    }
}

fn parse_shp(text: &str) -> Option<ShapeFont> {
    let mut shapes = HashMap::new();
    let mut names = HashMap::new();
    let mut number: Option<u16> = None;
    let mut name = String::new();
    let mut codes = Vec::new();
    let flush = |number: &mut Option<u16>,
                 name: &mut String,
                 codes: &mut Vec<i16>,
                 shapes: &mut HashMap<u16, ShapeDef>,
                 names: &mut HashMap<String, u16>| {
        let Some(number) = number.take() else {
            return;
        };
        if !name.is_empty() {
            names.insert(name.to_ascii_uppercase(), number);
        }
        name.clear();
        shapes.insert(
            number,
            ShapeDef {
                codes: std::mem::take(codes),
            },
        );
    };
    for line in text.lines() {
        let line = line.split(';').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix('*') {
            flush(&mut number, &mut name, &mut codes, &mut shapes, &mut names);
            let mut parts = rest.splitn(3, ',');
            number = parts.next().and_then(|part| part.trim().parse().ok());
            let _length = parts.next();
            name = parts.next().unwrap_or("").trim().to_string();
        } else if number.is_some() {
            codes.extend(shp_numbers(line));
        }
    }
    flush(&mut number, &mut name, &mut codes, &mut shapes, &mut names);
    if shapes.is_empty() {
        return None;
    }
    let above = shapes
        .get(&0)
        .and_then(|shape| shape.codes.first().copied())
        .unwrap_or(8)
        .max(1) as f64;
    // Unicode SHP files use shape numbers above the legacy 8-bit range;
    // their code-7 subshape references therefore carry two bytes as well.
    let unicode = shapes.keys().any(|number| *number > 255);
    Some(ShapeFont {
        above,
        base_down: 0.0,
        shapes,
        names,
        bigfont: None,
        ink_em_height: 0.0,
        baseline_ink_padding: 0.0,
        unifont: false,
        unifont_baseline_origin: false,
        unicode,
    })
}

fn shp_numbers(line: &str) -> Vec<i16> {
    line.replace(['(', ')'], ",")
        .split(',')
        .filter_map(|token| token.trim().parse::<i16>().ok())
        .collect()
}

pub(super) fn parse_shx(data: &[u8]) -> Option<ShapeFont> {
    let end = data.iter().position(|byte| *byte == 0x1A)?;
    let header = std::str::from_utf8(&data[..end]).ok()?.to_ascii_lowercase();
    if header.contains("bigfont") { return parse_bigfont(data, end + 1); }
    let unicode = header.contains("unifont");
    if !header.contains("shapes") && !unicode { return None; }
    let rest = &data[end + 1..];
    if rest.len() < 2 {
        return None;
    }
    let count = u16::from_le_bytes([rest[0], rest[1]]) as usize;
    if count == 0 || count > 100_000 {
        return None;
    }
    // AutoCAD's binary SHX format stores the shape directory as a sequence of
    // records. Each record starts with its shape number and byte length,
    // followed immediately by the record payload. The old implementation
    // first consumed all record headers as an index and then tried to read the
    // payloads, which works for neither the native Unicode SHX layout nor
    // `txt.shx` (the first payload is the font name and copyright string).
    let mut offset = 2;
    let mut shapes = HashMap::new();
    let mut names = HashMap::new();
    for _ in 0..count {
        if offset + 4 > rest.len() {
            return None;
        }
        let number = u16::from_le_bytes([rest[offset], rest[offset + 1]]);
        let length = u16::from_le_bytes([rest[offset + 2], rest[offset + 3]]) as usize;
        offset += 4;
        if offset + length > rest.len() {
            return None;
        }
        let record = &rest[offset..offset + length];
        offset += length;
        // Shape #0 is the raw font-info block. Unlike ordinary glyphs it
        // must not be split at NUL: its CR/LF terminator is followed by
        // baseUp, baseDown and the font-mode byte.
        let (name, codes) = if number == 0 {
            (String::new(), record.iter().map(|byte| *byte as i16).collect())
        } else {
            let name_end = record.iter().position(|byte| *byte == 0).unwrap_or(record.len());
            let name = String::from_utf8_lossy(&record[..name_end]).into_owned();
            let codes = if name_end < record.len() {
                record[name_end + 1..].iter().map(|byte| *byte as i16).collect()
            } else {
                Vec::new()
            };
            (name, codes)
        };
        if !name.is_empty() {
            names.insert(name.to_ascii_uppercase(), number);
        }
        shapes.insert(number, ShapeDef { codes });
    }
    let (above, base_down, dual_orientation) = parse_shape_font_metrics(
        shapes.get(&0).map(|shape| shape.codes.as_slice()).unwrap_or(&[]),
    );
    let mut font = ShapeFont {
        above,
        base_down,
        shapes,
        names,
        bigfont: None,
        ink_em_height: 0.0,
        baseline_ink_padding: 0.0,
        unifont: unicode,
        unifont_baseline_origin: false,
        unicode,
    };
    font.unifont_baseline_origin = detect_unifont_baseline_origin(&font, dual_orientation);
    Some(font)
}

fn parse_bigfont(data: &[u8], content_start: usize) -> Option<ShapeFont> {
    let mut cursor = content_start;
    let _item_length = read_u16(data, &mut cursor)?;
    let count = read_u16(data, &mut cursor)? as usize;
    let range_count = read_u16(data, &mut cursor)? as usize;
    if count == 0 || count > 100_000 || range_count > 4096 { return None; }
    cursor = cursor.checked_add(range_count.checked_mul(4)?)?;
    if cursor.checked_add(count.checked_mul(8)?)? > data.len() { return None; }
    let mut directory = Vec::with_capacity(count);
    for _ in 0..count {
        let code = read_u16(data, &mut cursor)?;
        let length = read_u16(data, &mut cursor)? as usize;
        let offset = read_u32(data, &mut cursor)? as usize;
        if code != 0 || length != 0 || offset != 0 { directory.push((code, length, offset)); }
    }
    let mut shapes = HashMap::with_capacity(directory.len());
    for (code, length, offset) in directory {
        let end = offset.checked_add(length)?;
        if end > data.len() || offset < content_start { continue; }
        let record = &data[offset..end];
        // BigFont records also carry a NUL-terminated name. CJK glyph names
        // are commonly the encoded character itself; the shared 0x8E/0x8F
        // subroutines have Chinese descriptive names. Strip the name for every
        // non-metadata entry so the interpreter sees bytecode, not GBK bytes.
        let codes = if code == 0 {
            record.iter().map(|b| *b as i16).collect()
        } else {
            let Some(name_end) = record.iter().position(|byte| *byte == 0) else {
                continue;
            };
            record[name_end + 1..].iter().map(|b| *b as i16).collect()
        };
        shapes.entry(code).or_insert_with(|| ShapeDef { codes });
    }
    if shapes.is_empty() { return None; }
    let metrics = parse_bigfont_metrics(shapes.get(&0).map(|s| s.codes.as_slice()).unwrap_or(&[]));
    let above = metrics.map(|m| m.base_up).unwrap_or(1.0).max(1.0);
    let mut font = ShapeFont {
        above,
        shapes,
        names: HashMap::new(),
        base_down: metrics.map(|m| m.base_down).unwrap_or(0.0),
        bigfont: metrics,
        ink_em_height: 0.0,
        baseline_ink_padding: 0.0,
        unifont: false,
        unifont_baseline_origin: false,
        unicode: false,
    };
    font.ink_em_height = detect_bigfont_ink_em_height(&font).unwrap_or(font.above());
    font.baseline_ink_padding = detect_bigfont_baseline_ink_padding(&font);
    Some(font)
}

/// Read shape #0 metadata using the SHX specification: the cap-height and
/// descender bytes follow the info string's CR/LF/NUL terminator.
fn parse_shape_font_metrics(codes: &[i16]) -> (f64, f64, bool) {
    let Some(index) = codes.iter().position(|value| matches!(*value as u8, 0x0d | 0x0a | 0x00)) else {
        return (8.0, 2.0, false);
    };
    if index + 3 >= codes.len() {
        return (8.0, 2.0, false);
    }
    let base_up = codes[index + 1] as u8 as f64;
    let base_down = codes[index + 2] as u8 as f64;
    let modes = codes[index + 3] as u8;
    (
        if base_up > 0.0 { base_up } else { 8.0 },
        base_down,
        modes == 2,
    )
}

/// UNIFONTs with mode 2 (dual orientation) already use baseline-origin
/// horizontal glyphs. Otherwise inspect the stock ASCII samples as upstream does.
fn detect_unifont_baseline_origin(font: &ShapeFont, dual_orientation: bool) -> bool {
    if !font.unifont {
        return false;
    }
    if dual_orientation {
        return true;
    }
    let threshold = -(font.base_down + font.above * 0.05);
    for code in [48_u16, 65, 78, 49] {
        let Some(shape) = font.shapes.get(&code) else { continue; };
        let (strokes, _) = interpret(font, &shape.codes, 0, false);
        let min_y = strokes.iter().flatten().map(|point| point.y)
            .fold(f64::INFINITY, f64::min);
        let max_y = strokes.iter().flatten().map(|point| point.y)
            .fold(f64::NEG_INFINITY, f64::max);
        let ink_height = max_y - min_y;
        if min_y >= threshold && ink_height >= font.above * 0.05 {
            return true;
        }
    }
    false
}

fn consider_bigfont_baseline_sample(
    font: &ShapeFont,
    code: u16,
    max_body_min_y: f64,
    samples: &mut Vec<f64>,
    seen: &mut std::collections::HashSet<u16>,
) {
    if samples.len() >= 48 || code <= 0xff || !seen.insert(code) {
        return;
    }
    let Some(shape) = font.shapes.get(&code) else { return; };
    let (strokes, _) = interpret(font, &shape.codes, 0, false);
    let min_y = strokes.iter().flatten().map(|point| point.y)
        .fold(f64::INFINITY, f64::min);
    if min_y.is_finite() && min_y > 0.0 && min_y <= max_body_min_y {
        samples.push(min_y);
    }
}

/// Port of @mlightcad/shx-parser's BIGFONT baseline-ink-padding detection.
/// Only fonts without a descender band are sampled; top-zone punctuation is
/// excluded, and the median of representative double-byte body glyphs is used.
/// Derive one shared BigFont ink-height scale from the distribution of all
/// available double-byte glyphs. Median is robust to punctuation, symbols,
/// and unusually short/large individual characters, which must retain their
/// natural proportions when rendered.
fn detect_bigfont_ink_em_height(font: &ShapeFont) -> Option<f64> {
    if font.bigfont.is_none() { return None; }
    let mut codes: Vec<u16> = font.shapes.keys().copied().filter(|code| *code > 0xff).collect();
    codes.sort_unstable();
    let mut heights = Vec::with_capacity(codes.len());
    for code in codes {
        let shape = font.shapes.get(&code)?;
        let (strokes, _) = interpret(font, &shape.codes, 0, false);
        let (min_y, max_y) = strokes.iter().flatten().fold(
            (f64::INFINITY, f64::NEG_INFINITY),
            |(lo, hi), point| (lo.min(point.y), hi.max(point.y)),
        );
        let height = max_y - min_y;
        if height.is_finite() && height > 1e-6 {
            heights.push(height);
        }
    }
    if heights.is_empty() { return None; }
    heights.sort_by(f64::total_cmp);
    let mid = heights.len() / 2;
    Some(if heights.len() % 2 == 0 {
        (heights[mid - 1] + heights[mid]) * 0.5
    } else {
        heights[mid]
    })
}

fn detect_bigfont_baseline_ink_padding(font: &ShapeFont) -> f64 {
    const SAMPLE_CODES: &[u16] = &[
        0xcbc4, 0xb2e3, 0xc2a5, 0xc3e6, 0xd6d0, 0xb9fa, 0xd5e2, 0xb5c4,
        0xcac2, 0xd2bb, 0xc0b4, 0xc9fa, 0xd3d0, 0xced2, 0xcdea, 0xcbfb,
        0xb2bb, 0xc8cb, 0xc4ea, 0xcbad, 0xc7b0, 0xc9cf, 0xc3c7, 0xcfc2,
        0xb5bd, 0xc8a5, 0xcbb5, 0xb7a8, 0xcab1, 0xb3c9, 0xb7bd, 0xd6f7,
        0xbbfa, 0xc6f7, 0xb9ab, 0xcafd, 0xd6d8,
    ];
    const MIN_SAMPLES: usize = 8;
    const MAX_SAMPLES: usize = 48;
    let Some(metrics) = font.bigfont else { return 0.0; };
    if metrics.base_down > 0.0 || metrics.height <= 0.0 {
        return 0.0;
    }
    let max_body_min_y = metrics.height * 0.4;
    let mut samples = Vec::with_capacity(MAX_SAMPLES);
    let mut seen = std::collections::HashSet::new();
    for code in SAMPLE_CODES {
        consider_bigfont_baseline_sample(font, *code, max_body_min_y, &mut samples, &mut seen);
        if samples.len() >= MAX_SAMPLES { break; }
    }
    if samples.len() < MIN_SAMPLES {
        for code in font.shapes.keys() {
            consider_bigfont_baseline_sample(font, *code, max_body_min_y, &mut samples, &mut seen);
            if samples.len() >= MAX_SAMPLES { break; }
        }
    }
    if samples.len() < MIN_SAMPLES {
        return 0.0;
    }
    samples.sort_by(f64::total_cmp);
    let mid = samples.len() / 2;
    if samples.len() % 2 == 0 {
        (samples[mid - 1] + samples[mid]) * 0.5
    } else {
        samples[mid]
    }
}

fn read_u16(data: &[u8], cursor: &mut usize) -> Option<u16> {
    let end = (*cursor).checked_add(2)?;
    let bytes = data.get(*cursor..end)?;
    *cursor = end;
    Some(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u32(data: &[u8], cursor: &mut usize) -> Option<u32> {
    let end = (*cursor).checked_add(4)?;
    let bytes = data.get(*cursor..end)?;
    *cursor = end;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn parse_bigfont_metrics(codes: &[i16]) -> Option<BigFontMetrics> {
    let info_end = codes.iter().position(|v| *v == 0)?;
    let mut tail = &codes[info_end + 1..];
    while tail.first() == Some(&0) { tail = &tail[1..]; }
    let byte = |i: usize| tail.get(i).copied().map(|v| v as u8);
    let (base_up, base_down, height, width, vertical, extended, vertical_dual) = match tail.len() {
        n if n >= 5 => { let h = byte(0)? as f64; let mode = byte(2)?; (h, 0.0, h, byte(3)? as f64, mode != 0, true, mode == 2) }
        4 if byte(1)? == 0 && byte(3)? != 0 && byte(3)? != byte(0)? => {
            let h = byte(0)? as f64; let mode = byte(2)?; (h, 0.0, h, byte(3)? as f64, mode != 0, true, mode == 2)
        }
        4 => { let up=byte(0)? as f64; let down=byte(1)? as f64; (up,down,up+down,up+down,byte(2)?!=0,false,byte(2)?==2) }
        // Regular BigFonts store [height, modes, 0]. Mode 2 enables
        // vertical/dual-orientation command 0x0E; it does NOT make the font
        // an extended BigFont. Extended fonts have an extra width field in
        // their metadata record (handled by the n >= 5 branch).
        3 => { let up=byte(0)? as f64; let modes=byte(1)?; let dual=modes==2; (up,0.0,up,up,modes!=0,false,dual) }
        _ => return None,
    };
    Some(BigFontMetrics { height, width, base_up, base_down, extended, vertical, vertical_dual })
}

fn interpret(font: &ShapeFont, codes: &[i16], depth: u32, vertical_text: bool) -> (Vec<Vec<Vector2>>, f64) {
    // AutoCAD SHAPES and UNIFONT glyph programs begin with the pen down;
    // BIGFONT parent glyphs begin pen-up and use explicit draw commands.
    let initial_pen_down = font.bigfont.is_none();
    let mut pen = Pen {
        x: 0.0,
        y: 0.0,
        down: initial_pen_down,
        scale: 1.0,
    };
    let mut stack = Vec::new();
    let mut strokes = Vec::new();
    let mut current = if initial_pen_down {
        vec![Vector2::new(0.0, 0.0)]
    } else {
        Vec::new()
    };
    interpret_into(font, codes, depth, vertical_text, &mut pen, &mut stack, &mut strokes, &mut current);
    finish(&mut current, &mut strokes);
    (strokes, pen.x)
}

/// Interpret a shape program in the caller's state. AutoCAD subshapes are
/// subroutines: they share the pen position, pen state, scale and push/pop
/// stack with the calling glyph. In particular gbcbig's 0x8E and 0x8F
/// routines establish and restore the scale around each CJK glyph.
/// Execute a UNIFONT subshape in its own interpreter state, inheriting
/// the parent's scale; their local pen state is restored on return. UNIFONT subshapes are inserted
/// at the current point and return their endpoint to the parent; their stack,
/// local pen toggles and scale changes must not leak into the parent program.
fn interpret_unifont_subshape(
    font: &ShapeFont,
    codes: &[i16],
    depth: u32,
    vertical_text: bool,
    parent: &mut Pen,
    strokes: &mut Vec<Vec<Vector2>>,
    current: &mut Vec<Vector2>,
) {
    if depth > 8 {
        return;
    }
    let origin = Vector2::new(parent.x, parent.y);
    let parent_scale = parent.scale;
    // UNIFONT subshapes are parsed as standalone glyphs with the pen
    // initially down, regardless of the caller's current pen state. The
    // caller's pen state is restored after insertion (MLightCAD behavior).
    let mut child = Pen {
        x: 0.0,
        y: 0.0,
        down: true,
        scale: 1.0,
    };
    let mut child_stack = Vec::new();
    let mut child_strokes = Vec::new();
    let mut child_current = vec![Vector2::new(0.0, 0.0)];
    interpret_into(
        font, codes, depth, vertical_text, &mut child, &mut child_stack,
        &mut child_strokes, &mut child_current,
    );
    finish(&mut child_current, &mut child_strokes);

    // MLightCAD flushes the caller's current polyline before every
    // UNIFONT subshape call, including blank/missing components.
    finish(current, strokes);

    // An empty child leaves the caller's point untouched. For a parent
    // pen-up state, MLightCAD parses the child without flushing its final
    // open polyline; explicit pen-up segments inside the child are retained.
    if !parent.down {
        // Keep only strokes explicitly completed by child pen-up commands.
    } else {
        finish(&mut child_current, &mut child_strokes);
    }

    if child_strokes.iter().any(|chain| chain.len() >= 2) {
        for mut chain in child_strokes {
            for point in &mut chain {
                *point = origin + *point * parent_scale;
            }
            if chain.len() >= 2 {
                strokes.push(chain);
            }
        }
        parent.x = origin.x + child.x * parent_scale;
        parent.y = origin.y + child.y * parent_scale;
        if parent.down {
            current.push(Vector2::new(parent.x, parent.y));
        }
    }
}

fn interpret_into(
    font: &ShapeFont,
    codes: &[i16],
    depth: u32,
    vertical_text: bool,
    pen: &mut Pen,
    stack: &mut Vec<(f64, f64)>,
    strokes: &mut Vec<Vec<Vector2>>,
    current: &mut Vec<Vector2>,
) {
    if depth > 8 {
        return;
    }
    let mut index = 0;
    while index < codes.len() {
        let code = codes[index];
        index += 1;
        match code {
            0 => break,
            1 => pen.down = true,
            2 => {
                pen.down = false;
                finish(current, strokes);
            }
            3 => {
                let divisor = next(codes, &mut index);
                if divisor != 0 {
                    pen.scale /= divisor as f64;
                }
            }
            4 => pen.scale *= next(codes, &mut index) as f64,
            5 => stack.push((pen.x, pen.y)),
            6 => {
                if let Some((x, y)) = stack.pop() {
                    finish(current, strokes);
                    pen.x = x;
                    pen.y = y;
                }
            }
            7 => {
                let first = next(codes, &mut index) as u8;
                if font.bigfont.is_some() && first == 0 {
                    // Extended BigFont primitive reference. Its six payload
                    // bytes are primitive number, base point, width, height.
                    let _metrics = font.bigfont.expect("checked above");
                    // Extended subshape syntax is 7,0,shape-number,
                    // basepoint-x,basepoint-y,width,height. Shape numbers
                    // are little-endian, like the SHX directory.
                    let lo = next(codes, &mut index) as u8;
                    let hi = next(codes, &mut index) as u8;
                    let ox = disp(next(codes, &mut index)) * pen.scale;
                    let oy = disp(next(codes, &mut index)) * pen.scale;
                    let width = next(codes, &mut index) as u8 as f64 * pen.scale;
                    let height = next(codes, &mut index) as u8 as f64 * pen.scale;
                    let number = u16::from_le_bytes([lo, hi]);
                    if let Some(shape) = font.shapes.get(&number) {
                        let (nested, _nested_advance) = interpret(font, &shape.codes, depth + 1, vertical_text);
                        let origin_x = pen.x;
                        let origin_y = pen.y;
                        let mut bounds = (
                            f64::INFINITY,
                            f64::INFINITY,
                            f64::NEG_INFINITY,
                            f64::NEG_INFINITY,
                        );
                        for point in nested.iter().flatten() {
                            bounds.0 = bounds.0.min(point.x);
                            bounds.1 = bounds.1.min(point.y);
                            bounds.2 = bounds.2.max(point.x);
                            bounds.3 = bounds.3.max(point.y);
                        }
                        let sx = if bounds.2 > bounds.0 { width / (bounds.2 - bounds.0) } else { 1.0 };
                        let sy = if bounds.3 > bounds.1 { height / (bounds.3 - bounds.1) } else { 1.0 };
                        for mut chain in nested {
                            for point in &mut chain {
                                *point = Vector2::new(
                                    origin_x + ox + (point.x - bounds.0) * sx,
                                    origin_y + oy + (point.y - bounds.1) * sy,
                                );
                            }
                            if chain.len() >= 2 {
                                strokes.push(chain);
                            }
                        }
                    }
                } else {
                    let number = if font.unicode {
                        let second = next(codes, &mut index) as u8;
                        u16::from_be_bytes([first, second])
                    } else {
                        first as u16
                    };
                    if let Some(shape) = font.shapes.get(&number) {
                        if font.unifont {
                            // UNIFONT subshapes are parsed as independent glyph
                            // programs at the parent's current point. They inherit
                            // the parent's pen-down state and scale, but must not
                            // share its stack or mutate its pen state. This matches
                            // MLightCAD's UNIFONT subshape execution and prevents
                            // nested ASCII glyph components (e.g. D/0) from
                            // corrupting the caller's strokes.
                            interpret_unifont_subshape(
                                font, &shape.codes, depth + 1, vertical_text,
                                pen, strokes, current,
                            );
                        } else {
                            // Legacy SHAPES and BIGFONT routines execute in the
                            // caller's state (notably gbcbig's 0x8E/0x8F scale
                            // setup/restore routines).
                            interpret_into(font, &shape.codes, depth + 1, vertical_text, pen, stack, strokes, current);
                        }
                    }
                }
            }
            8 => {
                let dx = disp(next(codes, &mut index)) * pen.scale;
                let dy = disp(next(codes, &mut index)) * pen.scale;
                move_pen(pen, current, dx, dy);
            }
            9 => loop {
                let dx = disp(next(codes, &mut index));
                let dy = disp(next(codes, &mut index));
                if dx == 0.0 && dy == 0.0 {
                    break;
                }
                let scale = pen.scale;
                move_pen(pen, current, dx * scale, dy * scale);
            },
            10 => {
                let radius = next(codes, &mut index) as f64 * pen.scale;
                let spec = next(codes, &mut index);
                draw_octant(pen, current, radius, spec);
            }
            11 => draw_fractional_arc(pen, current, codes, &mut index),
            12 => draw_bulge_arc(pen, current, codes, &mut index),
            13 => draw_multiple_bulge_arcs(pen, current, codes, &mut index),
            14 => {
                // For BigFonts, 0x0E is active only when metadata mode is 2.
                // In that mode it gates the following command on the actual
                // text-style orientation, not merely on the font capability.
                let honored = font.bigfont.map(|metrics| metrics.vertical_dual).unwrap_or(true);
                if honored && !vertical_text {
                    skip_command(codes, &mut index, font.bigfont, font.unicode);
                }
            }
            code if code >= 16 => {
                let length = ((code as u16) >> 4) as f64 * pen.scale;
                let direction = (code & 0x0F) as f64;
                let angle = direction * std::f64::consts::PI / 8.0;
                move_pen(
                    pen,
                    current,
                    length * angle.cos(),
                    length * angle.sin(),
                );
            }
            _ => {}
        }
    }
}
fn move_pen(pen: &mut Pen, current: &mut Vec<Vector2>, dx: f64, dy: f64) {
    let start = Vector2::new(pen.x, pen.y);
    pen.x += dx;
    pen.y += dy;
    if pen.down {
        if current.is_empty() {
            current.push(start);
        }
        current.push(Vector2::new(pen.x, pen.y));
    }
}

fn finish(current: &mut Vec<Vector2>, strokes: &mut Vec<Vec<Vector2>>) {
    if current.len() >= 2 {
        strokes.push(std::mem::take(current));
    } else {
        current.clear();
    }
}

fn next(codes: &[i16], index: &mut usize) -> i16 {
    let value = codes.get(*index).copied().unwrap_or(0);
    *index += 1;
    value
}

fn disp(value: i16) -> f64 {
    (value as u8 as i8) as f64
}

fn draw_octant(pen: &mut Pen, current: &mut Vec<Vector2>, radius: f64, spec: i16) {
    // Binary SHX stores specification bytes unsigned; direction is the sign
    // bit of the original 8-bit value, not the sign of the widened i16.
    let signed_spec = spec as u8 as i8 as i16;
    let clockwise = signed_spec < 0;
    let spec = signed_spec.unsigned_abs();
    let start = (spec & 0x0F) as f64 * std::f64::consts::FRAC_PI_4;
    let mut span = ((spec >> 4) & 0x0F) as f64;
    if span == 0.0 {
        span = 8.0;
    }
    let sweep = span * std::f64::consts::FRAC_PI_4 * if clockwise { -1.0 } else { 1.0 };
    let steps = span.max(1.0) as usize * 2;
    let origin_x = pen.x;
    let origin_y = pen.y;
    for step in 1..=steps {
        let angle = start + sweep * step as f64 / steps as f64;
        let x = origin_x + radius * (angle.cos() - start.cos());
        let y = origin_y + radius * (angle.sin() - start.sin());
        move_pen(pen, current, x - pen.x, y - pen.y);
    }
}

fn draw_fractional_arc(pen: &mut Pen, current: &mut Vec<Vector2>, codes: &[i16], index: &mut usize) {
    let start_offset = next(codes, index) as u8 as f64;
    let end_offset = next(codes, index) as u8 as f64;
    let high = next(codes, index) as u8 as f64;
    let low = next(codes, index) as u8 as f64;
    // The high radius byte contributes 256 units, not 255.
    let radius = (high * 256.0 + low) * pen.scale;
    let flag = next(codes, index) as u8;
    let start_octant = ((flag & 0x70) >> 4) as f64;
    let mut octants = (flag & 0x07) as f64;
    if octants == 0.0 { octants = 8.0; }
    if end_offset != 0.0 { octants -= 1.0; }
    let direction = if (flag as i8) < 0 { -1.0 } else { 1.0 };
    let quarter = std::f64::consts::FRAC_PI_4;
    let mut start = quarter * start_octant;
    let mut end = start + quarter * octants * direction;
    start += quarter * start_offset / 256.0 * direction;
    end += quarter * end_offset / 256.0 * direction;
    let center = Vector2::new(pen.x - radius * start.cos(), pen.y - radius * start.sin());
    let span = end - start;
    let steps = ((span.abs() / (std::f64::consts::PI / 18.0)).ceil() as usize).max(1);
    if pen.down && current.is_empty() {
        current.push(Vector2::new(pen.x, pen.y));
    }
    for step in 1..=steps {
        let angle = start + span * step as f64 / steps as f64;
        let point = Vector2::new(center.x + radius * angle.cos(), center.y + radius * angle.sin());
        if pen.down { current.push(point); }
    }
    pen.x = center.x + radius * end.cos();
    pen.y = center.y + radius * end.sin();
}

fn draw_bulge_arc(pen: &mut Pen, current: &mut Vec<Vector2>, codes: &[i16], index: &mut usize) {
    let dx = disp(next(codes, index)) * pen.scale;
    let dy = disp(next(codes, index)) * pen.scale;
    let bulge = disp(next(codes, index)) / 127.0;
    draw_bulge_segment(pen, current, dx, dy, bulge);
}

fn draw_multiple_bulge_arcs(pen: &mut Pen, current: &mut Vec<Vector2>, codes: &[i16], index: &mut usize) {
    while *index + 1 < codes.len() {
        let dx = disp(next(codes, index)) * pen.scale;
        let dy = disp(next(codes, index)) * pen.scale;
        if dx == 0.0 && dy == 0.0 { break; }
        let bulge = disp(next(codes, index)) / 127.0;
        draw_bulge_segment(pen, current, dx, dy, bulge);
    }
}

fn draw_bulge_segment(pen: &mut Pen, current: &mut Vec<Vector2>, dx: f64, dy: f64, bulge: f64) {
    let start = Vector2::new(pen.x, pen.y);
    let end = Vector2::new(pen.x + dx, pen.y + dy);
    let chord = dx.hypot(dy);
    if chord <= 1e-12 || bulge.abs() <= 1e-12 {
        move_pen(pen, current, dx, dy);
        return;
    }
    let sweep = 4.0 * bulge.atan();
    let radius = chord * (1.0 + bulge * bulge) / (4.0 * bulge.abs());
    let midpoint = Vector2::new((start.x + end.x) * 0.5, (start.y + end.y) * 0.5);
    let offset = chord * (1.0 - bulge * bulge) / (4.0 * bulge);
    let center = Vector2::new(midpoint.x - dy / chord * offset, midpoint.y + dx / chord * offset);
    let start_angle = (start.y - center.y).atan2(start.x - center.x);
    let steps = ((sweep.abs() / (std::f64::consts::PI / 18.0)).ceil() as usize).max(1);
    if pen.down {
        if current.is_empty() {
            current.push(start);
        }
        for step in 1..=steps {
            let angle = start_angle + sweep * step as f64 / steps as f64;
            current.push(Vector2::new(center.x + radius * angle.cos(), center.y + radius * angle.sin()));
        }
    }
    pen.x = end.x;
    pen.y = end.y;
}

fn skip_command(
    codes: &[i16],
    index: &mut usize,
    bigfont: Option<BigFontMetrics>,
    unicode: bool,
) {
    let Some(code) = codes.get(*index).copied() else {
        return;
    };
    *index += 1;
    let extra = match code {
        3 | 4 => 1,
        7 => {
            if bigfont.is_some() {
                let subcode = codes.get(*index).copied().unwrap_or(0) as u8;
                *index += 1;
                if subcode == 0 {
                    // Extended BigFont primitive: 7,0,shape(2),x,y,width,height.
                    6
                } else {
                    // Ordinary BigFont subshape number (one byte), including
                    // the shared 0x8E/0x8F routines.
                    0
                }
            } else if unicode {
                // Two-byte big-endian UNIFONT shape number.
                2
            } else {
                // One-byte subshape number.
                1
            }
        }
        8 | 10 => 2,
        9 => {
            while *index + 1 < codes.len() {
                let dx = codes[*index];
                let dy = codes[*index + 1];
                *index += 2;
                if dx == 0 && dy == 0 {
                    break;
                }
            }
            0
        }
        11 => 5,
        12 => 3,
        13 => {
            while *index + 1 < codes.len() {
                let dx = codes[*index];
                let dy = codes[*index + 1];
                *index += 2;
                if dx == 0 && dy == 0 {
                    break;
                }
                *index += 1; // one bulge byte for each nonterminal segment
            }
            0
        }
        _ => 0,
    };
    *index += extra;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unifont_subshape_keeps_parent_pen_state_and_uses_local_stack() {
        let mut shapes = HashMap::new();
        shapes.insert(0, ShapeDef { codes: vec![0] });
        // Child glyph deliberately toggles its own pen state. Those changes
        // must not leak back into the parent UNIFONT glyph.
        shapes.insert(3, ShapeDef {
            codes: vec![2, 8, 0, 5, 1, 8, 5, 0],
        });
        let font = ShapeFont {
            above: 10.0,
            base_down: 0.0,
            shapes,
            names: HashMap::new(),
            bigfont: None,
            ink_em_height: 0.0,
            baseline_ink_padding: 0.0,
            unifont: true,
            unifont_baseline_origin: true,
            unicode: true,
        };
        // Draw a parent stroke, insert child #3, then continue drawing.
        let (strokes, advance) = interpret(
            &font,
            &[1, 8, 10, 0, 7, 0, 3, 8, 10, 0, 0],
            0,
            false,
        );
        assert!(strokes.len() >= 3, "child geometry and both parent segments must survive");
        assert!((advance - 25.0).abs() < 1e-9, "child endpoint must be returned before parent drawing continues");
        assert!(strokes.iter().any(|line| line.iter().any(|p| (p.x - 15.0).abs() < 1e-9)));
        assert!(strokes.iter().any(|line| line.iter().any(|p| (p.x - 25.0).abs() < 1e-9)));
    }

    #[test]
    fn empty_unifont_subshape_does_not_advance_or_break_parent_polyline() {
        let mut shapes = HashMap::new();
        shapes.insert(0, ShapeDef { codes: vec![0] });
        // The child moves its local pen but produces no drawable geometry.
        shapes.insert(3, ShapeDef { codes: vec![2, 8, 20, 0] });
        let font = ShapeFont {
            above: 10.0,
            base_down: 0.0,
            shapes,
            names: HashMap::new(),
            bigfont: None,
            ink_em_height: 0.0,
            baseline_ink_padding: 0.0,
            unifont: true,
            unifont_baseline_origin: true,
            unicode: true,
        };
        let (strokes, advance) = interpret(
            &font,
            &[1, 8, 10, 0, 7, 0, 3, 8, 5, 0],
            0,
            false,
        );
        assert_eq!(advance, 15.0, "blank child must not change the parent advance");
        assert!(strokes.iter().any(|line| line.iter().any(|p| (p.x - 15.0).abs() < 1e-9)));
    }

    #[test]
    fn bigfont_baseline_padding_uses_median_body_glyph_ink_offset() {
        let mut shapes = HashMap::new();
        shapes.insert(0, ShapeDef { codes: vec![0] });
        for code in [0xcbc4, 0xb2e3, 0xc2a5, 0xc3e6, 0xd6d0, 0xb9fa, 0xd5e2, 0xb5c4] {
            // Pen-up to y=10, then draw a vertical stroke: representative
            // body glyphs have their lowest ink ten native units above baseline.
            shapes.insert(code, ShapeDef { codes: vec![8, 0, 10, 1, 8, 0, 10, 0] });
        }
        let font = ShapeFont {
            above: 100.0,
            base_down: 0.0,
            shapes,
            names: HashMap::new(),
            bigfont: Some(BigFontMetrics {
                height: 100.0, width: 100.0, base_up: 100.0, base_down: 0.0,
                extended: false, vertical: false, vertical_dual: false,
            }),
            ink_em_height: 0.0,
            baseline_ink_padding: 0.0,
            unifont: false,
            unifont_baseline_origin: false,
            unicode: false,
        };
        assert!((detect_bigfont_baseline_ink_padding(&font) - 10.0).abs() < 1e-9);
    }

    #[test]
    fn bigfont_with_descender_band_does_not_receive_ink_padding() {
        let mut font = ShapeFont {
            above: 100.0,
            base_down: 20.0,
            shapes: HashMap::new(),
            names: HashMap::new(),
            bigfont: Some(BigFontMetrics {
                height: 120.0, width: 100.0, base_up: 100.0, base_down: 20.0,
                extended: false, vertical: false, vertical_dual: false,
            }),
            ink_em_height: 0.0,
            baseline_ink_padding: 0.0,
            unifont: false,
            unifont_baseline_origin: false,
            unicode: false,
        };
        assert_eq!(detect_bigfont_baseline_ink_padding(&font), 0.0);
        font.bigfont = None;
        assert_eq!(detect_bigfont_baseline_ink_padding(&font), 0.0);
    }

    #[test]
    fn binary_arc_bytes_preserve_clockwise_sign_and_full_radius() {
        let mut clockwise = Pen { x: 0.0, y: 0.0, down: true, scale: 1.0 };
        let mut clockwise_stroke = vec![Vector2::new(0.0, 0.0)];
        // 0xF0 is the signed -16 spec byte: one clockwise octant.
        draw_octant(&mut clockwise, &mut clockwise_stroke, 10.0, 0xf0);
        assert!(clockwise.y < 0.0, "negative binary spec byte must sweep clockwise");

        let start = std::f64::consts::FRAC_PI_4;
        let mut fractional = Pen {
            x: 256.0 * start.cos(),
            y: 256.0 * start.sin(),
            down: true,
            scale: 1.0,
        };
        let mut fractional_stroke = Vec::new();
        // Radius = 1*256 + 0. Sweep from 45 to 90 degrees.
        let mut index = 0;
        draw_fractional_arc(
            &mut fractional,
            &mut fractional_stroke,
            &[0, 0, 1, 0, 0x11],
            &mut index,
        );
        assert_eq!(
            fractional_stroke.first().copied(),
            Some(Vector2::new(256.0 * start.cos(), 256.0 * start.sin())),
        );
        assert!(fractional.x.abs() < 1e-6);
        assert!((fractional.y - 256.0).abs() < 1e-6);
    }

    #[test]
    fn vertical_gate_skips_complete_arc_command_payloads() {
        let fractional = [11, 1, 2, 3, 4, 5, 99];
        let mut index = 0;
        skip_command(&fractional, &mut index, None, false);
        assert_eq!(fractional[index], 99);

        let bulge = [12, 1, 2, 3, 99];
        let mut index = 0;
        skip_command(&bulge, &mut index, None, false);
        assert_eq!(bulge[index], 99);

        let polyarc = [13, 1, 2, 3, 4, 5, 6, 0, 0, 99];
        let mut index = 0;
        skip_command(&polyarc, &mut index, None, false);
        assert_eq!(polyarc[index], 99);
    }

    #[test]
    fn binary_shapes_header_reads_cap_height_and_descender_from_shape_zero() {
        let mut data = b"AutoCAD-86 shapes 1.0\r\n".to_vec();
        data.push(0x1a);
        data.extend_from_slice(&2_u16.to_le_bytes());
        let info = [b'T', b'e', b's', b't', b' ', b'f', b'o', b'n', b't', 13, 33, 7, 2];
        data.extend_from_slice(&0_u16.to_le_bytes());
        data.extend_from_slice(&(info.len() as u16).to_le_bytes());
        data.extend_from_slice(&info);
        let glyph = [b'A', 0, 1, 8, 4, 0];
        data.extend_from_slice(&65_u16.to_le_bytes());
        data.extend_from_slice(&(glyph.len() as u16).to_le_bytes());
        data.extend_from_slice(&glyph);

        let font = parse_shx(&data).expect("valid test SHX");
        assert_eq!(font.above(), 33.0);
        assert_eq!(font.base_down, 7.0);
    }

    #[test]
    fn shape_zero_metadata_uses_base_up_after_info_terminator() {
        let mut info: Vec<i16> = b"AutoCAD shape font".iter().map(|byte| *byte as i16).collect();
        info.extend([13, 33, 7, 2]);
        assert_eq!(parse_shape_font_metrics(&info), (33.0, 7.0, true));
    }

    #[test]
    fn unifont_baseline_origin_detection_honors_dual_orientation() {
        let mut shapes = HashMap::new();
        shapes.insert(65, ShapeDef { codes: vec![8, 0, 246, 1, 8, 0, 2, 0] });
        let font = ShapeFont {
            above: 10.0,
            base_down: 2.0,
            shapes,
            names: HashMap::new(),
            bigfont: None,
            ink_em_height: 0.0,
            baseline_ink_padding: 0.0,
            unifont: true,
            unifont_baseline_origin: false,
            unicode: true,
        };
        assert!(detect_unifont_baseline_origin(&font, true));
        assert!(!detect_unifont_baseline_origin(&font, false));
    }

    #[test]
    fn shp_letter_advances_and_strokes() {
        let font =
            parse_shp("*0,4,TEST\n6,2,0,0\n*65,12,A\n1,8,(4,6),8,(4,-6),2,8,(2,0),0\n").unwrap();
        assert!((font.above() - 6.0).abs() < 1e-9);
        let (strokes, advance) = font.glyph_for_char('A');
        assert!((advance - 10.0).abs() < 1e-6);
        assert_eq!(strokes.len(), 1);
        assert!(strokes[0].iter().any(|point| (point.y - 6.0).abs() < 1e-6));
    }

    #[test]
    fn zero_width_bigfont_metadata_uses_measured_glyph_advance() {
        let mut shapes = HashMap::new();
        shapes.insert(
            0x4e2d,
            ShapeDef {
                // Pen-down, draw a four-unit horizontal stroke, pen-up, end.
                codes: vec![1, 8, 4, 0, 0],
            },
        );
        let font = ShapeFont {
            above: 64.0,
            base_down: 0.0,
            shapes,
            names: HashMap::new(),
            bigfont: Some(BigFontMetrics {
                height: 64.0,
                width: 0.0,
                base_up: 64.0,
                base_down: 0.0,
                extended: true,
                vertical: false,
                vertical_dual: false,
            }),
            ink_em_height: 0.0,
            baseline_ink_padding: 0.0,
            unifont: false,
            unifont_baseline_origin: false,
            unicode: false,
        };
        let (strokes, advance) = font.glyph(0x4e2d);
        assert_eq!(strokes.len(), 1);
        assert!((advance - 4.0).abs() < 1e-9);
    }

    #[test]
    fn binary_bigfont_reads_indexed_gbk_glyphs() {
        let mut data = b"AutoCAD-86 bigfont 1.0\r\n".to_vec();
        data.push(0x1a);
        let content_start = data.len();
        data.extend_from_slice(&8_u16.to_le_bytes()); // BigFont directory entry size
        data.extend_from_slice(&4_u16.to_le_bytes()); // #0, one glyph, two subroutines
        data.extend_from_slice(&1_u16.to_le_bytes()); // one GBK lead-byte range
        data.extend_from_slice(&[0xa1, 0x00, 0xfe, 0x00]); // A1-FE
        let directory_start = data.len();
        data.resize(data.len() + 32, 0);

        // BigFont #0 stores metadata, then NUL, then [cap height, mode, NUL].
        // Exact metadata record from mlightcad/cad-data/fonts/gbcbig.shx.
        let info = [
            0xb9, 0xa4, 0xb3, 0xcc, 0xba, 0xba, 0xd7, 0xd6, 0xd7, 0xd6, 0xb7, 0xfb, 0xbc, 0xaf,
            0x20, 0x31, 0x39, 0x39, 0x38, 0x2e, 0x31, 0x2e, 0x20, 0x46, 0x41, 0x57, 0x2f, 0x41,
            0x75, 0x74, 0x6f, 0x64, 0x65, 0x73, 0x6b, 0x20, 0x43, 0x54, 0x43, 0x20, 0x43, 0x42,
            0x58, 0x28, 0x30, 0x32, 0x39, 0x33, 0x29, 0, 0, 64, 2, 0,
        ];
        // The CJK glyph name is its GBK code followed by NUL.
        let glyph = [
            0xd6, 0xd0, 0, 7, 0x8e, 5, 2, 8, 12, 62, 1, 8, 42, 5, 2, 8, 214, 5, 1, 8, 0,
            212, 2, 8, 21, 62, 1, 8, 0, 167, 2, 8, 22, 68, 1, 8, 253, 226, 2, 8, 2, 0,
            1, 8, 214, 251, 7, 0x8f, 0,
        ];
        // Exact shared subroutine records from gbcbig.shx, including their
        // GBK descriptions before the NUL-terminated SHX instruction streams.
        let sub_8e = [
            0xc6, 0xf0, 0xca, 0xbc, 0xc3, 0xe8, 0xca, 0xf6, 0x28, 0xb1, 0xc8, 0xc0, 0xfd, 0xcf,
            0xb5, 0xca, 0xfd, 0xbc, 0xd3, 0xc8, 0xeb, 0xba, 0xcd, 0xc6, 0xf0, 0xb5, 0xe3, 0xb5,
            0xf7, 0xd5, 0xfb, 0x29, 0, 4, 9, 3, 102, 2, 14, 8, 222, 176, 2, 8, 0, 251, 0,
        ];
        let sub_8f = [
            0xbd, 0xe1, 0xce, 0xb2, 0xc3, 0xe8, 0xca, 0xf6, 0x28, 0xb1, 0xc8, 0xc0, 0xfd, 0xcf,
            0xb5, 0xca, 0xfd, 0xbb, 0xd6, 0xb8, 0xb4, 0xba, 0xcd, 0xbd, 0xe1, 0xce, 0xb2, 0xbf,
            0xd5, 0xd2, 0xc6, 0x29, 0, 6, 2, 14, 8, 224, 224, 2, 8, 66, 5, 4, 102, 3, 9, 0,
        ];
        let info_offset = data.len();
        data.extend_from_slice(&info);
        let glyph_offset = data.len();
        data.extend_from_slice(&glyph);
        let sub_8e_offset = data.len();
        data.extend_from_slice(&sub_8e);
        let sub_8f_offset = data.len();
        data.extend_from_slice(&sub_8f);

        let mut write_entry = |slot: usize, code: u16, bytes: &[u8], offset: usize| {
            let at = directory_start + slot * 8;
            data[at..at + 2].copy_from_slice(&code.to_le_bytes());
            data[at + 2..at + 4].copy_from_slice(&(bytes.len() as u16).to_le_bytes());
            data[at + 4..at + 8].copy_from_slice(&(offset as u32).to_le_bytes());
        };
        write_entry(0, 0, &info, info_offset);
        write_entry(1, 0xd6d0, &glyph, glyph_offset);
        write_entry(2, 0x8e, &sub_8e, sub_8e_offset);
        write_entry(3, 0x8f, &sub_8f, sub_8f_offset);

        let font = parse_shx(&data).expect("valid indexed BigFont");
        assert_eq!(inspect_shape_font(&data, "gbk", "中"), Some((font.shapes.len(), 1)));
        assert!(font.contains_number(0xd6d0));
        assert_eq!(font.above(), 64.0);
        let metrics = font.bigfont.unwrap();
        assert!(metrics.vertical_dual);
        assert!(!metrics.extended, "mode 2 is dual-orientation, not extended BigFont metadata");
        assert_eq!(font.shapes[&0x8e].codes[0], 4, "subshape name must be stripped");
        assert_eq!(font.shapes[&0x8f].codes[0], 6, "subshape name must be stripped");
        let (strokes, advance) = font.glyph(0xd6d0);
        assert!(!strokes.is_empty(), "gbcbig glyph bytecode should produce vector strokes");
        assert!(strokes.iter().all(|stroke| stroke.len() >= 2));
        let max_abs = strokes
            .iter()
            .flatten()
            .map(|point| point.x.abs().max(point.y.abs()))
            .fold(0.0_f64, f64::max);
        assert!(max_abs < 10.0, "0x8E must scale the caller's vectors; got {max_abs}");
        assert!(advance.is_finite());
        assert!((advance - 64.0).abs() < 1e-6, "BigFont cells advance by the font-record width");
        assert_eq!(content_start + 6 + 32, info_offset);
    }

    #[test]
    fn bigfont_mode_two_skips_vertical_only_commands_in_horizontal_text() {
        let mut shapes = HashMap::new();
        // 0x0E gates the following displacement: horizontal text must skip
        // (10,20), then draw only the final (3,4) vector.
        shapes.insert(0x4e2d, ShapeDef {
            codes: vec![1, 14, 8, 10, 20, 8, 3, 4, 0],
        });
        let font = ShapeFont {
            above: 64.0,
            base_down: 0.0,
            shapes,
            names: HashMap::new(),
            bigfont: Some(BigFontMetrics {
                height: 64.0,
                width: 64.0,
                base_up: 64.0,
                base_down: 0.0,
                extended: false,
                vertical: true,
                vertical_dual: true,
            }),
            ink_em_height: 0.0,
            baseline_ink_padding: 0.0,
            unifont: false,
            unifont_baseline_origin: false,
            unicode: false,
        };
        let (strokes, _) = font.glyph(0x4e2d);
        assert_eq!(strokes.len(), 1);
        assert_eq!(strokes[0].first().copied(), Some(Vector2::new(0.0, 0.0)));
        assert_eq!(strokes[0].last().copied(), Some(Vector2::new(3.0, 4.0)));

        let (vertical_strokes, _) = font.glyph_with_orientation(0x4e2d, true);
        assert_eq!(vertical_strokes.len(), 1);
        assert_eq!(
            vertical_strokes[0].last().copied(),
            Some(Vector2::new(13.0, 24.0)),
            "vertical text processes the command gated by 0x0E",
        );
    }

    #[test]
    fn extended_bigfont_uses_little_endian_shape_and_width_height_order() {
        let mut shapes = HashMap::new();
        // Primitive: a 10 x 10 diagonal. It is placed at (2,3), then
        // independently scaled to width 12 and height 9.
        shapes.insert(0x008e, ShapeDef {
            codes: vec![1, 8, 10, 10, 2, 0],
        });
        shapes.insert(0x4e2d, ShapeDef {
            codes: vec![7, 0, 0x8e, 0x00, 2, 3, 12, 9, 0],
        });
        let font = ShapeFont {
            above: 64.0,
            base_down: 0.0,
            shapes,
            names: HashMap::new(),
            bigfont: Some(BigFontMetrics {
                height: 64.0,
                width: 64.0,
                base_up: 64.0,
                base_down: 0.0,
                extended: true,
                vertical: false,
                vertical_dual: false,
            }),
            ink_em_height: 0.0,
            baseline_ink_padding: 0.0,
            unifont: false,
            unifont_baseline_origin: false,
            unicode: false,
        };
        let (strokes, _) = font.glyph(0x4e2d);
        assert_eq!(strokes.len(), 1);
        let points = &strokes[0];
        let min_x = points.iter().map(|p| p.x).fold(f64::INFINITY, f64::min);
        let max_x = points.iter().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max);
        let min_y = points.iter().map(|p| p.y).fold(f64::INFINITY, f64::min);
        let max_y = points.iter().map(|p| p.y).fold(f64::NEG_INFINITY, f64::max);
        assert!((min_x - 2.0).abs() < 1e-6);
        assert!((max_x - 14.0).abs() < 1e-6);
        assert!((min_y - 3.0).abs() < 1e-6);
        assert!((max_y - 12.0).abs() < 1e-6);
    }

    #[test]
    fn extended_bigfont_metadata_has_separate_character_width() {
        let metrics = parse_bigfont_metrics(&[
            b'F' as i16, b'O' as i16, b'N' as i16, b'T' as i16, 0, 64, 0, 2, 32, 0,
        ]).unwrap();
        assert!(metrics.extended);
        assert!(metrics.vertical_dual);
        assert_eq!(metrics.height, 64.0);
        assert_eq!(metrics.width, 32.0);
    }

    #[test]
    fn unicode_shx_reads_two_byte_subshape_numbers() {
        let mut data = b"AutoCAD-86 unifont 1.0\r\n".to_vec();
        data.push(0x1a);
        data.extend_from_slice(&3_u16.to_le_bytes());
        // Shape 0 contains the font name.
        data.extend_from_slice(&0_u16.to_le_bytes());
        data.extend_from_slice(&5_u16.to_le_bytes());
        data.extend_from_slice(b"UFNT\0");
        // 'A' calls shape 0x1234 using a two-byte big-endian UNIFONT reference.
        data.extend_from_slice(&65_u16.to_le_bytes());
        data.extend_from_slice(&6_u16.to_le_bytes());
        data.extend_from_slice(&[b'A', 0, 7, 0x12, 0x34, 0]);
        // The referenced subshape draws a five-unit horizontal stroke.
        data.extend_from_slice(&0x1234_u16.to_le_bytes());
        data.extend_from_slice(&10_u16.to_le_bytes());
        data.extend_from_slice(&[b'S', b'U', b'B', 0, 1, 8, 5, 0, 2, 0]);

        let font = parse_shx(&data).expect("valid Unicode SHX records");
        assert!(font.unicode);
        let (strokes, _) = font.glyph_for_char('A');
        assert_eq!(strokes.len(), 1);
        assert_eq!(strokes[0].first().copied(), Some(Vector2::new(0.0, 0.0)));
        assert_eq!(strokes[0].last().copied(), Some(Vector2::new(5.0, 0.0)));
    }


    #[test]
    fn bulge_arcs_keep_endpoints_and_mirror_for_opposite_signs() {
        let mut positive = Pen {
            x: 0.0,
            y: 0.0,
            down: true,
            scale: 1.0,
        };
        let mut positive_stroke = Vec::new();
        draw_bulge_segment(&mut positive, &mut positive_stroke, 10.0, 0.0, 1.0);

        let mut negative = Pen {
            x: 0.0,
            y: 0.0,
            down: true,
            scale: 1.0,
        };
        let mut negative_stroke = Vec::new();
        draw_bulge_segment(&mut negative, &mut negative_stroke, 10.0, 0.0, -1.0);

        assert_eq!(positive.x, 10.0);
        assert_eq!(positive.y, 0.0);
        assert_eq!(negative.x, 10.0);
        assert_eq!(negative.y, 0.0);
        assert_eq!(positive_stroke.first().copied(), Some(Vector2::new(0.0, 0.0)));
        assert!(positive_stroke.last().is_some_and(|point| (point.x - 10.0).abs() < 1e-9 && point.y.abs() < 1e-9));
        assert_eq!(negative_stroke.first().copied(), Some(Vector2::new(0.0, 0.0)));
        assert!(negative_stroke.last().is_some_and(|point| (point.x - 10.0).abs() < 1e-9 && point.y.abs() < 1e-9));

        let positive_low = positive_stroke.iter().map(|point| point.y).fold(f64::INFINITY, f64::min);
        let negative_high = negative_stroke.iter().map(|point| point.y).fold(f64::NEG_INFINITY, f64::max);
        assert!(positive_low < -4.99, "positive bulge should trace the clockwise lower semicircle");
        assert!(negative_high > 4.99, "negative bulge should mirror the arc above the chord");
    }

    #[test]
    fn binary_shx_reads_sequential_shape_records() {
        let mut data = b"AutoCAD-86 unifont 1.0\r\n".to_vec();
        data.push(0x1a);
        data.extend_from_slice(&2_u16.to_le_bytes());
        // Shape 0 carries the font name in its payload.
        data.extend_from_slice(&0_u16.to_le_bytes());
        data.extend_from_slice(&4_u16.to_le_bytes());
        data.extend_from_slice(b"TXT\0");
        // Shape 65 (A): pen down, one unit to the right, end.
        data.extend_from_slice(&65_u16.to_le_bytes());
        data.extend_from_slice(&4_u16.to_le_bytes());
        data.extend_from_slice(&[0, 1, 0x10, 0]);

        let font = parse_shx(&data).expect("valid sequential SHX records");
        let (strokes, advance) = font.glyph_for_char('A');
        assert_eq!(strokes.len(), 1);
        assert!((advance - 1.0).abs() < 1e-6);
        assert_eq!(strokes[0][0], Vector2::new(0.0, 0.0));
        assert_eq!(strokes[0][1], Vector2::new(1.0, 0.0));
    }
}
