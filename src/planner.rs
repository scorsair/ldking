use crate::elfinfo::ElfInfo;
use crate::resolver::SearchContext;
use anyhow::{Context, Result, bail};
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Binary,
    Lib,
    Interp,
}

#[derive(Debug)]
pub struct PlanItem {
    /// Host canonical source of a regular file; `None` for symlink entries.
    pub src: Option<PathBuf>,
    /// Destination path inside the image (starts with `/`).
    pub dest: String,
    /// Symlink target for symlink entries (verbatim, as in the sysroot).
    pub link_target: Option<String>,
    pub kind: Kind,
}

#[derive(Debug, Clone)]
pub struct ObjectPatch {
    /// Image path of the copied file to patch.
    pub dest: String,
    pub kind: Kind,
    pub new_runpath: Option<String>,
    pub old_runpath: Option<String>,
    /// Patch failure is fatal (explicit user request).
    pub optional: bool,
}

/// Every regular ELF object copied by the plan — used for target-tree
/// resolution simulation, rpath repair and the manifest.
#[derive(Debug, Clone)]
pub struct PlannedObject {
    pub dest: String,
    pub src: PathBuf,
    pub kind: Kind,
    pub machine: u16,
    pub needed: Vec<String>,
    pub rpath: Option<String>,
    pub runpath: Option<String>,
    pub interp: Option<String>,
}

pub struct PackPlan {
    pub items: Vec<PlanItem>,
    pub patches: Vec<ObjectPatch>,
    pub objects: Vec<PlannedObject>,
    pub binaries_dest: Vec<String>,
    pub warnings: Vec<String>,
    /// Highest GLIBC_x.y required by any copied object.
    pub glibc_required: Option<(u32, u32)>,
}

pub struct PackOptions {
    /// Sonames never to copy.
    pub user_excludes: Vec<String>,
    /// Sonames forced to be copied even when excluded.
    pub user_includes: Vec<String>,
    /// Explicit user override: set this RUNPATH on every packed binary.
    pub set_runpath: Option<String>,
}

pub struct BinaryRef {
    /// Canonical host path of the binary.
    pub real_path: PathBuf,
    /// Image path (inside sysroot).
    pub image_path: String,
    /// Image path of the user-specified path (symlink alias), when it differs
    /// from `image_path`: the alias symlink chain is recreated in the output.
    pub alias_image: Option<String>,
}

pub struct FileRef {
    /// Canonical host path of the extra file.
    pub real_path: PathBuf,
    /// Destination path inside the image (`DEST` override or canonical path).
    pub dest: String,
    /// Image path of the user-specified path (symlink alias), when it differs
    /// from `dest`.
    pub alias_image: Option<String>,
}

/// Work item of the closure BFS.
struct QueueEntry {
    real: PathBuf,
    dest: String,
    kind: Kind,
    /// Extra files tolerate non-ELF payloads (plain copy + warning);
    /// binaries fail loudly.
    is_file: bool,
}

