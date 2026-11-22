use crate::planner::PlanItem;
use anyhow::{Context, Result, bail};
use std::fs;
use std::path::Path;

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

fn create_link(root: &Path, item: &PlanItem) -> Result<()> {
    let dest = root.join(item.dest.trim_start_matches('/'));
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
    // (out is not a chroot).
    let to = root.join(target.trim_start_matches('/'));
    let rel = dest
        .parent()
        .map(|p| relative_to(p, &to))
        .unwrap_or_else(|| target.clone());
    std::os::unix::fs::symlink(&rel, &dest)
        .with_context(|| format!("symlink {} -> {}", dest.display(), rel))?;
    Ok(())
}

fn create_file(root: &Path, item: &PlanItem) -> Result<()> {
    let dest = root.join(item.dest.trim_start_matches('/'));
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
fn relative_to(from_dir: &Path, to: &Path) -> String {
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
