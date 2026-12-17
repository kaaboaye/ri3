//! i3-nagbar's command line.

/// `-t`: errors are red, warnings yellow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Type {
    Error,
    Warning,
}

/// `-b LABEL ACTION` or `-B LABEL ACTION`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Button {
    pub label: String,
    /// A shell command.
    pub action: String,
    /// Run the action in a terminal (`-b`).
    pub terminal: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Args {
    pub message: String,
    pub bar_type: Type,
    pub font: String,
    pub buttons: Vec<Button>,
    /// `-p`: on the primary output instead of the focused one.
    pub primary: bool,
    /// `-e bottom` (swaynag's option).
    pub bottom: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Parsed {
    Run(Args),
    Help,
    Version,
    /// What is wrong.
    Invalid(String),
}

const VALUE_OPTIONS: [(&str, &str); 6] =
    [("-m", "--message"), ("-t", "--type"), ("-f", "--font"), ("-b", "--button"), ("-B", "--button-no-terminal"), ("-e", "--edge")];

/// Reads the options like getopt does: `-t warning`, `-twarning`, `--type warning`, `--type=warning`.
pub fn parse(argv: impl IntoIterator<Item = String>) -> Parsed {
    let mut args = Args {
        message: "Please do not run this program.".into(),
        bar_type: Type::Error,
        font: "pango:monospace 8".into(),
        buttons: Vec::new(),
        primary: false,
        bottom: false,
    };
    let mut argv = argv.into_iter();
    while let Some(arg) = argv.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name.to_string(), Some(value.to_string())),
            _ if arg.len() > 2 && !arg.starts_with("--") && arg.is_char_boundary(2) => (arg[..2].to_string(), Some(arg[2..].to_string())),
            _ => (arg, None),
        };
        match name.as_str() {
            "-h" | "--help" => return Parsed::Help,
            "-v" | "--version" => return Parsed::Version,
            "-p" | "--primary" => args.primary = true,
            _ => {
                let Some((short, _)) = VALUE_OPTIONS.into_iter().find(|(short, long)| name == *short || name == *long) else {
                    return Parsed::Invalid(format!("unknown option {name}"));
                };
                let Some(value) = inline.or_else(|| argv.next()) else {
                    return Parsed::Invalid(format!("{name} needs a value"));
                };
                match short {
                    "-m" => args.message = value,
                    "-t" => args.bar_type = if value.eq_ignore_ascii_case("warning") { Type::Warning } else { Type::Error },
                    "-f" => args.font = value,
                    "-e" => args.bottom = value == "bottom",
                    _ => {
                        let Some(action) = argv.next() else {
                            return Parsed::Invalid(format!("{name} needs a label and a command"));
                        };
                        args.buttons.push(Button { label: value, action, terminal: short == "-b" });
                    }
                }
            }
        }
    }
    Parsed::Run(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(argv: &[&str]) -> Args {
        match parse(argv.iter().map(|s| s.to_string())) {
            Parsed::Run(args) => args,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn exit_binding_of_the_default_config() {
        let args = run(&[
            "-t",
            "warning",
            "-m",
            "You pressed the exit shortcut.",
            "-B",
            "Yes, exit i3",
            "i3-msg exit",
        ]);
        assert_eq!(args.bar_type, Type::Warning);
        assert_eq!(args.message, "You pressed the exit shortcut.");
        assert_eq!(
            args.buttons,
            [Button { label: "Yes, exit i3".into(), action: "i3-msg exit".into(), terminal: false }]
        );
        assert!(!args.primary && !args.bottom);
    }

    #[test]
    fn option_forms() {
        let args = run(&["-twarning", "--message=a=b", "--button", "edit", "vi x", "-fpango:mono 9", "-p", "-e", "bottom", "-b", "-x", "y"]);
        assert_eq!((args.bar_type, args.message.as_str(), args.font.as_str()), (Type::Warning, "a=b", "pango:mono 9"));
        assert!(args.primary && args.bottom);
        assert_eq!(args.buttons.len(), 2);
        assert_eq!((args.buttons[1].label.as_str(), args.buttons[1].terminal), ("-x", true));
        assert_eq!(run(&["-t", "nonsense"]).bar_type, Type::Error);
    }

    #[test]
    fn problems() {
        let parse = |argv: &[&str]| parse(argv.iter().map(|s| s.to_string()));
        assert_eq!(parse(&["-m", "x", "-h"]), Parsed::Help);
        assert_eq!(parse(&["--version"]), Parsed::Version);
        assert!(matches!(parse(&["-b", "label"]), Parsed::Invalid(_)));
        assert!(matches!(parse(&["-m"]), Parsed::Invalid(_)));
        assert!(matches!(parse(&["--nope"]), Parsed::Invalid(_)));
        assert!(matches!(parse(&["ż"]), Parsed::Invalid(_)));
    }
}
