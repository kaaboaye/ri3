//! Putting a picture together from what several monitors show, and its file.
//!
//! Monitors can have different scales. The picture has the pixels of the sharpest monitor it covers, one to one; what
//! others show is enlarged to the same size. Of a single monitor it is an exact copy.

use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use ri3_tree::Rect;
use smithay::utils::{Logical, Physical, Rectangle};

use crate::backend::Screenshot;

/// A monitor: its place in logical coordinates, its scale and its size in pixels.
#[derive(Debug, Clone, Copy)]
pub struct Monitor {
    pub rect: Rect,
    pub scale: f64,
    pub pixels: (i32, i32),
}

/// Which pixels of a monitor go where in the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Part {
    /// The monitor's number.
    pub monitor: usize,
    pub source: Rectangle<i32, Physical>,
    pub target: Rectangle<i32, Physical>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub size: (i32, i32),
    pub parts: Vec<Part>,
}

impl Monitor {
    fn place(&self) -> Rectangle<f64, Logical> {
        let r = self.rect;
        Rectangle::new((r.x as f64, r.y as f64).into(), (r.width as f64, r.height as f64).into())
    }

    /// The pixels `area` covers. Its logical size is rounded, so its edges are the monitor's last pixels.
    fn pixels_of(&self, area: Rectangle<f64, Logical>) -> Rectangle<i32, Physical> {
        let along = |at: f64, start: i32, length: i32, pixels: i32| {
            let inside = at - start as f64;
            if inside >= length as f64 { pixels } else { ((inside * self.scale).round() as i32).clamp(0, pixels) }
        };
        let x = |at| along(at, self.rect.x, self.rect.width, self.pixels.0);
        let y = |at| along(at, self.rect.y, self.rect.height, self.pixels.1);
        let end = (area.loc.x + area.size.w, area.loc.y + area.size.h);
        Rectangle::from_extremities((x(area.loc.x), y(area.loc.y)), (x(end.0), y(end.1)))
    }
}

/// The rectangle around all monitors.
pub fn whole(monitors: &[Monitor]) -> Option<Rectangle<f64, Logical>> {
    monitors.iter().map(Monitor::place).reduce(Rectangle::merge)
}

/// How to make a picture of `area`. `None` if it covers no pixel.
pub fn plan(monitors: &[Monitor], area: Rectangle<f64, Logical>) -> Option<Plan> {
    let area = area.intersection(whole(monitors)?)?;
    let shown = monitors.iter().enumerate().filter_map(|(i, monitor)| {
        let source = monitor.pixels_of(monitor.place().intersection(area)?);
        (!source.is_empty()).then_some((i, monitor, source))
    });
    let shown: Vec<_> = shown.collect();
    if let [(monitor, _, source)] = shown[..] {
        let part = Part { monitor, source, target: Rectangle::from_size(source.size) };
        return Some(Plan { size: (source.size.w, source.size.h), parts: vec![part] });
    }
    let scale = shown.iter().map(|(_, m, _)| m.scale).reduce(f64::max)?;
    let pixel = |at: f64, start: f64| ((at - start) * scale).round() as i32;
    let parts = shown.iter().filter_map(|(i, monitor, source)| {
        let r = monitor.place().intersection(area)?;
        let start = (pixel(r.loc.x, area.loc.x), pixel(r.loc.y, area.loc.y));
        let end = (pixel(r.loc.x + r.size.w, area.loc.x), pixel(r.loc.y + r.size.h, area.loc.y));
        Some(Part { monitor: *i, source: *source, target: Rectangle::from_extremities(start, end) })
    });
    let size = (pixel(area.loc.x + area.size.w, area.loc.x), pixel(area.loc.y + area.size.h, area.loc.y));
    Some(Plan { size, parts: parts.collect() })
}

