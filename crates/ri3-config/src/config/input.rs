//! `input` lines, a ri3 extension with sway's syntax: keyboard layout and key repeat, and the libinput settings
//! of pointers and touchpads, per device, per device type or for every device. Besides the parsed values this
//! holds the display-independent rules for applying them: which lines apply to a device and how a device's
//! identifier is built.

use std::fmt;

use super::{Config, Problem};
use crate::parser::Call;
use crate::util::str_arg;

/// The device types `input type:<type>` can name, as sway calls them.
pub const DEVICE_TYPES: [&str; 7] = ["keyboard", "pointer", "touchpad", "touch", "tablet_tool", "tablet_pad", "switch"];

/// Every option ri3 accepts, in the order of [`InputSettings`].
const OPTIONS: [&str; 20] = [
    "xkb_layout",
    "xkb_variant",
    "xkb_options",
    "xkb_model",
    "xkb_rules",
    "xkb_numlock",
    "xkb_capslock",
    "repeat_delay",
    "repeat_rate",
    "natural_scroll",
    "tap",
    "tap_button_map",
    "accel_profile",
    "pointer_accel",
    "left_handed",
    "middle_emulation",
    "dwt",
    "scroll_method",
    "scroll_factor",
    "click_method",
];

/// sway's other input options. A sway config that uses them should still load, with a warning instead of an
/// error.
const SWAY_ONLY_OPTIONS: &[&str] = &[
    "xkb_file",
    "xkb_switch_layout",
    "calibration_matrix",
    "clickfinger_button_map",
    "drag",
    "drag_lock",
    "dwtp",
    "events",
    "map_to_output",
    "map_to_region",
    "map_from_region",
    "rotation_angle",
    "scroll_button",
    "scroll_button_lock",
    "tool_mode",
];

/// The settings for one identifier, merged over all its lines.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InputConfig {
    /// What the lines apply to: a device identifier as [`input_identifier`] builds it
    /// (`1:1:AT_Translated_Set_2_keyboard`), `type:<type>` for every device of a type (see [`DEVICE_TYPES`]), or
    /// `*` for every device.
    pub identifier: String,
    pub settings: InputSettings,
}

/// Input settings. Fields that are `None` were not set and keep the device's default (or the value from a less
/// specific line, see [`resolve_input`]). Keyboard settings of a pointer and pointer settings of a keyboard are
/// simply not used.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InputSettings {
    /// `xkb_layout`: comma-separated layouts (`us,pl`), switched between with an `xkb_options` group toggle.
    pub xkb_layout: Option<String>,
    /// `xkb_variant`: one variant per layout, comma-separated (`,dvorak`).
    pub xkb_variant: Option<String>,
    /// `xkb_options`, comma-separated (`grp:alt_shift_toggle,caps:escape`).
    pub xkb_options: Option<String>,
    /// `xkb_model` (`pc105`).
    pub xkb_model: Option<String>,
    /// `xkb_rules` (`evdev`).
    pub xkb_rules: Option<String>,
    /// `xkb_numlock`: whether NumLock is on when the keyboard is set up.
    pub xkb_numlock: Option<bool>,
    /// `xkb_capslock`: the same for CapsLock.
    pub xkb_capslock: Option<bool>,
    /// `repeat_delay`: milliseconds a key is held before it repeats.
    pub repeat_delay: Option<i32>,
    /// `repeat_rate`: repeats per second; 0 turns repeat off.
    pub repeat_rate: Option<i32>,
    /// `natural_scroll`: content follows the fingers, like on a phone.
    pub natural_scroll: Option<bool>,
    /// `tap`: tap to click on touchpads.
    pub tap: Option<bool>,
    pub tap_button_map: Option<TapButtonMap>,
    pub accel_profile: Option<AccelProfile>,
    pub pointer_accel: Option<PointerAccel>,
    /// `left_handed`: swap the left and right buttons.
    pub left_handed: Option<bool>,
    /// `middle_emulation`: pressing left and right together is a middle click.
    pub middle_emulation: Option<bool>,
    /// `dwt`: disable the touchpad while typing.
    pub dwt: Option<bool>,
    pub scroll_method: Option<ScrollMethod>,
    pub scroll_factor: Option<ScrollFactor>,
    pub click_method: Option<ClickMethod>,
}

/// An enum of config values that parses and prints by the names the config uses. Names are matched ignoring case,
/// like sway does.
macro_rules! named_values {
    ($(#[$meta:meta])* $name:ident { $($(#[$variant_meta:meta])* $variant:ident = $text:literal,)+ }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$variant_meta])* $variant,)+
        }

        impl $name {
            /// Every value, in the order sway's documentation lists them.
            pub const ALL: &[$name] = &[$($name::$variant,)+];

            pub fn parse(text: &str) -> Option<$name> {
                $name::ALL.iter().copied().find(|value| value.name().eq_ignore_ascii_case(text))
            }

            /// The name `parse` accepts.
            pub fn name(self) -> &'static str {
                match self {
                    $($name::$variant => $text,)+
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.name())
            }
        }
    };
}

