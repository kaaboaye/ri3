//! App id → desktop file → theme → image, on a small data directory built for the test.

use std::fs;
use std::path::{Path, PathBuf};

use ri3_icons::{Icons, Image};

fn svg(color: &str) -> String {
    format!(r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="{color}"/></svg>"##)
}

fn write(path: PathBuf, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

struct DataDir(PathBuf);

impl DataDir {
    fn new(name: &str) -> DataDir {
        let dir = std::env::temp_dir().join(format!("ri3-icons-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let d = DataDir(dir);
        let hicolor = "[Icon Theme]\nName=Hicolor\nDirectories=scalable/apps\n[scalable/apps]\nSize=48\nMinSize=1\nMaxSize=512\nType=Scalable\n";
        write(d.path("icons/hicolor/index.theme"), hicolor);
        write(d.path("icons/Fancy/index.theme"), &hicolor.replace("Name=Hicolor", "Name=Fancy\nInherits=hicolor"));
        d
    }

    fn path(&self, p: &str) -> PathBuf {
        self.0.join(p)
    }

    fn app(&self, id: &str, body: &str) {
        write(self.path(&format!("applications/{id}.desktop")), &format!("[Desktop Entry]\n{body}\n[Desktop Action new]\nIcon=wrong\n"));
    }

    fn icon(&self, theme: &str, name: &str, color: &str) {
        write(self.path(&format!("icons/{theme}/scalable/apps/{name}.svg")), &svg(color));
    }

    fn icons(&self, theme: Option<&str>) -> Icons {
        Icons::with_dirs(&[PathBuf::from(&self.0)], theme)
    }
}

impl Drop for DataDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn color(image: Option<Image>) -> Option<[u8; 3]> {
    image.map(|i| [i.bgra[2], i.bgra[1], i.bgra[0]])
}

const RED: Option<[u8; 3]> = Some([255, 0, 0]);
const BLUE: Option<[u8; 3]> = Some([0, 0, 255]);

#[test]
fn finds_icons_by_desktop_id_wm_class_and_short_name() {
    let d = DataDir::new("ids");
    d.icon("hicolor", "browser", "#ff0000");
    d.app("org.example.Browser", "Icon=browser");
    d.app("code-oss", "Icon=browser\nStartupWMClass=Code - OSS");
    let mut icons = d.icons(None);
    for id in ["org.example.Browser", "org.example.browser", "Browser", "Code - OSS", "browser"] {
        assert_eq!(color(icons.for_app(id, 16)), RED, "{id}");
    }
    assert_eq!(icons.for_app("unknown", 16), None);
}

#[test]
fn the_configured_theme_wins_over_hicolor() {
    let d = DataDir::new("theme");
    d.icon("hicolor", "app", "#ff0000");
    d.icon("hicolor", "only-here", "#ff0000");
    d.icon("Fancy", "app", "#0000ff");
    assert_eq!(color(d.icons(Some("Fancy")).for_app("app", 16)), BLUE);
    assert_eq!(color(d.icons(Some("Fancy")).for_app("only-here", 16)), RED);
    assert_eq!(color(d.icons(None).for_app("app", 16)), RED);
    assert_eq!(color(d.icons(Some("Missing")).for_app("app", 16)), RED);
}

#[test]
fn an_applications_own_icon_directory() {
    let d = DataDir::new("extra");
    d.icon("Fancy", "themed", "#0000ff");
    let own = d.path("opt/icons");
    write(own.join("plain.svg"), &svg("#ff0000"));
    write(own.join("themed.svg"), &svg("#ff0000"));
    write(own.join("hicolor/scalable/apps/nested.svg"), &svg("#ff0000"));
    let icons = d.icons(Some("Fancy"));
    assert_eq!(icons.named("plain", 16), None);
    assert_eq!(color(icons.named_in("plain", 16, Some(&own))), RED);
    assert_eq!(color(icons.named_in("nested", 16, Some(&own))), RED);
    // The user's theme may restyle an application's icon.
    assert_eq!(color(icons.named_in("themed", 16, Some(&own))), BLUE);
}

#[test]
fn absolute_paths_and_newly_installed_applications() {
    let d = DataDir::new("install");
    let mut icons = d.icons(None);
    assert_eq!(icons.for_app("late", 16), None);
    write(d.path("opt/late.svg"), &svg("#0000ff"));
    d.app("late", &format!("Icon={}", d.path("opt/late.svg").display()));
    assert_eq!(color(icons.for_app("late", 16)), BLUE);
    assert!(Path::new(&d.0).exists());
}
