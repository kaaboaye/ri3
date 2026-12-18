//! What ri3 leaves for its successor: one text in a memory file both inherit. It is written while ri3 runs, not
//! only at its end, so it is also there after a crash.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;

/// Replaces the text. Uses a single write from offset 0 so an external crash never leaves the file empty.
pub fn write(file: &File, text: &str) -> io::Result<()> {
    let mut framed = Vec::with_capacity(8 + text.len());
    framed.extend_from_slice(&(text.len() as u64).to_ne_bytes());
    framed.extend_from_slice(text.as_bytes());
    write_framed(file, &framed)
}

/// Writes an already framed buffer (`[len: u64][payload]`), where `framed.len() == 8 + len`.
pub fn write_framed(file: &File, framed: &[u8]) -> io::Result<()> {
    debug_assert!(framed.len() >= 8);
    file.write_all_at(framed, 0)?;
    file.set_len(framed.len() as u64)
}

pub fn read(file: &File) -> Option<String> {
    let mut len = [0; 8];
    file.read_exact_at(&mut len, 0).ok()?;
    let len = u64::from_ne_bytes(len);
    if len == 0 || len + 8 > file.metadata().ok()?.len() {
        return None;
    }
    let mut text = vec![0; len as usize];
    file.read_exact_at(&mut text, 8).ok()?;
    String::from_utf8(text).ok()
}

#[cfg(test)]
mod tests {
    use rustix::fs::{MemfdFlags, memfd_create};

    use super::*;

    #[test]
    fn the_last_text_counts() {
        let file = File::from(memfd_create("test", MemfdFlags::CLOEXEC).unwrap());
        assert_eq!(read(&file), None);
        write(&file, "something long").unwrap();
        write(&file, "short").unwrap();
        assert_eq!(read(&file).as_deref(), Some("short"));
        // A writer that died in the middle.
        file.write_all_at(&0u64.to_ne_bytes(), 0).unwrap();
        assert_eq!(read(&file), None);
    }
}