named_values! {
    /// `accel_profile`: how the speed of the device maps to the speed of the pointer.
    AccelProfile {
        /// The pointer moves proportionally to the device, as set by `pointer_accel`.
        Flat = "flat",
        /// Faster device movements move the pointer disproportionately further.
        Adaptive = "adaptive",
    }
}

named_values! {
    /// `scroll_method`: how a touchpad or pointer scrolls.
    ScrollMethod {
        None = "none",
        TwoFinger = "two_finger",
        /// Along the right and bottom edges of the touchpad.
        Edge = "edge",
        /// Moving the device while a button is held.
        OnButtonDown = "on_button_down",
    }
}

named_values! {
    /// `click_method`: how a press on a touchpad without separate buttons becomes a left, right or middle click.
    ClickMethod {
        None = "none",
        /// Where on the touchpad it is pressed.
        ButtonAreas = "button_areas",
        /// How many fingers press it.
        Clickfinger = "clickfinger",
    }
}

named_values! {
    /// `tap_button_map`: the buttons a tap with one, two or three fingers presses.
    TapButtonMap {
        /// Left, right, middle.
        Lrm = "lrm",
        /// Left, middle, right.
        Lmr = "lmr",
    }
}

/// `pointer_accel`: libinput's acceleration speed from -1 (slowest) to 1 (fastest), in thousandths so the config
/// stays `Eq` (-0.3 is -300).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PointerAccel(pub i32);

impl PointerAccel {
    pub fn parse(text: &str) -> Option<PointerAccel> {
        Self::from_f64(text.parse().ok()?)
    }

    /// The nearest representable speed, if `speed` is in -1..=1.
    pub fn from_f64(speed: f64) -> Option<PointerAccel> {
        (-1.0..=1.0).contains(&speed).then(|| PointerAccel((speed * 1000.0).round() as i32))
    }

    pub fn as_f64(self) -> f64 {
        f64::from(self.0) / 1000.0
    }
}

impl fmt::Display for PointerAccel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_f64())
    }
}

/// `scroll_factor`: what scroll distances are multiplied with, in thousandths so the config stays `Eq` (1.5 is
/// 1500). sway only requires it not to be negative; the upper limit just keeps the value representable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScrollFactor(pub u32);

impl ScrollFactor {
    pub const ONE: ScrollFactor = ScrollFactor(1000);

    pub fn parse(text: &str) -> Option<ScrollFactor> {
        Self::from_f64(text.parse().ok()?)
    }

    /// The nearest representable factor, if `factor` is in 0..=1000.
    pub fn from_f64(factor: f64) -> Option<ScrollFactor> {
        (0.0..=1000.0).contains(&factor).then(|| ScrollFactor((factor * 1000.0).round() as u32))
    }

    pub fn as_f64(self) -> f64 {
        f64::from(self.0) / 1000.0
    }
}

impl fmt::Display for ScrollFactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_f64())
    }
}

impl InputConfig {
    pub fn new(identifier: impl Into<String>) -> InputConfig {
        InputConfig { identifier: identifier.into(), settings: InputSettings::default() }
    }
}

/// The config lines for it, as an `input <identifier> { … }` block that parses back to the same value.
impl fmt::Display for InputConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let id = &self.identifier;
        let needs_quotes = id.is_empty() || id.contains([' ', '\t', ']', ',', ';', '"']);
        if needs_quotes {
            writeln!(f, "input \"{}\" {{", id.replace('"', "\\\""))?;
        } else {
            writeln!(f, "input {id} {{")?;
        }
        for (option, value) in self.settings.options() {
            writeln!(f, "    {option} {value}")?;
        }
        f.write_str("}")
    }
}

