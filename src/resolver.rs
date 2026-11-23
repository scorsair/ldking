use crate::elfinfo::{ElfInfo, LibcFlavor, default_dirs};
use crate::ldconf::parse_ld_conf;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// One `ldconfig -p` line: `libfoo.so.1 (libc6,x86-64) => /path/libfoo.so.1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheEntry {
    pub soname: String,
    /// ABI tag from the parentheses, e.g. `x86-64` (None for untagged lines).
    pub abi: Option<String>,
    pub path: String,
}

/// Search context replicating glibc/musl ld.so lookup rules, executed against
/// a sysroot (the tree the image is built from).
///
/// The binary `/etc/ld.so.cache` format is intentionally not parsed (it is an
/// implementation detail and has changed between glibc releases). Instead the
/// cache is queried through the stable text interface of `ldconfig -p`, which
/// covers libraries reachable only via the cache (e.g. `/usr/local/lib64`
/// paths registered by `ldconfig` after a `make install`).
pub struct SearchContext {
    /// Canonical sysroot, e.g. `/`.
    pub sysroot: PathBuf,
    /// LD_LIBRARY_PATH entries (image-space, colon separated input).
    pub ld_library_path: Vec<String>,
    /// Directories from ld.so.conf (image-space).
    pub conf_dirs: Vec<String>,
    /// Entries reported by `ldconfig -p`.
    pub ld_cache: Vec<CacheEntry>,
    /// Bundler heuristic: extra image-space dirs searched after all
    /// standard rules (e.g. the directory of the packed binary).
    pub extra_dirs: Vec<String>,
    /// Last-resort filesystem search for the soname (enabled for `pack`).
    pub deep_search: bool,
    /// Image-space directories excluded from the deep search (e.g. --out).
    pub deep_search_skip: Vec<String>,
    /// Diagnostics produced by fallback resolutions.
    pub notes: Vec<String>,
    /// Cache of deep-search results: soname -> image path.
    deep_cache: std::collections::HashMap<String, Option<String>>,
}

