//! Applies the config's `input` lines (sway's syntax, see `ri3_config::config::InputConfig`): the keyboard
//! layout and repeat rate on the seat, and libinput settings (tap, natural scrolling, acceleration, …) on
//! real devices. Applied at startup, on `reload` and when a device is plugged in.
//!
//! The seat has one keyboard. Its layout comes from `input *` and `input type:keyboard` (falling back to the
//! `XKB_DEFAULT_*` environment variables); a keyboard with its own `input <identifier>` layout switches the
//! seat's keymap while it is typed on. In a nested ri3 (agent sessions, the development window) the keymap is
//! the parent's, forwarded with the key events, so the layout always matches what the user's keyboard sends.

use std::collections::HashMap;

use ri3_config::config::{
    AccelProfile, ClickMethod, InputSettings, ScrollMethod, TapButtonMap, input_identifier,
};
use smithay::input::keyboard::XkbConfig;
use smithay::reexports::input::{self as libinput, DeviceCapability};
use smithay::wayland::virtual_keyboard::VirtualKeyboardDevice;

use crate::backend::Backend;
use crate::state::Ri3;
use crate::virtual_keyboard::SeatKeymap;

/// xkb's rules, model, layout, variant and options; empty fields use the environment's defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Xkb {
    rules: String,
    model: String,
    layout: String,
    variant: String,
    options: String,
}

impl Xkb {
    fn from_settings(s: &InputSettings) -> Xkb {
        let text = |v: &Option<String>| v.clone().unwrap_or_default();
        Xkb {
            rules: text(&s.xkb_rules),
            model: text(&s.xkb_model),
            layout: text(&s.xkb_layout),
            variant: text(&s.xkb_variant),
            options: text(&s.xkb_options),
        }
    }

    pub fn xkb_config(&self) -> XkbConfig<'_> {
        XkbConfig {
            rules: &self.rules,
            model: &self.model,
            layout: &self.layout,
            variant: &self.variant,
            options: (!self.options.is_empty()).then(|| self.options.clone()),
        }
    }
}

/// The seat's keyboard as the config has it: its layout, and how long a key is held before it repeats and how often.
pub fn seat_keyboard(config: &ri3_config::config::Config) -> (Xkb, i32, i32) {
    let keyboard = config.input_settings("", &["keyboard"]);
    (Xkb::from_settings(&keyboard), keyboard.repeat_delay.unwrap_or(600), keyboard.repeat_rate.unwrap_or(25))
}

#[derive(Default)]
pub struct InputState {
    /// The keymap the seat uses now (`None` until the config was applied).
    active_xkb: Option<Xkb>,
    /// The seat-wide keyboard layout.
    seat_xkb: Xkb,
    /// Keyboards with a layout of their own, by device id (libinput's sysname).
    device_xkb: HashMap<String, Xkb>,
    /// Scroll speed per device id, where it is not 1.
    scroll_factors: HashMap<String, f64>,
    /// `xkb_numlock` and `xkb_capslock` as last applied.
    locks: (Option<bool>, Option<bool>),
    /// Set while the seat uses the keymap of a virtual keyboard.
    pub real_keymap: Option<SeatKeymap>,
    /// A virtual keyboard's keymap that stays until an X11 window looked its keys up (see [`crate::x11_keymap`]), and
    /// what virtual keyboards sent meanwhile.
    pub virtual_barrier: Option<crate::x11_keymap::Barrier>,
    pub held_virtual: std::collections::VecDeque<smithay::backend::input::InputEvent<smithay::wayland::virtual_keyboard::VirtualKeyboardBackend>>,
}

/// sway's device types of a libinput device: a pointer that can tap is a touchpad.
fn device_types(device: &libinput::Device) -> Vec<&'static str> {
    let mut types = Vec::new();
    if device.has_capability(DeviceCapability::Keyboard) {
        types.push("keyboard");
    }
    if device.has_capability(DeviceCapability::Pointer) {
        types.push(if device.config_tap_finger_count() > 0 { "touchpad" } else { "pointer" });
    }
    if device.has_capability(DeviceCapability::Touch) {
        types.push("touch");
    }
    if device.has_capability(DeviceCapability::TabletTool) {
        types.push("tablet_tool");
    }
    if device.has_capability(DeviceCapability::TabletPad) {
        types.push("tablet_pad");
    }
    if device.has_capability(DeviceCapability::Switch) {
        types.push("switch");
    }
    types
}

