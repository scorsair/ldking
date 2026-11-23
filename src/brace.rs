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
/// Supported form: alternatives `{a,b,c}` (nested groups are allowed).
///
/// A group without a comma is left untouched (`{x}`, `{1..5}`) and an
/// unterminated group is returned verbatim, matching bash. Path ranges are
/// deliberately not implemented: they are not useful for ELF paths. Braces
/// are not escape-aware.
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
    None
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
    fn ranges_are_left_literal() {
        check("/lib{1..3}.so", &["/lib{1..3}.so"]);
        check("{a..c}", &["{a..c}"]);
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
