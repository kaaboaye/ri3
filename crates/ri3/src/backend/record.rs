//! Keeps every picture a headless output shows, so a change can be watched frame by frame (`tests/visual`).
//!
//! `OUTPUT.rec` is a sequence of frames. Each starts with a header, all little-endian: the time on the monotonic clock in
//! nanoseconds (`u64`), then width, height and stride in pixels, pixels and bytes (`u32` each). `stride * height` bytes
//! of pixels follow, BGRX.

use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

/// Names the directory the recordings go to. Without it nothing is recorded, at no cost.
pub const ENV: &str = "RI3_HEADLESS_RECORD";

pub struct Recording {
    file: File,
    /// The pixels of the last frame written: a frame that shows the same is left out.
    last: Vec<u8>,
}

impl Recording {
    /// Appends to `OUTPUT.rec` in `dir`, so that a restart of ri3 continues the file.
    pub fn open(dir: &Path, output: &str) -> Result<Recording, String> {
        let path = dir.join(format!("{output}.rec"));
        let file = std::fs::create_dir_all(dir)
            .and_then(|()| File::options().append(true).create(true).open(&path))
            .map_err(|err| format!("{}: {err}", path.display()))?;
        Ok(Recording { file, last: Vec::new() })
    }

    /// Records the picture shown at `time`, unless it is the one already recorded.
    pub fn add(&mut self, time: Duration, size: (u32, u32), stride: u32, pixels: &[u8]) -> std::io::Result<()> {
        if self.last == pixels {
            return Ok(());
        }
        write_frame(&mut self.file, time, size, stride, pixels)?;
        self.last.clear();
        self.last.extend_from_slice(pixels);
        Ok(())
    }
}

fn write_frame(out: &mut impl Write, time: Duration, size: (u32, u32), stride: u32, pixels: &[u8]) -> std::io::Result<()> {
    let mut header = [0; 20];
    header[..8].copy_from_slice(&u64::try_from(time.as_nanos()).unwrap_or(u64::MAX).to_le_bytes());
    header[8..12].copy_from_slice(&size.0.to_le_bytes());
    header[12..16].copy_from_slice(&size.1.to_le_bytes());
    header[16..].copy_from_slice(&stride.to_le_bytes());
    out.write_all(&header)?;
    out.write_all(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recording_holds_the_header_and_the_pixels_of_each_new_picture() {
        let dir = std::env::temp_dir().join(format!("ri3-record-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut recording = Recording::open(&dir, "HEADLESS-1").unwrap();
        let (first, second) = ([1, 2, 3, 0, 4, 5, 6, 0], [7, 8, 9, 0, 4, 5, 6, 0]);
        recording.add(Duration::from_nanos(1_000_000_005), (2, 1), 8, &first).unwrap();
        recording.add(Duration::from_secs(2), (2, 1), 8, &first).unwrap();
        recording.add(Duration::from_secs(3), (2, 1), 8, &second).unwrap();
        let bytes = std::fs::read(dir.join("HEADLESS-1.rec")).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();

        let frame = |time: u64, pixels: &[u8]| {
            let mut frame = time.to_le_bytes().to_vec();
            for field in [2u32, 1, 8] {
                frame.extend_from_slice(&field.to_le_bytes());
            }
            frame.extend_from_slice(pixels);
            frame
        };
        assert_eq!(bytes, [frame(1_000_000_005, &first), frame(3_000_000_000, &second)].concat());
    }
}
