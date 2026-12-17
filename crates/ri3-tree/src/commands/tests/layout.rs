use super::Fixture;
use crate::con::{BorderStyle, Layout};
use crate::settings::Settings;

#[track_caller]
fn check(before: &str, command: &str, after: &str) {
    let mut f = Fixture::new();
    f.build(before);
    f.ok(command);
    assert_eq!(f.layout(), after, "`{command}` on {before}");
}

#[test]
fn split_and_layout_do_not_create_redundant_containers() {
    // 550-split-redundant-containers.t
    check("H[a*]", "split v, split h, split v", "V[a*]");
    check("H[a*]", "layout tabbed, layout stacked", "S[a*]");
    check("H[a*]", "split v, layout tabbed", "T[a*]");
    check("H[a*]", "layout tabbed, layout tabbed, layout tabbed, layout tabbed", "T[a*]");
    check("H[a*]", "layout tabbed, split v", "T[V[a*]]");
    check("H[a*]", "layout tabbed, split v, layout tabbed", "T[a*]");
    check("H[a*]", "layout tabbed, split v, layout tabbed, split v", "T[V[a*]]");

    let mut f = Fixture::new();
    f.build("T[a*]");
    f.ok("split v");
    f.open("b");
    f.ok("layout tabbed");
    assert_eq!(f.layout(), "T[T[a b*]]");
}

#[test]
fn split_wraps_the_container() {
    // 122-split.t
    let mut f = Fixture::new();
    f.open("a");
    f.open("b");
    f.ok("split v");
    assert_eq!(f.layout(), "a V[b*]");
    f.open("c");
    assert_eq!(f.layout(), "a V[b c*]");
    // `split toggle` splits against the parent's orientation.
    f.ok("split toggle");
    assert_eq!(f.layout(), "a V[b H[c*]]");
    // A lone child just changes its parent's orientation.
    f.ok("split v");
    f.open("d");
    assert_eq!(f.layout(), "a V[b V[c d*]]");
}

#[test]
fn split_on_a_workspace_changes_its_orientation_or_wraps_it() {
    let mut f = Fixture::new();
    f.ok("split v");
    assert_eq!(f.tree.get(f.ws()).layout, Layout::SplitV);
    f.open("a");
    f.open("b");
    f.ok("focus parent, split h");
    assert_eq!(f.layout(), "V[a b]");
    assert_eq!(f.tree.get(f.ws()).layout, Layout::SplitH);
}

#[test]
fn layout_on_a_workspace_wraps_its_children() {
    let mut f = Fixture::new();
    f.open("a");
    f.open("b");
    f.ok("layout stacked");
    assert_eq!(f.layout(), "S[a b*]");
    f.ok("layout toggle");
    assert_eq!(f.layout(), "T[a b*]");
    f.ok("layout toggle");
    assert_eq!(f.layout(), "H[a b*]");
    f.ok("layout toggle all");
    assert_eq!(f.layout(), "V[a b*]");
    f.ok("layout toggle all");
    assert_eq!(f.layout(), "S[a b*]");
    // Back to the split layout used last, then the other one.
    f.ok("layout toggle split");
    assert_eq!(f.layout(), "V[a b*]");
    f.ok("layout toggle split");
    assert_eq!(f.layout(), "H[a b*]");
    f.ok("layout default");
    assert_eq!(f.layout(), "H[a b*]");
}

#[test]
fn layout_toggle_with_a_list() {
    // 292-regress-layout-toggle.t
    let mut f = Fixture::new();
    f.build("H[a*]");
    f.ok("layout toggle tabbed stacked");
    assert_eq!(f.layout(), "T[a*]");
    f.ok("layout toggle tabbed stacked");
    assert_eq!(f.layout(), "S[a*]");
    f.ok("layout toggle tabbed stacked");
    assert_eq!(f.layout(), "T[a*]");
    f.ok("layout toggle splitv split");
    assert_eq!(f.layout(), "V[a*]");
    f.ok("layout toggle splitv split");
    assert_eq!(f.layout(), "H[a*]");
}

#[test]
fn layout_on_an_empty_workspace_sets_its_workspace_layout() {
    // 167-workspace_layout.t
    let mut f = Fixture::new();
    f.ok("layout tabbed");
    assert_eq!(f.tree.get(f.ws()).workspace_layout, Layout::Tabbed);
    f.open("a");
    f.open("b");
    assert_eq!(f.layout(), "T[a b*]");

    let mut f = Fixture::with_settings(Settings { workspace_layout: Layout::Stacked, ..Settings::default() });
    f.open("a");
    f.open("b");
    assert_eq!(f.layout(), "S[a b*]");
    // Moving a window to the workspace level wraps it into a new stacked container.
    f.ok("move right");
    assert_eq!(f.layout(), "S[a] S[b*]");
}

#[test]
fn border_styles_and_widths() {
    // 169-border-toggle.t, 228-border-widths.t
    let mut f = Fixture::new();
    let a = f.open("a");
    let style = |f: &Fixture| (f.tree.get(a).border_style, f.tree.get(a).border_width);
    assert_eq!(style(&f), (BorderStyle::Normal, 2));
    f.ok("border toggle");
    assert_eq!(style(&f), (BorderStyle::None, 0));
    f.ok("border toggle");
    assert_eq!(style(&f), (BorderStyle::Pixel, 1));
    f.ok("border toggle");
    assert_eq!(style(&f), (BorderStyle::Normal, 2));
    f.ok("border pixel 3");
    assert_eq!(style(&f), (BorderStyle::Pixel, 3));
    f.ok("border 1pixel");
    assert_eq!(style(&f), (BorderStyle::Pixel, 1));
    f.ok("border normal 5");
    assert_eq!(style(&f), (BorderStyle::Normal, 5));
    f.ok("border none");
    assert_eq!(style(&f), (BorderStyle::None, 0));
}

#[test]
fn border_change_keeps_floating_window_size() {
    let mut f = Fixture::new();
    f.open_floating("d", (200, 100));
    f.tree.render(&[]);
    let d = f.focused();
    let before = f.tree.get(d).window_rect;
    let fc = f.tree.get(d).parent.unwrap();
    let outer = f.tree.get(fc).rect;
    f.ok("border none");
    f.tree.render(&[]);
    assert_eq!((f.tree.get(d).window_rect.width, f.tree.get(d).window_rect.height), (before.width, before.height));
    assert!(f.tree.get(fc).rect.height < outer.height);
}

#[test]
fn title_format_and_window_icon() {
    // 314-window-icon-padding.t
    let mut f = Fixture::new();
    let a = f.open("a");
    f.ok("title_format <b>%title</b>");
    assert_eq!(f.tree.get(a).title_format.as_deref(), Some("<b>%title</b>"));
    f.ok("title_format %title");
    assert_eq!(f.tree.get(a).title_format, None);

    let padding = |f: &Fixture| f.tree.get(a).window_icon_padding;
    assert_eq!(padding(&f), -1);
    f.ok("title_window_icon yes");
    assert_eq!(padding(&f), 0);
    f.ok("title_window_icon padding 3");
    assert_eq!(padding(&f), 3);
    f.ok("title_window_icon toggle");
    assert_eq!(padding(&f), -4);
    f.ok("title_window_icon toggle");
    assert_eq!(padding(&f), 3);
    f.ok("title_window_icon no");
    assert_eq!(padding(&f), -1);
    f.ok("title_window_icon toggle 5");
    assert_eq!(padding(&f), 5);
}
