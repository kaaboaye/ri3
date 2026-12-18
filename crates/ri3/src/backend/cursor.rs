//! The pointer image when ri3 draws the pointer itself (the udev backend): cursors from the xcursor theme
//! named by `XCURSOR_THEME` at `XCURSOR_SIZE`, sized for each output's scale. Clients' own cursor surfaces
//! are drawn by the backend directly.

use std::collections::HashMap;

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::MemoryRenderBuffer;
use smithay::utils::Transform;
use xcursor::parser::{Image, parse_xcursor};

/// A cursor image ready to draw: pixels at the output's scale and the hotspot within them.
#[derive(Clone)]
pub struct CursorImage {
    pub buffer: MemoryRenderBuffer,
    /// Size in pixels of the buffer.
    pub size: (i32, i32),
    /// Hotspot in buffer pixels.
    pub hotspot: (i32, i32),
}

pub struct CursorTheme {
    theme: xcursor::CursorTheme,
    /// Nominal size at scale 1 (`XCURSOR_SIZE`).
    size: u32,
    /// Cursor files by name; `None` if the theme has no such cursor.
    files: HashMap<String, Option<Vec<Image>>>,
    /// Images by name and nominal size (small cache, scanned without allocating on hit).
    images: Vec<(String, u32, CursorImage)>,
}

impl CursorTheme {
    pub fn load() -> CursorTheme {
        let name = std::env::var("XCURSOR_THEME").ok().filter(|n| !n.is_empty()).unwrap_or_else(|| "default".into());
        let size = std::env::var("XCURSOR_SIZE").ok().and_then(|s| s.parse().ok()).filter(|&s| s > 0).unwrap_or(24);
        tracing::info!(theme = %name, size, "cursor theme");
        CursorTheme { theme: xcursor::CursorTheme::load(&name), size, files: HashMap::new(), images: Vec::new() }
    }

    /// The cursor called `name` (an xcursor / CSS cursor name like `default` or `text`) for an output at
    /// `scale`. Falls back to `default`, `left_ptr` and finally a built-in arrow.
    pub fn image(&mut self, name: &str, scale: f64) -> CursorImage {
        let nominal = ((self.size as f64) * scale).round().max(1.0) as u32;
        if let Some((_, _, image)) = self.images.iter().find(|(n, s, _)| *s == nominal && n == name) {
            return image.clone();
        }
        let mut image = None;
        for candidate in [name, "default", "left_ptr"] {
            if let Some(images) = self.file(candidate) {
                let i = nearest(images, nominal);
                // Despite the name, `pixels_rgba` is the file's little-endian ARGB32: B,G,R,A in memory.
                image = Some(to_cursor_image(&i.pixels_rgba, Fourcc::Argb8888, i.width, i.height, (i.xhot, i.yhot)));
                break;
            }
        }
        let image = image.unwrap_or_else(fallback_arrow);
        self.images.push((name.to_string(), nominal, image.clone()));
        image
    }

    /// Hotspot in physical pixels for `name` at `scale`, without cloning the buffer.
    pub fn hotspot(&mut self, name: &str, scale: f64) -> (i32, i32) {
        let nominal = ((self.size as f64) * scale).round().max(1.0) as u32;
        if let Some((_, _, image)) = self.images.iter().find(|(n, s, _)| *s == nominal && n == name) {
            return image.hotspot;
        }
        self.image(name, scale).hotspot
    }

    fn file(&mut self, name: &str) -> Option<&Vec<Image>> {
        if !self.files.contains_key(name) {
            let images = self
                .theme
                .load_icon(name)
                .and_then(|path| std::fs::read(path).ok())
                .and_then(|data| parse_xcursor(&data))
                .filter(|images| !images.is_empty());
            self.files.insert(name.to_string(), images);
        }
        self.files.get(name).and_then(Option::as_ref)
    }
}

/// The first frame of the image whose nominal size is closest to `size` (animations are not played).
fn nearest(images: &[Image], size: u32) -> &Image {
    images.iter().min_by_key(|image| (i64::from(image.size) - i64::from(size)).abs()).expect("non-empty cursor file")
}

fn to_cursor_image(pixels: &[u8], format: Fourcc, width: u32, height: u32, hotspot: (u32, u32)) -> CursorImage {
    let buffer = MemoryRenderBuffer::from_slice(pixels, format, (width as i32, height as i32), 1, Transform::Normal, None);
    CursorImage { buffer, size: (width as i32, height as i32), hotspot: (hotspot.0 as i32, hotspot.1 as i32) }
}

/// A plain arrow for systems without any cursor theme.
fn fallback_arrow() -> CursorImage {
    const ARROW: [&str; 19] = [
        "#           ",
        "##          ",
        "#.#         ",
        "#..#        ",
        "#...#       ",
        "#....#      ",
        "#.....#     ",
        "#......#    ",
        "#.......#   ",
        "#........#  ",
        "#.........# ",
        "#......#####",
        "#...#..#    ",
        "#..##..#    ",
        "#.# #..#    ",
        "##   #..#   ",
        "#    #..#   ",
        "      #..#  ",
        "       ##   ",
    ];
    let (width, height) = (ARROW[0].len() as u32, ARROW.len() as u32);
    let rgba: Vec<u8> = ARROW
        .iter()
        .flat_map(|row| row.bytes())
        .flat_map(|b| match b {
            b'#' => [0, 0, 0, 255],
            b'.' => [255, 255, 255, 255],
            _ => [0, 0, 0, 0],
        })
        .collect();
    // R,G,B,A in memory.
    to_cursor_image(&rgba, Fourcc::Abgr8888, width, height, (0, 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_arrow_is_well_formed() {
        let arrow = fallback_arrow();
        assert_eq!(arrow.size, (12, 19));
        assert_eq!(arrow.hotspot, (0, 0));
    }

    #[test]
    fn nearest_size_wins() {
        let image = |size| Image {
            size,
            width: size,
            height: size,
            xhot: 0,
            yhot: 0,
            delay: 0,
            pixels_rgba: vec![0; (size * size * 4) as usize],
            pixels_argb: Vec::new(),
        };
        let images = [image(24), image(32), image(48)];
        assert_eq!(nearest(&images, 36).size, 32);
        assert_eq!(nearest(&images, 40).size, 32);
        assert_eq!(nearest(&images, 42).size, 48);
        assert_eq!(nearest(&images, 12).size, 24);
    }
}
