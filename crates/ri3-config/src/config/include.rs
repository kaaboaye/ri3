//! Expanding `include` patterns. i3 passes them to wordexp(3) from the including file's directory, so a pattern
//! can hold several words, quotes, `~`, `$VARIABLES` and globs. This does the same without a shell: command
//! substitution and shell operators are rejected like wordexp's errors, globs are expanded with sorted results,
//! and a glob without matches stays as written (the loader then skips the missing file).

use std::path::{Path, PathBuf};

/// The paths an `include` pattern names, relative paths resolved against `dir`. They may not exist.
pub(super) fn expand(pattern: &str, dir: &Path) -> Result<Vec<PathBuf>, String> {
    let words = split_words(pattern)?;
    Ok(words.iter().filter(|word| !word.pattern.is_empty()).flat_map(|word| expand_word(word, dir)).collect())
}

/// One word of a pattern, as a glob pattern where quoted or escaped metacharacters are escaped with `\`.
#[derive(Debug, Default, PartialEq)]
struct Word {
    pattern: String,
    /// Whether the word has unquoted glob metacharacters.
    glob: bool,
}

impl Word {
    fn push_literal(&mut self, c: char) {
        if matches!(c, '*' | '?' | '[' | '\\') {
            self.pattern.push('\\');
        }
        self.pattern.push(c);
    }

    fn push_str_literal(&mut self, s: &str) {
        s.chars().for_each(|c| self.push_literal(c));
    }
}

/// Splits like a shell would: whitespace separates words, quotes and backslashes protect, `~` and `$NAME`
/// expand.
fn split_words(text: &str) -> Result<Vec<Word>, String> {
    let mut words = Vec::new();
    let mut word: Option<Word> = None;
    let mut quote: Option<char> = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, ' ' | '\t' | '\n') => words.extend(word.take()),
            (None, '|' | '&' | ';' | '<' | '>' | '(' | ')' | '{' | '}') => {
                return Err(format!("'{c}' must be quoted"));
            }
            (None | Some('"'), '`') => return Err("command substitution is not supported".into()),
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (Some(q), c) if c == q => quote = None,
            (None, '\\') => {
                let word = word.get_or_insert_default();
                if let Some(next) = chars.next() {
                    word.push_literal(next);
                }
            }
            (Some('"'), '\\') => {
                let escaped = chars.next_if(|next| matches!(next, '$' | '`' | '"' | '\\'));
                word.get_or_insert_default().push_literal(escaped.unwrap_or('\\'));
            }
            (None | Some('"'), '$') => {
                let value = expand_variable(&mut chars)?;
                word.get_or_insert_default().push_str_literal(&value);
            }
            (None, '~') if word.is_none() && matches!(chars.peek(), None | Some('/' | ' ' | '\t' | '\n')) => {
                let home = std::env::var("HOME").unwrap_or_else(|_| "~".into());
                word.get_or_insert_default().push_str_literal(&home);
            }
            (None, '*' | '?' | '[') => {
                let word = word.get_or_insert_default();
                word.pattern.push(c);
                word.glob = true;
            }
            _ => word.get_or_insert_default().push_literal(c),
        }
    }
    if quote.is_some() {
        return Err("unterminated quote".into());
    }
    words.extend(word);
    Ok(words)
}

/// Expands `$NAME` or `${NAME}` (the `$` already consumed) from the environment; unset variables are empty.
fn expand_variable(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Result<String, String> {
    let is_name_char = |c: &char| c.is_ascii_alphanumeric() || *c == '_';
    let name: String = match chars.peek() {
        Some('(') => return Err("command substitution is not supported".into()),
        Some('{') => {
            chars.next();
            let name: String = chars.by_ref().take_while(|&c| c != '}').collect();
            if name.is_empty() || !name.chars().all(|c| is_name_char(&c)) {
                return Err(format!("unsupported parameter expansion ${{{name}}}"));
            }
            name
        }
        Some(c) if c.is_ascii_alphabetic() || *c == '_' => std::iter::from_fn(|| chars.next_if(is_name_char)).collect(),
        _ => return Ok("$".into()),
    };
    Ok(std::env::var(name).unwrap_or_default())
}

fn expand_word(word: &Word, dir: &Path) -> Vec<PathBuf> {
    let literal = dir.join(unescape(&word.pattern));
    if !word.glob {
        return vec![literal];
    }
    let matches = glob(&word.pattern, dir);
    if matches.is_empty() { vec![literal] } else { matches }
}

fn unescape(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        out.push(if c == '\\' { chars.next().unwrap_or('\\') } else { c });
    }
    out
}

/// Whether a path component has unescaped glob metacharacters.
fn has_magic(component: &str) -> bool {
    let mut escaped = false;
    for c in component.chars() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '*' | '?' | '[' => return true,
            _ => {}
        }
    }
    false
}

