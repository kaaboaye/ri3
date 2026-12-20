//! `output` lines, a ri3 extension with sway's syntax: how monitors are set up (mode, position, scale, transform,
//! enabled). Besides the parsed values this holds the display-independent rules for applying them: which
//! config applies to a monitor, which of its modes to use, its size in logical pixels and where outputs
//! without a position go.

use super::{Config, Problem};
use crate::output_name::kernel_name;
use crate::parser::Call;
use crate::util::{clamp_i32, long_arg, str_arg};

/// The settings for one output name. Fields that are `None` were not set and keep their default (or the
/// value from a less specific line, see [`Config::output_config`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OutputConfig {
    /// What the line applies to: a connector name (`DP-1`), the monitor's `make model serial` (as
    /// `get_outputs` would show it, quoted in the config), or `*` for every output.
    pub name: String,
    pub mode: Option<OutputMode>,
    /// Top-left corner in the global logical coordinate space.
    pub position: Option<(i32, i32)>,
    pub scale: Option<OutputScale>,
    pub transform: Option<OutputTransform>,
    /// `enable` / `disable`.
    pub enabled: Option<bool>,
}

/// `mode [--custom] <width>x<height>[@<rate>[Hz]]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputMode {
    pub width: i32,
    pub height: i32,
    /// Refresh rate in mHz; `None` picks the best rate for the size.
    pub refresh: Option<i32>,
    /// `--custom`: use the mode even if the monitor does not list it.
    pub custom: bool,
}

/// A scale factor in 120ths, the unit `wp-fractional-scale-v1` sends, so every scale a client can be told
/// about is exact (1.5 is 180). Other factors are rounded to the nearest 120th.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OutputScale(pub u32);

/// Output transforms as sway's config has them: rotations turn the picture clockwise (the Wayland protocol's are
/// counter-clockwise), the flipped variants mirror around the vertical axis first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OutputTransform {
    Normal,
    Rotate90,
    Rotate180,
    Rotate270,
    Flipped,
    Flipped90,
    Flipped180,
    Flipped270,
}

impl OutputMode {
    /// Parses `1920x1080`, `1920x1080@60`, `2560x1440@59.951Hz`.
    pub fn parse(text: &str, custom: bool) -> Option<OutputMode> {
        let (size, rate) = match text.split_once('@') {
            Some((size, rate)) => (size, Some(rate)),
            None => (text, None),
        };
        let (w, h) = size.split_once('x')?;
        let (width, height) = (w.parse::<i32>().ok()?, h.parse::<i32>().ok()?);
        if width <= 0 || height <= 0 {
            return None;
        }
        let refresh = match rate {
            None => None,
            Some(rate) => {
                let rate = rate.strip_suffix("Hz").or_else(|| rate.strip_suffix("hz")).unwrap_or(rate);
                let hz: f64 = rate.parse().ok()?;
                if !hz.is_finite() || hz <= 0.0 || hz > 1000.0 {
                    return None;
                }
                Some((hz * 1000.0).round() as i32)
            }
        };
        Some(OutputMode { width, height, refresh, custom })
    }
}

impl std::fmt::Display for OutputMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}x{}", self.width, self.height)?;
        if let Some(refresh) = self.refresh {
            write!(f, "@{}.{:03}Hz", refresh / 1000, refresh % 1000)?;
        }
        Ok(())
    }
}

impl OutputScale {
    pub const ONE: OutputScale = OutputScale(120);

    /// Parses a positive factor like `1.5` or `2`; up to 10 like sway's sanity limit.
    pub fn parse(text: &str) -> Option<OutputScale> {
        let factor: f64 = text.parse().ok()?;
        Self::from_f64(factor)
    }

    /// The nearest representable scale, if `factor` is a sane scale (above 0, at most 10).
    pub fn from_f64(factor: f64) -> Option<OutputScale> {
        if !factor.is_finite() || factor <= 0.0 || factor > 10.0 {
            return None;
        }
        Some(OutputScale(((factor * 120.0).round() as u32).max(1)))
    }

    pub fn as_f64(self) -> f64 {
        f64::from(self.0) / 120.0
    }
}