/// Puts pictures of the parts together. What no monitor shows is transparent.
pub fn compose(size: (i32, i32), parts: Vec<(Screenshot, Rectangle<i32, Physical>)>) -> Screenshot {
    let (width, height) = (size.0.max(1) as usize, size.1.max(1) as usize);
    if let [(shot, _)] = &parts[..]
        && (shot.width as usize, shot.height as usize) == (width, height)
    {
        return parts.into_iter().next().expect("one part").0;
    }
    let mut rgba = vec![0; width * height * 4];
    for (shot, target) in parts {
        let columns = samples(target.size.w, shot.width);
        for (row, (top, bottom, down)) in samples(target.size.h, shot.height).into_iter().enumerate() {
            let y = target.loc.y + row as i32;
            if !(0..height as i32).contains(&y) {
                continue;
            }
            for (column, &(left, right, across)) in columns.iter().enumerate() {
                let x = target.loc.x + column as i32;
                if !(0..width as i32).contains(&x) {
                    continue;
                }
                let pixel = |x: usize, y: usize| &shot.rgba[(y * shot.width as usize + x) * 4..][..4];
                let (a, b, c, d) = (pixel(left, top), pixel(right, top), pixel(left, bottom), pixel(right, bottom));
                let out = &mut rgba[(y as usize * width + x as usize) * 4..][..4];
                for (i, out) in out.iter_mut().enumerate() {
                    let mix = |a: u8, b: u8, t: f32| f32::from(a) + (f32::from(b) - f32::from(a)) * t;
                    let (above, below) = (mix(a[i], b[i], across), mix(c[i], d[i], across));
                    *out = (above + (below - above) * down).round() as u8;
                }
            }
        }
    }
    Screenshot { width: width as u32, height: height as u32, rgba }
}

/// For each of `to` pixels, the two of `from` it lies between and how near it is to the second.
fn samples(to: i32, from: u32) -> Vec<(usize, usize, f32)> {
    let last = from.saturating_sub(1) as f32;
    let ratio = from as f32 / to.max(1) as f32;
    (0..to.max(0))
        .map(|i| {
            let at = ((i as f32 + 0.5) * ratio - 0.5).clamp(0.0, last);
            (at.floor() as usize, at.ceil() as usize, at.fract())
        })
        .collect()
}

// ----- files -----

/// Apps get a file to read. It lives in memory and is only theirs for a while: nobody says when they are done with it.
const FILES_KEPT: usize = 10;

pub fn directory() -> PathBuf {
    ri3_ipc::runtime_dir().join("screenshots")
}

/// Writes the picture to a new file in `dir` and deletes the oldest ones there.
pub fn save(picture: &Screenshot, dir: &Path) -> std::io::Result<PathBuf> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let name = format!("Screenshot {}", now());
    let names = (1..).map(|n| dir.join(if n == 1 { format!("{name}.png") } else { format!("{name} ({n}).png") }));
    for path in names {
        let file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path);
        let mut file = match file {
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            file => file?,
        };
        file.write_all(&picture.to_png())?;
        delete_old(dir);
        return Ok(path);
    }
    unreachable!("numbers do not end")
}

fn delete_old(dir: &Path) {
    let files = std::fs::read_dir(dir).into_iter().flatten().flatten();
    let mut files: Vec<_> = files.filter_map(|f| Some((f.metadata().ok()?.modified().ok()?, f.path()))).collect();
    files.sort();
    files.truncate(files.len().saturating_sub(FILES_KEPT));
    for (_, path) in files {
        let _ = std::fs::remove_file(path);
    }
}

/// The local time, as in `2026-12-17 21-45-30`.
fn now() -> String {
    // Safety: `time` gets no pointer, and the others only write into what they are given.
    let mut text = [0u8; 32];
    let length = unsafe {
        let seconds = libc::time(std::ptr::null_mut());
        let mut local = std::mem::zeroed();
        libc::localtime_r(&seconds, &mut local);
        libc::strftime(text.as_mut_ptr().cast(), text.len(), c"%Y-%m-%d %H-%M-%S".as_ptr(), &local)
    };
    String::from_utf8_lossy(&text[..length]).into_owned()
}

