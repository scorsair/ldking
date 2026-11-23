//! Path arithmetic shared by planning, resolution, verification and copying.

use anyhow::{Result, bail};
use std::path::{Component, Path};

/// Collapse `.`/`..`/duplicate slashes lexically and return an absolute image
/// path. Unlike [`normalize_dest`] this never fails: `..` above `/` is dropped.
pub fn normalize_lexical(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for comp in path.split('/') {
        match comp {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            c => parts.push(c),
        }
    }
    format!("/{}", parts.join("/"))
}

/// Normalize a user-supplied destination into an image path and refuse
/// anything that would escape the output root. Relative paths are interpreted
/// as image paths (`opt/x` -> `/opt/x`), `.` components are dropped and `..`
/// is only allowed when it stays inside the tree.
pub fn normalize_dest(dest: &str) -> Result<String> {
    if dest.is_empty() {
        bail!("destination must not be empty");
    }
    let mut parts: Vec<&str> = Vec::new();
    for comp in dest.split('/') {
        match comp {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    bail!("destination `{dest}` escapes the output directory");
                }
            }
            c => parts.push(c),
        }
    }
    if parts.is_empty() {
        bail!("destination `{dest}` resolves to the output directory itself");
    }
    Ok(format!("/{}", parts.join("/")))
}

/// Image-space path of a host path that must live under `sysroot`.
pub fn image_of(real: &Path, sysroot: &Path) -> Result<String> {
    match real.strip_prefix(sysroot) {
        Ok(rel) => {
            let rel = rel.to_string_lossy();
            if rel.is_empty() {
                Ok("/".into())
            } else {
                Ok(format!("/{rel}"))
            }
        }
        Err(_) => bail!(
            "path {} is outside sysroot {}",
            real.display(),
            sysroot.display()
        ),
    }
}

/// Image-space path for a host path under `sysroot`; unlike [`image_of`] an
/// outside path is still prefixed with `/` instead of failing (used for
/// search candidates, which are validated afterwards).
pub fn image_of_lenient(host: &Path, sysroot: &Path) -> String {
    match host.strip_prefix(sysroot) {
        Ok(rel) => {
            let rel = rel.to_string_lossy();
            if rel.is_empty() {
                "/".into()
            } else {
                format!("/{rel}")
            }
        }
        Err(_) => format!("/{}", host.display()),
    }
}

/// Make a path absolute in image space (`lib` -> `/lib`, `/lib` unchanged).
pub fn make_abs(p: &str) -> String {
    if p.starts_with('/') {
        p.to_string()
    } else {
        format!("/{p}")
    }
}

/// Directory component of an image path (`/usr/lib/x.so` -> `/usr/lib`).
pub fn dir_of(image: &str) -> &str {
    match image.rfind('/') {
        Some(0) => "/",
        Some(i) => &image[..i],
        None => "/",
    }
}

/// Relative path from `from_dir` to `to` (both absolute), e.g.
/// (`/out/lib64`, `/out/usr/lib/x.so`) -> `../usr/lib/x.so`.
pub fn relative_to(from_dir: &Path, to: &Path) -> String {
    let fc: Vec<Component> = from_dir.components().collect();
    let tc: Vec<Component> = to.components().collect();
    let mut i = 0;
    while i < fc.len() && i < tc.len() && fc[i] == tc[i] {
        i += 1;
    }
    let mut parts: Vec<String> = Vec::new();
    for _ in i..fc.len() {
        parts.push("..".into());
    }
    for comp in &tc[i..] {
        parts.push(comp.as_os_str().to_string_lossy().into_owned());
    }
    if parts.is_empty() {
        ".".into()
    } else {
        parts.join("/")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_safe_destinations() {
        assert_eq!(normalize_dest("/opt/app/conf").unwrap(), "/opt/app/conf");
        assert_eq!(normalize_dest("opt/app/conf").unwrap(), "/opt/app/conf");
        assert_eq!(normalize_dest("/opt/./app//conf").unwrap(), "/opt/app/conf");
        assert_eq!(normalize_dest("/opt/app/../conf").unwrap(), "/opt/conf");
        assert_eq!(normalize_dest("/a/b/../../c").unwrap(), "/c");
    }

    #[test]
    fn rejects_escaping_destinations() {
        for bad in ["", "/", "/..", "../../x", "/a/../../x", "a/../../../x"] {
            assert!(
                normalize_dest(bad).is_err(),
                "destination {bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn lexical_normalization_keeps_absolute_paths() {
        assert_eq!(normalize_lexical("/a/./b//c/../d"), "/a/b/d");
        assert_eq!(normalize_lexical("a/b"), "/a/b");
        assert_eq!(normalize_lexical("../../a"), "/a");
    }

    #[test]
    fn dir_and_relative_paths() {
        assert_eq!(dir_of("/usr/lib/x.so"), "/usr/lib");
        assert_eq!(dir_of("/x"), "/");
        assert_eq!(
            relative_to(Path::new("/out/lib64"), Path::new("/out/usr/lib/x.so")),
            "../usr/lib/x.so"
        );
        assert_eq!(relative_to(Path::new("/out/a"), Path::new("/out/a/b")), "b");
    }
}