pub fn build_plan(
    binaries: &[BinaryRef],
    files: &[FileRef],
    opts: &PackOptions,
    ctx: &mut SearchContext,
) -> Result<PackPlan> {
    let excludes: HashSet<String> = opts.user_excludes.iter().cloned().collect();
    let includes: HashSet<String> = opts.user_includes.iter().cloned().collect();

    let mut plan = PackPlan {
        items: Vec::new(),
        patches: Vec::new(),
        objects: Vec::new(),
        binaries_dest: Vec::new(),
        warnings: Vec::new(),
        glibc_required: None,
    };

    // Destination collisions among explicit destinations are reported but
    // do not abort (first copy wins, later ones overwrite deterministically).
    let mut known_dests: HashSet<String> = HashSet::new();
    for b in binaries {
        known_dests.insert(b.image_path.clone());
    }

    let mut visited: HashSet<PathBuf> = HashSet::new();
    let mut queue: VecDeque<QueueEntry> = VecDeque::new();

    for b in binaries {
        // The user-specified path is a symlink: recreate the whole chain
        // (alias -> ... -> real file) with the final target = dest.
        if let Some(alias) = &b.alias_image {
            enqueue_chain(ctx, alias, &b.real_path, &b.image_path, &mut plan.items)?;
        }
        queue.push_back(QueueEntry {
            real: b.real_path.clone(),
            dest: b.image_path.clone(),
            kind: Kind::Binary,
            is_file: false,
        });
    }
    for f in files {
        if !known_dests.insert(f.dest.clone()) {
            plan.warnings.push(format!(
                "destination `{}` is requested more than once; the earlier copy wins",
                f.dest
            ));
        }
        // The user-specified path is a symlink: recreate the whole chain
        // (alias -> ... -> real file) with the final target = dest.
        if let Some(alias) = &f.alias_image {
            enqueue_chain(ctx, alias, &f.real_path, &f.dest, &mut plan.items)?;
        }
        queue.push_back(QueueEntry {
            real: f.real_path.clone(),
            dest: f.dest.clone(),
            kind: Kind::Lib,
            is_file: true,
        });
    }

    while let Some(e) = queue.pop_front() {
        // The copied file lands at `dest` no matter what: push the item even
        // when the real path was already closed elsewhere (e.g. an explicit
        // --file DEST colliding with a closure member).
        plan.items.push(PlanItem {
            src: Some(e.real.clone()),
            dest: e.dest.clone(),
            link_target: None,
            kind: e.kind,
        });
        if !visited.insert(e.real.clone()) {
            continue;
        }

        let info = match ElfInfo::load(&e.real, e.dest.clone()) {
            Ok(info) => info,
            Err(err) => {
                if e.is_file {
                    plan.warnings.push(format!(
                        "`{}` copied as a plain file (not an ELF object: {err:#})",
                        e.dest
                    ));
                    continue;
                }
                return Err(err).with_context(|| format!("analyse {}", e.dest));
            }
        };

        if let Some((mj, mn)) = info.glibc_max() {
            plan.glibc_required = Some(match plan.glibc_required {
                Some((m, n)) if (m, n) >= (mj, mn) => (m, n),
                _ => (mj, mn),
            });
        }

        // Bundler heuristic: the object's own directory participates in the
        // search for its dependencies.
        ctx.extra_dirs = vec![info.dir().to_string()];

        let dest = e.dest.clone();

        // Explicit user override: set RUNPATH on every dynamically linked
        // binary. Static executables have no loader: patching them would only
        // fail (no dynamic section) or produce a useless value.
        if e.kind == Kind::Binary
            && info.interp.is_some()
            && let Some(rp) = &opts.set_runpath
        {
            plan.patches.push(ObjectPatch {
                dest: dest.clone(),
                kind: e.kind,
                new_runpath: Some(rp.clone()),
                old_runpath: info.runpath.clone().or(info.rpath.clone()),
                optional: false,
            });
        }

        // The interpreter is part of the closure: copy the file the
        // executable references via PT_INTERP (plus its symlink chain).
        if e.kind == Kind::Binary {
            plan.binaries_dest.push(dest.clone());
            if let Some(interp) = info.interp.clone() {
                let host_interp = ctx.to_host(&interp);
                if host_interp.is_file() {
                    let real_interp = host_interp
                        .canonicalize()
                        .with_context(|| format!("canonicalise {interp}"))?;
                    let real_image = image_of(&real_interp, &ctx.sysroot)?;
                    enqueue_chain(ctx, &interp, &host_interp, &real_image, &mut plan.items)?;
                    queue.push_back(QueueEntry {
                        real: real_interp,
                        dest: real_image,
                        kind: Kind::Interp,
                        is_file: false,
                    });
                } else {
                    plan.warnings
                        .push(format!("interpreter {interp} not found in sysroot"));
                }
            }
        }

        plan.objects.push(PlannedObject {
            dest: dest.clone(),
            src: e.real.clone(),
            kind: e.kind,
            machine: info.machine,
            needed: info.needed.clone(),
            rpath: info.rpath.clone(),
            runpath: info.runpath.clone(),
            interp: info.interp.clone(),
        });

        let exec = if e.kind == Kind::Binary {
            Some(info.clone())
        } else {
            None
        };

        for needed in &info.needed {
            if excludes.contains(needed) && !includes.contains(needed) {
                continue;
            }
            match ctx.resolve(needed, &info, exec.as_ref()) {
                None => plan
                    .warnings
                    .push(format!("cannot resolve `{needed}` (required by {dest})")),
                Some((cand_image, host)) => {
                    let real_dep = host
                        .canonicalize()
                        .with_context(|| format!("canonicalise {}", host.display()))?;
                    let real_image = image_of(&real_dep, &ctx.sysroot)?;
                    enqueue_chain(ctx, &cand_image, &host, &real_image, &mut plan.items)?;
                    queue.push_back(QueueEntry {
                        real: real_dep,
                        dest: real_image,
                        kind: Kind::Lib,
                        is_file: false,
                    });
                }
            }
        }
    }

    // Deduplicate plan items by destination (the same soname may be
    // requested by several objects, recording identical symlink entries).
    let mut seen_dests: HashSet<String> = HashSet::new();
    plan.items.retain(|it| seen_dests.insert(it.dest.clone()));

    // Drop patch entries for objects that were deduplicated away.
    let copied: HashSet<&String> = plan.items.iter().map(|it| &it.dest).collect();
    plan.patches.retain(|p| copied.contains(&p.dest));
    plan.objects.retain(|o| copied.contains(&o.dest));

    Ok(plan)
}