impl SearchContext {
    /// `use_env` controls whether `LD_LIBRARY_PATH` from the process
    /// environment participates (the explicit `ld_library_path` always wins).
    pub fn new(sysroot: &Path, ld_library_path: Option<&str>, use_env: bool) -> Self {
        let sysroot = sysroot
            .canonicalize()
            .unwrap_or_else(|_| sysroot.to_path_buf());
        let mut conf_dirs =
            parse_ld_conf(&sysroot, &sysroot.join("etc/ld.so.conf"), 0).unwrap_or_default();
        // dedupe preserving order
        let mut seen = HashSet::new();
        conf_dirs.retain(|d| seen.insert(d.clone()));

        // ld.so honours LD_LIBRARY_PATH; so do we unless the user overrides it.
        let env_llp = std::env::var("LD_LIBRARY_PATH").ok();
        let llp_source = ld_library_path
            .map(|s| s.to_string())
            .or_else(|| if use_env { env_llp.clone() } else { None });
        let llp = llp_source
            .map(|s| {
                s.split([':', ';'])
                    .filter(|s| !s.is_empty())
                    .map(make_abs)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        let ld_cache = load_ldconfig_cache(&sysroot);

        let mut ctx = Self {
            sysroot,
            ld_library_path: llp,
            conf_dirs,
            ld_cache,
            extra_dirs: Vec::new(),
            deep_search: false,
            deep_search_skip: Vec::new(),
            notes: Vec::new(),
            deep_cache: std::collections::HashMap::new(),
        };
        if ld_library_path.is_none()
            && use_env
            && let Some(v) = env_llp
            && !v.is_empty()
        {
            ctx.notes.push(format!(
                "using LD_LIBRARY_PATH from the environment: {v} \
                 (pass --no-env for reproducible resolution)"
            ));
        }
        ctx
    }

    /// Enable/disable the last-resort filesystem search for sonames.
    pub fn with_deep_search(mut self, enabled: bool) -> Self {
        self.deep_search = enabled;
        self
    }

    /// Skip an image-space directory during the deep search (the output tree).
    pub fn skip_deep_search_dir(&mut self, image_path: &str) {
        if image_path != "/" {
            self.deep_search_skip.push(image_path.to_string());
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

    /// Look the soname up in the ld.so cache (`ldconfig -p`), filtering by the
    /// requesting object's architecture when the cache tags the ABI.
    fn try_cache(&self, name: &str, machine: u16) -> Option<PathBuf> {
        let expected = abi_token(machine);
        for e in &self.ld_cache {
            if e.soname != name {
                continue;
            }
            if let Some(abi) = &e.abi
                && is_arch_token(abi)
                && let Some(expected) = expected
                && !abi.eq_ignore_ascii_case(expected)
            {
                continue;
            }
            let host = self.to_host(&e.path);
            if std::fs::metadata(&host).is_ok_and(|m| m.is_file()) {
                return Some(host);
            }
        }
        None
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
                // 4. ld.so.cache, then ld.so.conf dirs, then defaults
                if let Some(p) = self.try_cache(needed, obj.machine) {
                    return Some((make_abs_image(&p, &self.sysroot), p));
                }
                if let Some(p) = self.try_path_list(&self.conf_dirs, needed) {
                    return Some((make_abs_image(&p, &self.sysroot), p));
                }
                let defaults = default_dirs(obj.machine, obj.flavor);
                if let Some(p) = self.try_path_list(&defaults, needed) {
                    return Some((make_abs_image(&p, &self.sysroot), p));
                }
                if let Some(p) = self.try_path_list(&self.extra_dirs, needed) {
                    return Some((make_abs_image(&p, &self.sysroot), p));
                }
                self.deep_search(needed, obj.machine)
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
                if let Some(p) = self.try_path_list(&self.extra_dirs, needed) {
                    return Some((make_abs_image(&p, &self.sysroot), p));
                }
                self.deep_search(needed, obj.machine)
                    .map(|p| (make_abs_image(&p, &self.sysroot), p))
            }
        }
    }

    /// Last-resort search: walk the sysroot looking for a file named exactly
    /// like the soname, validate it (ELF machine + DT_SONAME) and pick the
    /// best candidate by a deterministic preference order. Records a note so
    /// pack can surface how the dependency was found.
    fn deep_search(&mut self, name: &str, machine: u16) -> Option<PathBuf> {
        if !self.deep_search || name.contains('/') {
            return None;
        }
        if let Some(cached) = self.deep_cache.get(name) {
            return cached.as_ref().map(|img| self.to_host(img));
        }

        let mut candidates = walk_for_name(
            &self.sysroot,
            name,
            &self.deep_search_skip,
            &mut 400_000usize,
        );
        candidates.sort_by(|a, b| {
            (preference(a), a.matches('/').count(), a).cmp(&(
                preference(b),
                b.matches('/').count(),
                b,
            ))
        });

        let chosen = candidates.into_iter().find(|img| {
            let host = self.to_host(img);
            std::fs::metadata(&host).is_ok_and(|m| m.is_file())
                && validate_candidate(&host, name, machine)
        });
        if let Some(img) = &chosen {
            self.notes.push(format!(
                "`{name}` was not found by ld.so rules; using {img} (deep filesystem search)"
            ));
        }
        self.deep_cache.insert(name.to_string(), chosen.clone());
        chosen.map(|img| self.to_host(&img))
    }
}

/// Deterministic directory preference for deep-search candidates.
fn preference(path: &str) -> u8 {
    const PREFIXES: [&str; 10] = [
        "/usr/lib64/",
        "/usr/lib/",
        "/lib64/",
        "/lib/",
        "/usr/local/lib64/",
        "/usr/local/lib/",
        "/usr/local/libexec/",
        "/opt/",
        "/usr/libexec/",
        "/usr/share/",
    ];
    PREFIXES
        .iter()
        .position(|p| path.starts_with(p))
        .map(|i| i as u8)
        .unwrap_or(20)
}

/// Recursively collect image paths named `name` under `sysroot`, skipping
/// kernel pseudo-filesystems and the output tree. `budget` bounds the number
/// of visited directory entries.
fn walk_for_name(
    sysroot: &Path,
    name: &str,
    skip_image_dirs: &[String],
    budget: &mut usize,
) -> Vec<String> {
    use std::collections::VecDeque;
    let mut found = Vec::new();
    let mut queue: VecDeque<(std::path::PathBuf, String)> =
        VecDeque::from([(sysroot.to_path_buf(), "/".to_string())]);
    let pseudo = ["proc", "sys", "dev", "run"];

    while let Some((host_dir, image_dir)) = queue.pop_front() {
        if *budget == 0 {
            break;
        }
        let Ok(rd) = std::fs::read_dir(&host_dir) else {
            continue;
        };
        for entry in rd.flatten() {
            if *budget == 0 {
                break;
            }
            *budget -= 1;
            let fname = entry.file_name().to_string_lossy().into_owned();
            let child_image = if image_dir == "/" {
                format!("/{fname}")
            } else {
                format!("{image_dir}/{fname}")
            };
            // never descend into virtual filesystems, the output tree, or
            // copies of ourselves
            if image_dir == "/" && pseudo.contains(&fname.as_str()) {
                continue;
            }
            if skip_image_dirs.iter().any(|s| s == &child_image) {
                continue;
            }
            match entry.file_type() {
                Ok(t) if t.is_dir() => queue.push_back((entry.path(), child_image)),
                _ => {
                    if fname == name {
                        found.push(child_image);
                        if found.len() >= 64 {
                            *budget = 0;
                            break;
                        }
                    }
                }
            }
        }
    }
    found
}

/// A deep-search candidate must be a compatible ELF object and, when it
/// declares a soname, that soname must match the requested one.
fn validate_candidate(host: &Path, name: &str, machine: u16) -> bool {
    let Ok(bytes) = std::fs::read(host) else {
        return false;
    };
    let Ok(elf) = goblin::elf::Elf::parse(&bytes) else {
        return false;
    };
    if elf.header.e_machine != machine {
        return false;
    }
    match elf.soname {
        Some(soname) => soname == name,
        None => true,
    }
}

/// Run `ldconfig -p` (or `-C <sysroot>/etc/ld.so.cache` for a custom sysroot)
/// and parse its text output. Failures are not fatal: without a cache the
/// resolver simply falls back to the file-based rules.
fn load_ldconfig_cache(sysroot: &Path) -> Vec<CacheEntry> {
    let is_live_root = sysroot == Path::new("/");
    let output = if is_live_root {
        std::process::Command::new("ldconfig").arg("-p").output()
    } else {
        let cache = sysroot.join("etc/ld.so.cache");
        if !cache.is_file() {
            return Vec::new();
        }
        std::process::Command::new("ldconfig")
            .args(["-p", "-C"])
            .arg(&cache)
            .output()
    };
    match output {
        Ok(o) if o.status.success() => parse_ldconfig_output(&String::from_utf8_lossy(&o.stdout)),
        _ => Vec::new(),
    }
}

/// Parse the output of `ldconfig -p`:
///
/// ```text
/// 175 libs found in cache `/etc/ld.so.cache`
///         libradcli.so.10 (libc6,x86-64) => /usr/local/lib64/libradcli.so.10
/// ```
pub fn parse_ldconfig_output(text: &str) -> Vec<CacheEntry> {
    let mut out = Vec::new();
    for line in text.lines() {
        let Some((left, path)) = line.split_once("=>") else {
            continue;
        };
        let path = path.trim();
        if path.is_empty() {
            continue;
        }
        let left = left.trim();
        let (soname, abi) = match left.split_once('(') {
            Some((name, rest)) => {
                let abi = rest.trim_end().trim_end_matches(')').to_string();
                let abi = abi.rsplit(',').next().map(|s| s.trim().to_string());
                (name.trim(), abi)
            }
            None => (left, None),
        };
        if soname.is_empty() {
            continue;
        }
        out.push(CacheEntry {
            soname: soname.to_string(),
            abi,
            path: make_abs(path),
        });
    }
    out
}

/// `ldconfig -p` ABI token for an e_machine value (only the common ones; an
/// unknown machine yields None, which disables ABI filtering).
fn abi_token(machine: u16) -> Option<&'static str> {
    match machine {
        3 => Some("i386"),
        62 => Some("x86-64"),
        183 => Some("aarch64"),
        40 => Some("arm"),
        243 => Some("riscv64"),
        _ => None,
    }
}

/// Legacy cache entries are tagged just `(libc6)`; only actual architecture
/// tokens must take part in ABI filtering.
fn is_arch_token(token: &str) -> bool {
    matches!(
        token.to_ascii_lowercase().as_str(),
        "x86-64" | "i386" | "aarch64" | "arm" | "riscv64" | "ppc64" | "ppc64le" | "s390x"
    )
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

    #[test]
    fn parse_ldconfig() {
        let text = "\
175 libs found in cache `/etc/ld.so.cache`
\tlibradcli.so.10 (libc6,x86-64) => /usr/local/lib64/libradcli.so.10
\tlibz.so.1 (libc6,x86-64) => /lib/x86_64-linux-gnu/libz.so.1
\tlibc.so.6 (libc6) => /lib/x86_64-linux-gnu/libc.so.6
\tgarbage line without arrow
";
        let entries = parse_ldconfig_output(text);
        assert_eq!(entries.len(), 3);
        assert_eq!(
            entries[0],
            CacheEntry {
                soname: "libradcli.so.10".into(),
                abi: Some("x86-64".into()),
                path: "/usr/local/lib64/libradcli.so.10".into(),
            }
        );
        assert_eq!(entries[2].soname, "libc.so.6");
        assert_eq!(entries[2].abi.as_deref(), Some("libc6"));
        assert_eq!(entries[2].path, "/lib/x86_64-linux-gnu/libc.so.6");
        assert!(!is_arch_token("libc6"));
        assert!(is_arch_token("x86-64"));
    }

    /// The live root cache is loaded through `ldconfig -p` when available.
    #[test]
    fn host_cache_is_loaded() {
        let Ok(out) = std::process::Command::new("ldconfig").arg("-p").output() else {
            eprintln!("skipping: no ldconfig");
            return;
        };
        if !out.status.success() {
            eprintln!("skipping: ldconfig -p failed");
            return;
        }
        let ctx = SearchContext::new(Path::new("/"), None, true);
        assert!(!ctx.ld_cache.is_empty(), "ldconfig cache should be parsed");
        assert!(
            ctx.ld_cache.iter().any(|e| e.soname == "libc.so.6"),
            "libc.so.6 must be present in the cache"
        );
    }
}
