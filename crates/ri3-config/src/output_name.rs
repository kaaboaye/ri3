//! Output names of X11 drivers.
//!
//! i3 configs name monitors like `xrandr` does, and there every driver made up its own names for the kernel's
//! connectors (`DisplayPort-0` on amdgpu is the kernel's `DP-1`). ri3 uses the kernel's, like every Wayland
//! compositor. The config and command parsers pass every output name through [`kernel_name`], so the rest of
//! ri3 only ever sees kernel names.
//!
//! How the drivers build the names (`drmmode_create_name` in xf86-video-amdgpu and in the X server's modesetting
//! driver, `sna_output_init` in xf86-video-intel, the "Display Device Names" appendix of NVIDIA's README):
//!
//! | kernel | amdgpu, radeon | modesetting, nouveau | intel | nvidia |
//! | --- | --- | --- | --- | --- |
//! | `DP-1` | `DisplayPort-0` | `DP-1` | `DP1` | `DP-0` |
//! | `DP-3` | `DisplayPort-2` | `DP-3` | `DP3` | unknown |
//! | `HDMI-A-1` | `HDMI-A-0` | `HDMI-1` | `HDMI1` | `HDMI-0` |
//! | `eDP-1` | `eDP` | `eDP-1` | `eDP1` | `eDP-0` |
//!
//! The kernel numbers each connector type from 1, amdgpu from 0 (and leaves the number out for the first
//! built-in panel). NVIDIA counts from 0 too, but gives a DisplayPort connector up to two numbers, so only its
//! first output can be told for sure.
//!
//! A name the kernel uses itself always means that connector: `HDMI-A-1` is the kernel's first HDMI output,
//! although amdgpu gives that name to the second. Monitors behind a DisplayPort hub (`DisplayPort-0-1`) and on a
//! second GPU (`HDMI-1-0`) have no fixed counterpart; their names stay as they are and match nothing.

/// X11 spellings of the kernel's connector types. Intel writes `DVI1` whatever the kind; its connectors are DVI-D.
const CONNECTOR_TYPES: [(&str, &str); 14] = [
    ("DP", "DP"),
    ("DisplayPort", "DP"),
    ("HDMI", "HDMI-A"),
    ("HDMI-A", "HDMI-A"),
    ("HDMI-B", "HDMI-B"),
    ("eDP", "eDP"),
    ("LVDS", "LVDS"),
    ("DSI", "DSI"),
    ("DVI", "DVI-D"),
    ("DVI-D", "DVI-D"),
    ("DVI-I", "DVI-I"),
    ("DVI-A", "DVI-A"),
    ("VGA", "VGA"),
    ("Virtual", "Virtual"),
];

/// The kernel's name for the connector an X11 driver calls `name`, or `name` itself if it is not such a name
/// (`primary`, `left`, a monitor's `make model serial`). Ignores case, like i3 does with output names.
pub fn kernel_name(name: &str) -> String {
    parse(name).unwrap_or_else(|| name.to_string())
}

fn parse(name: &str) -> Option<String> {
    let spelled = name.trim_end_matches(|c: char| c.is_ascii_digit());
    let digits = &name[spelled.len()..];
    let x11_type = spelled.strip_suffix('-').unwrap_or(spelled);
    let has_dash = x11_type.len() < spelled.len();
    let (x11_type, kernel_type) = CONNECTOR_TYPES.into_iter().find(|(x11, _)| x11.eq_ignore_ascii_case(x11_type))?;
    let number = match (has_dash, digits) {
        (false, "") if matches!(kernel_type, "eDP" | "LVDS" | "DSI") => 1,
        (_, "") => return None,
        (true, "0") => 1,
        (true, n) if x11_type == "DisplayPort" => n.parse::<u32>().ok()?.checked_add(1)?,
        (_, n) => n.parse().ok().filter(|&n: &u32| n > 0)?,
    };
    Some(format!("{kernel_type}-{number}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_are(names: &[&str], kernel: &str) {
        for name in names {
            assert_eq!(kernel_name(name), kernel, "{name}");
        }
    }

    #[test]
    fn drivers_names() {
        all_are(&["DisplayPort-0", "DP-1", "DP1", "DP-0", "displayport-0", "dp-1"], "DP-1");
        all_are(&["DisplayPort-2", "DP-3", "DP3"], "DP-3");
        all_are(&["HDMI-A-0", "HDMI-1", "HDMI1", "HDMI-0"], "HDMI-A-1");
        all_are(&["HDMI-2", "HDMI2"], "HDMI-A-2");
        all_are(&["eDP", "eDP-1", "eDP1", "eDP-0"], "eDP-1");
        all_are(&["LVDS", "LVDS-0", "LVDS1"], "LVDS-1");
        all_are(&["DVI-D-0", "DVI1"], "DVI-D-1");
        all_are(&["DVI-I-0"], "DVI-I-1");
        all_are(&["VGA-0", "VGA1"], "VGA-1");
    }

    /// If one of these meant another connector, `output DP-1` would configure the wrong monitor.
    #[test]
    fn kernel_names_win() {
        for kernel_type in ["DP", "HDMI-A", "HDMI-B", "eDP", "LVDS", "DSI", "DVI-D", "DVI-I", "DVI-A", "VGA", "Virtual"] {
            for number in 1..5 {
                let name = format!("{kernel_type}-{number}");
                assert_eq!(kernel_name(&name), name);
            }
        }
    }

    #[test]
    fn other_names_are_kept() {
        for name in [
            "", "*", "primary", "nonprimary", "left", "next", "none", "HEADLESS-1", "AGENT-1", "DP", "HDMI-A", "VGA", "DP0",
            "DP-", "DP-x", "DisplayPort-0-1", "HDMI-1-0", "DP-99999999999", "Dell Inc. DP-1", "Goldstar LG 42",
        ] {
            assert_eq!(kernel_name(name), name);
        }
    }
}