impl OutputTransform {
    pub fn parse(text: &str) -> Option<OutputTransform> {
        Some(match text {
            "normal" | "0" => OutputTransform::Normal,
            "90" => OutputTransform::Rotate90,
            "180" => OutputTransform::Rotate180,
            "270" => OutputTransform::Rotate270,
            "flipped" => OutputTransform::Flipped,
            "flipped-90" => OutputTransform::Flipped90,
            "flipped-180" => OutputTransform::Flipped180,
            "flipped-270" => OutputTransform::Flipped270,
            _ => return None,
        })
    }

    /// The name `parse` accepts.
    pub fn name(self) -> &'static str {
        match self {
            OutputTransform::Normal => "normal",
            OutputTransform::Rotate90 => "90",
            OutputTransform::Rotate180 => "180",
            OutputTransform::Rotate270 => "270",
            OutputTransform::Flipped => "flipped",
            OutputTransform::Flipped90 => "flipped-90",
            OutputTransform::Flipped180 => "flipped-180",
            OutputTransform::Flipped270 => "flipped-270",
        }
    }

    /// Whether width and height swap.
    pub fn is_rotated(self) -> bool {
        matches!(
            self,
            OutputTransform::Rotate90 | OutputTransform::Rotate270 | OutputTransform::Flipped90 | OutputTransform::Flipped270
        )
    }
}

impl OutputConfig {
    pub fn new(name: impl Into<String>) -> OutputConfig {
        OutputConfig { name: name.into(), ..OutputConfig::default() }
    }

    /// Takes over every field `other` sets.
    pub fn merge(&mut self, other: &OutputConfig) {
        self.mode = other.mode.or(self.mode);
        self.position = other.position.or(self.position);
        self.scale = other.scale.or(self.scale);
        self.transform = other.transform.or(self.transform);
        self.enabled = other.enabled.or(self.enabled);
    }

    /// The config line that sets what this sets, for the next ri3 of a restart (`Config::from_str` reads it back).
    pub fn to_line(&self) -> String {
        let mut line = format!("output \"{}\"", self.name.replace('\\', "\\\\").replace('"', "\\\""));
        if let Some(mode) = self.mode {
            line += &format!(" mode {}{mode}", if mode.custom { "--custom " } else { "" });
        }
        if let Some((x, y)) = self.position {
            line += &format!(" position {x} {y}");
        }
        if let Some(scale) = self.scale {
            line += &format!(" scale {}", scale.as_f64());
        }
        if let Some(transform) = self.transform {
            line += &format!(" transform {}", transform.name());
        }
        if let Some(enabled) = self.enabled {
            line += if enabled { " enable" } else { " disable" };
        }
        line
    }

    /// Whether the line names this monitor: by connector, by `make model serial`, or `*`.
    pub fn matches(&self, connector: &str, identifier: &str) -> bool {
        self.name == "*" || self.name == connector || (!identifier.is_empty() && self.name == identifier)
    }
}

impl Config {
    /// The settings for a monitor, merged like sway does: `output *` first, then the connector name, then the
    /// `make model serial` identifier, each overriding what the previous ones set. `name` of the result is
    /// the connector.
    pub fn output_config(&self, connector: &str, identifier: &str) -> OutputConfig {
        resolve_output_config(&self.outputs, connector, identifier)
    }
}

/// [`Config::output_config`] over any list of `output` lines.
pub fn resolve_output_config(lines: &[OutputConfig], connector: &str, identifier: &str) -> OutputConfig {
    let mut result = OutputConfig::new(connector);
    let specificity = |line: &OutputConfig| {
        if line.name == "*" {
            0
        } else if line.name == connector {
            1
        } else {
            2
        }
    };
    let mut matching: Vec<&OutputConfig> = lines.iter().filter(|l| l.matches(connector, identifier)).collect();
    matching.sort_by_key(|l| specificity(l));
    for line in matching {
        result.merge(line);
    }
    result
}

