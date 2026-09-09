use crate::elfinfo::{ElfInfo, LibcFlavor, default_dirs};
use crate::ldconf::parse_ld_conf;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Search context replicating glibc/musl ld.so lookup rules, executed against
/// a sysroot (the tree the image is built from). The ld.so cache is not
/// parsed: it is derived data, the same set of paths comes from ld.so.conf +
/// default dirs, which we scan directly.
pub struct SearchContext {
    /// Canonical sysroot, e.g. `/`.
    pub sysroot: PathBuf,
    /// LD_LIBRARY_PATH entries (image-space, colon separated input).
    pub ld_library_path: Vec<String>,
    /// Directories from ld.so.conf (image-space).
    pub conf_dirs: Vec<String>,
    /// Bundler heuristic: extra image-space dirs searched after all
    /// standard rules (e.g. the directory of the packed binary).
    pub extra_dirs: Vec<String>,
}

impl SearchContext {
    pub fn new(sysroot: &Path, ld_library_path: Option<&str>) -> Self {
        let sysroot = sysroot
            .canonicalize()
            .unwrap_or_else(|_| sysroot.to_path_buf());
        let conf_dirs = parse_ld_conf(&sysroot.join("etc/ld.so.conf"), 0).unwrap_or_default();
        let mut conf_dirs = conf_dirs;
        if let Ok(rd) = std::fs::read_dir(sysroot.join("etc/ld.so.conf.d")) {
            let mut files: Vec<_> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "conf"))
                .collect();
            files.sort();
            for f in files {
                if let Ok(mut d) = parse_ld_conf(&f, 1) {
                    conf_dirs.append(&mut d);
                }
            }
        }
        // dedupe preserving order
        let mut seen = HashSet::new();
        conf_dirs.retain(|d| seen.insert(d.clone()));

        let llp = ld_library_path
            .map(|s| {
                s.split([':', ';'])
                    .filter(|s| !s.is_empty())
                    .map(make_abs)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        Self {
            sysroot,
            ld_library_path: llp,
            conf_dirs,
            extra_dirs: Vec::new(),
        }
    }

    /// Host path for an image-space path.
    pub fn to_host(&self, image_path: &str) -> PathBuf {
        self.sysroot.join(image_path.trim_start_matches('/'))
    }

    fn dir_has_file(&self, dir: &str, name: &str) -> Option<PathBuf> {
        if dir.is_empty() {
            return None;
        }
        let host = self.to_host(dir).join(name);
        let md = std::fs::metadata(&host).ok()?; // follows symlinks
        if md.is_file() { Some(host) } else { None }
    }

    fn try_path_list(&self, dirs: &[String], name: &str) -> Option<PathBuf> {
        for d in dirs {
            if let Some(p) = self.dir_has_file(d, name) {
                return Some(p);
            }
        }
        None
    }

    fn try_rpath(&self, rpath: &str, origin_dir: &str, name: &str) -> Option<PathBuf> {
        let dirs = expand_path_list(rpath, origin_dir);
        self.try_path_list(&dirs, name)
    }

    /// Resolve one DT_NEEDED entry for requesting object `obj`.
    /// `exec` supplies the executable for glibc DT_RPATH inheritance.
    /// Returns `(image_path, host_path)` of the found file (as addressed by
    /// the search rule, before symlink resolution).
    pub fn resolve(
        &mut self,
        needed: &str,
        obj: &ElfInfo,
        exec: Option<&ElfInfo>,
    ) -> Option<(String, PathBuf)> {
        // DT_NEEDED may itself be a path (linked with -l./x.so or absolute path)
        if needed.contains('/') {
            let host = self.to_host(needed);
            if std::fs::metadata(&host).is_ok_and(|m| m.is_file()) {
                return Some((make_abs(needed), host));
            }
            // fall through: maybe it's a dir-qualified name present in sysroot
        }

        match obj.flavor {
            LibcFlavor::Static => None,
            LibcFlavor::Glibc | LibcFlavor::Uclibc => {
                // 1. DT_RPATH of the requesting object, then the executable's
                //    DT_RPATH (inherited for transitive deps), unless the
                //    respective object carries DT_RUNPATH (which disables RPATH).
                if obj.runpath.is_none() {
                    if let Some(rp) = &obj.rpath
                        && let Some(p) = self.try_rpath(rp, obj.dir(), needed)
                    {
                        return Some((make_abs_image(&p, &self.sysroot), p));
                    }
                    if let Some(e) = exec
                        && !exec_is_same(e, obj)
                        && e.runpath.is_none()
                        && let Some(rp) = &e.rpath
                        && let Some(p) = self.try_rpath(rp, e.dir(), needed)
                    {
                        return Some((make_abs_image(&p, &self.sysroot), p));
                    }
                }
                // 2. LD_LIBRARY_PATH
                if let Some(p) = self.try_path_list(&self.ld_library_path, needed) {
                    return Some((make_abs_image(&p, &self.sysroot), p));
                }
                // 3. DT_RUNPATH of the requesting object (direct deps only)
                if let Some(rp) = &obj.runpath
                    && let Some(p) = self.try_rpath(rp, obj.dir(), needed)
                {
                    return Some((make_abs_image(&p, &self.sysroot), p));
                }
                // 4. ld.so.conf dirs, then compiled-in defaults
                if let Some(p) = self.try_path_list(&self.conf_dirs, needed) {
                    return Some((make_abs_image(&p, &self.sysroot), p));
                }
                let defaults = default_dirs(obj.machine, obj.flavor);
                if let Some(p) = self.try_path_list(&defaults, needed) {
                    return Some((make_abs_image(&p, &self.sysroot), p));
                }
                self.try_path_list(&self.extra_dirs, needed)
                    .map(|p| (make_abs_image(&p, &self.sysroot), p))
            }
            LibcFlavor::Musl => {
                // musl: RPATH, LD_LIBRARY_PATH, RUNPATH, then /lib:/usr/lib
                if let Some(rp) = &obj.rpath
                    && let Some(p) = self.try_rpath(rp, obj.dir(), needed)
                {
                    return Some((make_abs_image(&p, &self.sysroot), p));
                }
                if let Some(p) = self.try_path_list(&self.ld_library_path, needed) {
                    return Some((make_abs_image(&p, &self.sysroot), p));
                }
                if let Some(rp) = &obj.runpath
                    && let Some(p) = self.try_rpath(rp, obj.dir(), needed)
                {
                    return Some((make_abs_image(&p, &self.sysroot), p));
                }
                let defaults = default_dirs(obj.machine, obj.flavor);
                if let Some(p) = self.try_path_list(&defaults, needed) {
                    return Some((make_abs_image(&p, &self.sysroot), p));
                }
                self.try_path_list(&self.extra_dirs, needed)
                    .map(|p| (make_abs_image(&p, &self.sysroot), p))
            }
        }
    }
}

