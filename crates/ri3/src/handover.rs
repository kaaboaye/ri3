//! Going on where the previous ri3 stopped without anybody noticing.
//!
//! After a restart the monitors still show the previous ri3's last picture (see `backend::takeover`). ri3 leaves it
//! there until the whole desktop is back: every window, panel and lock screen with its contents. Then it all appears
//! in one frame, which looks like the one before. Apps that take too long are not waited for.
//!
//! Until then windows are laid out as if the bars were there already, so they do not change their size twice.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use ri3_tree::Rect;
use serde::{Deserialize, Serialize};
use smithay::backend::renderer::utils::with_renderer_surface_state;
use smithay::desktop::layer_map_for_output;
use smithay::output::Output;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::with_states;
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::shell::wlr_layer::LayerSurfaceData;

use crate::backend::{AnyRenderer, Backend, RendererJob};
use crate::render::Scene;
use crate::state::Ri3;

/// The longest the previous picture may stay. Apps have nothing to do for a restart, so they are back long before.
const LIMIT: Duration = Duration::from_secs(1);

/// Time between two frames while nothing is shown yet.
const FRAME: Duration = Duration::from_millis(16);

/// What a monitor looked like, saved for the next ri3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedArea {
    /// Position and size of the whole monitor, and of the part bars leave to windows.
    output: [i32; 4],
    windows: [i32; 4],
}

pub struct Handover {
    started: Instant,
    areas: HashMap<String, SavedArea>,
    /// NumLock and CapsLock.
    key_locks: Option<(bool, bool)>,
    /// All Wayland apps are connected again.
    clients_are_back: bool,
    /// Everything that is drawn besides windows was asked for once, so it is ready for the first picture.
    rehearsed: bool,
    overdue: bool,
}

fn numbers(r: Rect) -> [i32; 4] {
    [r.x, r.y, r.width, r.height]
}

impl Handover {
    pub fn new(areas: HashMap<String, SavedArea>, key_locks: Option<(bool, bool)>) -> Handover {
        Handover { started: Instant::now(), areas, key_locks, clients_are_back: false, rehearsed: false, overdue: false }
    }

    /// The part of a monitor for windows, if the monitor is as it was.
    pub fn area(&self, name: &str, output: Rect) -> Option<Rect> {
        let saved = self.areas.get(name).filter(|a| a.output == numbers(output))?;
        let [x, y, width, height] = saved.windows;
        Some(Rect::new(x, y, width, height))
    }
}

fn has_contents(surface: &WlSurface) -> bool {
    with_renderer_surface_state(surface, |state| state.buffer().is_some()).unwrap_or(false)
}

fn layer_waiting_for_contents(surface: &WlSurface) -> bool {
    let configured = with_states(surface, |states| {
        states.data_map.get::<LayerSurfaceData>().is_some_and(|d| d.lock().unwrap().initial_configure_sent)
    });
    configured && !has_contents(surface)
}

/// Draws an output without showing it anywhere.
struct Rehearsal<'a, 'b>(&'a mut Scene<'b>, &'a Output);

impl RendererJob for Rehearsal<'_, '_> {
    type Output = ();
    fn run<R: AnyRenderer<T>, T: 'static>(self, renderer: &mut R) {
        self.0.output_elements(renderer, self.1);
    }
}

impl Ri3 {
    /// What the next ri3 needs for [`Handover::area`].
    pub fn areas_to_save(&self) -> HashMap<String, SavedArea> {
        let areas = self.usable_areas();
        let outputs = self.space.outputs().filter_map(|output| {
            let geometry = self.space.output_geometry(output)?;
            let whole = Rect::new(geometry.loc.x, geometry.loc.y, geometry.size.w, geometry.size.h);
            let con = self.tree.output_by_name(&output.name())?;
            let (_, windows) = areas.iter().find(|(c, _)| *c == con)?;
            Some((output.name(), SavedArea { output: numbers(whole), windows: numbers(*windows) }))
        });
        outputs.collect()
    }

    /// Apps can come back from now on.
    pub fn start_handover(&mut self) {
        let Some(handover) = &mut self.handover else { return self.settle() };
        handover.started = Instant::now();
        let limit = self.loop_handle.insert_source(Timer::from_duration(LIMIT), |_, _, state| {
            if let Some(handover) = &mut state.handover {
                handover.overdue = true;
            }
            TimeoutAction::Drop
        });
        // Some apps have to draw again, which they only do when asked to.
        let frames = self.loop_handle.insert_source(Timer::from_duration(FRAME), |_, _, state| {
            if state.handover.is_none() {
                return TimeoutAction::Drop;
            }
            state.space.outputs().for_each(|output| state.send_output_frames(output));
            TimeoutAction::ToDuration(FRAME)
        });
        if limit.is_err() || frames.is_err() {
            handover.overdue = true;
        }
        if let Some((num_lock, caps_lock)) = handover.key_locks {
            self.set_key_locks(Some(num_lock), Some(caps_lock));
        }
    }

    /// All Wayland apps from before the restart are connected again.
    pub fn clients_are_back(&mut self) {
        if let Some(handover) = &mut self.handover {
            handover.clients_are_back = true;
        }
    }