/// A mode a monitor supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AvailableMode {
    pub width: i32,
    pub height: i32,
    /// mHz.
    pub refresh: i32,
    /// The monitor's preferred (native) mode.
    pub preferred: bool,
}

/// Which of `modes` to use for the configured `wanted` mode, as an index into `modes`.
///
/// Without a configured mode this is the preferred mode (else the largest, fastest one). With one, the modes of
/// that size are considered: the one closest to the configured rate, or without a rate the preferred one if it
/// has that size, else the fastest. When no mode has the size this falls back to the default choice; the caller
/// can tell by comparing sizes. `None` only when `modes` is empty.
pub fn select_mode(modes: &[AvailableMode], wanted: Option<&OutputMode>) -> Option<usize> {
    let default = || {
        modes.iter().position(|m| m.preferred).or_else(|| {
            (0..modes.len()).max_by_key(|&i| (i64::from(modes[i].width) * i64::from(modes[i].height), modes[i].refresh))
        })
    };
    let Some(wanted) = wanted else { return default() };
    let same_size: Vec<usize> =
        (0..modes.len()).filter(|&i| modes[i].width == wanted.width && modes[i].height == wanted.height).collect();
    if same_size.is_empty() {
        return default();
    }
    match wanted.refresh {
        Some(refresh) => same_size.into_iter().min_by_key(|&i| ((modes[i].refresh - refresh).abs(), !modes[i].preferred)),
        None => same_size
            .iter()
            .copied()
            .find(|&i| modes[i].preferred)
            .or_else(|| same_size.into_iter().max_by_key(|&i| modes[i].refresh)),
    }
}

/// The size of an output in logical pixels: its mode rotated by `transform`, divided by `scale` and rounded
/// up (the way smithay's `Space` computes output geometry).
pub fn logical_size((width, height): (i32, i32), scale: OutputScale, transform: OutputTransform) -> (i32, i32) {
    let (w, h) = if transform.is_rotated() { (height, width) } else { (width, height) };
    let s = scale.as_f64();
    ((f64::from(w) / s).ceil() as i32, (f64::from(h) / s).ceil() as i32)
}

/// An output to place: its size in logical pixels and its configured position, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub size: (i32, i32),
    pub position: Option<(i32, i32)>,
}

/// Where each output goes, for outputs in a stable order (the order they were connected in). Outputs with a
/// position keep it; the others are lined up left to right, top-aligned at y = 0, to the right of everything
/// placed before them, like sway does.
pub fn arrange_outputs(outputs: &[Placement]) -> Vec<(i32, i32)> {
    let mut right_edge = outputs.iter().filter_map(|o| o.position.map(|(x, _)| x.saturating_add(o.size.0))).max();
    outputs
        .iter()
        .map(|o| {
            o.position.unwrap_or_else(|| {
                let x = right_edge.unwrap_or(0);
                right_edge = Some(x.saturating_add(o.size.0));
                (x, 0)
            })
        })
        .collect()
}

