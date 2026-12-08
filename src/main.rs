mod brace;
mod copier;
mod elfinfo;
mod ldconf;
mod patcher;
mod paths;
mod planner;
mod resolver;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use planner::{Kind, PackOptions};
use resolver::SearchContext;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};

/// Exit codes: clap uses 2 for parse errors; keep user-input errors and
/// verification failures distinguishable from generic runtime failures.
const EXIT_USAGE: i32 = 2;
const EXIT_VERIFY: i32 = 3;

#[derive(Debug)]
struct ExitCode {
    code: i32,
    message: String,
}

impl std::fmt::Display for ExitCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ExitCode {}

fn coded(code: i32, msg: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(ExitCode {
        code,
        message: msg.into(),
    })
}

macro_rules! usage_bail {
    ($($arg:tt)*) => {
        return Err(coded(EXIT_USAGE, format!($($arg)*)))
    };
}

macro_rules! say {
    ($quiet:expr, $($arg:tt)*) => {
        if !$quiet {
            println!($($arg)*);
        }
    };
}

macro_rules! verify_bail {
    ($($arg:tt)*) => {
        return Err(coded(EXIT_VERIFY, format!($($arg)*)))
    };
}

#[derive(Parser)]
#[command(
    name = "ldking",
    version,
    about = "Copy an ELF binary with its full dependency closure into a target directory (lddtree-style), repairing rpath when needed. Designed to run inside Docker."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show ELF metadata: interpreter, arch, DT_NEEDED, R[UN]PATH, glibc requirements
    Show {
        /// ELF file to inspect
        path: PathBuf,
        /// Tree root the paths are resolved against
        #[arg(long, default_value = "/", value_name = "DIR")]
        sysroot: PathBuf,
    },
    /// Print the recursive dependency tree
    Tree {
        /// ELF file to analyse
        path: PathBuf,
        /// Tree root the paths are resolved against
        #[arg(long, default_value = "/", value_name = "DIR")]
        sysroot: PathBuf,
        /// Colon-separated extra library search dirs (like LD_LIBRARY_PATH)
        #[arg(long, value_name = "DIRS")]
        ld_library_path: Option<String>,
    },
    /// Patch R[UN]PATH and/or interpreter of an ELF file
    Patch {
        /// ELF file to patch
        path: PathBuf,
        /// New R[UN]PATH value (in-place surgery; shorter values always fit)
        #[arg(long, value_name = "VALUE")]
        runpath: Option<String>,
        /// New PT_INTERP path (must not be longer than the current one)
        #[arg(long, value_name = "PATH")]
        interp: Option<String>,
        /// Write to a new file instead of patching in place
        #[arg(short, long, value_name = "PATH")]
        output: Option<PathBuf>,
    },
    /// Copy binaries plus their full dependency closure into the output
    /// directory, mirroring absolute paths. Verifies that every dependency
    /// resolves inside the assembled tree and exits non-zero on failure.
    Pack {
        /// Binary(ies) to pack: repeat the flag, list several values after one
        /// flag, or use braces (`--binary /usr/bin/{bash,less}`)
        #[arg(short = 'b', long = "binary", num_args = 1.., value_name = "PATH")]
        binaries: Vec<PathBuf>,
        /// Target directory (becomes an image root: contains usr/, lib/, ...)
        #[arg(short = 'o', long = "out", alias = "root")]
        out: PathBuf,
        #[arg(long, default_value = "/", value_name = "DIR")]
        sysroot: PathBuf,
        /// Colon-separated extra library search dirs (like LD_LIBRARY_PATH)
        #[arg(long, value_name = "DIRS")]
        ld_library_path: Option<String>,
        /// Never copy a library with this soname; list several values or
        /// repeat the flag
        #[arg(long = "exclude", value_name = "SONAME", num_args = 1..)]
        exclude: Vec<String>,
        /// Cancel --exclude for this soname (it does not add dependencies);
        /// list several values or repeat the flag
        #[arg(long = "include", value_name = "SONAME", num_args = 1..)]
        include: Vec<String>,
        /// Explicit override: set this RUNPATH on every dynamically linked
        /// binary. The value is authoritative: verification fails instead of
        /// silently extending it; static binaries are skipped
        #[arg(long, value_name = "VALUE")]
        set_runpath: Option<String>,
        /// Extra files: SRC or SRC:DEST (image path); symlink aliases are
        /// preserved and ELF dependencies are closed. Several values and
        /// braces (`--file /opt/app/{a.so,b.so}`) are accepted
        #[arg(long = "file", value_name = "SRC[:DEST]", num_args = 1..)]
        files: Vec<String>,
        /// Write a JSON manifest of the operation
        #[arg(long, value_name = "PATH")]
        manifest: Option<PathBuf>,
        /// Copy bytes exactly: no R[UN]PATH repair and no ELF edits.
        /// md5 of every regular file is verified; a mismatch exits 3
        #[arg(long)]
        no_patch: bool,
        /// With --no-patch: fail if dependencies do not resolve without repair
        #[arg(long)]
        check: bool,
        /// Skip the final resolution simulation/loader check (rpath repair still runs)
        #[arg(long)]
        no_verify: bool,
        /// Disable the last-resort filesystem search for unresolved sonames
        #[arg(long)]
        no_find_fallback: bool,
        /// Ignore LD_LIBRARY_PATH from the process environment
        #[arg(long)]
        no_env: bool,
        /// Treat approximate (non-root) verification failures as fatal
        #[arg(long)]
        strict_verify: bool,
        /// Print the plan and warnings, then exit without writing anything
        #[arg(long)]
        dry_run: bool,
        /// Suppress informational output (warnings and errors are kept)
        #[arg(short = 'q', long)]
        quiet: bool,
    },
    /// Verify an already assembled tree: every ELF dependency must resolve
    /// inside it (read-only, useful after several packs into one root)
    Verify {
        /// Tree root to check
        #[arg(long, value_name = "DIR")]
        root: PathBuf,
        /// Skip the live loader check
        #[arg(long)]
        no_live: bool,
        /// Treat approximate (non-root) loader failures as fatal
        #[arg(long)]
        strict: bool,
        /// Suppress informational output (missing dependencies are kept)
        #[arg(short = 'q', long)]
        quiet: bool,
    },
}