pub fn is_mouse(device: &libinput::Device) -> bool {
    device_types(device).contains(&"pointer")
}

/// Sets what the device supports of `settings`; libinput keeps its defaults for the rest.
fn configure_libinput(device: &mut libinput::Device, settings: &InputSettings) {
    let name = device.name().to_string();
    let check = |what: &str, result: Result<(), libinput::DeviceConfigError>| {
        if let Err(err) = result {
            tracing::warn!(device = %name, setting = what, ?err, "input setting not supported by this device");
        }
    };
    if let Some(on) = settings.tap
        && device.config_tap_finger_count() > 0
    {
        check("tap", device.config_tap_set_enabled(on));
    }
    if let Some(map) = settings.tap_button_map
        && device.config_tap_finger_count() > 0
    {
        let map = match map {
            TapButtonMap::Lrm => libinput::TapButtonMap::LeftRightMiddle,
            TapButtonMap::Lmr => libinput::TapButtonMap::LeftMiddleRight,
        };
        check("tap_button_map", device.config_tap_set_button_map(map));
    }
    if let Some(on) = settings.natural_scroll
        && device.config_scroll_has_natural_scroll()
    {
        check("natural_scroll", device.config_scroll_set_natural_scroll_enabled(on));
    }
    if device.config_accel_is_available() {
        if let Some(profile) = settings.accel_profile {
            let profile = match profile {
                AccelProfile::Flat => libinput::AccelProfile::Flat,
                AccelProfile::Adaptive => libinput::AccelProfile::Adaptive,
            };
            check("accel_profile", device.config_accel_set_profile(profile));
        }
        if let Some(speed) = settings.pointer_accel {
            check("pointer_accel", device.config_accel_set_speed(speed.as_f64()));
        }
    }
    if let Some(on) = settings.left_handed
        && device.config_left_handed_is_available()
    {
        check("left_handed", device.config_left_handed_set(on));
    }
    if let Some(on) = settings.middle_emulation
        && device.config_middle_emulation_is_available()
    {
        check("middle_emulation", device.config_middle_emulation_set_enabled(on));
    }
    if let Some(on) = settings.dwt
        && device.config_dwt_is_available()
    {
        check("dwt", device.config_dwt_set_enabled(on));
    }
    if let Some(method) = settings.scroll_method {
        let method = match method {
            ScrollMethod::None => libinput::ScrollMethod::NoScroll,
            ScrollMethod::TwoFinger => libinput::ScrollMethod::TwoFinger,
            ScrollMethod::Edge => libinput::ScrollMethod::Edge,
            ScrollMethod::OnButtonDown => libinput::ScrollMethod::OnButtonDown,
        };
        if device.config_scroll_methods().contains(&method) {
            check("scroll_method", device.config_scroll_set_method(method));
        }
    }
    if let Some(method) = settings.click_method {
        let method = match method {
            ClickMethod::None => None,
            ClickMethod::ButtonAreas => Some(libinput::ClickMethod::ButtonAreas),
            ClickMethod::Clickfinger => Some(libinput::ClickMethod::Clickfinger),
        };
        if let Some(method) = method.filter(|m| device.config_click_methods().contains(m)) {
            check("click_method", device.config_click_set_method(method));
        }
    }
}

impl InputState {
    /// With the seat's keyboard made with this keymap already.
    pub fn with_keymap(self, xkb: Xkb) -> InputState {
        InputState { active_xkb: Some(xkb.clone()), seat_xkb: xkb, ..self }
    }

    /// The virtual keyboard the last key came from, unless that was a real one.
    pub fn virtual_keyboard(&self) -> Option<&VirtualKeyboardDevice> {
        self.real_keymap.as_ref().map(|real| &real.device)
    }
}