/// Applies the `cfg_output*` calls: `cfg_output` names the output the rest of the line configures.
pub(super) fn apply(config: &mut Config, current: &mut Option<usize>, call: &Call, problems: &mut Vec<Problem>) {
    let text = |i: usize| str_arg(call, i).unwrap_or_default().to_string();
    if call.func == "cfg_output" {
        let name = kernel_name(&text(0));
        let index = config.outputs.iter().position(|o| o.name == name).unwrap_or_else(|| {
            config.outputs.push(OutputConfig::new(name));
            config.outputs.len() - 1
        });
        *current = Some(index);
        return;
    }
    let Some(entry) = current.and_then(|i| config.outputs.get_mut(i)) else { return };
    match call.func {
        "cfg_output_mode" => match OutputMode::parse(&text(1), str_arg(call, 0).is_some()) {
            Some(mode) => entry.mode = Some(mode),
            None => problems.push(Problem::Error(format!(
                "output {}: invalid mode \"{}\", expected <width>x<height>[@<rate>Hz]",
                entry.name,
                text(1)
            ))),
        },
        "cfg_output_position" => entry.position = Some((clamp_i32(long_arg(call, 0)), clamp_i32(long_arg(call, 1)))),
        "cfg_output_scale" => match OutputScale::parse(&text(0)) {
            Some(scale) => entry.scale = Some(scale),
            None => problems.push(Problem::Error(format!(
                "output {}: invalid scale \"{}\", expected a number above 0",
                entry.name,
                text(0)
            ))),
        },
        "cfg_output_transform" => match OutputTransform::parse(&text(0)) {
            Some(transform) => entry.transform = Some(transform),
            None => problems.push(Problem::Error(format!(
                "output {}: invalid transform \"{}\", expected normal, 90, 180, 270, flipped, flipped-90, \
                 flipped-180 or flipped-270",
                entry.name,
                text(0)
            ))),
        },
        "cfg_output_enable" => entry.enabled = Some(text(0) == "enable"),
        other => problems.push(Problem::Warning(format!("unsupported directive {other}, ignoring it"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{LoadError, LoadResult};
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

    fn errors(result: &LoadResult) -> Vec<String> {
        result.errors.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn parser_calls() {
        assert_eq!(
            calls("output DP-1 mode 2560x1440@59.951Hz position 0 0 scale 1.5\n"),
            [
                "cfg_output(DP-1)",
                "cfg_output_mode((null), 2560x1440@59.951Hz)",
                "cfg_output_position(0, 0)",
                "cfg_output_scale(1.5)",
            ]
        );
        assert_eq!(
            calls("output * res --custom 1280x720 pos -1280 0 transform 90 disable\n"),
            [
                "cfg_output(*)",
                "cfg_output_mode(--custom, 1280x720)",
                "cfg_output_position(-1280, 0)",
                "cfg_output_transform(90)",
                "cfg_output_enable(disable)",
            ]
        );
        assert_eq!(
            calls("output \"Dell Inc. DELL U2720Q 1234\" resolution 3840x2160 enable\n"),
            ["cfg_output(Dell Inc. DELL U2720Q 1234)", "cfg_output_mode((null), 3840x2160)", "cfg_output_enable(enable)"]
        );
    }

    #[test]
    fn parser_errors_skip_the_rest_of_the_line() {
        let got = calls("output DP-1 scale 2 bogus 1\nfont pango:Sans 9\n");
        assert_eq!(got[..2], ["cfg_output(DP-1)", "cfg_output_scale(2)"]);
        assert!(got[2].starts_with("ERROR: Expected one of these tokens: <end>, 'mode', 'resolution', 'res'"), "{got:?}");
        assert_eq!(got[3], "cfg_font(pango:Sans 9)");
        // A position needs both coordinates.
        assert!(calls("output DP-1 position 10\n")[1].starts_with("ERROR: Expected one of these tokens: <number>"));
    }

    #[test]
    fn i3_directives_still_parse_around_it() {
        // `workspace … output …` keeps its own meaning.
        assert_eq!(calls("workspace 1 output DP-1 HDMI-A-1\n"), ["cfg_workspace(1, DP-1)", "cfg_workspace((null), HDMI-A-1)"]);
    }

    #[test]
    fn a_line_reads_back_as_the_same() {
        let configs = [
            OutputConfig {
                name: "DP-1".into(),
                mode: Some(OutputMode { width: 2560, height: 1440, refresh: Some(59_951), custom: false }),
                position: Some((-1280, 40)),
                scale: Some(OutputScale(150)),
                transform: Some(OutputTransform::Flipped270),
                enabled: Some(true),
            },
            OutputConfig {
                name: "Dell Inc. DELL \"U2720Q\" 1234".into(),
                mode: Some(OutputMode { width: 1280, height: 720, refresh: None, custom: true }),
                enabled: Some(false),
                ..OutputConfig::default()
            },
            OutputConfig { name: "HEADLESS-2".into(), scale: Some(OutputScale(161)), ..OutputConfig::default() },
            OutputConfig::new("HDMI-A-1"),
        ];
        let text: String = configs.iter().map(|c| c.to_line() + "\n").collect();
        let result = load(&text);
        assert!(result.errors.is_empty(), "{text}{:?}", errors(&result));
        assert_eq!(result.config.outputs, configs);
    }

    #[test]
    fn lines_merge_per_name() {
        let result = load(
            "output DP-1 mode 2560x1440 scale 1.5\n\
             output HDMI-A-1 position 2560 0\n\
             output DP-1 position 0 0 transform 270\n\
             output * disable\n",
        );
        assert!(result.errors.is_empty() && result.warnings.is_empty(), "{:?}", errors(&result));
        let outputs = &result.config.outputs;
        assert_eq!(outputs.len(), 3);
        assert_eq!(
            outputs[0],
            OutputConfig {
                name: "DP-1".into(),
                mode: Some(OutputMode { width: 2560, height: 1440, refresh: None, custom: false }),
                position: Some((0, 0)),
                scale: Some(OutputScale(180)),
                transform: Some(OutputTransform::Rotate270),
                enabled: None,
            }
        );
        assert_eq!(outputs[1].position, Some((2560, 0)));
        assert_eq!(outputs[2].enabled, Some(false));
    }

    #[test]
    fn invalid_values_are_errors() {
        let result = load(
            "output DP-1 mode 1920y1080\n\
             output DP-1 scale 0\n\
             output DP-1 scale -2\n\
             output DP-1 transform 45\n\
             output DP-1 mode 1920x1080@fast\n",
        );
        let errors = errors(&result);
        assert_eq!(errors.len(), 5, "{errors:?}");
        assert_eq!(errors[0], "<test>:1: output DP-1: invalid mode \"1920y1080\", expected <width>x<height>[@<rate>Hz]");
        assert!(errors[1].contains("invalid scale \"0\""));
        assert!(errors[3].contains("invalid transform \"45\""));
        assert!(matches!(result.errors[4], LoadError::Semantic(_)));
        // The entry exists but nothing was set.
        assert_eq!(result.config.outputs, [OutputConfig::new("DP-1")]);
    }

    #[test]
    fn mode_parsing() {
        let mode = |s| OutputMode::parse(s, false);
        assert_eq!(mode("1920x1080"), Some(OutputMode { width: 1920, height: 1080, refresh: None, custom: false }));
        assert_eq!(mode("1920x1080@60").unwrap().refresh, Some(60_000));
        assert_eq!(mode("2560x1440@59.951Hz").unwrap().refresh, Some(59_951));
        assert_eq!(mode("3840x2160@143.999hz").unwrap().refresh, Some(143_999));
        assert_eq!(mode("1920x1080@60").unwrap().to_string(), "1920x1080@60.000Hz");
        for bad in ["1920", "x1080", "0x1080", "1920x-1", "1920x1080@", "1920x1080@0", "1920x1080@60Hz@1"] {
            assert_eq!(mode(bad), None, "{bad}");
        }
        assert!(OutputMode::parse("800x600", true).unwrap().custom);
    }

    #[test]
    fn scales_are_120ths() {
        assert_eq!(OutputScale::parse("1.5"), Some(OutputScale(180)));
        assert_eq!(OutputScale::parse("2"), Some(OutputScale(240)));
        assert_eq!(OutputScale::parse("1.333"), Some(OutputScale(160)));
        assert_eq!(OutputScale(180).as_f64(), 1.5);
        assert_eq!(OutputScale::parse("0.001"), Some(OutputScale(1)));
        for bad in ["0", "-1", "nan", "inf", "11", "x"] {
            assert_eq!(OutputScale::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn transforms() {
        for name in ["normal", "90", "180", "270", "flipped", "flipped-90", "flipped-180", "flipped-270"] {
            assert_eq!(OutputTransform::parse(name).unwrap().name(), name);
        }
        assert!(OutputTransform::Rotate90.is_rotated() && OutputTransform::Flipped270.is_rotated());
        assert!(!OutputTransform::Flipped180.is_rotated());
    }

    #[test]
    fn resolving_a_monitor() {
        let lines = load(
            "output * scale 2\n\
             output \"Dell Inc. U2720Q ABC\" scale 1.5\n\
             output DP-2 position 100 0 scale 1\n\
             output DP-1 transform 90\n",
        )
        .config
        .outputs;
        let dell_on_dp1 = resolve_output_config(&lines, "DP-1", "Dell Inc. U2720Q ABC");
        assert_eq!(dell_on_dp1.name, "DP-1");
        assert_eq!(dell_on_dp1.scale, Some(OutputScale(180)), "the identifier wins over * and the connector");
        assert_eq!(dell_on_dp1.transform, Some(OutputTransform::Rotate90));
        let other = resolve_output_config(&lines, "DP-2", "LG 27GL850 XYZ");
        assert_eq!((other.scale, other.position), (Some(OutputScale::ONE), Some((100, 0))));
        let unknown = resolve_output_config(&lines, "HDMI-A-1", "");
        assert_eq!((unknown.scale, unknown.transform), (Some(OutputScale(240)), None));
        assert_eq!(resolve_output_config(&[], "eDP-1", ""), OutputConfig::new("eDP-1"));
    }

    fn mode(width: i32, height: i32, hz: i32, preferred: bool) -> AvailableMode {
        AvailableMode { width, height, refresh: hz, preferred }
    }

    #[test]
    fn mode_selection() {
        let modes = [
            mode(3840, 2160, 60_000, true),
            mode(3840, 2160, 30_000, false),
            mode(2560, 1440, 143_998, false),
            mode(2560, 1440, 59_951, false),
            mode(1920, 1080, 60_000, false),
            mode(1920, 1080, 59_940, false),
        ];
        let wanted = |w, h, refresh| OutputMode { width: w, height: h, refresh, custom: false };
        assert_eq!(select_mode(&modes, None), Some(0), "preferred by default");
        assert_eq!(select_mode(&modes, Some(&wanted(3840, 2160, None))), Some(0), "preferred among the size");
        assert_eq!(select_mode(&modes, Some(&wanted(2560, 1440, None))), Some(2), "fastest of the size");
        assert_eq!(select_mode(&modes, Some(&wanted(2560, 1440, Some(60_000)))), Some(3), "closest rate");
        assert_eq!(select_mode(&modes, Some(&wanted(1920, 1080, Some(59_940)))), Some(5), "exact rate");
        assert_eq!(select_mode(&modes, Some(&wanted(1024, 768, None))), Some(0), "unknown size: default");
        assert_eq!(select_mode(&[], None), None);
        let no_preferred = [mode(1280, 720, 60_000, false), mode(1920, 1080, 50_000, false), mode(1920, 1080, 60_000, false)];
        assert_eq!(select_mode(&no_preferred, None), Some(2), "largest, then fastest");
    }

    #[test]
    fn logical_sizes() {
        let normal = OutputTransform::Normal;
        assert_eq!(logical_size((2560, 1440), OutputScale(180), normal), (1707, 960));
        assert_eq!(logical_size((3840, 2160), OutputScale::ONE, normal), (3840, 2160));
        assert_eq!(logical_size((3840, 2160), OutputScale(240), OutputTransform::Rotate90), (1080, 1920));
        assert_eq!(logical_size((1920, 1080), OutputScale::ONE, OutputTransform::Flipped), (1920, 1080));
    }

    #[test]
    fn arranging_outputs() {
        let auto = |w, h| Placement { size: (w, h), position: None };
        let at = |w, h, x, y| Placement { size: (w, h), position: Some((x, y)) };
        // The developer's setup: 2560x1440 at 1.5 next to 3840x2160 at 1.
        assert_eq!(arrange_outputs(&[auto(1707, 960), auto(3840, 2160)]), [(0, 0), (1707, 0)]);
        // Explicit positions stay; automatic outputs go right of everything placed.
        assert_eq!(
            arrange_outputs(&[auto(1920, 1080), at(1280, 1024, -1280, 0), auto(800, 600)]),
            [(0, 0), (-1280, 0), (1920, 0)]
        );
        assert_eq!(arrange_outputs(&[auto(1920, 1080), at(1920, 1080, 0, 1080)]), [(1920, 0), (0, 1080)]);
        assert_eq!(arrange_outputs(&[]), []);
    }
}
