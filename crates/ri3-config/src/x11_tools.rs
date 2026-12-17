//! Programs i3 configs start that only do something on a real X server, and what does their job on ri3.
//!
//! On ri3 they would talk to Xwayland, which has no say over monitors, input devices, idle time or the screen's
//! contents: most do nothing or fail, and a screen locker like `xss-lock` would count keys typed into Wayland
//! windows as idleness. So `exec` lines that only start such programs are skipped (see [`only_x11`]), and the
//! config loader warns about every use.

/// A program that needs a real X server.
#[derive(Debug, PartialEq, Eq)]
pub struct X11Tool {
    pub program: &'static str,
    /// What to do on ri3, for a message.
    pub instead: &'static str,
}

const fn tool(program: &'static str, instead: &'static str) -> X11Tool {
    X11Tool { program, instead }
}

const OUTPUTS: &str = "use `output` lines, or wlr-randr and kanshi";
const LAYOUT: &str = "use `input type:keyboard xkb_layout …` and the other xkb_ options";
const LOCK_AND_IDLE: &str = "use swayidle";
const SCREENSHOTS: &str = "use grim, with slurp for a region";
const WALLPAPER: &str = "use swaybg; without it the background is black";
const NOT_NEEDED: &str = "not needed, ri3 is the compositor";

const TOOLS: &[X11Tool] = &[
    tool("xrandr", OUTPUTS),
    tool("autorandr", OUTPUTS),
    tool("arandr", OUTPUTS),
    tool("setxkbmap", LAYOUT),
    tool("xmodmap", LAYOUT),
    tool("xcape", "use a tool that works on input devices, like keyd"),
    tool("numlockx", "use `input type:keyboard xkb_numlock enabled`"),
    tool("xinput", "use `input` lines"),
    tool("xset", "use swayidle for the timeouts, `output * power off`, `input type:keyboard repeat_delay …`"),
    tool("xss-lock", LOCK_AND_IDLE),
    tool("xautolock", LOCK_AND_IDLE),
    tool("xidlehook", LOCK_AND_IDLE),
    tool("xmousepasteblock", "use `primary_selection disabled`"),
    tool("xsetroot", WALLPAPER),
    tool("hsetroot", WALLPAPER),
    tool("nitrogen", WALLPAPER),
    tool("picom", NOT_NEEDED),
    tool("compton", NOT_NEEDED),
    tool("xcompmgr", NOT_NEEDED),
    tool("sxhkd", "use bindsym"),
    tool("maim", SCREENSHOTS),
    tool("scrot", SCREENSHOTS),
];

/// Commands that do nothing by themselves, like the `sleep 1 &&` in front of a program.
const GLUE: [&str; 4] = ["sleep", "true", ":", "killall"];

/// The X11-only programs a shell command runs, each once.
pub fn used_in(command: &str) -> Vec<&'static X11Tool> {
    let mut tools: Vec<&X11Tool> = Vec::new();
    for tool in programs(command).iter().filter_map(|p| find(p)) {
        if !tools.contains(&tool) {
            tools.push(tool);
        }
    }
    tools
}

/// Whether a shell command runs X11-only programs and nothing else.
pub fn only_x11(command: &str) -> bool {
    let programs = programs(command);
    programs.iter().any(|p| find(p).is_some()) && programs.iter().all(|p| find(p).is_some() || GLUE.contains(&p.as_str()))
}

fn find(program: &str) -> Option<&'static X11Tool> {
    TOOLS.iter().find(|t| t.program == program)
}

/// The names of the programs in a shell command: the first word of everything between `;`, `&`, `|` and
/// parentheses, without its directory. Programs started by others (`sh -c`, `xargs`) are not seen.
fn programs(command: &str) -> Vec<String> {
    let mut programs = Vec::new();
    // `None` until the program of the current simple command is known.
    let mut program: Option<String> = None;
    let mut word = String::new();
    let mut quote = None;
    let end_word = |word: &mut String, program: &mut Option<String>| {
        let w = std::mem::take(word);
        let is_assignment = w.split_once('=').is_some_and(|(name, _)| name.bytes().all(|b| b == b'_' || b.is_ascii_alphanumeric()));
        let is_redirection = w.trim_start_matches(|c: char| c.is_ascii_digit()).starts_with(['<', '>']);
        let is_prefix = matches!(w.as_str(), "" | "exec" | "nohup" | "setsid" | "!");
        if program.is_none() && !is_assignment && !is_redirection && !is_prefix {
            *program = Some(w.rsplit('/').next().unwrap_or_default().to_string());
        }
    };
    for c in command.chars() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => word.push(c),
            (None, '\'' | '"') => quote = Some(c),
            (None, ' ' | '\t') => end_word(&mut word, &mut program),
            // `2>&1`
            (None, '&') if word.ends_with('>') => word.push(c),
            (None, ';' | '&' | '|' | '(' | ')' | '\n') => {
                end_word(&mut word, &mut program);
                programs.extend(program.take());
            }
            (None, _) => word.push(c),
        }
    }
    end_word(&mut word, &mut program);
    programs.extend(program);
    programs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(command: &str) -> Vec<&'static str> {
        used_in(command).iter().map(|t| t.program).collect()
    }

    #[test]
    fn finds_programs_in_shell_commands() {
        assert_eq!(programs("a | /usr/bin/b --x && c;d"), ["a", "b", "c", "d"]);
        assert_eq!(programs("LANG=C X_Y=1 exec 'my prog' a=b"), ["my prog"]);
        assert_eq!(programs("sh -c 'xset s off; xrandr' >/dev/null 2>&1 && a &>/dev/null"), ["sh", "a"]);
        assert_eq!(programs(""), [""; 0]);
    }

    #[test]
    fn lines_with_only_x11_tools() {
        for line in [
            "numlockx on",
            "xss-lock --transfer-sleep-lock -- ~/.config/i3/lock.sh",
            "xss-lock -- i3lock -c '000000;'",
            "xset s 600 600 dpms 600 660 720",
            "sleep 1 && xmousepasteblock",
            "xset s off; xset -dpms",
            "/usr/bin/xrandr --output DP-1 --auto && nitrogen --restore &",
            "killall picom; picom -b",
            "xset -dpms >/dev/null 2>&1",
        ] {
            assert!(only_x11(line), "{line}");
        }
        for line in [
            "nm-applet",
            "~/.config/i3/monitors.sh",
            "sleep 1",
            "xrandr --output DP-1 --auto && ~/bin/wallpaper",
            "loginctl lock-session && sleep 0.5 && xset dpms force off",
            "xrdb -merge ~/.Xresources",
            "sh -c 'pgrep -x xsettingsd >/dev/null || exec xsettingsd'",
            "killall pasystray; pasystray",
        ] {
            assert!(!only_x11(line), "{line}");
        }
    }

    #[test]
    fn names_the_tools_in_mixed_lines() {
        assert_eq!(names("maim -s | xclip -selection clipboard -t image/png"), ["maim"]);
        assert_eq!(names("loginctl lock-session && sleep 0.5 && xset dpms force off; xset q"), ["xset"]);
        assert_eq!(names("foot -e maim"), [""; 0]);
    }
}
