//! Small parsing helpers ported from i3 (`i3/src/util.c`, `i3/libi3/boolstr.c`) and libc, so values are read
//! exactly like i3 reads them, and accessors for parser call arguments.

use crate::parser::{Call, Value};

/// `boolstr()`: whether a config value means "enabled" (`1`, `yes`, `true`, `on`, `enable`, `active`).
pub(crate) fn boolstr(value: &str) -> bool {
    ["1", "yes", "true", "on", "enable", "active"].iter().any(|v| value.eq_ignore_ascii_case(v))
}

/// C's `strtol(s, &end, base)`: the value of the number `s` starts with and the length of that prefix. `base` 0
/// detects `0x` (hex) and `0` (octal) prefixes. `None` when no digits were found. Saturates on overflow.
pub(crate) fn strtol(s: &str, base: u32) -> Option<(i64, usize)> {
    let bytes = s.as_bytes();
    let mut i = bytes.iter().take_while(|b| b.is_ascii_whitespace()).count();
    let negative = match bytes.get(i) {
        Some(b'-') => {
            i += 1;
            true
        }
        Some(b'+') => {
            i += 1;
            false
        }
        _ => false,
    };
    let has_hex_prefix = |i: usize| {
        bytes.get(i) == Some(&b'0')
            && matches!(bytes.get(i + 1), Some(b'x' | b'X'))
            && bytes.get(i + 2).is_some_and(|b| b.is_ascii_hexdigit())
    };
    let base = match base {
        0 if has_hex_prefix(i) => {
            i += 2;
            16
        }
        0 if bytes.get(i) == Some(&b'0') => 8,
        0 => 10,
        other => other,
    };
    let start = i;
    let mut value: i64 = 0;
    while let Some(digit) = bytes.get(i).and_then(|&b| (b as char).to_digit(base)) {
        value = value.saturating_mul(i64::from(base));
        value = if negative { value.saturating_sub(i64::from(digit)) } else { value.saturating_add(i64::from(digit)) };
        i += 1;
    }
    (i > start).then_some((value, i))
}

/// `parse_long()`: the whole string must be a non-negative number in `base` (0 = auto-detect `0x`/`0` prefixes).
pub(crate) fn parse_long(s: &str, base: u32) -> Option<i64> {
    match strtol(s, base) {
        // i3 rejects LONG_MAX too, which is what strtol returns on overflow.
        Some((value, end)) if end == s.len() && (0..i64::MAX).contains(&value) => Some(value),
        _ => None,
    }
}

/// C's `atoi()`: the leading number of `s`, 0 if there is none.
pub(crate) fn atoi(s: &str) -> i64 {
    strtol(s, 10).map_or(0, |(value, _)| value)
}

/// `ws_name_to_number()`: the number a workspace name starts with (`"3: www"` → 3), if it starts with one in
/// `0..=i32::MAX`. Named workspaces have no number.
pub(crate) fn ws_name_to_number(name: &str) -> Option<u32> {
    let (value, _) = strtol(name, 10)?;
    u32::try_from(value).ok().filter(|&n| i32::try_from(n).is_ok())
}

/// `s` without `prefix`, which is matched case-insensitively like `strncasecmp` (e.g. `Button3` → `3`).
pub(crate) fn strip_prefix_ignore_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &s[prefix.len()..])
}

/// Argument `i` of a call as a string; `None` for `NULL`, numbers and missing arguments.
pub(crate) fn str_arg(call: &Call, i: usize) -> Option<&str> {
    call.args.get(i).and_then(Value::as_str)
}

/// Argument `i` of a call as a number; 0 when missing, like an unset `&name` in i3's parser.
pub(crate) fn long_arg(call: &Call, i: usize) -> i64 {
    call.args.get(i).map_or(0, Value::as_long)
}

/// Clamps a number from the parser into an `i32`, the type i3 stores most config numbers in.
pub(crate) fn clamp_i32(n: i64) -> i32 {
    n.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_long_like_i3() {
        assert_eq!(parse_long("42", 10), Some(42));
        assert_eq!(parse_long("0x1f", 0), Some(31));
        assert_eq!(parse_long("010", 0), Some(8));
        assert_eq!(parse_long(" 7", 10), Some(7));
        assert_eq!(parse_long("7 ", 10), None);
        assert_eq!(parse_long("12abc", 10), None);
        assert_eq!(parse_long("-1", 10), None);
        assert_eq!(parse_long("99999999999999999999", 10), None);
        assert_eq!(parse_long("abc", 10), None);
    }

    #[test]
    fn workspace_numbers() {
        assert_eq!(ws_name_to_number("3"), Some(3));
        assert_eq!(ws_name_to_number("3: www"), Some(3));
        assert_eq!(ws_name_to_number(" 4"), Some(4));
        assert_eq!(ws_name_to_number("www"), None);
        assert_eq!(ws_name_to_number("-1"), None);
        assert_eq!(ws_name_to_number("2147483648"), None);
    }

    #[test]
    fn atoi_reads_leading_number() {
        assert_eq!(atoi("10px"), 10);
        assert_eq!(atoi("-5"), -5);
        assert_eq!(atoi("px"), 0);
    }

    #[test]
    fn boolstr_values() {
        assert!(boolstr("Yes") && boolstr("1") && boolstr("active"));
        assert!(!boolstr("no") && !boolstr("off") && !boolstr("2"));
    }
}