/// glob(3): the existing paths matching `pattern`, each directory level sorted by name.
fn glob(pattern: &str, dir: &Path) -> Vec<PathBuf> {
    let (mut candidates, rest) = match pattern.strip_prefix('/') {
        Some(rest) => (vec![PathBuf::from("/")], rest),
        None => (vec![dir.to_path_buf()], pattern),
    };
    for component in rest.split('/').filter(|c| !c.is_empty()) {
        if !has_magic(component) {
            let literal = unescape(component);
            candidates.iter_mut().for_each(|candidate| candidate.push(&literal));
            continue;
        }
        candidates = candidates
            .iter()
            .flat_map(|base| {
                let mut names: Vec<String> = std::fs::read_dir(base)
                    .into_iter()
                    .flatten()
                    .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
                    .filter(|name| fnmatch(component, name))
                    .collect();
                names.sort();
                names.into_iter().map(|name| base.join(name))
            })
            .collect();
    }
    candidates.retain(|path| path.symlink_metadata().is_ok());
    candidates
}

/// fnmatch(3) without flags, except that a leading `.` must be matched explicitly like glob(3) requires.
fn fnmatch(pattern: &str, name: &str) -> bool {
    if name.starts_with('.') && !pattern.starts_with('.') && !pattern.starts_with("\\.") {
        return false;
    }
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    matches(&pattern, &name)
}

fn matches(pattern: &[char], name: &[char]) -> bool {
    match pattern {
        [] => name.is_empty(),
        ['*', rest @ ..] => (0..=name.len()).any(|skip| matches(rest, &name[skip..])),
        ['?', rest @ ..] => !name.is_empty() && matches(rest, &name[1..]),
        ['[', rest @ ..] => match bracket(rest, name.first().copied()) {
            Some((matched, len)) => matched && matches(&rest[len..], &name[1..]),
            None => name.first() == Some(&'[') && matches(rest, &name[1..]),
        },
        ['\\', c, rest @ ..] | [c, rest @ ..] => name.first() == Some(c) && matches(rest, &name[1..]),
    }
}

/// Matches `c` against a bracket expression (the part after `[`). Returns whether it matched and how many
/// pattern characters the expression used, or `None` if it has no closing `]`.
fn bracket(pattern: &[char], c: Option<char>) -> Option<(bool, usize)> {
    let mut i = 0;
    let negated = matches!(pattern.first(), Some('!' | '^'));
    if negated {
        i += 1;
    }
    let mut matched = false;
    let mut first = true;
    loop {
        let mut start = *pattern.get(i)?;
        if start == ']' && !first {
            let hit = c.is_some() && matched != negated;
            return Some((hit, i + 1));
        }
        first = false;
        if start == '\\' {
            i += 1;
            start = *pattern.get(i)?;
        }
        let mut end = start;
        if pattern.get(i + 1) == Some(&'-') && pattern.get(i + 2).is_some_and(|&e| e != ']') {
            end = pattern[i + 2];
            i += 2;
        }
        if c.is_some_and(|c| start <= c && c <= end) {
            matched = true;
        }
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<(String, bool)> {
        split_words(text).unwrap().into_iter().map(|w| (w.pattern, w.glob)).collect()
    }

    #[test]
    fn splits_and_quotes() {
        assert_eq!(
            words("a b\t'c d' \"e*\" f*"),
            [
                ("a".into(), false),
                ("b".into(), false),
                ("c d".into(), false),
                ("e\\*".into(), false),
                ("f*".into(), true)
            ]
        );
        assert_eq!(words(r"a\ b"), [("a b".into(), false)]);
        assert!(split_words("a | b").is_err());
        assert!(split_words("$(ls)").is_err());
        assert!(split_words("`ls`").is_err());
        assert!(split_words("'open").is_err());
    }

    #[test]
    fn expands_home_and_variables() {
        let home = std::env::var("HOME").unwrap_or_else(|_| "~".into());
        assert_eq!(words("~/x"), [(format!("{home}/x"), false)]);
        assert_eq!(words("a~/x"), [("a~/x".into(), false)]);
        assert_eq!(words("${HOME}/y $HOME"), [(format!("{home}/y"), false), (home.clone(), false)]);
        assert_eq!(words("'$HOME'"), [("$HOME".into(), false)]);
        assert_eq!(words("$RI3_SURELY_UNSET_VARIABLE"), [(String::new(), false)]);
        assert_eq!(words("cost$"), [("cost$".into(), false)]);
    }

    #[test]
    fn fnmatch_rules() {
        assert!(fnmatch("*.conf", "a.conf"));
        assert!(!fnmatch("*.conf", ".hidden.conf"));
        assert!(fnmatch(".*", ".hidden"));
        assert!(fnmatch("file?", "file1"));
        assert!(fnmatch("[a-c]x", "bx"));
        assert!(!fnmatch("[!a-c]x", "bx"));
        assert!(fnmatch("[]]", "]"));
        assert!(fnmatch("\\*", "*"));
        assert!(!fnmatch("\\*", "a"));
        assert!(fnmatch("[ab", "[ab"));
    }

    #[test]
    fn globs_directories() {
        let dir = std::env::temp_dir().join(format!("ri3-include-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("conf.d")).unwrap();
        for name in ["b.conf", "a.conf", "c.txt", ".hidden.conf"] {
            std::fs::write(dir.join("conf.d").join(name), "").unwrap();
        }
        let found = expand("conf.d/*.conf missing/*.conf", &dir).unwrap();
        assert_eq!(found, [dir.join("conf.d/a.conf"), dir.join("conf.d/b.conf"), dir.join("missing/*.conf")]);
        let absolute = expand(&format!("{}/conf.d/?.txt", dir.display()), Path::new("/nonexistent")).unwrap();
        assert_eq!(absolute, [dir.join("conf.d/c.txt")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