fn exec_is_same(e: &ElfInfo, obj: &ElfInfo) -> bool {
    e.real_path == obj.real_path
}

/// Image-space path for a host path under `sysroot` (returns `/`-absolute).
fn make_abs_image(host: &Path, sysroot: &Path) -> String {
    if let Ok(rel) = host.strip_prefix(sysroot) {
        let rel = rel.to_string_lossy();
        if rel.is_empty() {
            "/".into()
        } else {
            format!("/{rel}")
        }
    } else {
        format!("/{}", host.display())
    }
}

fn make_abs(p: &str) -> String {
    if p.starts_with('/') {
        p.to_string()
    } else {
        format!("/{p}")
    }
}

/// Expand `$ORIGIN`, `${ORIGIN}`, `$LIB`, `${LIB}` and `$PLATFORM` in a
/// colon-separated rpath-style string, given the directory of the referencing
/// object (image-space).
pub fn expand_path_list(spec: &str, origin_dir: &str) -> Vec<String> {
    spec.split(':')
        .filter(|s| !s.is_empty())
        .map(|item| {
            let mut s = item.to_string();
            for tok in ["$ORIGIN", "${ORIGIN}"] {
                s = s.replace(tok, origin_dir);
            }
            // $LIB: /lib64 on 64-bit ABIs; keep simple per glibc tables
            for tok in ["$LIB", "${LIB}"] {
                s = s.replace(tok, "/lib64");
            }
            // $PLATFORM has no portable expansion here; drop the token so the
            // dir at least resolves to the parent
            for tok in ["$PLATFORM", "${PLATFORM}"] {
                s = s.replace(tok, "");
            }
            make_abs(&s)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expand_origin() {
        assert_eq!(
            expand_path_list("$ORIGIN/../lib:${ORIGIN}", "/app/bin"),
            vec!["/app/bin/../lib", "/app/bin"]
        );
        assert_eq!(
            expand_path_list("/lib64:$LIB/x", "/x"),
            vec!["/lib64", "/lib64/x"]
        );
    }
}
