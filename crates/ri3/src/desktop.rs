//! What the bar's controls switch in ri3 itself, also with commands: night light (warmer colors on all monitors) and
//! staying awake (idle timeouts do not pass). Both last until they are switched off or the user logs out, also across
//! restarts of ri3. Here is also what the bar learns about the desktop: these two, screen casts and the lock.

use ri3_config::command::{PanelAction, ToggleAction};
use ri3_ipc::reply::{self, DesktopCast};
use ri3_ipc::{EventType, reply::DesktopState};
use serde::{Deserialize, Serialize};

use crate::state::Ri3;

/// What `night_light enable` means without a color temperature.
const DEFAULT_KELVIN: u32 = 4500;
/// Daylight, which changes nothing, and about a candle.
const KELVIN: std::ops::RangeInclusive<u32> = 1000..=6500;

/// Also what the next ri3 gets.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Desktop {
    /// The color temperature of the night light while it is on.
    pub night_light: Option<u32>,
    pub stay_awake: bool,
    /// What the night light was switched on with last.
    kelvin: Option<u32>,
    /// What subscribers were told last.
    #[serde(skip)]
    told: DesktopState,
}

/// How much of red, green and blue light of this color temperature has, from 0 to 1, 6500 K and more being white. Tanner
/// Helland's approximation of the black body's color.
fn white_point(kelvin: u32) -> [f64; 3] {
    if kelvin >= *KELVIN.end() {
        return [1.0; 3];
    }
    let t = f64::from(kelvin) / 100.0;
    let green = 99.470_802_586_1 * t.ln() - 161.119_568_166_1;
    let blue = if t <= 19.0 { 0.0 } else { 138.517_731_223_1 * (t - 10.0).ln() - 305.044_792_730_7 };
    [1.0, green / 255.0, blue / 255.0].map(|c| c.clamp(0.0, 1.0))
}

/// Gamma ramps (red, green, blue, `size` entries each) for this color temperature.
pub fn ramps(kelvin: u32, size: u32) -> Vec<u16> {
    let last = f64::from(size.saturating_sub(1).max(1));
    let ramp = |white: f64| (0..size).map(move |i| (f64::from(i) / last * white * 65535.0).round() as u16);
    white_point(kelvin).into_iter().flat_map(ramp).collect()
}

fn switched(action: ToggleAction, now: bool) -> bool {
    match action {
        ToggleAction::Enable => true,
        ToggleAction::Disable => false,
        ToggleAction::Toggle => !now,
    }
}

impl Ri3 {
    /// `night_light enable|disable|toggle [<kelvin>]`.
    pub fn night_light_command(&mut self, action: ToggleAction, kelvin: Option<u32>) {
        if let Some(kelvin) = kelvin {
            self.desktop.kelvin = Some(kelvin.clamp(*KELVIN.start(), *KELVIN.end()));
        }
        let on = switched(action, self.desktop.night_light.is_some());
        let night_light = on.then(|| self.desktop.kelvin.unwrap_or(DEFAULT_KELVIN));
        if std::mem::replace(&mut self.desktop.night_light, night_light) != night_light {
            self.reset_unclaimed_gamma();
            self.save_soon();
            self.tell_desktop();
        }
    }

    /// `stay_awake enable|disable|toggle`.
    pub fn stay_awake_command(&mut self, action: ToggleAction) {
        let on = switched(action, self.desktop.stay_awake);
        if std::mem::replace(&mut self.desktop.stay_awake, on) != on {
            self.update_idle_inhibit();
            self.save_soon();
            self.tell_desktop();
        }
    }

    /// `bar controls open|close|toggle [<bar_id>]`: the bar named, or the first one on the focused output.
    pub fn bar_controls_command(&mut self, action: PanelAction, bar_id: Option<&str>) {
        let focused = self.focused_output().map(|o| o.name());
        let bars = &self.config.config.bars;
        let on_focused = |bar: &&ri3_config::config::BarConfig| {
            bar.outputs.is_empty()
                || bar.outputs.iter().any(|o| focused.as_deref().is_some_and(|f| o.eq_ignore_ascii_case(f)))
        };
        let bar = match bar_id {
            Some(id) => bars.iter().find(|b| b.id == id),
            None => bars.iter().find(on_focused).or(bars.first()),
        };
        let Some(id) = bar.map(|b| b.id.clone()) else { return };
        let controls = match action {
            PanelAction::Open => reply::PanelAction::Open,
            PanelAction::Close => reply::PanelAction::Close,
            PanelAction::Toggle => reply::PanelAction::Toggle,
        };
        let visible_by_modifier = self.bars.is_shown_by_modifier(&id);
        self.broadcast_with(EventType::BarStateUpdate, || reply::BarStateUpdate {
            id,
            visible_by_modifier,
            controls: Some(controls),
        });
    }

    /// The reply to `GET_DESKTOP`, and what the `ri3_desktop` event says.
    pub fn desktop_state(&self) -> DesktopState {
        let has_ramps = |o: &smithay::output::Output| self.backend.gamma_size(o).is_some_and(|size| size > 0);
        DesktopState {
            night_light: self.desktop.night_light,
            has_night_light: self.space.outputs().any(has_ramps),
            stay_awake: self.desktop.stay_awake,
            locked: self.lock.locked,
            casts: self.screencast.shared().map(|(id, what)| DesktopCast { id, what }).collect(),
        }
    }

    /// Tells subscribers (the bar) if anything of it changed.
    pub fn tell_desktop(&mut self) {
        if !self.ipc_clients.has_subscribers(EventType::Ri3Desktop) {
            return;
        }
        let state = self.desktop_state();
        if state != self.desktop.told {
            self.broadcast_with(EventType::Ri3Desktop, || &state);
            self.desktop.told = state;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warmer_is_less_blue() {
        assert_eq!(white_point(6500), [1.0; 3]);
        let [red, green, blue] = white_point(4500);
        assert_eq!(red, 1.0);
        assert!((0.8..0.9).contains(&green) && (0.7..0.8).contains(&blue), "{green} {blue}");
        let [_, green_3000, blue_3000] = white_point(3000);
        assert!(green_3000 < green && blue_3000 < blue);
        assert_eq!(white_point(1500)[2], 0.0);
    }

    #[test]
    fn ramps_of_three_colors() {
        assert_eq!(ramps(6500, 3), [0, 32768, 65535, 0, 32768, 65535, 0, 32768, 65535]);
        let warm = ramps(3000, 256);
        assert_eq!((warm.len(), warm[255]), (768, 65535));
        assert!(warm[767] < warm[511] && warm[511] < 65535);
        assert_eq!(ramps(3000, 1).len(), 3);
    }

    #[test]
    fn switching() {
        assert!(switched(ToggleAction::Toggle, false) && !switched(ToggleAction::Toggle, true));
        assert!(switched(ToggleAction::Enable, true) && !switched(ToggleAction::Disable, false));
    }
}
