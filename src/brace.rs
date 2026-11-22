//! Shell-style brace expansion for path arguments.
//!
//! Docker runs `RUN` commands through `/bin/sh`, and POSIX shells (dash,
//! busybox ash, ...) do not perform brace expansion. `ldking` expands braces
//! itself, so `--binary /usr/bin/{bash,less,env}` works no matter which shell
//! invoked it (and still works when bash already expanded the argument).

use anyhow::{Result, bail};

/// Upper bound on the number of arguments one brace expression may produce.
const MAX_RESULTS: usize = 4096;

/// Expand one argument into all of its brace alternatives.
///
/// Supported forms mirror the common bash subset:
/// * alternatives: `{a,b,c}` (nested groups are allowed)
/// * integer ranges: `{1..5}`, `{01..05}`, `{5..1}`, `{1..9..2}`
/// * character ranges: `{a..e}`, `{a..z..2}`
///
/// A group without a comma or a valid range is left untouched (`{x}`) and an
/// unterminated group is returned verbatim, matching bash. Braces are not
/// escape-aware: ELF paths do not normally contain braces.
pub fn expand(input: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    expand_into(input, &mut out)?;
    Ok(out)
}

fn expand_into(s: &str, out: &mut Vec<String>) -> Result<()> {
    if out.len() >= MAX_RESULTS {
        bail!("brace expansion produced more than {MAX_RESULTS} arguments");
    }
    match find_group(s) {
        Some((open, close, alternatives)) => {
            for alt in alternatives {
                let combined = format!("{}{}{}", &s[..open], alt, &s[close + 1..]);
                expand_into(&combined, out)?;
            }
        }
        None => out.push(s.to_string()),
    }
    Ok(())
}

/// Find the first brace group that actually expands, i.e. has at least two
/// top-level comma separated alternatives or contains a valid range.
fn find_group(s: &str) -> Option<(usize, usize, Vec<String>)> {
    let mut from = 0;
    while let Some(off) = s[from..].find('{') {
        let open = from + off;
        if let Some(close) = matching_close(s, open) {
            let inner = &s[open + 1..close];
            if let Some(alternatives) = alternatives(inner) {
                return Some((open, close, alternatives));
            }
        }
        from = open + 1;
    }
    None
}

/// Byte offset of the `}` matching the `{` at `open`.
fn matching_close(s: &str, open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, b) in s.bytes().enumerate().skip(open) {
        match b {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// Alternatives of a group body: comma separated values, or a single range.
fn alternatives(inner: &str) -> Option<Vec<String>> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (i, b) in inner.bytes().enumerate() {
        match b {
            b'{' => depth += 1,
            b'}' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                parts.push(inner[start..i].to_string());
                start = i + 1;
            }
            _ => {}
        }
    }
    if !parts.is_empty() {
        parts.push(inner[start..].to_string());
        return Some(parts);
    }
    expand_range(inner)
}

/// Expand `start..end` or `start..end..step`, numeric or single character.
fn expand_range(inner: &str) -> Option<Vec<String>> {
    let parts: Vec<&str> = inner.split("..").collect();
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }
    let step = match parts.get(2) {
        Some(s) => Some(s.parse::<i64>().ok()?),
        None => None,
    };
    if step == Some(0) {
        return None;
    }

    if let (Ok(a), Ok(b)) = (parts[0].parse::<i64>(), parts[1].parse::<i64>()) {
        let step = step.map(i64::abs).unwrap_or(1);
        let pad = if a >= 0 && b >= 0 && (is_zero_padded(parts[0]) || is_zero_padded(parts[1])) {
            parts[0].len().max(parts[1].len())
        } else {
            0
        };
        let mut out = Vec::new();
        let mut v = a;
        if a <= b {
            while v <= b {
                out.push(format_number(v, pad));
                if out.len() > MAX_RESULTS {
                    return None;
                }
                v += step;
            }
        } else {
            while v >= b {
                out.push(format_number(v, pad));
                if out.len() > MAX_RESULTS {
                    return None;
                }
                v -= step;
            }
        }
        return Some(out);
    }

    // Single-character ranges such as {a..e}; only ASCII is supported.
    let (a, b) = (
        single_ascii(parts[0])? as i32,
        single_ascii(parts[1])? as i32,
    );
    let step = step.map(|v| v.unsigned_abs() as i32).unwrap_or(1).max(1);
    let mut out = Vec::new();
    let mut v = a;
    if a <= b {
        while v <= b {
            out.push((v as u8 as char).to_string());
            if out.len() > MAX_RESULTS {
                return None;
            }
            v += step;
        }
    } else {
        while v >= b {
            out.push((v as u8 as char).to_string());
            if out.len() > MAX_RESULTS {
                return None;
            }
            v -= step;
        }
    }
    Some(out)
}

fn single_ascii(s: &str) -> Option<u32> {
    let mut chars = s.chars();
    let c = chars.next()?;
    if chars.next().is_some() || !c.is_ascii() {
        return None;
    }
    Some(c as u32)
}

fn is_zero_padded(s: &str) -> bool {
    s.len() > 1 && s.starts_with('0')
}

fn format_number(v: i64, pad: usize) -> String {
    if pad > 0 && v >= 0 {
        format!("{v:0pad$}")
    } else {
        v.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::expand;

    fn check(input: &str, expected: &[&str]) {
        assert_eq!(expand(input).unwrap(), expected, "input: {input}");
    }

    #[test]
    fn expands_alternatives() {
        check(
            "/usr/bin/{bash,less,env}",
            &["/usr/bin/bash", "/usr/bin/less", "/usr/bin/env"],
        );
        check(
            "/usr/lib/{libfoo,libbar}.so.1",
            &["/usr/lib/libfoo.so.1", "/usr/lib/libbar.so.1"],
        );
    }

    #[test]
    fn expands_nested_groups() {
        check("/x/{a,{b,c}}/y", &["/x/a/y", "/x/b/y", "/x/c/y"]);
        check("{a{b,c}}", &["{ab}", "{ac}"]);
    }

    #[test]
    fn expands_multiple_groups() {
        check("/{a,b}/{1,2}", &["/a/1", "/a/2", "/b/1", "/b/2"]);
    }

    #[test]
    fn expands_ranges() {
        check("/lib{1..3}.so", &["/lib1.so", "/lib2.so", "/lib3.so"]);
        check("{5..1}", &["5", "4", "3", "2", "1"]);
        check("{01..03}", &["01", "02", "03"]);
        check("{1..9..3}", &["1", "4", "7"]);
        check("{a..c}", &["a", "b", "c"]);
    }

    #[test]
    fn leaves_non_expanding_text_alone() {
        check("/usr/bin/bash", &["/usr/bin/bash"]);
        check("/usr/lib/{x}", &["/usr/lib/{x}"]);
        check("/usr/lib/{a,b", &["/usr/lib/{a,b"]);
        check("x", &["x"]);
    }

    #[test]
    fn non_expanding_group_does_not_hide_later_group() {
        check("/{x}/y/{a,b}", &["/{x}/y/a", "/{x}/y/b"]);
    }
}