impl InputSettings {
    /// Takes over every field `other` sets.
    pub fn merge(&mut self, other: &InputSettings) {
        fn take<T: Clone>(field: &mut Option<T>, value: &Option<T>) {
            if value.is_some() {
                field.clone_from(value);
            }
        }
        // Destructured so that a new field cannot be forgotten here.
        let InputSettings {
            xkb_layout,
            xkb_variant,
            xkb_options,
            xkb_model,
            xkb_rules,
            xkb_numlock,
            xkb_capslock,
            repeat_delay,
            repeat_rate,
            natural_scroll,
            tap,
            tap_button_map,
            accel_profile,
            pointer_accel,
            left_handed,
            middle_emulation,
            dwt,
            scroll_method,
            scroll_factor,
            click_method,
        } = other;
        take(&mut self.xkb_layout, xkb_layout);
        take(&mut self.xkb_variant, xkb_variant);
        take(&mut self.xkb_options, xkb_options);
        take(&mut self.xkb_model, xkb_model);
        take(&mut self.xkb_rules, xkb_rules);
        take(&mut self.xkb_numlock, xkb_numlock);
        take(&mut self.xkb_capslock, xkb_capslock);
        take(&mut self.repeat_delay, repeat_delay);
        take(&mut self.repeat_rate, repeat_rate);
        take(&mut self.natural_scroll, natural_scroll);
        take(&mut self.tap, tap);
        take(&mut self.tap_button_map, tap_button_map);
        take(&mut self.accel_profile, accel_profile);
        take(&mut self.pointer_accel, pointer_accel);
        take(&mut self.left_handed, left_handed);
        take(&mut self.middle_emulation, middle_emulation);
        take(&mut self.dwt, dwt);
        take(&mut self.scroll_method, scroll_method);
        take(&mut self.scroll_factor, scroll_factor);
        take(&mut self.click_method, click_method);
    }

    /// The options that are set, as config option names and values (`("tap", "enabled")`).
    pub fn options(&self) -> Vec<(&'static str, String)> {
        fn shown<T: ToString>(value: &Option<T>) -> Option<String> {
            value.as_ref().map(ToString::to_string)
        }
        fn flag(value: &Option<bool>) -> Option<String> {
            value.map(|on| if on { "enabled" } else { "disabled" }.to_string())
        }
        let InputSettings {
            xkb_layout,
            xkb_variant,
            xkb_options,
            xkb_model,
            xkb_rules,
            xkb_numlock,
            xkb_capslock,
            repeat_delay,
            repeat_rate,
            natural_scroll,
            tap,
            tap_button_map,
            accel_profile,
            pointer_accel,
            left_handed,
            middle_emulation,
            dwt,
            scroll_method,
            scroll_factor,
            click_method,
        } = self;
        let values = [
            shown(xkb_layout),
            shown(xkb_variant),
            shown(xkb_options),
            shown(xkb_model),
            shown(xkb_rules),
            flag(xkb_numlock),
            flag(xkb_capslock),
            shown(repeat_delay),
            shown(repeat_rate),
            flag(natural_scroll),
            flag(tap),
            shown(tap_button_map),
            shown(accel_profile),
            shown(pointer_accel),
            flag(left_handed),
            flag(middle_emulation),
            flag(dwt),
            shown(scroll_method),
            shown(scroll_factor),
            shown(click_method),
        ];
        OPTIONS.into_iter().zip(values).filter_map(|(option, value)| Some((option, value?))).collect()
    }

    /// Sets `option` (any case) from its config value. Errors are messages without the `input <identifier>: `
    /// prefix; options only sway has are a warning.
    fn set(&mut self, option: &str, value: &str) -> Result<(), Problem> {
        let invalid = |expected: &str| Problem::Error(format!("invalid {option} \"{value}\", expected {expected}"));
        let list = || xkb_list(value).ok_or_else(|| invalid("a comma-separated list without spaces"));
        let count = |unit: &str| {
            value.parse::<i32>().ok().filter(|n| *n >= 0).ok_or_else(|| invalid(&format!("a whole number of {unit}")))
        };
        let flag = || parse_flag(value).ok_or_else(|| invalid("enabled or disabled"));
        match option.to_ascii_lowercase().as_str() {
            "xkb_layout" => self.xkb_layout = Some(list()?),
            "xkb_variant" => self.xkb_variant = Some(list()?),
            "xkb_options" => self.xkb_options = Some(list()?),
            "xkb_model" => self.xkb_model = Some(list()?),
            "xkb_rules" => self.xkb_rules = Some(list()?),
            "xkb_numlock" => self.xkb_numlock = Some(flag()?),
            "xkb_capslock" => self.xkb_capslock = Some(flag()?),
            "repeat_delay" => self.repeat_delay = Some(count("milliseconds")?),
            "repeat_rate" => self.repeat_rate = Some(count("characters per second")?),
            "natural_scroll" => self.natural_scroll = Some(flag()?),
            "tap" => self.tap = Some(flag()?),
            "tap_button_map" => {
                let map = TapButtonMap::parse(value).ok_or_else(|| invalid(&one_of(TapButtonMap::ALL)))?;
                self.tap_button_map = Some(map);
            }
            "accel_profile" => {
                let profile = AccelProfile::parse(value).ok_or_else(|| invalid(&one_of(AccelProfile::ALL)))?;
                self.accel_profile = Some(profile);
            }
            "pointer_accel" => {
                self.pointer_accel = Some(PointerAccel::parse(value).ok_or_else(|| invalid("a number from -1 to 1"))?);
            }
            "left_handed" => self.left_handed = Some(flag()?),
            "middle_emulation" => self.middle_emulation = Some(flag()?),
            "dwt" => self.dwt = Some(flag()?),
            "scroll_method" => {
                let method = ScrollMethod::parse(value).ok_or_else(|| invalid(&one_of(ScrollMethod::ALL)))?;
                self.scroll_method = Some(method);
            }
            "scroll_factor" => {
                let factor = ScrollFactor::parse(value).ok_or_else(|| invalid("a number from 0 to 1000"))?;
                self.scroll_factor = Some(factor);
            }
            "click_method" => {
                let method = ClickMethod::parse(value).ok_or_else(|| invalid(&one_of(ClickMethod::ALL)))?;
                self.click_method = Some(method);
            }
            other if SWAY_ONLY_OPTIONS.contains(&other) => {
                return Err(Problem::Warning(format!("sway's option {option} is not supported, ignoring it")));
            }
            _ => {
                return Err(Problem::Error(format!(
                    "unknown option \"{option}\", expected one of {}",
                    OPTIONS.join(", ")
                )));
            }
        }
        Ok(())
    }
}

