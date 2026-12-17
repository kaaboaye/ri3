//! Icon lookup following the freedesktop icon theme specification.

use std::path::{Path, PathBuf};

/// One size directory of a theme.
#[derive(Debug, Clone, PartialEq)]
struct SizeDir {
    path: String,
    /// The range of pixel sizes the images in it are meant for.
    min: u32,
    max: u32,
}

struct Theme {
    name: String,
    dirs: Vec<SizeDir>,
}

/// The configured theme, the themes it inherits from, and hicolor.
pub struct Themes {
    icon_dirs: Vec<PathBuf>,
    pixmap_dirs: Vec<PathBuf>,
    themes: Vec<Theme>,
}

impl Themes {
    pub fn new(data_dirs: &[PathBuf], theme: Option<&str>) -> Themes {
        let icon_dirs: Vec<PathBuf> = data_dirs.iter().map(|d| d.join("icons")).collect();
        let mut themes: Vec<Theme> = Vec::new();
        let mut queue: Vec<String> = theme.map(String::from).into_iter().collect();
        while !queue.is_empty() {
            let name = queue.remove(0);
            if name != "hicolor" && !themes.iter().any(|t| t.name == name) {
                let (dirs, inherits) = load_index(&icon_dirs, &name);
                themes.push(Theme { name, dirs });
                queue.extend(inherits);
            }
        }
        // Where applications install their own icons; every lookup ends here.
        themes.push(Theme { name: "hicolor".into(), dirs: load_index(&icon_dirs, "hicolor").0 });
        Themes { icon_dirs, pixmap_dirs: data_dirs.iter().map(|d| d.join("pixmaps")).collect(), themes }
    }

    /// The file that fits `size` pixels best: from the first theme that has the icon at all. `extra` is one more
    /// directory with themes or plain image files (where an application keeps its own icons).
    pub fn find(&self, icon: &str, size: u32, extra: Option<&Path>) -> Option<PathBuf> {
        if icon.contains('/') {
            return None;
        }
        let in_theme = self.themes.iter().find_map(|theme| {
            let mut best: Option<(u32, PathBuf)> = None;
            for dir in &theme.dirs {
                let distance = dir.distance(size);
                if best.as_ref().is_some_and(|(d, _)| *d <= distance) {
                    continue;
                }
                let bases = self.icon_dirs.iter().map(PathBuf::as_path).chain(extra);
                let mut folders = bases.map(|base| base.join(&theme.name).join(&dir.path));
                if let Some(path) = folders.find_map(|f| image_in(&f, icon)) {
                    best = Some((distance, path));
                }
            }
            best.map(|(_, path)| path)
        });
        in_theme.or_else(|| {
            let plain = self.icon_dirs.iter().chain(&self.pixmap_dirs).map(PathBuf::as_path);
            extra.into_iter().chain(plain).find_map(|dir| image_in(dir, icon))
        })
    }
}

impl SizeDir {
    /// How badly the directory fits. Scaling down looks better than scaling up.
    fn distance(&self, size: u32) -> u32 {
        if size < self.min {
            self.min - size
        } else if size > self.max {
            (size - self.max) * 4
        } else {
            0
        }
    }
}

fn image_in(dir: &Path, icon: &str) -> Option<PathBuf> {
    ["svg", "png"].iter().map(|ext| dir.join(format!("{icon}.{ext}"))).find(|p| p.is_file())
}

/// The size directories and parents from a theme's `index.theme`.
fn load_index(icon_dirs: &[PathBuf], theme: &str) -> (Vec<SizeDir>, Vec<String>) {
    let index = icon_dirs.iter().find_map(|d| std::fs::read_to_string(d.join(theme).join("index.theme")).ok());
    match index {
        Some(text) => parse_index(&text),
        None => (Vec::new(), Vec::new()),
    }
}

fn parse_index(text: &str) -> (Vec<SizeDir>, Vec<String>) {
    let mut dirs = Vec::new();
    let mut inherits = Vec::new();
    let mut group = String::new();
    let mut values: Vec<(&str, &str)> = Vec::new();
    for line in text.lines().map(str::trim).chain(["[end]"]) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let get = |key: &str| values.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
            if group == "Icon Theme" {
                let parents = get("Inherits").unwrap_or("").split(',').map(str::trim).filter(|p| !p.is_empty());
                inherits.extend(parents.map(String::from));
            } else if let Some(dir) = size_dir(&group, &get) {
                dirs.push(dir);
            }
            group = name.to_string();
            values.clear();
        } else if !line.starts_with('#') && let Some((key, value)) = line.split_once('=') {
            values.push((key.trim(), value.trim()));
        }
    }
    (dirs, inherits)
}

fn size_dir<'a>(path: &str, get: &impl Fn(&str) -> Option<&'a str>) -> Option<SizeDir> {
    let number = |key: &str| get(key).and_then(|v| v.parse::<u32>().ok());
    let size = number("Size")?;
    let scale = number("Scale").unwrap_or(1);
    let (min, max) = match get("Type").unwrap_or("Threshold") {
        "Fixed" => (size, size),
        "Scalable" => (number("MinSize").unwrap_or(size), number("MaxSize").unwrap_or(size)),
        _ => {
            let threshold = number("Threshold").unwrap_or(2);
            (size.saturating_sub(threshold), size + threshold)
        }
    };
    Some(SizeDir { path: path.to_string(), min: min * scale, max: max * scale })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_index_theme() {
        let (dirs, inherits) = parse_index(
            "[Icon Theme]\nName=Test\nInherits=Adwaita, breeze\nDirectories=16x16/apps,scalable/apps\n\n\
             [16x16/apps]\nSize=16\nType=Fixed\n\n[16x16@2/apps]\nSize=16\nScale=2\nType=Fixed\n\n\
             [scalable/apps]\nSize=48\nMinSize=8\nMaxSize=512\nType=Scalable\n\n[24x24/apps]\nSize=24\n",
        );
        assert_eq!(inherits, ["Adwaita", "breeze"]);
        let dir = |path: &str, min, max| SizeDir { path: path.into(), min, max };
        let expected =
            [dir("16x16/apps", 16, 16), dir("16x16@2/apps", 32, 32), dir("scalable/apps", 8, 512), dir("24x24/apps", 22, 26)];
        assert_eq!(dirs, expected);
    }

    #[test]
    fn larger_images_fit_better_than_smaller_ones() {
        let dir = |min, max| SizeDir { path: String::new(), min, max };
        assert_eq!(dir(22, 26).distance(24), 0);
        assert!(dir(32, 32).distance(20) < dir(16, 16).distance(20) + 1);
        assert!(dir(48, 48).distance(32) < dir(24, 24).distance(32));
    }
}
