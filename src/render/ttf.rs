//! TrueType/OpenType outline extraction for the vector-only CAD renderer.
//!
//! Font bytes are retained once per text style. Individual glyph outlines are
//! parsed on demand and kept in a small per-font LRU, so large CJK fonts do not
//! expand every glyph during drawing open.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use crate::types::Vector2;

const GLYPH_CACHE_CAPACITY: usize = 512;
const QUADRATIC_STEPS: usize = 12;
const CUBIC_STEPS: usize = 18;
const SYMBOL_ENCODING_OFFSET: u32 = 0xF000;

#[derive(Clone, Debug)]
pub(crate) struct TtfGlyph {
    pub contours: Vec<Vec<Vector2>>,
    pub advance: f64,
}

#[derive(Debug)]
struct GlyphCache {
    entries: HashMap<char, Option<TtfGlyph>>,
    order: VecDeque<char>,
}

impl GlyphCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn get(&mut self, ch: char) -> Option<Option<TtfGlyph>> {
        let value = self.entries.get(&ch)?.clone();
        self.order.retain(|item| *item != ch);
        self.order.push_back(ch);
        Some(value)
    }

    fn insert(&mut self, ch: char, glyph: Option<TtfGlyph>) {
        self.entries.insert(ch, glyph);
        self.order.retain(|item| *item != ch);
        self.order.push_back(ch);
        while self.entries.len() > GLYPH_CACHE_CAPACITY {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            } else {
                break;
            }
        }
    }
}

/// A parsed TrueType/OpenType face backed by the original font bytes.
///
/// ttf-parser is stateless and zero-allocation; retaining the bytes and
/// caching only requested glyph contours keeps this object WASM-friendly.
#[derive(Debug)]
pub(crate) struct TtfFont {
    bytes: Arc<[u8]>,
    above: f64,
    cache: RefCell<GlyphCache>,
}

impl TtfFont {
    pub(crate) fn load_bytes(bytes: &[u8]) -> Option<Self> {
        let sfnt = match bytes.get(..4) {
            Some(b"wOFF") => wuff::decompress_woff1(bytes).ok()?,
            Some(b"wOF2") => wuff::decompress_woff2(bytes).ok()?,
            _ => bytes.to_vec(),
        };
        let bytes: Arc<[u8]> = Arc::from(sfnt);
        let face = ttf_parser::Face::parse(&bytes, 0).ok()?;
        let cap_height = face
            .glyph_index('A')
            .and_then(|id| face.glyph_bounding_box(id))
            .map(|bounds| f64::from(bounds.y_max))
            .filter(|height| *height > 0.0)
            .unwrap_or_else(|| f64::from(face.ascender()).max(1.0));
        Some(Self {
            bytes,
            above: cap_height.max(1.0),
            cache: RefCell::new(GlyphCache::new()),
        })
    }

    pub(crate) fn above(&self) -> f64 {
        self.above
    }

    /// Returns vector contours and horizontal advance in font units.
    /// Missing Unicode glyphs return None; spaces return an empty outline
    /// with their real advance width.
    pub(crate) fn glyph(&self, ch: char) -> Option<TtfGlyph> {
        let cached = { self.cache.borrow_mut().get(ch) };
        if let Some(cached) = cached {
            return cached;
        }

        let face = ttf_parser::Face::parse(&self.bytes, 0).ok()?;
        let glyph_id = face
            .glyph_index(ch)
            .or_else(|| {
                let code = u32::from(ch);
                if (0x20..=0x7e).contains(&code) {
                    char::from_u32(SYMBOL_ENCODING_OFFSET + code)
                        .and_then(|symbol| face.glyph_index(symbol))
                } else {
                    None
                }
            });

        let Some(glyph_id) = glyph_id else {
            self.cache.borrow_mut().insert(ch, None);
            return None;
        };

        let advance = f64::from(face.glyph_hor_advance(glyph_id).unwrap_or(0));
        let mut builder = OutlineCollector::default();
        // A missing outline is valid for spacing glyphs such as U+0020.
        // ttf-parser can emit partial callbacks before reporting malformed
        // outlines, so discard the builder whenever outlining returns None.
        let has_outline = face.outline_glyph(glyph_id, &mut builder).is_some();
        let contours = if has_outline { builder.finish() } else { Vec::new() };
        // Keep spacing glyphs, but let the SHX/BIGFONT chain replace visible
        // characters whose TTF face has no vector outline (e.g. bitmap-only).
        if contours.is_empty() && !ch.is_whitespace() {
            self.cache.borrow_mut().insert(ch, None);
            return None;
        }
        let glyph = Some(TtfGlyph { contours, advance });
        self.cache.borrow_mut().insert(ch, glyph.clone());
        glyph
    }
}

