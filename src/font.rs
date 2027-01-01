//! Lazy TTF metrics and individual outlines; never preprocess an entire font.
use geometry::lyon_tessellation::{
    FillRule,
    math::point,
    path::{Path, path::Builder},
};
use luma_vector_geometry::{self as geometry, Vertex};
use owned_ttf_parser::{Face, GlyphId, OutlineBuilder};
use std::{os::fd::AsRawFd, ptr};

pub struct Font {
    // Borrows `_data`, so it is declared (and dropped) first.
    face: Face<'static>,
    _data: Data,
}

enum Data {
    Read(Vec<u8>),
    Mapped(Mapping),
}

/// Takes no room and is never drawn: joiners and variation selectors, which
/// follow many emoji and are missing from most fonts.
pub fn invisible(c: char) -> bool {
    matches!(c, '\u{200B}'..='\u{200F}' | '\u{2060}' | '\u{FE00}'..='\u{FE0F}' | '\u{FEFF}')
}

/// A font file mapped read-only: only the pages of the glyphs in use take
/// memory, and the system can drop them again. The Chinese font is 10 MB.
struct Mapping {
    start: *mut libc::c_void,
    len: usize,
}
impl Mapping {
    fn open(path: &std::path::Path) -> Result<Self, String> {
        let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        let len = file.metadata().map_err(|e| e.to_string())?.len() as usize;
        // SAFETY: a new private read-only mapping of a file open for reading;
        // it stays valid after the descriptor closes.
        let start = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_PRIVATE,
                file.as_raw_fd(),
                0,
            )
        };
        if start == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(Self { start, len })
    }
}
impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: `start` and `len` come from the successful mmap above.
        unsafe { libc::munmap(self.start, self.len) };
    }
}

pub struct LineMetrics {
    pub ascent: f32,
    pub descent: f32,
}

pub struct Metrics {
    pub advance_width: f32,
}

impl Font {
    /// `mapped` suits the large fallback fonts. The small ones are read whole:
    /// every screen needs them, and a copy cannot fault if the file changes.
    pub fn open(path: &std::path::Path, mapped: bool) -> Result<Self, String> {
        let data = if mapped {
            Data::Mapped(Mapping::open(path)?)
        } else {
            Data::Read(std::fs::read(path).map_err(|e| e.to_string())?)
        };
        let (start, len) = match &data {
            Data::Read(bytes) => (bytes.as_ptr(), bytes.len()),
            Data::Mapped(file) => (file.start.cast_const().cast::<u8>(), file.len),
        };
        // SAFETY: neither the heap buffer nor the mapping moves or changes, and
        // both outlive `face`, which is private and dropped first. An update
        // replaces font files instead of writing into them.
        let bytes: &'static [u8] = unsafe { std::slice::from_raw_parts(start, len) };
        let face = Face::parse(bytes, 0).map_err(|e| e.to_string())?;
        Ok(Self { face, _data: data })
    }

    pub fn lookup_glyph_index(&self, character: char) -> u16 {
        self.face.glyph_index(character).map_or(0, |id| id.0)
    }

    pub fn horizontal_line_metrics(&self, size: f32) -> Option<LineMetrics> {
        let face = &self.face;
        let scale = size / f32::from(face.units_per_em());
        Some(LineMetrics {
            ascent: f32::from(face.ascender()) * scale,
            descent: f32::from(face.descender()) * scale,
        })
    }

    pub fn metrics(&self, character: char, size: f32) -> Metrics {
        let face = &self.face;
        let glyph = GlyphId(self.lookup_glyph_index(character));
        Metrics {
            advance_width: f32::from(face.glyph_hor_advance(glyph).unwrap_or(0)) * size
                / f32::from(face.units_per_em()),
        }
    }

    pub fn horizontal_kern(&self, left: char, right: char, size: f32) -> Option<f32> {
        let face = &self.face;
        let left = face.glyph_index(left)?;
        let right = face.glyph_index(right)?;
        for table in face.tables().kern?.subtables {
            if table.horizontal
                && !table.has_cross_stream
                && let Some(value) = table.glyphs_kerning(left, right)
            {
                return Some(f32::from(value) * size / f32::from(face.units_per_em()));
            }
        }
        None
    }

    pub fn geometry(&self, character: char) -> Result<Vec<Vertex>, String> {
        let face = &self.face;
        let mut outline = GlyphOutline {
            builder: Path::builder(),
            scale: 1. / f32::from(face.units_per_em()),
            open: false,
        };
        let glyph = GlyphId(self.lookup_glyph_index(character));
        if face.outline_glyph(glyph, &mut outline).is_none() {
            return Ok(Vec::new());
        }
        if outline.open {
            outline.builder.end(true);
        }
        // Flatten at subpixel precision for glyphs up to 256 physical px/em,
        // covering the current 1080p and 4K typography with the same geometry.
        geometry::tessellate(&outline.builder.build(), 0.15 / 256., FillRule::NonZero)
    }
}

struct GlyphOutline {
    builder: Builder,
    scale: f32,
    open: bool,
}

impl OutlineBuilder for GlyphOutline {
    fn move_to(&mut self, x: f32, y: f32) {
        if self.open {
            self.builder.end(true);
        }
        self.builder.begin(point(x * self.scale, -y * self.scale));
        self.open = true;
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.builder.line_to(point(x * self.scale, -y * self.scale));
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.builder.quadratic_bezier_to(
            point(x1 * self.scale, -y1 * self.scale),
            point(x * self.scale, -y * self.scale),
        );
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.builder.cubic_bezier_to(
            point(x1 * self.scale, -y1 * self.scale),
            point(x2 * self.scale, -y2 * self.scale),
            point(x * self.scale, -y * self.scale),
        );
    }
    fn close(&mut self) {
        if self.open {
            self.builder.end(true);
            self.open = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Font;
    use std::path::Path;

    #[test]
    fn read_and_mapped_fonts_give_the_same_glyphs() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let path = root.join("assets/fonts/archivo.ttf");
        let [read, mapped] = [false, true].map(|mapped| Font::open(&path, mapped).unwrap());
        for c in ['A', 'é', '8'] {
            assert_ne!(mapped.lookup_glyph_index(c), 0);
            assert_eq!(read.lookup_glyph_index(c), mapped.lookup_glyph_index(c));
            let geometry = mapped.geometry(c).unwrap();
            assert!(!geometry.is_empty());
            assert_eq!(read.geometry(c).unwrap().len(), geometry.len());
        }
        for mapped in [false, true] {
            assert!(Font::open(&root.join("assets/fonts/missing.ttf"), mapped).is_err());
            assert!(Font::open(&root.join("Cargo.toml"), mapped).is_err());
        }
    }
}
