use anyhow::Result;
use std::path::Path;

/// Parse an ld.so.conf-style file (glibc ldconfig syntax):
/// - one directory per line, `#` comments, blank lines
/// - `include GLOB` directives (glob expanded, sorted like ldconfig does)
///
/// `sysroot` is the tree the configuration belongs to: absolute include
/// patterns are resolved inside it, never against the host filesystem.
///
/// Returns image-space directory paths (made absolute: relative entries are
/// treated as relative to `/`, matching how distro configs are written).
pub fn parse_ld_conf(sysroot: &Path, path: &Path, depth: usize) -> Result<Vec<String>> {
    let mut dirs = Vec::new();
    if depth > 16 {
        return Ok(dirs);
    }
    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(_) => return Ok(dirs),
    };
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // Only the `include` keyword, not `includedir`.
        let include = line
            .strip_prefix("include")
            .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace));
        if let Some(rest) = include {
            let pattern = rest.trim();
            if pattern.is_empty() {
                continue;
            }
            // Resolve the glob inside the sysroot: absolute config paths are
            // image paths, relative ones are relative to the including file.
            let host_pattern = if pattern.starts_with('/') {
                sysroot.join(pattern.trim_start_matches('/'))
            } else {
                path.parent().unwrap_or(sysroot).join(pattern)
            };
            let pattern_s = host_pattern.to_string_lossy().into_owned();
            if let Ok(entries) = glob_like(&pattern_s) {
                // ldconfig sorts include matches
                let mut entries = entries;
                entries.sort();
                for e in entries {
                    dirs.extend(parse_ld_conf(sysroot, Path::new(&e), depth + 1)?);
                }
            }
            continue;
        }
        dirs.push(make_abs(line));
    }
    Ok(dirs)
}

fn make_abs(p: &str) -> String {
    if p.starts_with('/') {
        p.to_string()
    } else {
        format!("/{p}")
    }
}

/// Minimal glob supporting `*` and `?` via a hand-rolled matcher over
/// directory listings (avoids pulling in the `glob` crate). Paths are host
/// paths here: the caller has already rebased the pattern into the sysroot.
fn glob_like(pattern: &str) -> Result<Vec<String>> {
    let (dir_part, file_pat) = match pattern.rfind('/') {
        Some(0) => ("/", &pattern[1..]),
        Some(i) => (&pattern[..i], &pattern[i + 1..]),
        None => (".", pattern),
    };
    if !file_pat.contains('*') && !file_pat.contains('?') {
        return Ok(if Path::new(pattern).exists() {
            vec![pattern.to_string()]
        } else {
            vec![]
        });
    }
    let mut out = Vec::new();
    let rd = match std::fs::read_dir(dir_part) {
        Ok(rd) => rd,
        Err(_) => return Ok(out),
    };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if wildcard_match(file_pat, &name) {
            let full = if dir_part == "/" {
                format!("/{name}")
            } else {
                format!("{dir_part}/{name}")
            };
            out.push(full);
        }
    }
    Ok(out)
}

fn wildcard_match(pat: &str, text: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    fn rec(p: &[char], t: &[char]) -> bool {
        if p.is_empty() {
            return t.is_empty();
        }
        match p[0] {
            '*' => {
                for i in 0..=t.len() {
                    if rec(&p[1..], &t[i..]) {
                        return true;
                    }
                }
                false
            }
            '?' => !t.is_empty() && rec(&p[1..], &t[1..]),
            c => !t.is_empty() && t[0] == c && rec(&p[1..], &t[1..]),
        }
    }
    rec(&p, &t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard() {
        assert!(wildcard_match("*.conf", "libc.conf"));
        assert!(!wildcard_match("*.conf", "libc.txt"));
        assert!(wildcard_match("a?c", "abc"));
        assert!(wildcard_match("*", "anything"));
    }

    #[test]
    fn include_is_resolved_inside_the_sysroot() {
        let sysroot = std::env::temp_dir().join(format!("ldking-ldconf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&sysroot);
        std::fs::create_dir_all(sysroot.join("etc/ld.so.conf.d")).unwrap();
        std::fs::write(
            sysroot.join("etc/ld.so.conf"),
            "include /etc/ld.so.conf.d/*.conf\n/usr/local/lib\n",
        )
        .unwrap();
        std::fs::write(
            sysroot.join("etc/ld.so.conf.d/vendor.conf"),
            "# vendor\n/opt/vendor/lib64\n",
        )
        .unwrap();

        let dirs = parse_ld_conf(&sysroot, &sysroot.join("etc/ld.so.conf"), 0).unwrap();
        assert!(dirs.contains(&"/opt/vendor/lib64".to_string()), "{dirs:?}");
        assert!(dirs.contains(&"/usr/local/lib".to_string()), "{dirs:?}");
        assert!(
            dirs.iter().all(|d| !d.starts_with("/etc/")),
            "host include leaked: {dirs:?}"
        );

        let _ = std::fs::remove_dir_all(&sysroot);
    }

    #[test]
    fn includedir_keyword_is_not_include() {
        let sysroot = std::env::temp_dir().join(format!("ldking-ldconf2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&sysroot);
        std::fs::create_dir_all(&sysroot).unwrap();
        let conf = sysroot.join("ld.so.conf");
        std::fs::write(&conf, "includedir /opt/x\n").unwrap();
        let dirs = parse_ld_conf(&sysroot, &conf, 0).unwrap();
        assert_eq!(dirs, vec!["/includedir /opt/x".to_string()]);
        let _ = std::fs::remove_dir_all(&sysroot);
    }
}