impl Ri3 {
    /// Applies the `input` lines: the seat's keyboard and every connected device.
    pub fn apply_input_config(&mut self) {
        let config = &self.config.config;
        let keyboard = config.input_settings("", &["keyboard"]);
        let (seat_xkb, delay, rate) = seat_keyboard(config);
        self.input.seat_xkb = seat_xkb;
        self.input.device_xkb.clear();
        self.input.scroll_factors.clear();
        self.seat.get_keyboard().unwrap().change_repeat_info(rate, delay);
        // A nested ri3 types with the parent's keymap (see the module docs).
        if !matches!(self.backend, Backend::Nested(_)) {
            let seat_xkb = self.input.seat_xkb.clone();
            self.use_xkb(&seat_xkb);
            // Only when the config changed: a reload must not undo what the user pressed since.
            let locks = (keyboard.xkb_numlock, keyboard.xkb_capslock);
            if locks != self.input.locks {
                self.input.locks = locks;
                self.set_key_locks(locks.0, locks.1);
            }
        }
        let devices = match &self.backend {
            Backend::Udev(udev) => udev.input_devices(),
            _ => Vec::new(),
        };
        for device in devices {
            self.configure_input_device(device);
        }
    }

    /// Applies the settings for one libinput device (on plug-in and reload).
    pub fn configure_input_device(&mut self, mut device: libinput::Device) {
        let identifier = input_identifier(device.id_vendor(), device.id_product(), &device.name());
        let types = device_types(&device);
        let settings = self.config.config.input_settings(&identifier, &types);
        tracing::info!(device = %identifier, types = ?types, settings = %settings, "input device");
        configure_libinput(&mut device, &settings);
        let id = device.sysname().to_string();
        if types.contains(&"keyboard") {
            let xkb = Xkb::from_settings(&settings);
            if xkb != self.input.seat_xkb {
                self.input.device_xkb.insert(id.clone(), xkb);
            }
        }
        match settings.scroll_factor.map(|f| f.as_f64()) {
            Some(factor) if factor != 1.0 => {
                self.input.scroll_factors.insert(id, factor);
            }
            _ => {}
        }
    }

    /// Before a key from `device` is handled: the keymap of that keyboard.
    pub fn keyboard_device_used(&mut self, device: &str) {
        self.use_real_keyboard();
        if self.input.device_xkb.is_empty() || matches!(self.backend, Backend::Nested(_)) {
            return;
        }
        let xkb = self.input.device_xkb.get(device).cloned().unwrap_or_else(|| self.input.seat_xkb.clone());
        self.use_xkb(&xkb);
    }

    /// The `scroll_factor` of a device.
    pub fn scroll_factor(&self, device: &str) -> f64 {
        self.input.scroll_factors.get(device).copied().unwrap_or(1.0)
    }

    fn use_xkb(&mut self, xkb: &Xkb) {
        self.use_real_keyboard();
        if self.input.active_xkb.as_ref() == Some(xkb) {
            return;
        }
        let keyboard = self.seat.get_keyboard().unwrap();
        let before = keyboard.modifier_state();
        match keyboard.set_xkb_config(self, xkb.xkb_config()) {
            Ok(()) => {
                tracing::info!(?xkb, "keyboard layout");
                self.input.active_xkb = Some(xkb.clone());
                // A new keymap starts with everything unlocked.
                if before.num_lock || before.caps_lock {
                    self.set_key_locks(Some(before.num_lock), Some(before.caps_lock));
                }
                self.eis_update_keymap();
            }
            Err(err) => tracing::error!(?xkb, ?err, "invalid keyboard layout, keeping the previous one"),
        }
    }

    /// Turns NumLock and CapsLock on or off, where given, like pressing the key would.
    pub fn set_key_locks(&mut self, num_lock: Option<bool>, caps_lock: Option<bool>) {
        let keyboard = self.seat.get_keyboard().unwrap();
        let mut mods = keyboard.modifier_state();
        mods.num_lock = num_lock.unwrap_or(mods.num_lock);
        mods.caps_lock = caps_lock.unwrap_or(mods.caps_lock);
        if keyboard.set_modifier_state(mods) != 0 {
            keyboard.advertise_modifier_state(self);
            self.backend.update_leds(keyboard.led_state());
        }
    }
}
