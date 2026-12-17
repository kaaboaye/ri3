//! Looks icons up like the compositor does: `cargo run -p ri3-icons --example find -- [--theme NAME] APP_ID…`.
//! Prints how long each lookup took and how much of the icon is painted.

use std::time::Instant;

use ri3_icons::{Icons, gtk_icon_theme};

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let theme = match args.first().map(String::as_str) {
        Some("--theme") if args.len() > 1 => Some(args.drain(..2).nth(1).unwrap()),
        _ => gtk_icon_theme(),
    };
    println!("theme: {}", theme.as_deref().unwrap_or("(none, hicolor only)"));
    let start = Instant::now();
    let mut icons = Icons::new(theme.as_deref());
    println!("index: {:?}", start.elapsed());
    for app in args {
        let start = Instant::now();
        let image = icons.for_app(&app, 16);
        let painted = image.map(|i| i.bgra.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count() * 100 / (16 * 16));
        println!("{app}: {} in {:?}", painted.map_or("not found".into(), |p| format!("found, {p}% painted")), start.elapsed());
    }
}