/// The set options as `option value` pairs separated by `; `, for logs.
impl fmt::Display for InputSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, (option, value)) in self.options().into_iter().enumerate() {
            if i > 0 {
                f.write_str("; ")?;
            }
            write!(f, "{option} {value}")?;
        }
        Ok(())
    }
}

/// A comma-separated xkb list (`us,pl`) with the spaces around its commas removed. `None` if it is empty or an
/// item contains whitespace, which usually means a second option was put on the line.
fn xkb_list(value: &str) -> Option<String> {
    let items: Vec<&str> = value.split(',').map(str::trim).collect();
    if value.is_empty() || items.iter().any(|item| item.contains(char::is_whitespace)) {
        return None;
    }
    Some(items.join(","))
}

/// sway's `parse_boolean` words, except that sway takes every unknown word as "disabled".
pub(super) fn parse_flag(value: &str) -> Option<bool> {
    let is = |words: [&str; 7]| words.iter().any(|word| value.eq_ignore_ascii_case(word));
    if is(["enabled", "enable", "yes", "on", "true", "1", "active"]) {
        Some(true)
    } else if is(["disabled", "disable", "no", "off", "false", "0", "inactive"]) {
        Some(false)
    } else {
        None
    }
}

/// `a, b or c`.
fn one_of<T: fmt::Display>(values: &[T]) -> String {
    let names: Vec<String> = values.iter().map(ToString::to_string).collect();
    match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
        _ => names.concat(),
    }
}

impl Config {
    /// The settings for a device, see [`resolve_input`].
    pub fn input_settings(&self, identifier: &str, device_types: &[&str]) -> InputSettings {
        resolve_input(&self.inputs, identifier, device_types)
    }
}

/// The settings for a device: the `input *` line, then the `type:<type>` lines for `device_types` in that order,
/// then the line with the device's `identifier`, each overriding what the previous ones set. The most specific
/// line wins whatever the order of the lines; in sway a later `input *` line also overrides what earlier lines
/// set for specific devices, which is rarely what a config means.
///
/// `device_types` are sway's names (see [`DEVICE_TYPES`]). Like in sway a touchpad is only `touchpad`, not also
/// `pointer`, so `type:pointer` lines are for mice, trackballs and trackpoints. A libinput device with several
/// capabilities (a keyboard with a touchpad) can pass several types; sway treats it as one device per type.
///
/// With an empty `identifier` only `*` and the type lines apply: `resolve_input(lines, "", &["keyboard"])` gives
/// the settings of a seat's keyboard, which has one keymap whichever device a key comes from.
pub fn resolve_input(configs: &[InputConfig], identifier: &str, device_types: &[&str]) -> InputSettings {
    let mut settings = InputSettings::default();
    let mut merge_matching = |matches: &dyn Fn(&str) -> bool| {
        for config in configs.iter().filter(|config| matches(&config.identifier)) {
            settings.merge(&config.settings);
        }
    };
    merge_matching(&|id| id == "*");
    for &device_type in device_types {
        merge_matching(&|id| id.strip_prefix("type:") == Some(device_type));
    }
    if !identifier.is_empty() {
        merge_matching(&|id| id == identifier);
    }
    settings
}

/// sway's identifier of an input device, as `swaymsg -t get_inputs` shows it: `vendor:product:name` with the
/// vendor and product ids in decimal and the name trimmed, every space and every byte that is not printable ASCII
/// replaced with `_` (`1:1:AT_Translated_Set_2_keyboard`). Configs written for sway keep matching.
pub fn input_identifier(vendor: u32, product: u32, name: &str) -> String {
    let name = name.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r'));
    let name: String = name.bytes().map(|b| if b.is_ascii_graphic() { char::from(b) } else { '_' }).collect();
    format!("{vendor}:{product}:{name}")
}

