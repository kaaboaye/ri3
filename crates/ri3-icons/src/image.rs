//! Decoding PNG and SVG icons into square, premultiplied pixels, and putting them together.

use std::path::Path;

use resvg::{tiny_skia, usvg};

/// `size`×`size` pixels, premultiplied, 4 bytes each in the order blue, green, red, alpha (what Wayland and
/// cairo call ARGB8888 on little-endian machines).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub size: u32,
    pub bgra: Vec<u8>,
}

/// Larger files are not icons; do not read them into memory.
const MAX_FILE_SIZE: u64 = 4 * 1024 * 1024;

impl Image {
    pub fn load(path: &Path, size: u32) -> Option<Image> {
        if size == 0 || std::fs::metadata(path).ok()?.len() > MAX_FILE_SIZE {
            return None;
        }
        let data = std::fs::read(path).ok()?;
        match path.extension()?.to_str()? {
            "svg" => from_svg(&data, size),
            "png" => Image::from_png(&data, size),
            _ => None,
        }
    }

    /// From straight (not premultiplied) RGBA pixels of any dimensions, scaled to fit and centred.
    pub fn from_rgba(width: u32, height: u32, rgba: &[u8], size: u32) -> Option<Image> {
        let mut source = tiny_skia::Pixmap::new(width, height)?;
        if rgba.len() != source.data().len() {
            return None;
        }
        for (dst, src) in source.pixels_mut().iter_mut().zip(rgba.as_chunks::<4>().0.iter()) {
            *dst = tiny_skia::ColorU8::from_rgba(src[0], src[1], src[2], src[3]).premultiply();
        }
        // Halve until close to the target: filtering alone skips pixels when shrinking a lot.
        while source.width().min(source.height()) >= size * 2 {
            source = halve(&source)?;
        }
        let mut target = tiny_skia::Pixmap::new(size, size)?;
        let (w, h) = (source.width() as f32, source.height() as f32);
        let scale = size as f32 / w.max(h);
        let (dx, dy) = ((size as f32 - w * scale) / 2.0, (size as f32 - h * scale) / 2.0);
        let transform = tiny_skia::Transform::from_row(scale, 0.0, 0.0, scale, dx, dy);
        let paint = tiny_skia::PixmapPaint { quality: tiny_skia::FilterQuality::Bilinear, ..Default::default() };
        target.draw_pixmap(0, 0, source.as_ref(), &paint, transform, None);
        Some(from_pixmap(&target))
    }

    /// From a PNG file's contents.
    pub fn from_png(data: &[u8], size: u32) -> Option<Image> {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
        decoder.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
        let mut reader = decoder.read_info().ok()?;
        let mut pixels = vec![0; reader.output_buffer_size()?];
        let info = reader.next_frame(&mut pixels).ok()?;
        pixels.truncate(info.buffer_size());
        let rgba: Vec<u8> = match info.color_type {
            png::ColorType::Rgba => pixels,
            png::ColorType::GrayscaleAlpha => pixels.as_chunks::<2>().0.iter().flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
            png::ColorType::Rgb => pixels.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
            png::ColorType::Grayscale => pixels.iter().flat_map(|&g| [g, g, g, 255]).collect(),
            png::ColorType::Indexed => return None,
        };
        Image::from_rgba(info.width, info.height, &rgba, size)
    }

    /// Replaces all colors with `rgb`, keeping the shape: how symbolic icons are drawn.
    pub fn tint(&mut self, [r, g, b]: [u8; 3]) {
        for pixel in self.bgra.as_chunks_mut::<4>().0 {
            let alpha = u16::from(pixel[3]);
            for (channel, color) in pixel.iter_mut().zip([b, g, r]) {
                *channel = ((u16::from(color) * alpha + 127) / 255) as u8;
            }
        }
    }

    /// Draws a smaller image over the bottom right corner.
    pub fn put_in_corner(&mut self, emblem: &Image) {
        let Some(offset) = self.size.checked_sub(emblem.size) else { return };
        for y in 0..emblem.size {
            for x in 0..emblem.size {
                let from = ((y * emblem.size + x) * 4) as usize;
                let to = (((y + offset) * self.size + x + offset) * 4) as usize;
                let through = 255 - u16::from(emblem.bgra[from + 3]);
                for c in 0..4 {
                    let below = (u16::from(self.bgra[to + c]) * through + 127) / 255;
                    self.bgra[to + c] = emblem.bgra[from + c].saturating_add(below as u8);
                }
            }
        }
    }
}