fn main() {
    let cli = Cli::parse();
    if let Err(e) = run(cli) {
        eprintln!("error: {e:#}");
        let code = e.downcast_ref::<ExitCode>().map(|c| c.code).unwrap_or(1);
        std::process::exit(code);
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Show { path, sysroot } => cmd_show(&path, &sysroot),
        Command::Tree {
            path,
            sysroot,
            ld_library_path,
        } => cmd_tree(&path, &sysroot, ld_library_path.as_deref()),
        Command::Patch {
            path,
            runpath,
            interp,
            output,
        } => cmd_patch(&path, runpath, interp, output),
        Command::Pack {
            binaries,
            out,
            sysroot,
            ld_library_path,
            exclude,
            include,
            set_runpath,
            files,
            manifest,
            no_patch,
            check,
            no_verify,
            no_find_fallback,
            no_env,
            strict_verify,
            dry_run,
            quiet,
        } => {
            // Expand brace expressions here: `RUN` uses /bin/sh, which does not
            // perform brace expansion. Arguments already expanded by bash
            // contain no braces and pass through unchanged.
            let binaries = expand_path_args(&binaries, "--binary")?;
            let files = expand_string_args(&files, "--file")?;
            cmd_pack(PackArgs {
                binaries,
                out,
                sysroot,
                ld_library_path,
                exclude,
                include,
                set_runpath,
                files,
                manifest,
                no_patch,
                check,
                no_verify,
                no_find_fallback,
                no_env,
                strict_verify,
                dry_run,
                quiet,
            })
        }
        Command::Verify {
            root,
            no_live,
            strict,
            quiet,
        } => cmd_verify(&root, no_live, strict, quiet),
    }
}

fn expand_path_args(args: &[PathBuf], flag: &str) -> Result<Vec<PathBuf>> {
    let mut out: Vec<PathBuf> = Vec::new();
    for arg in args {
        match arg.to_str() {
            Some(s) if s.contains('{') => {
                for e in brace::expand(s).with_context(|| format!("expand {flag} value {s}"))? {
                    out.push(PathBuf::from(e));
                }
            }
            _ => out.push(arg.clone()),
        }
    }
    dedup_preserving_order(&mut out);
    Ok(out)
}

fn expand_string_args(args: &[String], flag: &str) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for arg in args {
        if arg.contains('{') {
            for e in brace::expand(arg).with_context(|| format!("expand {flag} value {arg}"))? {
                out.push(e);
            }
        } else {
            out.push(arg.clone());
        }
    }
    dedup_preserving_order(&mut out);
    Ok(out)
}

/// Drop repeated values (e.g. overlapping brace expressions such as
/// `/usr/bin/{bash,less}` and `/usr/bin/{less,env}`) while keeping the order.
fn dedup_preserving_order<T: Clone + std::hash::Hash + Eq>(values: &mut Vec<T>) {
    let mut seen = std::collections::HashSet::new();
    values.retain(|v| seen.insert(v.clone()));
}

fn load_binary(path: &Path, sysroot: &Path) -> Result<elfinfo::ElfInfo> {
    let real = path
        .canonicalize()
        .with_context(|| format!("resolve {}", path.display()))?;
    let image = paths::image_of(&real, sysroot)?;
    elfinfo::ElfInfo::load(&real, image)
}

/// Image path of the user-specified path when it addresses the same file
/// through a symlink alias: the alias chain is recreated in the output so
/// both the original symlink path and the resolved file exist there.
/// Returns None when the path is relative-resolved outside the sysroot or
/// equals the destination (no alias to recreate).
fn symlink_alias(user_path: &Path, sysroot: &Path, dest: &str) -> Option<String> {
    let sys_c = std::fs::canonicalize(sysroot).unwrap_or_else(|_| sysroot.to_path_buf());
    let abs = if user_path.is_absolute() {
        user_path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(user_path)
    };
    let sys_norm = paths::normalize_lexical(&sys_c.to_string_lossy());
    let norm = paths::normalize_lexical(&abs.to_string_lossy());
    // Compare path components, not strings: `/opt/root` must not match
    // `/opt/rootfs`.
    let rel = Path::new(&norm).strip_prefix(Path::new(&sys_norm)).ok()?;
    let image = paths::normalize_lexical(&format!("/{}", rel.to_string_lossy()));
    if image == dest { None } else { Some(image) }
}

fn cmd_show(path: &Path, sysroot: &Path) -> Result<()> {
    let info = load_binary(path, sysroot)?;
    println!("file:          {}", info.real_path.display());
    println!("image path:    {}", info.image_path);
    println!("arch:          {}", info.machine_str());
    println!("libc:          {}", info.flavor.name());
    match &info.interp {
        Some(i) => println!("interpreter:   {i}"),
        None => println!("interpreter:   (none, static)"),
    }
    if let Some(s) = &info.soname {
        println!("soname:        {s}");
    }
    if let Some(rp) = &info.rpath {
        println!("rpath:         {rp}");
    }
    if let Some(rp) = &info.runpath {
        println!("runpath:       {rp}");
    }
    if !info.needed.is_empty() {
        println!("needed:");
        for n in &info.needed {
            println!("  {n}");
        }
    }
    for (file, versions) in &info.verneed {
        println!("verneed:       {file} -> {}", versions.join(", "));
    }
    if let Some((mj, mn)) = info.glibc_max() {
        println!("glibc max:     {mj}.{mn}");
    }
    Ok(())
}

fn cmd_tree(path: &Path, sysroot: &Path, ld_library_path: Option<&str>) -> Result<()> {
    let mut ctx = SearchContext::new(sysroot, ld_library_path, true);
    let info = load_binary(path, sysroot)?;
    println!("{}", info.image_path);
    walk_tree(
        &mut ctx,
        &info,
        None,
        "",
        &mut std::collections::HashSet::new(),
    );
    Ok(())
}

fn walk_tree(
    ctx: &mut SearchContext,
    info: &elfinfo::ElfInfo,
    exec: Option<&elfinfo::ElfInfo>,
    prefix: &str,
    seen: &mut std::collections::HashSet<PathBuf>,
) {
    let n = info.needed.len();
    for (i, needed) in info.needed.iter().enumerate() {
        let last = i + 1 == n;
        let branch = if last { "`-- " } else { "|-- " };
        match ctx.resolve(needed, info, exec) {
            Some((img, host)) => {
                println!("{prefix}{branch}{needed} -> {img}");
                if let Ok(real) = host.canonicalize()
                    && seen.insert(real.clone())
                    && let Ok(dep) = elfinfo::ElfInfo::load(&real, img.clone())
                {
                    let np = format!("{prefix}{}", if last { "    " } else { "|   " });
                    walk_tree(ctx, &dep, None, &np, seen);
                }
            }
            None => println!("{prefix}{branch}{needed} -> (not found)"),
        }
    }
}