    /// Ends the handover once everything is there. Runs after every dispatch.
    pub fn continue_handover(&mut self) {
        let Some(handover) = &self.handover else { return };
        let _step = crate::stall::step("the handover");
        let missing = if handover.clients_are_back { self.missing_from_desktop() } else { Some("apps".into()) };
        match missing {
            Some(missing) if handover.overdue => {
                tracing::info!(missing, "the desktop is shown before everything is back");
            }
            Some(_) => return,
            None if !handover.rehearsed && !handover.overdue => {
                self.rehearse();
                if self.icons.are_loading() {
                    return;
                }
            }
            None => {}
        }
        let Some(handover) = self.handover.take() else { return };
        // Bars have their real sizes now.
        self.apply_layout();
        let gamma = crate::stall::step("the monitors' gamma after the handover");
        self.gamma_resumed();
        self.reset_unclaimed_gamma();
        drop(gamma);
        if matches!(&self.backend, Backend::Udev(udev) if udev.keeps_a_picture()) {
            let _step = crate::stall::step("the first picture");
            self.show_first_picture();
            tracing::info!(after = ?handover.started.elapsed(), "the desktop is back on the monitors");
        }
        self.settle();
        self.look_for_stray_bars();
    }

    /// Nothing of the previous ri3 is needed anymore.
    pub fn settle(&mut self) {
        let Backend::Udev(udev) = &mut self.backend else { return };
        // ri3-session keeps the devices of the previous ri3 for this one until then (see `Ri3::start_input`).
        if udev.opening_input() {
            return;
        }
        let events = std::mem::take(&mut udev.held_input);
        let missed = udev.seat().kept().map(|seat| {
            seat.settled();
            std::mem::take(&mut *seat.missed())
        });
        // In the order things happened.
        if let Some(missed) = missed {
            self.catch_up_on_input(missed);
        }
        for event in events {
            self.handle_libinput_event(event);
        }
    }

    /// Asks for everything a picture needs that is loaded on demand: icons, texts, the windows' contents on the GPU.
    fn rehearse(&mut self) {
        if let Some(handover) = &mut self.handover {
            handover.rehearsed = true;
        }
        for output in self.space.outputs().cloned().collect::<Vec<_>>() {
            let (mut scene, backend) = self.scene();
            let _ = backend.with_renderer(Rehearsal(&mut scene, &output));
        }
    }

    /// What is still missing for a complete picture.
    fn missing_from_desktop(&self) -> Option<String> {
        let mut outputs = self.space.outputs().filter(|o| !self.is_blank(o));
        if self.lock.locked {
            let covered = |o: &Output| self.lock.surface(o).is_some_and(|s| has_contents(s.wl_surface()));
            return outputs.find(|o| !covered(o)).map(|o| format!("the lock screen on {}", o.name()));
        }
        if self.icons.are_loading() {
            return Some("icons".into());
        }
        let layout = self.layouts.current();
        if self.layout_is_torn() {
            let torn = layout.windows.iter().filter(|p| p.visible).find_map(|p| {
                let w = self.windows.get(p.window)?;
                let t = w.toplevel()?;
                let wanted = (p.rect.width, p.rect.height);
                let committed = t.with_committed_state(|s| s.and_then(|s| s.size));
                let geo = w.geometry().size;
                (committed != Some(wanted.into()) && geo != wanted.into()).then(|| {
                    let app = self.tree.find_window(p.window).and_then(|c| self.tree.get(c).window.as_ref()?.class.clone());
                    format!("the new size of window {} ({app:?}: wanted {wanted:?}, committed {committed:?}, geo {geo:?})", p.window.0)
                })
            });
            return Some(torn.unwrap_or_else(|| "the new size of a window".into()));
        }
        let is_there = |id| {
            let surface = self.windows.get(id).and_then(|w| w.wl_surface().map(|s| has_contents(&s)));
            surface.unwrap_or(false)
        };
        if let Some(window) = layout.windows.iter().find(|p| p.visible && !is_there(p.window)) {
            let app = self.tree.find_window(window.window).and_then(|c| self.tree.get(c).window.as_ref()?.class.clone());
            let reason = match self.windows.get(window.window) {
                None => "not back",
                Some(w) if w.wl_surface().is_none() => "no surface",
                Some(_) => "no buffer",
            };
            return Some(format!("window {} ({app:?}: {reason})", window.window.0));
        }
        outputs.find_map(|output| {
            let map = layer_map_for_output(output);
            if let Some(layer) = map.layers().find(|l| layer_waiting_for_contents(l.wl_surface())) {
                return Some(format!("the contents of {} on {}", layer.namespace(), output.name()));
            }
            let geometry = self.space.output_geometry(output)?;
            let whole = Rect::new(geometry.loc.x, geometry.loc.y, geometry.size.w, geometry.size.h);
            let zone = map.non_exclusive_zone();
            let now = Rect::new(whole.x + zone.loc.x, whole.y + zone.loc.y, zone.size.w, zone.size.h);
            let before = self.handover.as_ref()?.area(&output.name(), whole)?;
            // There may be more than before: after a crash, one that says so.
            let has_room_for_bars = now.x >= before.x
                && now.y >= before.y
                && now.x + now.width <= before.x + before.width
                && now.y + now.height <= before.y + before.height;
            (!has_room_for_bars).then(|| format!("a bar on {}", output.name()))
        })
    }
}