/// The `file://` address of a path.
pub fn uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"/-._~".contains(&b);
    let encoded = path.as_os_str().as_bytes().iter().map(|&b| if plain(b) { (b as char).to_string() } else { format!("%{b:02X}") });
    format!("file://{}", encoded.collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 4K monitor at 1.5 and a smaller one at 1 on its right.
    fn monitors() -> [Monitor; 2] {
        [
            Monitor { rect: Rect::new(0, 0, 2560, 1440), scale: 1.5, pixels: (3840, 2160) },
            Monitor { rect: Rect::new(2560, 0, 1920, 1080), scale: 1.0, pixels: (1920, 1080) },
        ]
    }

    fn area(x: f64, y: f64, w: f64, h: f64) -> Rectangle<f64, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    fn pixels(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Physical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    #[test]
    fn one_monitor_is_copied_exactly() {
        let monitors = monitors();
        // Two thirds of a logical pixel are one of the monitor's.
        let plan1 = plan(&monitors, area(100.0 + 2.0 / 3.0, 10.0, 200.0, 20.0)).unwrap();
        assert_eq!(plan1.size, (300, 30));
        assert_eq!(plan1.parts, [Part { monitor: 0, source: pixels(151, 15, 300, 30), target: pixels(0, 0, 300, 30) }]);
        let plan2 = plan(&monitors, area(2560.0, 0.0, 1920.0, 1080.0)).unwrap();
        assert_eq!(plan2.parts[0].source, pixels(0, 0, 1920, 1080));
    }

    #[test]
    fn several_monitors_get_the_sharpest_scale() {
        let plan = plan(&monitors(), whole(&monitors()).unwrap()).unwrap();
        assert_eq!(plan.size, (6720, 2160));
        assert_eq!(plan.parts[0].target, pixels(0, 0, 3840, 2160), "one to one");
        assert_eq!(plan.parts[1].source, pixels(0, 0, 1920, 1080));
        assert_eq!(plan.parts[1].target, pixels(3840, 0, 2880, 1620), "enlarged");
    }

    #[test]
    fn rounded_sizes_lose_no_pixel() {
        // 1000 pixels at scale 3 are 333.3 logical ones, rounded to 333.
        let monitor = Monitor { rect: Rect::new(0, 0, 333, 333), scale: 3.0, pixels: (1000, 1000) };
        assert_eq!(plan(&[monitor], whole(&[monitor]).unwrap()).unwrap().size, (1000, 1000));
    }

    #[test]
    fn areas_outside_show_nothing() {
        assert_eq!(plan(&monitors(), area(-100.0, 0.0, 50.0, 50.0)), None);
        assert_eq!(plan(&monitors(), area(2600.0, 1100.0, 50.0, 50.0)), None, "below the smaller monitor");
        assert_eq!(plan(&monitors(), area(-10.0, -10.0, 20.0, 20.0)).unwrap().size, (15, 15), "cut off");
    }

    #[test]
    fn composes_and_enlarges() {
        let shot = |width: u32, height: u32, rgba: &[[u8; 4]]| Screenshot { width, height, rgba: rgba.concat() };
        let (red, blue) = ([200, 0, 0, 255], [0, 0, 200, 255]);
        let picture = compose((5, 2), vec![
            (shot(1, 2, &[red, red]), pixels(0, 0, 1, 2)),
            (shot(2, 1, &[red, blue]), pixels(1, 0, 4, 1)),
        ]);
        let pixel = |x: usize, y: usize| <[u8; 4]>::try_from(&picture.rgba[(y * 5 + x) * 4..][..4]).unwrap();
        assert_eq!([pixel(0, 0), pixel(0, 1), pixel(1, 0), pixel(4, 0)], [red, red, red, blue]);
        assert_eq!(pixel(2, 0), [150, 0, 50, 255], "between the two");
        assert_eq!(pixel(3, 1), [0; 4], "no monitor there");
    }

    #[test]
    fn files_do_not_pile_up() {
        let dir = std::env::temp_dir().join(format!("ri3 shots {}", std::process::id()));
        let picture = Screenshot { width: 1, height: 1, rgba: vec![1, 2, 3, 255] };
        let paths: Vec<PathBuf> = (0..FILES_KEPT + 3).map(|_| save(&picture, &dir).unwrap()).collect();
        assert!(paths.last().unwrap().exists());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), FILES_KEPT);
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(uri(Path::new("/run/a b/ü (2).png")), "file:///run/a%20b/%C3%BC%20%282%29.png");
    }
}
