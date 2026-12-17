//! Config preprocessing done before parsing: line continuations, `set $var value` and variable substitution.
//! Follows `parse_file_inner` in `i3/src/config_parser.c`.

/// Variables collected from `set` lines, longest key first so `$mod` never shadows `$mod_alt`.
#[derive(Debug, Default, Clone)]
pub struct Variables {
    entries: Vec<(String, String)>,
}

impl Variables {
    pub fn upsert(&mut self, key: &str, value: &str) {
        if let Some(entry) = self.entries.iter_mut().find(|(k, _)| k == key) {
            entry.1 = value.to_string();
            return;
        }
        // Insert after every strictly longer key (i3 puts it before keys of equal length).
        let at = self.entries.iter().position(|(k, _)| key.len() >= k.len()).unwrap_or(self.entries.len());
        self.entries.insert(at, (key.to_string(), value.to_string()));
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    /// Adds the variables of `other` that are not defined here. Returns whether there were any.
    pub fn add_missing(&mut self, other: &Variables) -> bool {
        let before = self.entries.len();
        for (key, value) in &other.entries {
            if self.get(key).is_none() {
                self.upsert(key, value);
            }
        }
        self.entries.len() > before
    }

    /// Replaces every variable (matched case-insensitively) with its value.
    pub fn substitute(&self, text: &str) -> String {
        if self.entries.is_empty() {
            return text.to_string();
        }
        let lower = text.to_ascii_lowercase();
        let keys: Vec<String> = self.entries.iter().map(|(k, _)| k.to_ascii_lowercase()).collect();
        let mut out = String::with_capacity(text.len());
        let mut walk = 0;
        loop {
            // The nearest match wins; on a tie the earlier (longer) variable.
            let mut nearest: Option<(usize, usize)> = None;
            for (i, key) in keys.iter().enumerate() {
                if let Some(pos) = lower[walk..].find(key.as_str())
                    && nearest.is_none_or(|(best, _)| pos < best)
                {
                    nearest = Some((pos, i));
                }
            }
            match nearest {
                None => {
                    out.push_str(&text[walk..]);
                    return out;
                }
                Some((pos, i)) => {
                    out.push_str(&text[walk..walk + pos]);
                    out.push_str(&self.entries[i].1);
                    walk += pos + self.entries[i].0.len();
                }
            }
        }
    }
}

/// Result of preprocessing one config file.
#[derive(Debug, Default, Clone)]
pub struct Preprocessed {
    /// The text with continuations joined, before substitution.
    pub joined: String,
    /// The text to parse: continuations joined, variables substituted.
    pub text: String,
    /// True if a `set` line was malformed (i3 then shows its error bar).
    pub invalid_sets: bool,
}

/// `%Ns %[^\n]`-style split: the first whitespace-separated word, then the rest of the line after whitespace.
fn split_key_value(line: &str) -> (Option<&str>, &str) {
    let line = line.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let end = line.find(|c: char| c.is_ascii_whitespace()).unwrap_or(line.len());
    if end == 0 {
        return (None, "");
    }
    let rest = line[end..].trim_start_matches(|c: char| c.is_ascii_whitespace());
    let rest = &rest[..rest.find('\n').unwrap_or(rest.len())];
    (Some(&line[..end]), rest)
}

/// Collects `set` variables into `vars` (shared across included files) and returns the substituted text.
/// `set_from_resource` has no X resource database on Wayland, so it always uses its fallback value.
pub fn preprocess(raw: &str, vars: &mut Variables) -> Preprocessed {
    let mut buf = String::with_capacity(raw.len());
    let mut invalid_sets = false;
    let mut pending = String::new();

    for line in raw.split_inclusive('\n') {
        let mut buffer = std::mem::take(&mut pending);
        buffer.push_str(line);

        let (key, value) = split_key_value(&buffer);
        let skip_line = key.is_none_or(|k| k.len() < 3);
        let comment = key.is_some_and(|k| k.starts_with('#'));

        if let Some(cont) = buffer.find("\\\n")
            && !comment
        {
            buffer.truncate(cont);
            pending = buffer;
            continue;
        }

        buf.push_str(&buffer);
        if skip_line || comment {
            continue;
        }

        let key = key.unwrap();
        if key.eq_ignore_ascii_case("set") && !value.is_empty() {
            let (v_key, v_value) = split_key_value(value);
            match v_key {
                Some(k) if k.starts_with('$') => vars.upsert(k, v_value),
                _ => invalid_sets = true,
            }
        } else if key.eq_ignore_ascii_case("set_from_resource") {
            let (v_key, rest) = split_key_value(value);
            let (_resource, fallback) = split_key_value(rest);
            match v_key {
                Some(k) if k.starts_with('$') => vars.upsert(k, fallback),
                _ => invalid_sets = true,
            }
        }
    }
    // A continuation on the last line has nothing to join with; keep what we have.
    buf.push_str(&pending);

    Preprocessed { text: vars.substitute(&buf), joined: buf, invalid_sets }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn substitutes_longest_variable_first() {
        let mut vars = Variables::default();
        let p = preprocess("set $mod Mod4\nset $mod_alt Mod1\nbindsym $mod_alt+x nop\nbindsym $MOD+y nop\n", &mut vars);
        assert!(p.text.ends_with("bindsym Mod1+x nop\nbindsym Mod4+y nop\n"), "{}", p.text);
        assert!(!p.invalid_sets);
    }

    #[test]
    fn later_set_overrides_earlier_everywhere() {
        let mut vars = Variables::default();
        let p = preprocess("set $a 1\nworkspace $a\nset $a 2\n", &mut vars);
        assert!(p.text.contains("workspace 2"));
    }

    #[test]
    fn joins_continuation_lines() {
        let mut vars = Variables::default();
        let p = preprocess("bindsym Mod4+x \\\n    exec foo\n# comment \\\nworkspace 1\n", &mut vars);
        assert_eq!(p.text, "bindsym Mod4+x     exec foo\n# comment \\\nworkspace 1\n");
    }

    #[test]
    fn flags_invalid_set() {
        let mut vars = Variables::default();
        assert!(preprocess("set mod Mod4\n", &mut vars).invalid_sets);
    }
}
