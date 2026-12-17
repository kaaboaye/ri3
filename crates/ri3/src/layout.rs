//! Placeholder tiling until the i3 tree (`ri3-tree`) is wired in: all windows side by side on the first output.

use smithay::desktop::Window;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;

use crate::state::Ri3;

#[derive(Default)]
pub struct Layout {
    pub windows: Vec<Window>,
}

impl Ri3 {
    pub fn relayout(&mut self) {
        let Some(output) = self.space.outputs().next().cloned() else { return };
        let Some(area) = self.space.output_geometry(&output) else { return };
        let n = self.layout.windows.len() as i32;
        if n == 0 {
            return;
        }
        let width = area.size.w / n;
        for (i, window) in self.layout.windows.clone().iter().enumerate() {
            let i = i as i32;
            let w = if i == n - 1 { area.size.w - width * (n - 1) } else { width };
            let toplevel = window.toplevel().unwrap();
            toplevel.with_pending_state(|state| {
                state.size = Some((w, area.size.h).into());
                for s in [
                    xdg_toplevel::State::TiledLeft,
                    xdg_toplevel::State::TiledRight,
                    xdg_toplevel::State::TiledTop,
                    xdg_toplevel::State::TiledBottom,
                ] {
                    state.states.set(s);
                }
            });
            toplevel.send_pending_configure();
            self.space.map_element(window.clone(), (area.loc.x + width * i, area.loc.y), false);
        }
    }
}
