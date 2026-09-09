use crate::planner::PlanItem;
use anyhow::{Context, Result, bail};
use std::fs;
use std::path::Path;

/// Materialise the plan into `root`. The directory may be missing or already
/// contain files: packing is a deterministic, idempotent merge — only the
/// planned paths are (over)written, nothing is wiped.
pub fn materialize(root: &Path, items: &[PlanItem]) -> Result<()> {
    fs::create_dir_all(root).with_context(|| format!("create {}", root.display()))?;

    for item in items {
        let dest = root.join(item.dest.trim_start_matches('/'));
        let parent = dest
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| root.to_path_buf());
        fs::create_dir_all(&parent).with_context(|| format!("create {}", parent.display()))?;
        match (&item.src, &item.link_target) {
            (Some(src), _) => {
                // Never copy through a pre-existing symlink at dest.
                if dest
                    .symlink_metadata()
                    .is_ok_and(|m| m.file_type().is_symlink())
                {
                    fs::remove_file(&dest)?;
                }
                fs::copy(src, &dest)
                    .with_context(|| format!("copy {} -> {}", src.display(), dest.display()))?;
            }
            (None, Some(target)) => {
                if dest.symlink_metadata().is_ok() {
                    fs::remove_file(&dest)?;
                }
                // Rewrite absolute image-space targets as relative paths:
                // the link then always resolves inside the tree, regardless
                // of host directory overlays (out is not a chroot).
                let to = root.join(target.trim_start_matches('/'));
                let rel = dest
                    .parent()
                    .map(|p| relative_to(p, &to))
                    .unwrap_or_else(|| target.clone());
                std::os::unix::fs::symlink(&rel, &dest)
                    .with_context(|| format!("symlink {} -> {}", dest.display(), rel))?;
            }
            (None, None) => bail!("plan item {} has neither source nor link target", item.dest),
        }
    }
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
