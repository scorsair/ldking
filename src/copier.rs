use crate::planner::PlanItem;
use anyhow::{Context, Result, bail};
use std::fs;
use std::path::{Path, PathBuf};

/// Materialise the plan into `root`. The directory may be missing or already
/// contain files: packing is a deterministic, idempotent merge — only the
/// planned paths are (over)written, nothing is wiped.
///
/// Symlinks are created first (shallow paths first), then regular files, so
/// directory symlinks such as `/lib64 -> usr/lib64` exist before any file is
/// placed beneath them.
pub fn materialize(root: &Path, items: &[PlanItem]) -> Result<()> {
    fs::create_dir_all(root).with_context(|| format!("create {}", root.display()))?;

    let mut links: Vec<&PlanItem> = items.iter().filter(|i| i.link_target.is_some()).collect();
    links.sort_by_key(|i| i.dest.matches('/').count());
    for item in links {
        create_link(root, item)?;
    }

    for item in items.iter().filter(|i| i.src.is_some()) {
        create_file(root, item)?;
    }
    Ok(())
}

/// Map an image path to a host path, refusing `..` components as a last line
/// of defence: plan destinations are normalized earlier, but nothing that
/// escapes the output root may ever be written.
fn host_dest(root: &Path, dest: &str) -> Result<std::path::PathBuf> {
    use std::path::Component;
    let mut rel = std::path::PathBuf::new();
    for comp in std::path::Path::new(dest.trim_start_matches('/')).components() {
        match comp {
            Component::Normal(c) => rel.push(c),
            Component::CurDir => {}
            Component::ParentDir => {
                bail!("destination `{dest}` escapes the output directory")
            }
            Component::RootDir | Component::Prefix(_) => {}
        }
    }
    if rel.as_os_str().is_empty() {
        bail!("destination `{dest}` resolves to the output directory itself");
    }
    Ok(root.join(rel))
}

fn create_link(root: &Path, item: &PlanItem) -> Result<()> {
    let dest = host_dest(root, &item.dest)?;
    let parent = dest
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| root.to_path_buf());
    fs::create_dir_all(&parent).with_context(|| format!("create {}", parent.display()))?;

    let target = match &item.link_target {
        Some(t) => t,
        None => bail!("plan item {} has no link target", item.dest),
    };

    if let Ok(md) = dest.symlink_metadata() {
        if md.file_type().is_symlink() || md.is_file() {
            fs::remove_file(&dest)?;
        } else if md.is_dir() {
            // A previous run (or the user) created a real directory here.
            // Replacing it would drop its contents; keep the directory and
            // let callers notice through the warning.
            eprintln!(
                "warning: {} exists as a directory; not replacing it with a symlink \
                 (remove the output directory for a clean layout)",
                dest.display()
            );
            return Ok(());
        }
    }

    // Rewrite absolute image-space targets as relative paths: the link then
    // always resolves inside the tree, regardless of host directory overlays
    // (out is not a chroot). The relative path must be computed from the
    // *physical* parent directory, because `dest` may be reached through a
    // directory symlink (e.g. /lib64 -> usr/lib64); the target may not exist
    // yet (files are copied after links), so its path is resolved physically
    // as far as it exists.
    let physical_parent = parent.canonicalize().unwrap_or_else(|_| parent.clone());
    let target_host = root.join(target.trim_start_matches('/'));
    let physical_target = physical_path(&target_host);
    let rel = relative_to(&physical_parent, &physical_target);
    std::os::unix::fs::symlink(&rel, &dest)
        .with_context(|| format!("symlink {} -> {}", dest.display(), rel))?;
    Ok(())
}

/// Resolve `path` physically as far as it exists (deepest existing ancestor is
/// canonicalised, the remaining components are appended lexically). Used to
/// compute correct relative symlink targets for files that are not copied yet.
pub(crate) fn physical_path(path: &Path) -> PathBuf {
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = path.to_path_buf();
    loop {
        if let Ok(real) = cur.canonicalize() {
            let mut p = real;
            for comp in suffix.iter().rev() {
                p.push(comp);
            }
            return p;
        }
        match (cur.file_name(), cur.parent()) {
            (Some(name), Some(parent)) => {
                suffix.push(name.to_os_string());
                cur = parent.to_path_buf();
            }
            _ => return path.to_path_buf(),
        }
    }
}

fn create_file(root: &Path, item: &PlanItem) -> Result<()> {
    let dest = host_dest(root, &item.dest)?;
    let parent = dest
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| root.to_path_buf());
    fs::create_dir_all(&parent).with_context(|| format!("create {}", parent.display()))?;

    let src = match &item.src {
        Some(s) => s,
        None => bail!("plan item {} has no source", item.dest),
    };
    // Never copy through a pre-existing symlink at dest.
    if dest
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
    {
        fs::remove_file(&dest)?;
    }
    fs::copy(src, &dest)
        .with_context(|| format!("copy {} -> {}", src.display(), dest.display()))?;
    Ok(())
}

/// Relative path from `from_dir` to `to` (both absolute), e.g.
/// (`/out/lib64`, `/out/usr/lib/x.so`) -> `../usr/lib/x.so`.
pub(crate) fn relative_to(from_dir: &Path, to: &Path) -> String {
    use std::path::Component;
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