/// Record symlink-chain items from `cand_image` (image path as addressed by
/// the search rule or the user-specified alias) down to the real file; the
/// real file itself is copied by the caller at `target_dest`.
///
/// Two phases are needed because distributions disagree on the layout:
///
/// * **Directory symlinks** (`/lib64 -> usr/lib64`, `/lib -> usr/lib` on
///   RHEL/Oracle Linux/Fedora, also Debian merged-usr) are canonicalised
///   component by component and recreated as directory links pointing at the
///   canonical image directory. Without this a PT_INTERP such as
///   `/lib64/ld-linux-x86-64.so.2` would have no path in the assembled tree.
/// * **File symlinks** (soname aliases) are recreated with their target
///   rewritten to `target_dest` (the canonical image path of the real file,
///   or an explicit `--file DEST`): relative targets through indirect
///   symlinks would not resolve inside the mirrored tree.
fn enqueue_chain(
    ctx: &SearchContext,
    cand_image: &str,
    host_cand: &Path,
    target_dest: &str,
    items: &mut Vec<PlanItem>,
) -> Result<()> {
    let real = host_cand
        .canonicalize()
        .with_context(|| format!("canonicalise {}", host_cand.display()))?;
    let real_image = image_of(&real, &ctx.sysroot)?;

    let split = match cand_image.rfind('/') {
        Some(0) => ("/".to_string(), &cand_image[1..]),
        Some(i) => (cand_image[..i].to_string(), &cand_image[i + 1..]),
        None => ("/".to_string(), cand_image),
    };
    let (dir_part, base_name) = split;

    // Phase A: walk the directory prefix component by component, recreating
    // every directory symlink at its original path.
    let mut resolved_dir = String::from("/");
    for comp in dir_part.split('/') {
        if comp.is_empty() {
            continue;
        }
        let cur = if resolved_dir == "/" {
            format!("/{comp}")
        } else {
            format!("{resolved_dir}/{comp}")
        };
        let host_cur = ctx.to_host(&cur);
        match std::fs::read_link(&host_cur) {
            Ok(_) => {
                let dir_real = host_cur
                    .canonicalize()
                    .with_context(|| format!("canonicalise {}", host_cur.display()))?;
                let dir_real_image = image_of(&dir_real, &ctx.sysroot)?;
                items.push(PlanItem {
                    src: None,
                    dest: cur.clone(),
                    link_target: Some(dir_real_image.clone()),
                    kind: Kind::Lib,
                });
                resolved_dir = dir_real_image;
            }
            Err(_) => resolved_dir = cur,
        }
    }

    // Phase B: follow the file-level symlink chain down to the real file.
    let mut cur = if resolved_dir == "/" {
        format!("/{base_name}")
    } else {
        format!("{resolved_dir}/{base_name}")
    };
    let mut guard = 0;
    while cur != real_image {
        guard += 1;
        if guard > 32 {
            bail!("symlink chain too long at {cur}");
        }
        let host_cur = ctx.to_host(&cur);
        let target = match std::fs::read_link(&host_cur) {
            Ok(t) => t,
            Err(_) => break,
        };
        items.push(PlanItem {
            src: None,
            dest: cur.clone(),
            link_target: Some(target_dest.to_string()),
            kind: Kind::Lib,
        });
        // step lexically through the original chain to enumerate links
        cur = if target.is_absolute() {
            normalize_lexical(&target.to_string_lossy())
        } else {
            let parent = match cur.rfind('/') {
                Some(0) => "/".to_string(),
                Some(i) => cur[..i].to_string(),
                None => "/".to_string(),
            };
            normalize_lexical(&format!("{}/{}", parent, target.to_string_lossy()))
        };
    }
    Ok(())
}

/// Lexically resolve `.` and `..` in an absolute path.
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

#[cfg(test)]
mod tests {
    use super::normalize_dest;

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
}