/// Applies the `cfg_input*` calls: `cfg_input` names the identifier the following `cfg_input_option` calls (the
/// rest of the line or the block) configure.
pub(super) fn apply(config: &mut Config, current: &mut Option<usize>, call: &Call, problems: &mut Vec<Problem>) {
    if call.func == "cfg_input" {
        let identifier = str_arg(call, 0).unwrap_or_default();
        if let Some(device_type) = identifier.strip_prefix("type:")
            && !DEVICE_TYPES.contains(&device_type)
        {
            problems.push(Problem::Error(format!(
                "input {identifier}: unknown device type \"{device_type}\", expected {}, ignoring it",
                one_of(&DEVICE_TYPES)
            )));
            *current = None;
            return;
        }
        let index = config.inputs.iter().position(|input| input.identifier == identifier).unwrap_or_else(|| {
            config.inputs.push(InputConfig::new(identifier));
            config.inputs.len() - 1
        });
        *current = Some(index);
        return;
    }
    let Some(entry) = current.and_then(|i| config.inputs.get_mut(i)) else { return };
    if call.func != "cfg_input_option" {
        problems.push(Problem::Warning(format!("unsupported directive {}, ignoring it", call.func)));
        return;
    }
    let (option, value) = (str_arg(call, 0).unwrap_or_default(), str_arg(call, 1).unwrap_or_default());
    if let Err(problem) = entry.settings.set(option, value.trim()) {
        let prefixed = |message: String| format!("input {}: {message}", entry.identifier);
        problems.push(match problem {
            Problem::Error(message) => Problem::Error(prefixed(message)),
            Problem::Warning(message) => Problem::Warning(prefixed(message)),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::LoadResult;
    use crate::parser::{ConfigEvent, parse_config};

    fn calls(input: &str) -> Vec<String> {
        parse_config(input, "<test>")
            .into_iter()
            .filter_map(|event| match event {
                ConfigEvent::Call(c) if c.func != "cfg_criteria_init" => Some(c.to_string()),
                ConfigEvent::Call(_) => None,
                ConfigEvent::Error(e) => Some(format!("ERROR: {}", e.message)),
            })
            .collect()
    }

    fn load(text: &str) -> LoadResult {
        Config::from_str(text, "<test>")
    }

    /// Loads a config that must not produce errors or warnings.
    fn clean(text: &str) -> Vec<InputConfig> {
        let result = load(text);
        assert!(result.errors.is_empty(), "errors: {:#?}", result.errors);
        assert!(result.warnings.is_empty(), "warnings: {:#?}", result.warnings);
        result.config.inputs
    }

    fn errors(result: &LoadResult) -> Vec<String> {
        result.errors.iter().map(ToString::to_string).collect()
    }

    fn keyboard(layout: &str) -> InputSettings {
        InputSettings { xkb_layout: Some(layout.into()), ..InputSettings::default() }
    }

    #[test]
    fn parser_calls() {
        assert_eq!(
            calls("input type:keyboard xkb_layout pl\n"),
            ["cfg_input(type:keyboard)", "cfg_input_option(xkb_layout, pl)"]
        );
        assert_eq!(
            calls("input * {\n  xkb_options grp:alt_shift_toggle,caps:escape\n\n  # comment\n  tap enabled\n}\nfont x\n"),
            [
                "cfg_input(*)",
                "cfg_input_option(xkb_options, grp:alt_shift_toggle,caps:escape)",
                "cfg_input_option(tap, enabled)",
                "cfg_font(x)",
            ]
        );
        // Quoted identifiers and values.
        assert_eq!(
            calls("input \"1:1:AT Translated, Set 2\" xkb_layout \"us,pl\"\n"),
            ["cfg_input(1:1:AT Translated, Set 2)", "cfg_input_option(xkb_layout, us,pl)"]
        );
    }

    #[test]
    fn parser_errors() {
        // A missing value: the line is skipped, the next one parses.
        let got = calls("input * repeat_rate\nfont x\n");
        assert_eq!(got[0], "cfg_input(*)");
        assert!(got[1].starts_with("ERROR: Expected one of these tokens: <string>"), "{got:?}");
        assert_eq!(got[2], "cfg_font(x)");
        // Inside a block the error only skips its line, the block stays open.
        let got = calls("input * {\n  tap\n  dwt enabled\n}\nfont x\n");
        assert_eq!(got[0], "cfg_input(*)");
        assert!(got[1].starts_with("ERROR: Expected one of these tokens: <string>"), "{got:?}");
        assert_eq!(got[2..], ["cfg_input_option(dwt, enabled)", "cfg_font(x)"]);
        // Without an identifier.
        assert!(calls("input\n")[0].starts_with("ERROR: Expected one of these tokens: <word>"));
    }

    #[test]
    fn brace_on_the_next_line() {
        assert_eq!(
            calls("input type:touchpad\n\n{\n  tap enabled\n}\n"),
            ["cfg_input(type:touchpad)", "cfg_input_option(tap, enabled)"]
        );
        // Like `bar`, a line that is neither a brace nor empty is an error and is skipped.
        let got = calls("input type:touchpad\nfont x\nfont y\n");
        assert!(got[1].starts_with("ERROR: Expected one of these tokens: <end>, '{'"), "{got:?}");
        assert_eq!(got[2], "cfg_font(y)");
    }

    #[test]
    fn block_and_one_line_forms() {
        let block = clean(
            "input type:keyboard {\n\
             \txkb_layout pl\n\
             \trepeat_delay 300\n\
             }\n",
        );
        let lines = clean("input type:keyboard xkb_layout pl\ninput type:keyboard repeat_delay 300\n");
        assert_eq!(block, lines);
        assert_eq!(
            block,
            [InputConfig {
                identifier: "type:keyboard".into(),
                settings: InputSettings { repeat_delay: Some(300), ..keyboard("pl") },
            }]
        );
    }

    #[test]
    fn comments_blank_lines_and_variables_in_blocks() {
        let inputs = clean(
            "set $layout us,pl\n\
             input * {\n\
             \n\
             # the developer's keyboard\n\
             \x20   # indented comment\n\
             \x20   xkb_layout $layout\n\
             set $unused 1\n\
             \x20   XKB_OPTIONS   grp:alt_shift_toggle , caps:escape   \n\
             }\n",
        );
        let settings = &inputs[0].settings;
        assert_eq!(settings.xkb_layout.as_deref(), Some("us,pl"));
        assert_eq!(settings.xkb_options.as_deref(), Some("grp:alt_shift_toggle,caps:escape"), "spaces removed");
    }

    #[test]
    fn every_option() {
        let inputs = clean(
            "input \"1267:12377:ELAN1300:00 04F3:3059 Touchpad\" {\n\
             \x20   xkb_layout us,pl\n\
             \x20   xkb_variant ,legacy\n\
             \x20   xkb_options grp:alt_shift_toggle,caps:escape\n\
             \x20   xkb_model pc105\n\
             \x20   xkb_rules evdev\n\
             \x20   xkb_numlock enabled\n\
             \x20   xkb_capslock disabled\n\
             \x20   repeat_delay 250\n\
             \x20   repeat_rate 0\n\
             \x20   natural_scroll enabled\n\
             \x20   tap yes\n\
             \x20   tap_button_map lmr\n\
             \x20   accel_profile flat\n\
             \x20   pointer_accel -0.3\n\
             \x20   left_handed disabled\n\
             \x20   middle_emulation on\n\
             \x20   dwt false\n\
             \x20   scroll_method two_finger\n\
             \x20   scroll_factor 1.5\n\
             \x20   click_method clickfinger\n\
             }\n",
        );
        let expected = InputConfig {
            identifier: "1267:12377:ELAN1300:00 04F3:3059 Touchpad".into(),
            settings: InputSettings {
                xkb_layout: Some("us,pl".into()),
                xkb_variant: Some(",legacy".into()),
                xkb_options: Some("grp:alt_shift_toggle,caps:escape".into()),
                xkb_model: Some("pc105".into()),
                xkb_rules: Some("evdev".into()),
                xkb_numlock: Some(true),
                xkb_capslock: Some(false),
                repeat_delay: Some(250),
                repeat_rate: Some(0),
                natural_scroll: Some(true),
                tap: Some(true),
                tap_button_map: Some(TapButtonMap::Lmr),
                accel_profile: Some(AccelProfile::Flat),
                pointer_accel: Some(PointerAccel(-300)),
                left_handed: Some(false),
                middle_emulation: Some(true),
                dwt: Some(false),
                scroll_method: Some(ScrollMethod::TwoFinger),
                scroll_factor: Some(ScrollFactor(1500)),
                click_method: Some(ClickMethod::Clickfinger),
            },
        };
        assert_eq!(inputs, std::slice::from_ref(&expected));
        assert_eq!(expected.settings.options().len(), OPTIONS.len());
        // Display writes a block that loads back to the same value.
        let written = expected.to_string();
        assert!(written.starts_with("input \"1267:12377:ELAN1300:00 04F3:3059 Touchpad\" {\n    xkb_layout us,pl\n"));
        assert!(written.contains("\n    pointer_accel -0.3\n    left_handed disabled\n"), "{written}");
        assert!(written.ends_with("\n    scroll_factor 1.5\n    click_method clickfinger\n}"), "{written}");
        assert_eq!(clean(&written), [expected]);
    }

    #[test]
    fn values_ignore_case_like_sway() {
        let inputs = clean("input * Accel_Profile ADAPTIVE\ninput * tap Disabled\ninput * Scroll_Method On_Button_Down\n");
        let settings = &inputs[0].settings;
        assert_eq!(settings.accel_profile, Some(AccelProfile::Adaptive));
        assert_eq!(settings.tap, Some(false));
        assert_eq!(settings.scroll_method, Some(ScrollMethod::OnButtonDown));
    }

    #[test]
    fn lines_merge_per_identifier() {
        let inputs = clean(
            "input type:keyboard xkb_layout pl\n\
             input type:touchpad {\n\
             \x20   tap enabled\n\
             \x20   natural_scroll enabled\n\
             }\n\
             input type:keyboard {\n\
             \x20   xkb_layout us,pl\n\
             \x20   repeat_rate 30\n\
             }\n\
             input type:touchpad natural_scroll disabled\n",
        );
        let ids: Vec<&str> = inputs.iter().map(|input| input.identifier.as_str()).collect();
        assert_eq!(ids, ["type:keyboard", "type:touchpad"], "first-seen order");
        assert_eq!(inputs[0].settings, InputSettings { repeat_rate: Some(30), ..keyboard("us,pl") });
        assert_eq!((inputs[1].settings.tap, inputs[1].settings.natural_scroll), (Some(true), Some(false)));
    }

    #[test]
    fn invalid_values_are_errors() {
        let result = load(
            "input * {\n\
             \x20   repeat_rate fast\n\
             \x20   repeat_delay -1\n\
             \x20   pointer_accel 1.5\n\
             \x20   tap maybe\n\
             \x20   accel_profile linear\n\
             \x20   xkb_layout pl repeat_rate 30\n\
             \x20   scroll_factor -1\n\
             \x20   tap_button_map rml\n\
             \x20   bogus 1\n\
             \x20   xkb_layout pl\n\
             }\n\
             input * scroll_method circular\n\
             input * click_method nan\n\
             input * pointer_accel nan\n",
        );
        let errors = errors(&result);
        assert_eq!(
            errors[..9],
            [
                "<test>:2: input *: invalid repeat_rate \"fast\", expected a whole number of characters per second",
                "<test>:3: input *: invalid repeat_delay \"-1\", expected a whole number of milliseconds",
                "<test>:4: input *: invalid pointer_accel \"1.5\", expected a number from -1 to 1",
                "<test>:5: input *: invalid tap \"maybe\", expected enabled or disabled",
                "<test>:6: input *: invalid accel_profile \"linear\", expected flat or adaptive",
                "<test>:7: input *: invalid xkb_layout \"pl repeat_rate 30\", expected a comma-separated list without \
                 spaces",
                "<test>:8: input *: invalid scroll_factor \"-1\", expected a number from 0 to 1000",
                "<test>:9: input *: invalid tap_button_map \"rml\", expected lrm or lmr",
                "<test>:10: input *: unknown option \"bogus\", expected one of xkb_layout, xkb_variant, xkb_options, \
                 xkb_model, xkb_rules, xkb_numlock, xkb_capslock, repeat_delay, repeat_rate, natural_scroll, tap, \
                 tap_button_map, accel_profile, \
                 pointer_accel, left_handed, middle_emulation, dwt, scroll_method, scroll_factor, click_method",
            ]
        );
        assert_eq!(
            errors[9..],
            [
                "<test>:13: input *: invalid scroll_method \"circular\", expected none, two_finger, edge or \
                 on_button_down",
                "<test>:14: input *: invalid click_method \"nan\", expected none, button_areas or clickfinger",
                "<test>:15: input *: invalid pointer_accel \"nan\", expected a number from -1 to 1",
            ]
        );
        // The valid lines still apply.
        assert_eq!(result.config.inputs, [InputConfig { identifier: "*".into(), settings: keyboard("pl") }]);
    }

    #[test]
    fn sway_only_options_and_unknown_types() {
        let result = load(
            "input type:touchpad events disabled_on_external_mouse\n\
             input type:keybaord xkb_layout pl\n\
             input type:keybaord {\n\
             \x20   repeat_rate 30\n\
             }\n",
        );
        let warnings: Vec<String> = result.warnings.iter().map(ToString::to_string).collect();
        assert_eq!(warnings, ["<test>:1: input type:touchpad: sway's option events is not supported, ignoring it"]);
        let errors = errors(&result);
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert_eq!(
            errors[0],
            "<test>:2: input type:keybaord: unknown device type \"keybaord\", expected keyboard, pointer, touchpad, \
             touch, tablet_tool, tablet_pad or switch, ignoring it"
        );
        assert_eq!(result.config.inputs, [InputConfig::new("type:touchpad")]);
    }

    #[test]
    fn resolving_a_device() {
        let lines = clean(
            "input * {\n\
             \x20   xkb_layout us\n\
             \x20   natural_scroll enabled\n\
             \x20   repeat_rate 25\n\
             }\n\
             input 1:1:AT_Translated_Set_2_keyboard xkb_layout de\n\
             input type:keyboard {\n\
             \x20   xkb_layout pl\n\
             \x20   xkb_options caps:escape\n\
             }\n\
             input type:pointer natural_scroll disabled\n\
             input type:touchpad tap enabled\n\
             input * repeat_delay 300\n",
        );
        // The exact identifier wins over the type, which wins over *, whatever the order of the lines.
        let laptop = resolve_input(&lines, "1:1:AT_Translated_Set_2_keyboard", &["keyboard"]);
        assert_eq!(laptop.xkb_layout.as_deref(), Some("de"));
        assert_eq!(laptop.xkb_options.as_deref(), Some("caps:escape"));
        assert_eq!((laptop.repeat_rate, laptop.repeat_delay), (Some(25), Some(300)));
        // Seat-wide keyboard settings: * and type:keyboard only.
        let seat = resolve_input(&lines, "", &["keyboard"]);
        assert_eq!(seat.xkb_layout.as_deref(), Some("pl"));
        // A touchpad is not a pointer.
        let touchpad = resolve_input(&lines, "1267:12377:ELAN1300:00_04F3:3059_Touchpad", &["touchpad"]);
        assert_eq!((touchpad.tap, touchpad.natural_scroll), (Some(true), Some(true)));
        let mouse = resolve_input(&lines, "1133:49291:Logitech_G502", &["pointer"]);
        assert_eq!((mouse.tap, mouse.natural_scroll), (None, Some(false)));
        // Several types apply in the order given.
        let combo = resolve_input(&lines, "", &["touchpad", "pointer"]);
        assert_eq!((combo.tap, combo.natural_scroll), (Some(true), Some(false)));
        assert_eq!(resolve_input(&[], "x", &["keyboard"]), InputSettings::default());
        let config = Config { inputs: lines, ..Config::default() };
        assert_eq!(config.input_settings("", &["keyboard"]), seat);
    }

    #[test]
    fn merging_settings() {
        let mut settings = InputSettings { tap: Some(true), repeat_rate: Some(30), ..keyboard("us") };
        settings.merge(&InputSettings { tap: Some(false), ..keyboard("pl") });
        assert_eq!(settings, InputSettings { tap: Some(false), repeat_rate: Some(30), ..keyboard("pl") });
        settings.merge(&InputSettings::default());
        assert_eq!(settings.to_string(), "xkb_layout pl; repeat_rate 30; tap disabled");
    }

    #[test]
    fn identifiers_like_sway() {
        assert_eq!(input_identifier(1, 1, "AT Translated Set 2 keyboard"), "1:1:AT_Translated_Set_2_keyboard");
        assert_eq!(
            input_identifier(1267, 12377, "  ELAN1300:00 04F3:3059 Touchpad\n"),
            "1267:12377:ELAN1300:00_04F3:3059_Touchpad"
        );
        // Tabs, control characters and every byte of non-ASCII characters become `_`.
        assert_eq!(input_identifier(0, 0, "a\tb\x01c ż"), "0:0:a_b_c___");
        assert_eq!(input_identifier(0, 0, ""), "0:0:");
    }

    #[test]
    fn numbers() {
        assert_eq!(PointerAccel::parse("-0.3"), Some(PointerAccel(-300)));
        assert_eq!(PointerAccel::parse("1"), Some(PointerAccel(1000)));
        assert_eq!(PointerAccel(-300).as_f64(), -0.3);
        assert_eq!(PointerAccel(-300).to_string(), "-0.3");
        for bad in ["-1.001", "2", "nan", "inf", "x", ""] {
            assert_eq!(PointerAccel::parse(bad), None, "{bad}");
        }
        assert_eq!(ScrollFactor::parse("0.5"), Some(ScrollFactor(500)));
        assert_eq!(ScrollFactor::parse("0"), Some(ScrollFactor(0)));
        assert_eq!(ScrollFactor::ONE.as_f64(), 1.0);
        assert_eq!(ScrollFactor(1500).to_string(), "1.5");
        for bad in ["-0.1", "1001", "inf", "x"] {
            assert_eq!(ScrollFactor::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn named_values() {
        for profile in AccelProfile::ALL {
            assert_eq!(AccelProfile::parse(profile.name()), Some(*profile));
        }
        assert_eq!(ClickMethod::parse("BUTTON_AREAS"), Some(ClickMethod::ButtonAreas));
        assert_eq!(TapButtonMap::Lrm.to_string(), "lrm");
        assert_eq!(one_of(ScrollMethod::ALL), "none, two_finger, edge or on_button_down");
        assert_eq!(one_of(&["x"]), "x");
    }
}