/// Atomically replace a file's contents, preserving its mode. A crash during
/// in-place ELF surgery must not leave a truncated binary behind.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "ldking".to_string());
    let tmp = parent.join(format!(".{name}.ldking-{}", std::process::id()));
    let perms = std::fs::metadata(path)?.permissions();
    let result = (|| -> Result<()> {
        let mut f =
            std::fs::File::create(&tmp).with_context(|| format!("create {}", tmp.display()))?;
        f.write_all(bytes)
            .with_context(|| format!("write {}", tmp.display()))?;
        f.sync_all().ok();
        std::fs::set_permissions(&tmp, perms)?;
        std::fs::rename(&tmp, path)
            .with_context(|| format!("rename {} -> {}", tmp.display(), path.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn cmd_patch(
    path: &Path,
    runpath: Option<String>,
    interp: Option<String>,
    output: Option<PathBuf>,
) -> Result<()> {
    if runpath.is_none() && interp.is_none() {
        usage_bail!("nothing to do: pass --runpath and/or --interp");
    }
    let mut bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    if let Some(rp) = &runpath {
        let outcome = patcher::set_runpath(&mut bytes, rp)?;
        println!("runpath: {} ({})", rp, outcome.describe());
    }
    if let Some(ip) = &interp {
        patcher::set_interp(&mut bytes, ip)?;
        println!("interp: {ip}");
    }
    match output {
        Some(out) => {
            std::fs::write(&out, &bytes).with_context(|| format!("write {}", out.display()))?;
            let perms = std::fs::metadata(path)?.permissions();
            std::fs::set_permissions(&out, perms)?;
            println!("written: {}", out.display());
        }
        None => {
            write_atomic(path, &bytes)?;
            println!("patched in place: {}", path.display());
        }
    }
    Ok(())
}

struct PackArgs {
    binaries: Vec<PathBuf>,
    out: PathBuf,
    sysroot: PathBuf,
    ld_library_path: Option<String>,
    exclude: Vec<String>,
    include: Vec<String>,
    set_runpath: Option<String>,
    files: Vec<String>,
    manifest: Option<PathBuf>,
    no_patch: bool,
    check: bool,
    no_verify: bool,
    no_find_fallback: bool,
    no_env: bool,
    strict_verify: bool,
    dry_run: bool,
    quiet: bool,
}

fn out_is_inside_sysroot(out: &Path, sysroot: &Path) -> bool {
    sysroot != Path::new("/") && out.starts_with(sysroot)
}

/// Safety rails for the output directory: never write to `/`, never write
/// into the sysroot itself, never overwrite a source file (packing to a
/// parent of the binaries would otherwise patch the originals in place).
fn guard_out(out: &Path, sysroot: &Path, plan: &planner::PackPlan) -> Result<()> {
    let out_c = std::fs::canonicalize(out).unwrap_or_else(|_| out.to_path_buf());
    if out_c == Path::new("/") {
        bail!("refusing to use / as the output directory");
    }
    let sys_c = std::fs::canonicalize(sysroot).unwrap_or_else(|_| sysroot.to_path_buf());
    if out_c == sys_c {
        bail!(
            "output directory {} equals sysroot — this would modify the source tree",
            out_c.display()
        );
    }
    if out_is_inside_sysroot(&out_c, &sys_c) {
        bail!(
            "output directory {} is inside sysroot {} — this would modify the source tree",
            out_c.display(),
            sys_c.display()
        );
    }
    for it in &plan.items {
        let Some(src) = &it.src else { continue };
        let dest = out_c.join(it.dest.trim_start_matches('/'));
        let same = match (std::fs::metadata(&dest), std::fs::metadata(src)) {
            (Ok(d), Ok(s)) => {
                use std::os::unix::fs::MetadataExt;
                d.dev() == s.dev() && d.ino() == s.ino()
            }
            _ => false,
        };
        if same {
            bail!(
                "output would overwrite its own source file {} (choose a different --out)",
                src.display()
            );
        }
    }
    Ok(())
}

fn cmd_pack(a: PackArgs) -> Result<()> {
    if a.binaries.is_empty() && a.files.is_empty() {
        usage_bail!("nothing to pack: pass at least one --binary or --file");
    }
    if a.no_patch && a.set_runpath.is_some() {
        usage_bail!(
            "--no-patch cannot be combined with --set-runpath (that would modify ELF files)"
        );
    }
    if a.check && !a.no_patch {
        usage_bail!("--check requires --no-patch");
    }
    if a.no_patch && a.strict_verify {
        usage_bail!(
            "--strict-verify is not used with --no-patch; use --check for a fatal resolution check"
        );
    }
    if a.no_patch && a.no_verify && a.check {
        usage_bail!("--no-verify cannot be combined with --check");
    }
    let mut ctx = SearchContext::new(&a.sysroot, a.ld_library_path.as_deref(), !a.no_env)
        .with_deep_search(!a.no_find_fallback);
    // Never let the deep search pick up files from the output tree itself.
    let out_abs = a.out.canonicalize().unwrap_or_else(|_| a.out.clone());
    if let Ok(img) = paths::image_of(&out_abs, &a.sysroot) {
        ctx.skip_deep_search_dir(&img);
    }
    let mut binaries = Vec::new();
    for b in &a.binaries {
        let real = b
            .canonicalize()
            .with_context(|| format!("resolve {}", b.display()))?;
        let image = paths::image_of(&real, &a.sysroot)?;
        let alias_image = symlink_alias(b, &a.sysroot, &image);
        binaries.push(planner::BinaryRef {
            real_path: real,
            image_path: image,
            alias_image,
        });
    }

    let mut files = Vec::new();
    for f in &a.files {
        let (src, dest) = match f.split_once(':') {
            Some((s, d)) => (
                s.to_string(),
                paths::normalize_dest(d).map_err(|e| coded(EXIT_USAGE, e.to_string()))?,
            ),
            None => {
                let real = Path::new(f)
                    .canonicalize()
                    .with_context(|| format!("resolve {f}"))?;
                (f.clone(), paths::image_of(&real, &a.sysroot)?)
            }
        };
        let real = Path::new(&src)
            .canonicalize()
            .with_context(|| format!("resolve {src}"))?;
        let alias_image = symlink_alias(Path::new(&src), &a.sysroot, &dest);
        files.push(planner::FileRef {
            real_path: real,
            dest,
            alias_image,
        });
    }

    let opts = PackOptions {
        user_excludes: a.exclude.clone(),
        user_includes: a.include.clone(),
        set_runpath: a.set_runpath.clone(),
    };

    let mut plan = planner::build_plan(&binaries, &files, &opts, &mut ctx)?;
    plan.warnings.append(&mut ctx.notes);

    guard_out(&a.out, &a.sysroot, &plan)?;

    if !a.quiet {
        print_plan(&plan);
    }

    // Surface planner warnings before anything else: they explain why a
    // dependency may be missing (e.g. an unresolvable soname) and matter even
    // for --dry-run.
    if !plan.warnings.is_empty() {
        eprintln!("\nwarnings:");
        for w in &plan.warnings {
            eprintln!("  - {w}");
        }
    }

    if a.dry_run {
        if !a.quiet {
            println!("\ndry run: nothing written (repair and verification not run)");
        }
        return Ok(());
    }

    let digests = copier::materialize(&a.out, &plan.items, a.no_patch)?;
    if !a.quiet {
        println!(
            "\npacked {} file(s) into {}",
            plan.items.len(),
            a.out.display()
        );
    }

    if !a.no_patch {
        apply_patches(&a.out, &mut plan, a.quiet)?;
    }

    // Repair is part of building a working tree and always runs in patch mode;
    // --no-verify only relaxes the final simulation/loader check. In as-is mode
    // nothing is repaired, and --check controls whether unresolved deps fail.
    let repair = !a.no_patch;
    let check = if a.no_patch { a.check } else { !a.no_verify };
    if a.no_patch && a.no_verify {
        say!(
            a.quiet,
            "verification skipped (--no-verify): no repairs, loader not run"
        );
    } else {
        verify_tree(
            &a.out,
            &mut plan,
            &opts,
            check,
            a.strict_verify,
            a.quiet,
            repair,
        )?;
    }

    let mismatches: Vec<&copier::FileDigest> = digests.iter().filter(|d| !d.ok).collect();
    if a.no_patch {
        if !a.quiet {
            println!(
                "md5: {}/{} identical",
                digests.len() - mismatches.len(),
                digests.len()
            );
        }
        for d in &mismatches {
            eprintln!("md5 mismatch: {} (size {})", d.dest, d.size);
        }
    }

    if let Some(mpath) = &a.manifest {
        let verification = if a.no_patch {
            "as-is"
        } else if a.no_verify {
            "skipped"
        } else {
            "ok"
        };
        write_manifest(
            mpath,
            &a.out,
            &a,
            &plan,
            verification,
            &digests,
            mismatches.len(),
        )?;
    }

    if !mismatches.is_empty() {
        verify_bail!(
            "md5 verification failed for {} file(s); see the manifest for details",
            mismatches.len()
        );
    }

    Ok(())
}

/// Read-only verification of an assembled tree (no repair).
fn cmd_verify(root: &Path, no_live: bool, strict: bool, quiet: bool) -> Result<()> {
    let root = root
        .canonicalize()
        .with_context(|| format!("resolve {}", root.display()))?;
    if !root.is_dir() {
        bail!("{} is not a directory", root.display());
    }
    let mut tree_ctx = resolver::SearchContext::new(&root, None, false);
    let objects = collect_tree_objects(&root)?;
    if objects.is_empty() {
        verify_bail!("no ELF objects found under {}", root.display());
    }

    let mut missing = 0usize;
    for obj in &objects {
        for needed in &obj.info.needed {
            if !resolvable_in_root(&mut tree_ctx, needed, obj) {
                eprintln!("missing: `{needed}` (required by {})", obj.info.image_path);
                missing += 1;
            }
        }
    }
    if missing > 0 {
        verify_bail!(
            "verification failed: {missing} unresolved dependenc(ies) in {}",
            root.display()
        );
    }
    say!(
        quiet,
        "checked {} ELF object(s): all dependencies resolve inside the tree",
        objects.len()
    );

    if !no_live {
        live_check(&root, &objects, strict, quiet)?;
    }
    Ok(())
}

/// Walk a tree and describe every regular ELF file inside it. Symlinks are
/// not followed (their targets are visited directly), and kernel pseudo
/// filesystems at the root are skipped.
fn collect_tree_objects(root: &Path) -> Result<Vec<planner::PlannedObject>> {
    use std::io::Read;

    fn is_elf(path: &Path) -> bool {
        let mut magic = [0u8; 4];
        std::fs::File::open(path)
            .and_then(|mut f| f.read_exact(&mut magic))
            .is_ok()
            && &magic == b"\x7fELF"
    }

    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), "/".to_string())];
    let mut visited = 0usize;
    while let Some((dir, image_dir)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            visited += 1;
            if visited > 500_000 {
                bail!("tree is too large (>500000 entries)");
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            let image = if image_dir == "/" {
                format!("/{name}")
            } else {
                format!("{image_dir}/{name}")
            };
            if ft.is_dir() {
                if image_dir == "/" && matches!(name.as_str(), "proc" | "sys" | "dev" | "run") {
                    continue;
                }
                stack.push((entry.path(), image));
            } else if ft.is_file() && is_elf(&entry.path()) {
                let Ok(info) = elfinfo::ElfInfo::load(&entry.path(), image.clone()) else {
                    continue;
                };
                let kind = if info.interp.is_some() {
                    Kind::Binary
                } else {
                    Kind::Lib
                };
                out.push(planner::PlannedObject { info, kind });
            }
        }
    }
    Ok(out)
}

fn print_plan(plan: &planner::PackPlan) {
    let kind_tag = |k: Kind| match k {
        Kind::Binary => "exe ",
        Kind::Lib => "lib ",
        Kind::Interp => "intp",
    };
    println!("plan:");
    for item in &plan.items {
        match (&item.src, &item.link_target) {
            (Some(src), _) => println!(
                "  + [{}] {:<55} <- {}",
                kind_tag(item.kind),
                item.dest,
                src.display()
            ),
            (None, Some(t)) => println!("  + [{}] {:<55} -> {}", kind_tag(item.kind), item.dest, t),
            _ => {}
        }
    }
    if !plan.patches.is_empty() {
        println!("patches:");
        for p in &plan.patches {
            if let Some(rp) = &p.new_runpath {
                println!(
                    "  ~ [{}] {} runpath: {} (was: {})",
                    kind_tag(p.kind),
                    p.dest,
                    rp,
                    p.old_runpath.as_deref().unwrap_or("(none)")
                );
            }
        }
    }
}

fn apply_patches(out: &Path, plan: &mut planner::PackPlan, quiet: bool) -> Result<()> {
    let mut errors: Vec<String> = Vec::new();
    // Clone the (small) patch list so the plan can be updated while iterating.
    let patches = plan.patches.clone();
    for p in &patches {
        let Some(rp) = &p.new_runpath else { continue };
        let dest = out.join(p.dest.trim_start_matches('/'));
        let mut bytes = std::fs::read(&dest).with_context(|| format!("read {}", dest.display()))?;
        let outcome = patcher::set_runpath(&mut bytes, rp);
        match outcome {
            Ok(o) => {
                say!(
                    quiet,
                    "patched {} runpath -> {} ({})",
                    p.dest,
                    rp,
                    o.describe()
                );
                write_atomic(&dest, &bytes)?;
                // Keep the in-memory object in sync with the file on disk so
                // verification simulates the tree as it actually is and never
                // overwrites an explicit --set-runpath value.
                if let Ok(info) = elfinfo::ElfInfo::load(&dest, p.dest.clone())
                    && let Some(obj) = plan
                        .objects
                        .iter_mut()
                        .find(|o| o.info.image_path == p.dest)
                {
                    obj.info.rpath = info.rpath;
                    obj.info.runpath = info.runpath;
                }
            }
            Err(e) => errors.push(format!("runpath {}: {e}", p.dest)),
        }
    }
    if !errors.is_empty() {
        bail!("patching failed:\n  {}", errors.join("\n  "));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Verification: simulate the target-tree resolution for every copied object,
// repair R[UN]PATH when a dependency lives outside the object's search rules,
// then run the real loader inside the assembled tree.
// ---------------------------------------------------------------------------

/// Simulate ld.so search inside the assembled tree using the same resolver as
/// planning. The context is rooted at `out`, with environment search, extra
/// dirs and the deep fallback disabled.
fn resolvable_in_root(
    ctx: &mut resolver::SearchContext,
    needed: &str,
    obj: &planner::PlannedObject,
) -> bool {
    ctx.resolve(needed, &obj.info, None).is_some()
}

/// Target-tree resolution simulation, rpath repair, then the live loader run.
fn verify_tree(
    out: &Path,
    plan: &mut planner::PackPlan,
    opts: &PackOptions,
    check: bool,
    strict_verify: bool,
    quiet: bool,
    repair: bool,
) -> Result<()> {
    let mut tree_ctx = resolver::SearchContext::new(out, None, false);
    let excludes: std::collections::HashSet<&String> = opts.user_excludes.iter().collect();
    let includes: std::collections::HashSet<&String> = opts.user_includes.iter().collect();

    // file name -> copied destinations (owned: plan.objects is mutated below).
    // Includes symlink plan items: DT_NEEDED normally names the soname, which
    // is a symlink to the real file (libfoo.so.1 -> libfoo.so.1.2.3).
    let copied_by_name: std::collections::HashMap<String, Vec<String>> = {
        let mut m: std::collections::HashMap<String, Vec<String>> =
            std::collections::HashMap::new();
        for item in &plan.items {
            let name = Path::new(&item.dest)
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let e = m.entry(name).or_default();
            if !e.contains(&item.dest) {
                e.push(item.dest.clone());
            }
        }
        m
    };

    // 1. simulate + collect repairs: obj dest -> [(soname, search dir)]
    let mut repairs: std::collections::BTreeMap<String, Vec<(String, String)>> = Default::default();
    for obj in &plan.objects {
        // As-is mode never repairs: section 3 below reports unresolved deps.
        if !repair {
            break;
        }
        let obj_dir = paths::dir_of(&obj.info.image_path).to_string();
        for needed in &obj.info.needed {
            if excludes.contains(&needed) && !includes.contains(&needed) {
                continue;
            }
            if resolvable_in_root(&mut tree_ctx, needed, obj) {
                continue;
            }
            // An explicit --set-runpath is authoritative: never silently
            // rewrite the user's value during repair.
            if opts.set_runpath.is_some() && obj.kind == Kind::Binary {
                let msg = format!(
                    "`{needed}` (required by {}) does not resolve via the explicit \
                     --set-runpath value; add the library directory to the value or \
                     drop --set-runpath",
                    obj.info.image_path
                );
                if check {
                    verify_bail!("verification failed: {msg}");
                }
                eprintln!("warning: {msg}");
                continue;
            }
            let dir = copied_by_name
                .get(needed)
                .and_then(|v| v.first())
                .map(|d| paths::dir_of(d).to_string());
            match dir {
                // lib sits next to the object: $ORIGIN covers it
                Some(d) => {
                    let v = if d == obj_dir {
                        "$ORIGIN".to_string()
                    } else {
                        d
                    };
                    let e = repairs.entry(obj.info.image_path.clone()).or_default();
                    if !e.iter().any(|(n, _)| n == needed) {
                        e.push((needed.clone(), v));
                    }
                }
                None => {
                    let msg = format!(
                        "`{needed}` (required by {}) was not copied and does not resolve \
                         inside the target tree\n  hint: if the library exists only at \
                         runtime (ld.so.cache, LD_LIBRARY_PATH, custom prefix), pass \
                         `--ld-library-path DIR`, `--sysroot DIR` or copy it explicitly \
                         with `--file SRC[:DEST]`",
                        obj.info.image_path
                    );
                    if check {
                        verify_bail!("verification failed: {msg}");
                    }
                    eprintln!("warning: {msg}");
                }
            }
        }
    }

    // 2. apply repairs: keep only R[UN]PATH dirs that exist in the target
    // tree (the rest is useless, see patchelf --shrink-rpath) and add the
    // missing ones. If the new value does not fit into the ELF (no spare
    // dynstr space), fall back to exposing the libraries from a directory the
    // loader searches by default, via relative symlinks.
    if repair && !repairs.is_empty() {
        say!(quiet, "\nrepairing rpath:");
        for (obj_dest, missing) in &repairs {
            let obj = plan
                .objects
                .iter()
                .find(|o| &o.info.image_path == obj_dest)
                .ok_or_else(|| anyhow::anyhow!("internal: repair target {obj_dest} not in plan"))?;
            let existing = obj.info.runpath.as_ref().or(obj.info.rpath.as_ref());
            let mut parts: Vec<String> = existing
                .map(|e| {
                    e.split(':')
                        .filter(|p| {
                            p.starts_with('$')
                                || out
                                    .join(p.trim_start_matches('/'))
                                    .symlink_metadata()
                                    .is_ok()
                        })
                        .map(|p| p.to_string())
                        .collect()
                })
                .unwrap_or_default();
            for (_, dir) in missing {
                if !parts.contains(dir) {
                    parts.push(dir.clone());
                }
            }
            let new_value = parts.join(":");
            if existing == Some(&new_value) {
                continue;
            }
            let host = out.join(obj_dest.trim_start_matches('/'));
            let mut bytes =
                std::fs::read(&host).with_context(|| format!("read {}", host.display()))?;
            match patcher::set_runpath(&mut bytes, &new_value) {
                Ok(outcome) => {
                    write_atomic(&host, &bytes)?;
                    say!(
                        quiet,
                        "  ~ {} runpath: {} ({})",
                        obj_dest,
                        new_value,
                        outcome.describe()
                    );
                    plan.patches.push(planner::ObjectPatch {
                        dest: obj_dest.clone(),
                        kind: obj.kind,
                        new_runpath: Some(new_value.clone()),
                        old_runpath: obj.info.runpath.clone().or(obj.info.rpath.clone()),
                    });
                    // update in-memory object so the next simulation sees it
                    let o = plan
                        .objects
                        .iter_mut()
                        .find(|o| &o.info.image_path == obj_dest)
                        .ok_or_else(|| {
                            anyhow::anyhow!("internal: repair target {obj_dest} not in plan")
                        })?;
                    if o.info.runpath.is_some() {
                        o.info.runpath = Some(new_value);
                    } else if o.info.rpath.is_some() {
                        o.info.rpath = Some(new_value);
                    } else {
                        o.info.runpath = Some(new_value);
                    }
                }
                Err(err) => {
                    // No space for the new R[UN]PATH: link the libraries into
                    // a default search directory instead of patching the ELF.
                    say!(
                        quiet,
                        "  ! {obj_dest}: rpath repair not possible ({err}); \
                         linking libraries into a default search directory"
                    );
                    for (soname, _) in missing {
                        let lib_dest = copied_by_name
                            .get(soname)
                            .and_then(|v| v.first())
                            .cloned()
                            .ok_or_else(|| {
                                anyhow::anyhow!("internal: `{soname}` missing from the plan")
                            })?;
                        match link_into_default_dir(out, obj, soname, &lib_dest)? {
                            Some((dest, target)) => {
                                say!(quiet, "    + [lib ] {dest} -> {target}");
                                plan.items.push(planner::PlanItem {
                                    src: None,
                                    dest,
                                    link_target: Some(target),
                                    kind: Kind::Lib,
                                });
                            }
                            None => {
                                let msg = format!("cannot repair `{soname}` for {obj_dest}: {err}");
                                if check {
                                    verify_bail!("verification failed: {msg}");
                                }
                                eprintln!("warning: {msg}");
                            }
                        }
                    }
                }
            }
        }
    }

    // 3. re-simulate to be sure
    let mut unresolved = 0usize;
    for obj in &plan.objects {
        for needed in &obj.info.needed {
            if excludes.contains(&needed) && !includes.contains(&needed) {
                continue;
            }
            if !resolvable_in_root(&mut tree_ctx, needed, obj) {
                let msg = format!(
                    "`{needed}` (required by {}) does not resolve inside the target tree",
                    obj.info.image_path
                );
                if check {
                    verify_bail!("verification failed: {msg}");
                }
                eprintln!("warning: {msg}");
                unresolved += 1;
            }
        }
    }

    if check {
        if repair {
            say!(
                quiet,
                "verification: all dependencies resolve inside the tree"
            );
            // 4. live check with the real loader
            live_check(out, &plan.objects, strict_verify, quiet)?;
        } else {
            say!(
                quiet,
                "verification: as-is, all dependencies resolve; loader not run"
            );
        }
    } else if repair {
        if unresolved > 0 {
            eprintln!("warning: {unresolved} unresolved dependenc(ies) after repair");
        }
        say!(
            quiet,
            "verification skipped (--no-verify): repairs applied, loader check not run"
        );
    } else {
        if unresolved > 0 {
            eprintln!("warning: {unresolved} unresolved dependenc(ies) without repair (as-is)");
        }
        say!(
            quiet,
            "verification skipped (--no-patch): no repairs, loader not run"
        );
    }
    Ok(())
}

/// Last-resort repair when the object's R[UN]PATH cannot be extended (no
/// spare dynstr space): expose the library from a directory the loader
/// searches by default, via a relative symlink that stays inside the tree.
/// Returns `(dest_image, target_image)` of the created link.
fn link_into_default_dir(
    out: &Path,
    obj: &planner::PlannedObject,
    soname: &str,
    lib_dest: &str,
) -> Result<Option<(String, String)>> {
    let defaults = elfinfo::default_dirs(obj.info.machine, obj.info.flavor);
    if defaults.is_empty() {
        return Ok(None);
    }
    // Prefer a default directory that already exists in the tree.
    let chosen = defaults
        .iter()
        .find(|d| out.join(d.trim_start_matches('/')).is_dir())
        .cloned()
        .unwrap_or_else(|| defaults[0].clone());

    let dir_host = out.join(chosen.trim_start_matches('/'));
    let target_host = out.join(lib_dest.trim_start_matches('/'));
    if !target_host.is_file() {
        return Ok(None);
    }
    std::fs::create_dir_all(&dir_host).with_context(|| format!("create {}", dir_host.display()))?;
    // The default directory may itself be reached through a directory symlink
    // (e.g. /lib64 -> usr/lib64): create the link at the physical location and
    // compute the relative target from there.
    let dir_real = dir_host
        .canonicalize()
        .with_context(|| format!("canonicalise {}", dir_host.display()))?;
    let target_real = target_host
        .canonicalize()
        .with_context(|| format!("canonicalise {}", target_host.display()))?;
    let dest_host = dir_real.join(soname);
    if dest_host == target_real {
        return Ok(None);
    }
    if dest_host.symlink_metadata().is_ok() {
        std::fs::remove_file(&dest_host)?;
    }
    let rel = paths::relative_to(&dir_real, &target_real);
    std::os::unix::fs::symlink(&rel, &dest_host)
        .with_context(|| format!("symlink {} -> {}", dest_host.display(), rel))?;
    Ok(Some((
        format!("{}/{}", chosen.trim_end_matches('/'), soname),
        lib_dest.to_string(),
    )))
}

fn live_check(
    out: &Path,
    objects: &[planner::PlannedObject],
    strict_verify: bool,
    quiet: bool,
) -> Result<()> {
    let is_root = uid0();
    for obj in objects.iter().filter(|o| o.kind == Kind::Binary) {
        let Some(interp) = &obj.info.interp else {
            say!(
                quiet,
                "verify {}: static binary, nothing to check",
                obj.info.image_path
            );
            continue;
        };
        let is_musl = interp.contains("musl");
        if is_musl {
            say!(
                quiet,
                "verify {}: musl loader does not support --list, skipped (static simulation passed)",
                obj.info.image_path
            );
            continue;
        }
        let (cmd, label) = if is_root {
            // Enter the assembled tree with chroot(2) in the child before
            // exec: this works in minimal build containers (distroless,
            // scratch-based) that ship no `chroot` binary.
            let root = out
                .canonicalize()
                .with_context(|| format!("canonicalise {}", out.display()))?;
            let c_root = std::ffi::CString::new(root.as_os_str().as_bytes())
                .context("chroot path contains a NUL byte")?;
            let mut cmd = std::process::Command::new(interp);
            cmd.arg("--list").arg(&obj.info.image_path);
            // The child must not inherit build-time search paths: it verifies
            // the tree, not the environment ldking itself was started with.
            cmd.env_remove("LD_LIBRARY_PATH");
            // SAFETY: pre_exec runs in the forked child before exec; the
            // closure only calls async-signal-safe chroot(2)/chdir(2).
            unsafe {
                cmd.pre_exec(move || {
                    if libc::chroot(c_root.as_ptr()) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::chdir(c"/".as_ptr()) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            (cmd.output(), "chroot")
        } else {
            let mut cmd = std::process::Command::new(out.join(interp.trim_start_matches('/')));
            cmd.arg("--list")
                .arg(out.join(obj.info.image_path.trim_start_matches('/')))
                .env_remove("LD_LIBRARY_PATH");
            (cmd.output(), "approximate (no chroot)")
        };
        say!(
            quiet,
            "verify ({label}): {interp} --list {}",
            obj.info.image_path
        );
        match cmd {
            Ok(o) => {
                let out_text = format!(
                    "{}{}",
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                );
                // Raw loader output is diagnostic: stderr, and silent with -q.
                if !quiet {
                    eprint!("{}", String::from_utf8_lossy(&o.stdout));
                    if !o.stderr.is_empty() {
                        eprint!("{}", String::from_utf8_lossy(&o.stderr));
                    }
                }
                let bad = [
                    "not found",
                    "cannot open shared object file",
                    "error while loading",
                ]
                .iter()
                .any(|m| out_text.contains(m));
                if bad {
                    if is_root || strict_verify {
                        verify_bail!(
                            "verification failed for {} (loader reported missing libraries)",
                            obj.info.image_path
                        );
                    }
                    eprintln!(
                        "warning: approximate verification for {} reports missing libraries; \
                         run as root for the exact chroot check, or pass --strict-verify \
                         to fail (the in-tree simulation passed)",
                        obj.info.image_path
                    );
                }
                if !o.status.success() {
                    if is_root || strict_verify {
                        verify_bail!(
                            "verification failed for {}: loader exited with {}",
                            obj.info.image_path,
                            o.status
                        );
                    }
                    eprintln!(
                        "warning: approximate verification for {} exited with {} \
                         (run as root for the exact chroot check, or pass --strict-verify)",
                        obj.info.image_path, o.status
                    );
                }
            }
            // A spawn failure means the loader could not be started at all
            // (cross-arch target, chroot without CAP_SYS_CHROOT, non-executable
            // interpreter). That is not evidence of a broken tree, so warn and
            // let the strict in-tree simulation stand.
            Err(e) => {
                if strict_verify {
                    verify_bail!("verification failed for {}: {e}", obj.info.image_path);
                }
                eprintln!(
                    "warning: could not live-check {}: {e} (the in-tree simulation passed)",
                    obj.info.image_path
                );
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// JSON manifest
// ---------------------------------------------------------------------------

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn json_opt_str(value: Option<&str>) -> String {
    match value {
        Some(v) => format!("\"{}\"", json_escape(v)),
        None => "null".to_string(),
    }
}

fn json_string_array(values: &[String]) -> String {
    let items: Vec<String> = values
        .iter()
        .map(|v| format!("\"{}\"", json_escape(v)))
        .collect();
    format!("[{}]", items.join(", "))
}

fn write_manifest(
    path: &Path,
    out_root: &Path,
    args: &PackArgs,
    plan: &planner::PackPlan,
    verification: &str,
    digests: &[copier::FileDigest],
    mismatches: usize,
) -> Result<()> {
    let by_dest: std::collections::HashMap<&str, &copier::FileDigest> =
        digests.iter().map(|d| (d.dest.as_str(), d)).collect();
    let canonical_out = std::fs::canonicalize(out_root).unwrap_or_else(|_| out_root.to_path_buf());
    let canonical_sysroot =
        std::fs::canonicalize(&args.sysroot).unwrap_or_else(|_| args.sysroot.clone());
    let mut s = String::new();
    s.push_str("{\n");
    s.push_str("  \"schema_version\": 1,\n");
    s.push_str(&format!(
        "  \"tool\": {{\"name\": \"ldking\", \"version\": \"{}\"}},\n",
        env!("CARGO_PKG_VERSION")
    ));
    s.push_str(&format!(
        "  \"out\": \"{}\",\n",
        json_escape(&canonical_out.display().to_string())
    ));
    s.push_str(&format!(
        "  \"sysroot\": \"{}\",\n",
        json_escape(&canonical_sysroot.display().to_string())
    ));
    s.push_str(&format!(
        "  \"verification\": \"{}\",\n",
        json_escape(verification)
    ));
    s.push_str(&format!(
        "  \"mode\": \"{}\",\n",
        if args.no_patch { "as-is" } else { "patch" }
    ));
    if args.no_patch {
        s.push_str("  \"integrity\": {\n");
        s.push_str("    \"algorithm\": \"md5\",\n");
        s.push_str(&format!("    \"verified\": {},\n", mismatches == 0));
        s.push_str(&format!("    \"files\": {},\n", digests.len()));
        s.push_str(&format!("    \"mismatches\": {}\n", mismatches));
        s.push_str("  },\n");
    }
    s.push_str("  \"options\": {\n");
    s.push_str(&format!(
        "    \"ld_library_path\": {},\n",
        json_opt_str(args.ld_library_path.as_deref())
    ));
    s.push_str(&format!(
        "    \"set_runpath\": {},\n",
        json_opt_str(args.set_runpath.as_deref())
    ));
    s.push_str(&format!(
        "    \"exclude\": {},\n",
        json_string_array(&args.exclude)
    ));
    s.push_str(&format!(
        "    \"include\": {},\n",
        json_string_array(&args.include)
    ));
    s.push_str(&format!("    \"no_verify\": {},\n", args.no_verify));
    s.push_str(&format!(
        "    \"no_find_fallback\": {},\n",
        args.no_find_fallback
    ));
    s.push_str(&format!("    \"no_env\": {},\n", args.no_env));
    s.push_str(&format!("    \"strict_verify\": {},\n", args.strict_verify));
    s.push_str(&format!("    \"no_patch\": {},\n", args.no_patch));
    s.push_str(&format!("    \"check\": {}\n", args.check));
    s.push_str("  },\n");
    match plan.glibc_required {
        Some((mj, mn)) => s.push_str(&format!("  \"glibc_required\": \"{mj}.{mn}\",\n")),
        None => s.push_str("  \"glibc_required\": null,\n"),
    }

    s.push_str("  \"binaries\": [\n");
    let bins: Vec<_> = plan
        .objects
        .iter()
        .filter(|o| o.kind == Kind::Binary)
        .collect();
    for (i, o) in bins.iter().enumerate() {
        let extra = by_dest
            .get(o.info.image_path.as_str())
            .map(|d| format!(", \"size\": {}, \"md5\": \"{}\"", d.size, d.md5))
            .unwrap_or_default();
        s.push_str(&format!(
            "    {{\"src\": \"{}\", \"dest\": \"{}\"{}}}{}\n",
            json_escape(&o.info.real_path.display().to_string()),
            json_escape(&o.info.image_path),
            extra,
            if i + 1 < bins.len() { "," } else { "" }
        ));
    }
    s.push_str("  ],\n");

    s.push_str("  \"files\": [\n");
    let files: Vec<_> = plan
        .items
        .iter()
        .filter(|it| it.src.is_some() && it.kind != Kind::Binary)
        .collect();
    for (i, it) in files.iter().enumerate() {
        let kind = match it.kind {
            Kind::Lib => "lib",
            Kind::Interp => "interp",
            Kind::Binary => "bin",
        };
        let extra = by_dest
            .get(it.dest.as_str())
            .map(|d| format!(", \"size\": {}, \"md5\": \"{}\"", d.size, d.md5))
            .unwrap_or_default();
        s.push_str(&format!(
            "    {{\"src\": \"{}\", \"dest\": \"{}\", \"kind\": \"{}\"{}}}{}\n",
            json_escape(&it.src.as_ref().unwrap().display().to_string()),
            json_escape(&it.dest),
            kind,
            extra,
            if i + 1 < files.len() { "," } else { "" }
        ));
    }
    s.push_str("  ],\n");

    s.push_str("  \"symlinks\": [\n");
    let links: Vec<_> = plan
        .items
        .iter()
        .filter(|it| it.link_target.is_some())
        .collect();
    for (i, it) in links.iter().enumerate() {
        s.push_str(&format!(
            "    {{\"dest\": \"{}\", \"target\": \"{}\"}}{}\n",
            json_escape(&it.dest),
            json_escape(it.link_target.as_ref().unwrap()),
            if i + 1 < links.len() { "," } else { "" }
        ));
    }
    s.push_str("  ],\n");

    s.push_str("  \"patches\": [\n");
    for (i, p) in plan.patches.iter().enumerate() {
        s.push_str(&format!(
            "    {{\"dest\": \"{}\", \"old_runpath\": {}, \"new_runpath\": {}}}{}\n",
            json_escape(&p.dest),
            p.old_runpath
                .as_deref()
                .map_or("null".to_string(), |v| format!("\"{}\"", json_escape(v))),
            p.new_runpath
                .as_deref()
                .map_or("null".to_string(), |v| format!("\"{}\"", json_escape(v))),
            if i + 1 < plan.patches.len() { "," } else { "" }
        ));
    }
    s.push_str("  ],\n");

    s.push_str("  \"warnings\": [\n");
    for (i, w) in plan.warnings.iter().enumerate() {
        s.push_str(&format!(
            "    \"{}\"{}\n",
            json_escape(w),
            if i + 1 < plan.warnings.len() { "," } else { "" }
        ));
    }
    s.push_str("  ]\n}\n");

    std::fs::write(path, s).with_context(|| format!("write {}", path.display()))?;
    println!("manifest written: {}", path.display());
    Ok(())
}

fn uid0() -> bool {
    // geteuid works without /proc (distroless, scratch-based build steps).
    unsafe { libc::geteuid() == 0 }
}

#[cfg(test)]
mod guard_tests {
    use super::*;

    fn test_object(dest: &str, flavor: elfinfo::LibcFlavor) -> planner::PlannedObject {
        planner::PlannedObject {
            info: elfinfo::ElfInfo {
                real_path: PathBuf::from("/bin/true"),
                image_path: dest.to_string(),
                machine: 62,
                flavor,
                interp: Some("/lib/ld-musl-x86_64.so.1".to_string()),
                needed: Vec::new(),
                rpath: None,
                runpath: None,
                soname: None,
                verneed: Vec::new(),
            },
            kind: Kind::Binary,
        }
    }

    #[test]
    fn musl_fallback_uses_musl_default_dirs() {
        let root =
            std::env::temp_dir().join(format!("ldking-musl-fallback-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("opt/lib")).unwrap();
        std::fs::write(root.join("opt/lib/libz.so"), b"x").unwrap();

        let obj = test_object("/usr/bin/prog", elfinfo::LibcFlavor::Musl);
        let (dest, target) = link_into_default_dir(&root, &obj, "libz.so", "/opt/lib/libz.so")
            .unwrap()
            .expect("musl fallback link");
        assert!(
            dest == "/lib/libz.so" || dest == "/usr/lib/libz.so",
            "musl must not use a glibc multiarch dir: {dest}"
        );
        assert_eq!(target, "/opt/lib/libz.so");
        assert!(root.join(dest.trim_start_matches('/')).exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sysroot_prefix_is_matched_by_components() {
        let dest = "/sub/real";
        assert_eq!(
            symlink_alias(Path::new("/srv/root/sub/bin"), Path::new("/srv/root"), dest),
            Some("/sub/bin".to_string())
        );
        assert_eq!(
            symlink_alias(Path::new("/srv/rootx/bin"), Path::new("/srv/root"), dest),
            None,
            "a sibling with the same string prefix must not match"
        );
    }

    #[test]
    fn json_escaping_covers_control_characters() {
        assert_eq!(json_escape("a\"b\\c\nd\te"), "a\\\"b\\\\c\\nd\\te");
        assert_eq!(json_escape("\u{1}"), "\\u0001");
    }

    #[test]
    fn output_inside_sysroot_is_rejected() {
        assert!(out_is_inside_sysroot(
            Path::new("/srv/root/out"),
            Path::new("/srv/root")
        ));
        assert!(out_is_inside_sysroot(
            Path::new("/srv/root"),
            Path::new("/srv/root")
        ));
        assert!(!out_is_inside_sysroot(
            Path::new("/srv/rootfs"),
            Path::new("/srv/root")
        ));
        assert!(!out_is_inside_sysroot(
            Path::new("/tmp/out"),
            Path::new("/")
        ));
    }
}