fn halve(source: &tiny_skia::Pixmap) -> Option<tiny_skia::Pixmap> {
    let (w, h) = (source.width() / 2, source.height() / 2);
    let mut half = tiny_skia::Pixmap::new(w, h)?;
    let (from, stride) = (source.data(), source.width() as usize * 4);
    for (i, out) in half.data_mut().iter_mut().enumerate() {
        let (pixel, channel) = (i / 4, i % 4);
        let (x, y) = (pixel % w as usize, pixel / w as usize);
        let at = |dx: usize, dy: usize| u32::from(from[(2 * y + dy) * stride + (2 * x + dx) * 4 + channel]);
        *out = ((at(0, 0) + at(1, 0) + at(0, 1) + at(1, 1) + 2) / 4) as u8;
    }
    Some(half)
}

fn from_svg(data: &[u8], size: u32) -> Option<Image> {
    let tree = usvg::Tree::from_data(data, &usvg::Options::default(), &usvg::Resolvers::default()).ok()?;
    let (w, h) = (tree.size().width(), tree.size().height());
    let scale = size as f32 / w.max(h);
    let (dx, dy) = ((size as f32 - w * scale) / 2.0, (size as f32 - h * scale) / 2.0);
    let mut target = tiny_skia::Pixmap::new(size, size)?;
    resvg::render(&tree, tiny_skia::Transform::from_row(scale, 0.0, 0.0, scale, dx, dy), &mut target.as_mut());
    Some(from_pixmap(&target))
}

fn from_pixmap(pixmap: &tiny_skia::Pixmap) -> Image {
    let bgra = pixmap.data().as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], p[3]]).collect();
    Image { size: pixmap.width(), bgra }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(image: &Image, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * image.size + x) * 4) as usize;
        image.bgra[i..i + 4].try_into().unwrap()
    }

    #[test]
    fn scales_and_centres() {
        // 64×32 opaque red becomes 16×8 in the middle of 16×16.
        let rgba: Vec<u8> = [255, 0, 0, 255].repeat(64 * 32);
        let image = Image::from_rgba(64, 32, &rgba, 16).unwrap();
        assert_eq!(pixel(&image, 8, 8), [0, 0, 255, 255]);
        assert_eq!(pixel(&image, 8, 1), [0, 0, 0, 0]);
    }

    #[test]
    fn premultiplies() {
        let rgba: Vec<u8> = [255, 255, 255, 128].repeat(16);
        let image = Image::from_rgba(4, 4, &rgba, 4).unwrap();
        assert_eq!(pixel(&image, 1, 1), [128, 128, 128, 128]);
    }

    #[test]
    fn renders_svg() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="#0000ff"/></svg>"##;
        assert_eq!(pixel(&from_svg(svg, 24).unwrap(), 12, 12), [255, 0, 0, 255]);
        assert!(from_svg(b"not svg", 24).is_none());
    }

    #[test]
    fn tints_and_adds_emblems() {
        let mut image = Image { size: 2, bgra: vec![0, 0, 0, 255, 10, 10, 10, 128, 0, 0, 0, 0, 9, 9, 9, 255] };
        image.tint([255, 0, 128]);
        assert_eq!((pixel(&image, 0, 0), pixel(&image, 1, 0)), ([128, 0, 255, 255], [64, 0, 128, 128]));
        assert_eq!(pixel(&image, 0, 1), [0, 0, 0, 0]);
        image.put_in_corner(&Image { size: 1, bgra: vec![100, 0, 0, 100] });
        assert_eq!(pixel(&image, 1, 1), [178, 0, 155, 255]);
        assert_eq!(pixel(&image, 0, 0), [128, 0, 255, 255]);
    }

    #[test]
    fn rejects_wrong_sizes() {
        assert!(Image::from_rgba(4, 4, &[0; 7], 16).is_none());
        assert!(Image::from_rgba(0, 4, &[], 16).is_none());
    }
}