#[derive(Default)]
struct OutlineCollector {
    contours: Vec<Vec<Vector2>>,
    current: Vec<Vector2>,
    position: Vector2,
}

impl OutlineCollector {
    fn flush(&mut self) {
        if self.current.len() >= 2 {
            self.contours.push(std::mem::take(&mut self.current));
        } else {
            self.current.clear();
        }
    }

    fn append(&mut self, x: f32, y: f32) {
        let point = Vector2::new(f64::from(x), f64::from(y));
        if self.current.last().is_none_or(|last| {
            (last.x - point.x).abs() > 1e-6 || (last.y - point.y).abs() > 1e-6
        }) {
            self.current.push(point);
        }
        self.position = point;
    }

    fn finish(mut self) -> Vec<Vec<Vector2>> {
        self.flush();
        self.contours
    }
}

impl ttf_parser::OutlineBuilder for OutlineCollector {
    fn move_to(&mut self, x: f32, y: f32) {
        self.flush();
        self.append(x, y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.append(x, y);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let p0 = self.position;
        let p1 = Vector2::new(f64::from(x1), f64::from(y1));
        let p2 = Vector2::new(f64::from(x), f64::from(y));
        for step in 1..=QUADRATIC_STEPS {
            let t = step as f64 / QUADRATIC_STEPS as f64;
            let u = 1.0 - t;
            let point = p0 * (u * u) + p1 * (2.0 * u * t) + p2 * (t * t);
            self.append(point.x as f32, point.y as f32);
        }
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let p0 = self.position;
        let p1 = Vector2::new(f64::from(x1), f64::from(y1));
        let p2 = Vector2::new(f64::from(x2), f64::from(y2));
        let p3 = Vector2::new(f64::from(x), f64::from(y));
        for step in 1..=CUBIC_STEPS {
            let t = step as f64 / CUBIC_STEPS as f64;
            let u = 1.0 - t;
            let point = p0 * (u * u * u)
                + p1 * (3.0 * u * u * t)
                + p2 * (3.0 * u * t * t)
                + p3 * (t * t * t);
            self.append(point.x as f32, point.y as f32);
        }
    }

    fn close(&mut self) {
        if let Some(first) = self.current.first().copied() {
            let last = self.current.last().copied();
            if last.is_some_and(|point| {
                (point.x - first.x).abs() > 1e-6 || (point.y - first.y).abs() > 1e-6
            }) {
                self.current.push(first);
            }
        }
        self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_FONT: &[u8] = include_bytes!("../../tests/data/acadrust-test.ttf");

    #[test]
    fn parses_true_type_and_extracts_vector_outlines() {
        let font = TtfFont::load_bytes(TEST_FONT).expect("test TTF should parse");
        let glyph = font.glyph('A').expect("A should exist in the test font");
        assert!(!glyph.contours.is_empty(), "A should have vector contours");
        assert!(glyph.advance > 0.0);
        assert!(font.above() > 0.0);
    }

    #[test]
    fn caches_missing_and_present_glyphs_with_bounded_lru() {
        let font = TtfFont::load_bytes(TEST_FONT).expect("test TTF should parse");
        let first = font.glyph('A').expect("A should exist");
        let second = font.glyph('A').expect("cached A should exist");
        assert_eq!(first.contours, second.contours);
        assert_eq!(first.advance, second.advance);
        assert!(font.glyph('\u{10ffff}').is_none());
        assert!(font.glyph('\u{10fffe}').is_none());
        assert!(font.cache.borrow().entries.len() <= GLYPH_CACHE_CAPACITY);
    }

    #[test]
    fn spacing_glyph_keeps_advance_without_outline() {
        let font = TtfFont::load_bytes(TEST_FONT).expect("test TTF should parse");
        if let Some(space) = font.glyph(' ') {
            assert!(space.contours.is_empty());
            assert!(space.advance >= 0.0);
        }
    }
}
