//! i3lock's command line as swaylock's. swaylock started out with i3lock's options, so most are the same.

/// Options with a value, for both programs.
const WITH_VALUE: [(char, &str); 5] =
    [('c', "color"), ('p', "pointer"), ('i', "image"), ('I', "inactivity-timeout"), ('r', "raw")];

const FLAGS: [(char, &str); 10] = [
    ('n', "nofork"),
    ('b', "beep"),
    ('d', "dpms"),
    ('u', "no-unlock-indicator"),
    ('t', "tiling"),
    ('e', "ignore-empty-password"),
    ('f', "show-failed-attempts"),
    ('k', "show-keyboard-layout"),
    ('v', "version"),
    ('h', "help"),
];

/// The arguments for swaylock that do what `args` do for i3lock.
pub fn swaylock_args(args: impl IntoIterator<Item = String>) -> Result<Vec<String>, String> {
    let mut args = args.into_iter();
    let mut result = Vec::new();
    let mut fork = true;
    let mut option = |letter: char, value: Option<String>| {
        let mut pass = |flag: &str| result.push(flag.to_string());
        match letter {
            'n' => fork = false,
            'u' => pass("--no-unlock-indicator"),
            't' => pass("--tiling"),
            'e' => pass("--ignore-empty-password"),
            'f' => pass("--show-failed-attempts"),
            'k' => pass("--show-keyboard-layout"),
            'v' => pass("--version"),
            'h' => pass("--help"),
            'c' | 'i' => {
                pass(if letter == 'c' { "--color" } else { "--image" });
                result.push(value.unwrap_or_default());
            }
            // The pointer's look and what i3lock stopped supporting. `--raw` describes an image swaylock cannot
            // read; a locked screen without it is better than none.
            _ => {}
        }
    };
    while let Some(arg) = args.next() {
        if let Some(long) = arg.strip_prefix("--") {
            let (name, inline) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value.to_string())),
                None => (long, None),
            };
            if let Some((letter, _)) = FLAGS.iter().find(|(_, l)| *l == name) {
                option(*letter, None);
            } else if let Some((letter, _)) = WITH_VALUE.iter().find(|(_, l)| *l == name) {
                let value = inline.or_else(|| args.next()).ok_or_else(|| format!("{arg} needs a value"))?;
                option(*letter, Some(value));
            } else if name != "debug" {
                return Err(format!("unknown option {arg}"));
            }
            continue;
        }
        let Some(letters) = arg.strip_prefix('-').filter(|l| !l.is_empty()) else {
            return Err(format!("unexpected argument {arg}"));
        };
        // `-nc 000000`, `-c000000`
        for (i, letter) in letters.char_indices() {
            if FLAGS.iter().any(|(l, _)| *l == letter) {
                option(letter, None);
            } else if letter != 'r' && WITH_VALUE.iter().any(|(l, _)| *l == letter) {
                let rest = &letters[i + 1..];
                let value = if rest.is_empty() { args.next() } else { Some(rest.to_string()) };
                option(letter, Some(value.ok_or_else(|| format!("-{letter} needs a value"))?));
                break;
            } else {
                return Err(format!("unknown option -{letter}"));
            }
        }
    }
    // i3lock returns once the screen is locked, unless told not to.
    if fork {
        result.insert(0, "--daemonize".into());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Result<Vec<String>, String> {
        swaylock_args(list.iter().map(|s| s.to_string()))
    }

    #[test]
    fn translates_options() {
        assert_eq!(args(&["--nofork", "-c", "1a1a1a"]).unwrap(), ["--color", "1a1a1a"]);
        assert_eq!(args(&[]).unwrap(), ["--daemonize"]);
        assert_eq!(args(&["-nc000000", "-fe"]).unwrap(), ["--color", "000000", "--show-failed-attempts", "--ignore-empty-password"]);
        assert_eq!(args(&["-i", "/tmp/a b.png", "-t", "-p", "win"]).unwrap(), ["--daemonize", "--image", "/tmp/a b.png", "--tiling"]);
        assert_eq!(args(&["--color=ffffff", "--debug", "--raw", "10x10:rgb", "-n"]).unwrap(), ["--color", "ffffff"]);
    }

    #[test]
    fn problems() {
        assert!(args(&["-c"]).is_err());
        assert!(args(&["--frobnicate"]).is_err());
        assert!(args(&["-x"]).is_err());
        assert!(args(&["image.png"]).is_err());
    }
}
