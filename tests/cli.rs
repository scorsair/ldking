//! End-to-end tests for the Docker-oriented contract:
//! `ldking pack -b BIN -o DIR` mirrors the dependency closure, repairs
//! R[UN]PATH when needed, verifies resolution inside the assembled tree and
//! exits non-zero on failure. Fixtures are compiled with `cc`; tests skip
//! gracefully when no C compiler is available.

use std::path::{Path, PathBuf};
use std::process::Command;

fn have_cc() -> bool {
    Command::new("cc")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

struct Fixture {
    dir: PathBuf,
    main: PathBuf,
    lib: PathBuf,
}

/// Builds `libadd3.so` (shared lib) and `main` (exe) linked against it with a
/// deliberately long, nonexistent RUNPATH to exercise relocation.
fn build_fixture(tag: &str) -> Fixture {
    build_fixture_rpath(tag, "/opt/some/very/long/original/path")
}

fn build_fixture_rpath(tag: &str, rpath: &str) -> Fixture {
    let dir = std::env::temp_dir().join(format!("ldking-test-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("lib.c"),
        "int add3(int a, int b, int c) { return a + b + c; }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("main.c"),
        "extern int add3(int, int, int);\nint main(void) { return add3(1, 2, 3); }\n",
    )
    .unwrap();

    let lib = dir.join("libadd3.so");
    let main = dir.join("main");
    let ok = Command::new("cc")
        .args(["-shared", "-fPIC"])
        .arg("-o")
        .arg(&lib)
        .arg(dir.join("lib.c"))
        .status()
        .unwrap()
        .success();
    assert!(ok, "failed to build libadd3.so");
    let ok = Command::new("cc")
        .arg("-o")
        .arg(&main)
        .arg(dir.join("main.c"))
        .arg("-L")
        .arg(&dir)
        .arg("-ladd3")
        .arg(format!("-Wl,-rpath,{rpath}"))
        .status()
        .unwrap()
        .success();
    assert!(ok, "failed to build main");
    Fixture { dir, main, lib }
}

fn ldking() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_ldking"))
}

fn pack_out(args: &[&str]) -> (String, String, bool) {
    let out = Command::new(ldking()).args(args).output().unwrap();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.success(),
    )
}

fn run_code(args: &[&str]) -> (String, String, i32) {
    let out = Command::new(ldking()).args(args).output().unwrap();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

fn show(path: &Path) -> String {
    let out = Command::new(ldking())
        .arg("show")
        .arg(path)
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// `show` prints `rpath:` or `runpath:`, depending on which dynamic tag the
/// toolchain emitted. RHEL/Oracle Linux linkers often use DT_RPATH.
fn show_has_path_value(show: &str, value: &str) -> bool {
    show.lines().any(|line| {
        let line = line.trim();
        (line.starts_with("rpath:") || line.starts_with("runpath:")) && line.ends_with(value)
    })
}

fn unique_dir(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("ldking-root-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    p
}

fn walk(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    fn rec(p: &Path, out: &mut Vec<String>) {
        if let Ok(rd) = std::fs::read_dir(p) {
            for e in rd.flatten() {
                let path = e.path();
                if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    rec(&path, out);
                } else {
                    out.push(path.to_string_lossy().into_owned());
                }
            }
        }
    }
    rec(root, &mut out);
    out
}

#[test]
fn pack_mirrors_closure_repairs_rpath_and_runs() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    let fix = build_fixture("pack");
    let root = unique_dir("pack");
    let manifest =
        std::env::temp_dir().join(format!("ldking-manifest-{}.json", std::process::id()));

    let (out, err, ok) = pack_out(&[
        "pack",
        "-b",
        fix.main.to_str().unwrap(),
        "-o",
        root.to_str().unwrap(),
        "--manifest",
        manifest.to_str().unwrap(),
    ]);
    assert!(ok, "pack failed\nstdout:\n{out}\nstderr:\n{err}");

    // closure mirrored under the root: binary, next-to-binary lib, libc, loader
    let copied = walk(&root);
    assert!(copied.iter().any(|p| p.ends_with("/main")), "{copied:?}");
    assert!(
        copied.iter().any(|p| p.ends_with("libadd3.so")),
        "{copied:?}"
    );
    assert!(copied.iter().any(|p| p.contains("libc.so.6")), "{copied:?}");
    assert!(copied.iter().any(|p| p.contains("ld-linux")), "{copied:?}");
    // loader is reachable through its original absolute path
    assert!(root.join("lib64/ld-linux-x86-64.so.2").is_file());

    // rpath repair: broken build-time dirs dropped, $ORIGIN covers the lib
    let main_dest = copied
        .iter()
        .find(|p| p.ends_with("/main"))
        .unwrap()
        .clone();
    let s = show(Path::new(&main_dest));
    assert!(s.contains("$ORIGIN"), "show:\n{s}");
    assert!(!s.contains("original/path"), "show:\n{s}");

    // functional: run the packed binary (host provides /lib64 loader;
    // libadd3 resolves via the repaired $ORIGIN inside the tree)
    let st = Command::new(&main_dest).status().unwrap();
    assert_eq!(
        st.code(),
        Some(6),
        "packed binary did not compute add3(1,2,3)"
    );

    // manifest exists and describes the copy
    let m = std::fs::read_to_string(&manifest).unwrap();
    assert!(m.contains("\"binaries\""));
    assert!(m.contains("\"files\""));
    assert!(m.contains("\"symlinks\""));
    assert!(
        m.contains("\"glibc_required\": \"2.") || m.contains("\"glibc_required\": null"),
        "manifest:\n{m}"
    );

    let _ = std::fs::remove_dir_all(&fix.dir);
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_file(&manifest);
}

#[test]
fn pack_fails_when_dependency_unresolvable() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    // main linked against a lib in another directory that no search rule covers
    let fix = build_fixture("fail");
    let other = unique_dir("other");
    std::fs::create_dir_all(other.join("lib")).unwrap();
    std::fs::rename(&fix.lib, other.join("lib/libadd3.so")).unwrap();
    let root = unique_dir("fail");

    let (out, err, ok) = pack_out(&[
        "pack",
        "-b",
        fix.main.to_str().unwrap(),
        "-o",
        root.to_str().unwrap(),
        "--no-find-fallback",
    ]);
    assert!(
        !ok,
        "pack must fail on unresolvable closure\nstdout:\n{out}"
    );
    assert!(
        err.contains("verification failed") || err.contains("cannot resolve"),
        "stderr:\n{err}"
    );

    let _ = std::fs::remove_dir_all(&fix.dir);
    let _ = std::fs::remove_dir_all(&other);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn pack_exclude_skips_soname() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    let fix = build_fixture("excl");
    let root = unique_dir("excl");

    let (out, err, ok) = pack_out(&[
        "pack",
        "-b",
        fix.main.to_str().unwrap(),
        "-o",
        root.to_str().unwrap(),
        "--exclude",
        "libc.so.6",
        "--no-verify",
    ]);
    assert!(ok, "pack failed\nstdout:\n{out}\nstderr:\n{err}");
    let copied = walk(&root);
    assert!(
        !copied.iter().any(|p| p.contains("libc.so.6")),
        "{copied:?}"
    );
    assert!(copied.iter().any(|p| p.ends_with("libadd3.so")));

    let _ = std::fs::remove_dir_all(&fix.dir);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn patch_subcommand_rewrites_rpath() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    let fix = build_fixture("patch");
    let patched = fix.dir.join("main.patched");

    let out = Command::new(ldking())
        .args([
            "patch",
            fix.main.to_str().unwrap(),
            "--runpath",
            "$ORIGIN",
            "-o",
            patched.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "patch failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let s = show(&patched);
    assert!(
        s.contains("rpath:         $ORIGIN") || s.contains("runpath:       $ORIGIN"),
        "show:\n{s}"
    );

    // original long value must be gone
    let bytes = std::fs::read(&patched).unwrap();
    let text = bytes.iter().map(|&b| b as char).collect::<String>();
    assert!(!text.contains("/opt/some/very/long/original/path"));

    // run the patched binary with LD_LIBRARY_PATH pointing at the lib
    let st = Command::new(&patched)
        .env("LD_LIBRARY_PATH", &fix.dir)
        .status()
        .unwrap();
    assert_eq!(st.code(), Some(6));

    let _ = std::fs::remove_dir_all(&fix.dir);
}

#[test]
fn tree_walks_recursively() {
    let bin = if Path::new("/bin/true").is_file() {
        "/bin/true"
    } else {
        "/usr/bin/true"
    };
    if !Path::new(bin).is_file() {
        eprintln!("skipping: no /bin/true");
        return;
    }
    let out = Command::new(ldking())
        .arg("tree")
        .arg(bin)
        .output()
        .unwrap();
    assert!(out.status.success());
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("libc.so.6"), "tree:\n{s}");
    assert!(s.contains("ld-linux"), "tree:\n{s}");
}

#[test]
fn pack_binary_via_symlink_preserves_structure() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    let fix = build_fixture("ln-bin");
    // alias2 -> alias1 -> main
    std::os::unix::fs::symlink("main", fix.dir.join("alias1")).unwrap();
    std::os::unix::fs::symlink("alias1", fix.dir.join("alias2")).unwrap();
    let root = unique_dir("ln-bin");

    let (out, err, ok) = pack_out(&[
        "pack",
        "-b",
        fix.dir.join("alias2").to_str().unwrap(),
        "-o",
        root.to_str().unwrap(),
        "--manifest",
        std::env::temp_dir()
            .join(format!("ln-bin-m-{}.json", std::process::id()))
            .to_str()
            .unwrap(),
    ]);
    assert!(ok, "pack failed\nstdout:\n{out}\nstderr:\n{err}");

    let copied = walk(&root);
    // real file at the canonical path
    let _main_dest = copied
        .iter()
        .find(|p| p.ends_with("/main"))
        .unwrap()
        .clone();
    // every symlink of the chain is recreated
    assert!(
        copied.iter().any(|p| p.ends_with("/alias1")),
        "alias1 missing: {copied:?}"
    );
    assert!(
        copied.iter().any(|p| p.ends_with("/alias2")),
        "alias2 missing: {copied:?}"
    );
    // links point at the resolved file
    assert!(
        root.join("tmp/")
            .join(fix.dir.file_name().unwrap())
            .join("alias2")
            .is_file()
    );
    // execution through the alias path works: add3(1,2,3) = 6
    let alias_dest = copied
        .iter()
        .find(|p| p.ends_with("/alias2"))
        .unwrap()
        .clone();
    let st = Command::new(&alias_dest).status().unwrap();
    assert_eq!(st.code(), Some(6));

    let _ = std::fs::remove_dir_all(&fix.dir);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn pack_file_symlink_copies_link_file_and_dependencies() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    let fix = build_fixture("ln-file");
    std::os::unix::fs::symlink("libadd3.so", fix.dir.join("add3-link")).unwrap();
    let root = unique_dir("ln-file");

    let (out, err, ok) = pack_out(&[
        "pack",
        "-b",
        if Path::new("/bin/true").is_file() {
            "/bin/true"
        } else {
            "/usr/bin/true"
        },
        "-o",
        root.to_str().unwrap(),
        "--file",
        fix.dir.join("add3-link").to_str().unwrap(),
    ]);
    assert!(ok, "pack failed\nstdout:\n{out}\nstderr:\n{err}");

    let copied = walk(&root);
    // the symlink itself
    assert!(
        copied.iter().any(|p| p.ends_with("/add3-link")),
        "{copied:?}"
    );
    // the referenced real file
    assert!(
        copied.iter().any(|p| p.ends_with("/libadd3.so")),
        "{copied:?}"
    );
    // and its dependencies: libc must be in the closure too
    assert!(copied.iter().any(|p| p.contains("libc.so.6")), "{copied:?}");

    let _ = std::fs::remove_dir_all(&fix.dir);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn pack_file_symlink_with_dest_relinks_chain() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    let fix = build_fixture("ln-dest");
    std::os::unix::fs::symlink("libadd3.so", fix.dir.join("add3-link")).unwrap();
    let root = unique_dir("ln-dest");

    let (out, err, ok) = pack_out(&[
        "pack",
        "-b",
        if Path::new("/bin/true").is_file() {
            "/bin/true"
        } else {
            "/usr/bin/true"
        },
        "-o",
        root.to_str().unwrap(),
        "--file",
        &format!(
            "{}:/data/lib/libadd3.so",
            fix.dir.join("add3-link").to_str().unwrap()
        ),
    ]);
    assert!(ok, "pack failed\nstdout:\n{out}\nstderr:\n{err}");

    // file lands at the explicit DEST
    assert!(root.join("data/lib/libadd3.so").is_file());
    // the chain link points at DEST (relative, resolves inside the tree)
    let link_path = root
        .join("tmp/")
        .join(fix.dir.file_name().unwrap())
        .join("add3-link");
    let link = std::fs::read_link(&link_path).unwrap();
    assert!(
        !link.is_absolute(),
        "link target must be relative: {link:?}"
    );
    let resolved = link_path.parent().unwrap().join(&link);
    assert_eq!(
        std::fs::canonicalize(&resolved).unwrap(),
        std::fs::canonicalize(root.join("data/lib/libadd3.so")).unwrap()
    );

    let _ = std::fs::remove_dir_all(&fix.dir);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn pack_file_non_elf_is_plain_copy() {
    let root = unique_dir("plain");
    let conf = std::env::temp_dir().join(format!("ldking-conf-{}.txt", std::process::id()));
    std::fs::write(&conf, "key=value\n").unwrap();

    let (_out, err, ok) = pack_out(&[
        "pack",
        "-b",
        if Path::new("/bin/true").is_file() {
            "/bin/true"
        } else {
            "/usr/bin/true"
        },
        "-o",
        root.to_str().unwrap(),
        "--file",
        conf.to_str().unwrap(),
    ]);
    assert!(ok, "pack must not fail on non-ELF files\nstderr:\n{err}");
    let copied = walk(&root);
    assert!(
        copied
            .iter()
            .any(|p| p.ends_with(&format!("ldking-conf-{}.txt", std::process::id()))),
        "{copied:?}"
    );

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_file(&conf);
}

/// RHEL/Oracle Linux layout: libraries live in `/usr/lib64` and `/lib64` is a
/// *directory* symlink to it. PT_INTERP `/lib64/ld-linux-x86-64.so.2` must
/// still resolve inside the assembled tree, so the directory symlink has to be
/// recreated (regression test for the Oracle Linux 9 build).
#[test]
fn rhel_layout_dir_symlinks_are_recreated() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    let fix = build_fixture("rhel");
    let sysroot = unique_dir("rhel-sysroot");
    let out = unique_dir("rhel-out");

    std::fs::create_dir_all(sysroot.join("usr/lib64")).unwrap();
    std::fs::create_dir_all(sysroot.join("usr/lib")).unwrap();
    std::fs::create_dir_all(sysroot.join("tmp/fix")).unwrap();

    // Locate the host loader exactly as recorded in PT_INTERP.
    let interp_real = std::fs::canonicalize("/lib64/ld-linux-x86-64.so.2")
        .or_else(|_| std::fs::canonicalize("/lib/ld-linux-x86-64.so.2"))
        .expect("cannot locate the host dynamic loader");
    let libc_real = [
        "/usr/lib/x86_64-linux-gnu/libc.so.6",
        "/lib/x86_64-linux-gnu/libc.so.6",
        "/lib64/libc.so.6",
        "/usr/lib64/libc.so.6",
    ]
    .iter()
    .map(Path::new)
    .find(|p| p.is_file())
    .expect("cannot locate the host libc");
    for dir in ["usr/lib64", "usr/lib"] {
        std::fs::copy(&interp_real, sysroot.join(dir).join("ld-linux-x86-64.so.2")).unwrap();
        std::fs::copy(libc_real, sysroot.join(dir).join("libc.so.6")).unwrap();
    }
    std::fs::copy(&fix.lib, sysroot.join("tmp/fix/libadd3.so")).unwrap();
    std::fs::copy(&fix.main, sysroot.join("tmp/fix/main")).unwrap();
    // RHEL-style merged usr: /lib64 and /lib are directory symlinks.
    std::os::unix::fs::symlink("usr/lib64", sysroot.join("lib64")).unwrap();
    std::os::unix::fs::symlink("usr/lib", sysroot.join("lib")).unwrap();

    let (stdout, stderr, ok) = pack_out(&[
        "pack",
        "-b",
        sysroot.join("tmp/fix/main").to_str().unwrap(),
        "--sysroot",
        sysroot.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);
    assert!(ok, "pack failed\nstdout:\n{stdout}\nstderr:\n{stderr}");

    // The loader path must exist in the tree: /lib64 is a directory symlink.
    let lib64 = out.join("lib64");
    assert!(
        lib64.symlink_metadata().unwrap().file_type().is_symlink(),
        "/lib64 must be recreated as a symlink"
    );
    assert_eq!(
        std::fs::read_link(&lib64).unwrap().to_string_lossy(),
        "usr/lib64"
    );
    assert!(out.join("usr/lib64/ld-linux-x86-64.so.2").is_file());
    assert!(out.join("usr/lib64/libc.so.6").is_file());

    // Functional: the packed binary starts (host loader, $ORIGIN lib).
    let st = Command::new(out.join("tmp/fix/main")).status().unwrap();
    assert_eq!(st.code(), Some(6));
    // And the tree's own loader resolves the closure.
    let listing = Command::new(out.join("lib64/ld-linux-x86-64.so.2"))
        .arg("--list")
        .arg(out.join("tmp/fix/main"))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&listing.stdout);
    assert!(text.contains("libadd3.so"), "loader listing:\n{text}");

    let _ = std::fs::remove_dir_all(&fix.dir);
    let _ = std::fs::remove_dir_all(&sysroot);
    let _ = std::fs::remove_dir_all(&out);
}

/// ld.so honours LD_LIBRARY_PATH; ldking must do the same automatically.
#[test]
fn ld_library_path_env_is_honoured() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    let fix = build_fixture("env-ldlp");
    let libdir = unique_dir("envlib");
    std::fs::create_dir_all(&libdir).unwrap();
    std::fs::rename(&fix.lib, libdir.join("libadd3.so")).unwrap();
    let root = unique_dir("env-out");

    // Without the env var and without the last-resort search the library is
    // unreachable -> hard failure with hints.
    let (stdout, stderr, ok) = pack_out(&[
        "pack",
        "-b",
        fix.main.to_str().unwrap(),
        "-o",
        root.to_str().unwrap(),
        "--no-find-fallback",
    ]);
    assert!(
        !ok,
        "pack must fail without LD_LIBRARY_PATH\nstdout:\n{stdout}"
    );
    assert!(
        stderr.contains("cannot resolve `libadd3.so`"),
        "stderr:\n{stderr}"
    );
    assert!(stderr.contains("--ld-library-path"), "stderr:\n{stderr}");

    // With LD_LIBRARY_PATH (like ld.so) the closure resolves.
    let out = Command::new(ldking())
        .args([
            "pack",
            "-b",
            fix.main.to_str().unwrap(),
            "-o",
            root.to_str().unwrap(),
        ])
        .env("LD_LIBRARY_PATH", &libdir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "pack with LD_LIBRARY_PATH failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let copied = walk(&root);
    assert!(
        copied.iter().any(|p| p.ends_with("libadd3.so")),
        "{copied:?}"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("using LD_LIBRARY_PATH from the environment"),
        "the env source must be reported"
    );

    // --no-env ignores the variable: resolution fails again.
    let out = Command::new(ldking())
        .args([
            "pack",
            "-b",
            fix.main.to_str().unwrap(),
            "-o",
            root.to_str().unwrap(),
            "--no-env",
            "--no-find-fallback",
        ])
        .env("LD_LIBRARY_PATH", &libdir)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "--no-env must ignore LD_LIBRARY_PATH"
    );
    assert!(stderr.contains("cannot resolve `libadd3.so`"), "{stderr}");

    let _ = std::fs::remove_dir_all(&fix.dir);
    let _ = std::fs::remove_dir_all(&libdir);
    let _ = std::fs::remove_dir_all(&root);
}

/// When the repaired R[UN]PATH does not fit into the ELF (no dynstr space),
/// ldking must still produce a working tree: the library is exposed from a
/// default search directory through a relative symlink.
#[test]
fn repair_falls_back_to_default_dir_symlink() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    // Short baked-in rpath so the repaired value cannot fit in place.
    let fix = build_fixture_rpath("fallback", "/x");
    let libdir = unique_dir("fallback-lib");
    let deep = libdir.join("some/deep/library/directory");
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::rename(&fix.lib, deep.join("libadd3.so")).unwrap();
    let root = unique_dir("fallback-out");

    let out = Command::new(ldking())
        .args([
            "pack",
            "-b",
            fix.main.to_str().unwrap(),
            "-o",
            root.to_str().unwrap(),
        ])
        .env("LD_LIBRARY_PATH", &deep)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "pack failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("linking libraries into a default search directory"),
        "stdout:\n{stdout}"
    );

    // A link must exist in one of the loader's default directories and
    // resolve to the mirrored library.
    let defaults = [
        "usr/lib/x86_64-linux-gnu",
        "lib/x86_64-linux-gnu",
        "usr/lib64",
        "lib64",
        "usr/lib",
        "lib",
    ];
    let mut found = None;
    for d in defaults {
        let p = root.join(d).join("libadd3.so");
        if p.symlink_metadata().is_ok() {
            let resolved = std::fs::canonicalize(&p).unwrap();
            assert!(
                resolved.ends_with("libadd3.so"),
                "link {} resolves to {}",
                p.display(),
                resolved.display()
            );
            found = Some(p);
            break;
        }
    }
    let _link = found.expect("no default-dir symlink was created");

    // The ELF itself must stay untouched (the rpath repair did not fit).
    let main_dest = root
        .join("tmp")
        .join(fix.dir.file_name().unwrap())
        .join("main");
    let shown = show(&main_dest);
    assert!(
        shown.contains("runpath:       /x") || shown.contains("rpath:         /x"),
        "show:\n{shown}"
    );
    // Note: the authoritative runtime check is the chroot verification inside
    // `pack` (executed when running as root, e.g. in the CI container job).

    let _ = std::fs::remove_dir_all(&fix.dir);
    let _ = std::fs::remove_dir_all(&libdir);
    let _ = std::fs::remove_dir_all(&root);
}

/// Sonames are normally symlinks (libfoo.so.1 -> libfoo.so.1.2.3); repair
/// lookups must work by the soname, not only by the real file name.
#[test]
fn soname_symlink_is_repaired() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    let dir = std::env::temp_dir().join(format!("ldking-test-soname-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("lib.c"),
        "int add3(int a, int b, int c) { return a + b + c; }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("main.c"),
        "extern int add3(int, int, int);\nint main(void) { return add3(1, 2, 3); }\n",
    )
    .unwrap();
    // versioned library with a distinct soname
    let real = dir.join("libadd3.so.1.0.0");
    assert!(
        Command::new("cc")
            .args(["-shared", "-fPIC", "-Wl,-soname,libadd3.so.1", "-o"])
            .arg(&real)
            .arg(dir.join("lib.c"))
            .status()
            .unwrap()
            .success()
    );
    std::os::unix::fs::symlink("libadd3.so.1.0.0", dir.join("libadd3.so.1")).unwrap();
    let main = dir.join("main");
    assert!(
        Command::new("cc")
            .arg("-o")
            .arg(&main)
            .arg(dir.join("main.c"))
            .args(["-L"])
            .arg(&dir)
            .args(["-l:libadd3.so.1", "-Wl,-rpath,/nonexistent"])
            .status()
            .unwrap()
            .success()
    );

    // Move the library to a deep custom prefix: no rpath/cache/conf sees it.
    let libdir =
        std::env::temp_dir().join(format!("ldking-test-soname-lib-{}", std::process::id()));
    let deep = libdir.join("opt/some/deep/prefix/lib");
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::rename(&real, deep.join("libadd3.so.1.0.0")).unwrap();
    std::os::unix::fs::symlink("libadd3.so.1.0.0", deep.join("libadd3.so.1")).unwrap();
    let root = unique_dir("soname-out");

    let out = Command::new(ldking())
        .args([
            "pack",
            "-b",
            main.to_str().unwrap(),
            "-o",
            root.to_str().unwrap(),
        ])
        .env("LD_LIBRARY_PATH", &deep)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "pack failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    // both the soname symlink and the real file are copied
    let copied = walk(&root);
    assert!(
        copied.iter().any(|p| p.ends_with("libadd3.so.1")),
        "{copied:?}"
    );
    assert!(
        copied.iter().any(|p| p.ends_with("libadd3.so.1.0.0")),
        "{copied:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&libdir);
    let _ = std::fs::remove_dir_all(&root);
}

/// Last-resort filesystem search: a library no ld.so rule can see is still
/// found, with a warning; disabling the fallback makes pack fail.
#[test]
fn deep_search_fallback_finds_unlisted_library() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    // Isolated sysroot so the deep search is deterministic (it walks only the
    // sysroot, never the host filesystem / other tests).
    let fix = build_fixture("deep");
    let sysroot = unique_dir("deep-sysroot");
    std::fs::create_dir_all(sysroot.join("usr/lib64")).unwrap();
    std::fs::create_dir_all(sysroot.join("usr/lib")).unwrap();
    std::fs::create_dir_all(sysroot.join("tmp/fix")).unwrap();
    std::fs::create_dir_all(sysroot.join("opt/vendor/app/lib64")).unwrap();

    let interp_real = std::fs::canonicalize("/lib64/ld-linux-x86-64.so.2")
        .or_else(|_| std::fs::canonicalize("/lib/ld-linux-x86-64.so.2"))
        .expect("cannot locate the host dynamic loader");
    let libc_real = [
        "/usr/lib/x86_64-linux-gnu/libc.so.6",
        "/lib/x86_64-linux-gnu/libc.so.6",
        "/lib64/libc.so.6",
        "/usr/lib64/libc.so.6",
    ]
    .iter()
    .map(Path::new)
    .find(|p| p.is_file())
    .expect("cannot locate the host libc");
    for d in ["usr/lib64", "usr/lib"] {
        std::fs::copy(&interp_real, sysroot.join(d).join("ld-linux-x86-64.so.2")).unwrap();
        std::fs::copy(libc_real, sysroot.join(d).join("libc.so.6")).unwrap();
    }
    std::fs::copy(&fix.main, sysroot.join("tmp/fix/main")).unwrap();
    std::fs::copy(&fix.lib, sysroot.join("opt/vendor/app/lib64/libadd3.so")).unwrap();
    std::os::unix::fs::symlink("usr/lib64", sysroot.join("lib64")).unwrap();
    std::os::unix::fs::symlink("usr/lib", sysroot.join("lib")).unwrap();

    let root = unique_dir("deep-out");
    let main_path = sysroot.join("tmp/fix/main");
    let base = [
        "pack",
        "-b",
        main_path.to_str().unwrap(),
        "--sysroot",
        sysroot.to_str().unwrap(),
        "-o",
        root.to_str().unwrap(),
    ];

    // strict mode: must fail
    let mut strict = base.to_vec();
    strict.push("--no-find-fallback");
    let (_, stderr, ok) = pack_out(&strict);
    assert!(!ok, "strict mode must not find the library");
    assert!(
        stderr.contains("cannot resolve `libadd3.so`"),
        "stderr:
{stderr}"
    );

    // default mode: deep search finds and mirrors it
    let (stdout, stderr, ok) = pack_out(&base);
    assert!(
        ok,
        "deep search failed
stdout:
{stdout}
stderr:
{stderr}"
    );
    assert!(
        stderr.contains("deep filesystem search"),
        "expected a deep-search warning, stderr:
{stderr}"
    );
    let copied = walk(&root);
    let lib = copied
        .iter()
        .find(|p| p.ends_with("opt/vendor/app/lib64/libadd3.so"))
        .expect("library must be mirrored at its original path");
    assert!(std::path::Path::new(lib).is_file());

    let _ = std::fs::remove_dir_all(&fix.dir);
    let _ = std::fs::remove_dir_all(&sysroot);
    let _ = std::fs::remove_dir_all(&root);
}

/// `RUN` goes through /bin/sh, which does not expand braces; ldking must do it
/// itself: `--binary /path/{main,main2}` packs both.
#[test]
fn pack_expands_braces_in_binary_list() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    let fix = build_fixture("braces");
    let second = fix.dir.join("main2");
    std::fs::copy(&fix.main, &second).unwrap();
    let root = unique_dir("braces-out");
    let braced = format!("{}/{{main,main2}}", fix.dir.display());

    let (out, err, ok) = pack_out(&[
        "pack",
        "-b",
        &braced,
        "-o",
        root.to_str().unwrap(),
        "--no-find-fallback",
    ]);
    assert!(ok, "pack failed\nstdout:\n{out}\nstderr:\n{err}");

    let copied = walk(&root);
    assert!(copied.iter().any(|p| p.ends_with("/main")), "{copied:?}");
    assert!(copied.iter().any(|p| p.ends_with("/main2")), "{copied:?}");

    let _ = std::fs::remove_dir_all(&fix.dir);
    let _ = std::fs::remove_dir_all(&root);
}

/// Several values may follow a single flag: `-b main main2 -o DIR`.
#[test]
fn pack_accepts_multiple_binary_values() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    let fix = build_fixture("multibin");
    let second = fix.dir.join("main2");
    std::fs::copy(&fix.main, &second).unwrap();
    let root = unique_dir("multibin-out");

    let (out, err, ok) = pack_out(&[
        "pack",
        "-b",
        fix.main.to_str().unwrap(),
        second.to_str().unwrap(),
        "-o",
        root.to_str().unwrap(),
        "--no-find-fallback",
    ]);
    assert!(ok, "pack failed\nstdout:\n{out}\nstderr:\n{err}");

    let copied = walk(&root);
    assert!(copied.iter().any(|p| p.ends_with("/main")), "{copied:?}");
    assert!(copied.iter().any(|p| p.ends_with("/main2")), "{copied:?}");

    let _ = std::fs::remove_dir_all(&fix.dir);
    let _ = std::fs::remove_dir_all(&root);
}

/// `--file SRC:DEST` must never write outside --out via `..`.
#[test]
fn file_dest_cannot_escape_output_root() {
    let root = unique_dir("dest-escape");
    let src = std::env::temp_dir().join(format!("ldking-src-{}.txt", std::process::id()));
    std::fs::write(&src, b"payload").unwrap();
    let escaped_name = format!("ldking-escaped-{}.txt", std::process::id());
    let escaped = root.parent().unwrap().join(&escaped_name);
    let _ = std::fs::remove_file(&escaped);

    let dest = format!("../{escaped_name}");
    let arg = format!("{}:{dest}", src.display());
    let (out, err, ok) = pack_out(&[
        "pack",
        "-b",
        "/bin/true",
        "-o",
        root.to_str().unwrap(),
        "--file",
        &arg,
        "--no-find-fallback",
    ]);
    assert!(
        !ok,
        "pack must reject an escaping destination\nstdout:\n{out}"
    );
    assert!(
        err.contains("escapes the output directory"),
        "stderr:\n{err}"
    );
    assert!(
        !escaped.exists(),
        "file was written outside --out: {escaped:?}"
    );

    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_dir_all(&root);
}

/// Safe `..` components are normalized inside the tree, and relative image
/// paths get a leading slash.
#[test]
fn file_dest_is_normalized_inside_root() {
    let root = unique_dir("dest-normalize");
    let src = std::env::temp_dir().join(format!("ldking-src2-{}.txt", std::process::id()));
    std::fs::write(&src, b"payload").unwrap();

    let arg = format!("{}:opt/app/../conf/data.txt", src.display());
    let (out, err, ok) = pack_out(&[
        "pack",
        "-b",
        "/bin/true",
        "-o",
        root.to_str().unwrap(),
        "--file",
        &arg,
        "--no-find-fallback",
    ]);
    assert!(ok, "pack failed\nstdout:\n{out}\nstderr:\n{err}");
    assert!(
        root.join("opt/conf/data.txt").is_file(),
        "destination was not normalized: {:?}",
        walk(&root)
    );

    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_dir_all(&root);
}

/// `--no-verify` skips the final check but must still repair rpath; the
/// packed binary has to run.
#[test]
fn no_verify_still_repairs_rpath() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    let fix = build_fixture("noverify");
    let root = unique_dir("noverify-out");
    let (out, err, ok) = pack_out(&[
        "pack",
        "-b",
        fix.main.to_str().unwrap(),
        "-o",
        root.to_str().unwrap(),
        "--no-verify",
        "--no-find-fallback",
    ]);
    assert!(ok, "pack failed\nstdout:\n{out}\nstderr:\n{err}");
    assert!(
        out.contains("repairing rpath"),
        "repair did not run with --no-verify:\nstdout:\n{out}"
    );
    assert!(
        out.contains("verification skipped (--no-verify)"),
        "stdout:\n{out}"
    );

    let main_dest = walk(&root)
        .into_iter()
        .find(|p| p.ends_with("/main"))
        .expect("packed binary");
    let st = Command::new(&main_dest).status().unwrap();
    assert_eq!(st.code(), Some(6), "packed binary did not run");

    let _ = std::fs::remove_dir_all(&fix.dir);
    let _ = std::fs::remove_dir_all(&root);
}

/// An explicit --set-runpath that covers the dependency is kept verbatim.
#[test]
fn set_runpath_is_kept_when_it_resolves() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    let fix = build_fixture("setrp-ok");
    let root = unique_dir("setrp-ok-out");
    let (out, err, ok) = pack_out(&[
        "pack",
        "-b",
        fix.main.to_str().unwrap(),
        "-o",
        root.to_str().unwrap(),
        "--set-runpath",
        "$ORIGIN",
        "--no-find-fallback",
    ]);
    assert!(ok, "pack failed\nstdout:\n{out}\nstderr:\n{err}");

    let main_dest = walk(&root)
        .into_iter()
        .find(|p| p.ends_with("/main"))
        .unwrap();
    let s = show(Path::new(&main_dest));
    assert!(show_has_path_value(&s, "$ORIGIN"), "show:\n{s}");
    let st = Command::new(&main_dest).status().unwrap();
    assert_eq!(st.code(), Some(6));

    let _ = std::fs::remove_dir_all(&fix.dir);
    let _ = std::fs::remove_dir_all(&root);
}

/// An explicit --set-runpath that does not resolve must fail loudly instead of
/// being silently rewritten by the repair phase.
#[test]
fn set_runpath_is_not_silently_overwritten() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    let fix = build_fixture("setrp-bad");
    let root = unique_dir("setrp-bad-out");
    let (out, err, ok) = pack_out(&[
        "pack",
        "-b",
        fix.main.to_str().unwrap(),
        "-o",
        root.to_str().unwrap(),
        "--set-runpath",
        "/custom",
        "--no-find-fallback",
    ]);
    assert!(
        !ok,
        "pack must fail when --set-runpath cannot resolve\nstdout:\n{out}"
    );
    assert!(
        err.contains("--set-runpath"),
        "error must name the flag, stderr:\n{err}"
    );

    let main_dest = walk(&root)
        .into_iter()
        .find(|p| p.ends_with("/main"))
        .expect("binary was copied before verification");
    let s = show(Path::new(&main_dest));
    assert!(
        show_has_path_value(&s, "/custom"),
        "explicit value was rewritten: show:\n{s}"
    );

    let _ = std::fs::remove_dir_all(&fix.dir);
    let _ = std::fs::remove_dir_all(&root);
}

/// Static executables have no loader; --set-runpath must skip them (with a
/// dynamic binary in the same run still being patched).
#[test]
fn set_runpath_skips_static_binaries() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    let fix = build_fixture("mixed");
    let dir = fix.dir.clone();
    std::fs::write(dir.join("static.c"), "int main(void) { return 7; }\n").unwrap();
    let static_bin = dir.join("static-bin");
    let built = Command::new("cc")
        .arg("-static")
        .arg("-o")
        .arg(&static_bin)
        .arg(dir.join("static.c"))
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !built {
        eprintln!("skipping: static libc is not available");
        let _ = std::fs::remove_dir_all(&fix.dir);
        return;
    }

    let root = unique_dir("mixed-out");
    let (out, err, ok) = pack_out(&[
        "pack",
        "-b",
        fix.main.to_str().unwrap(),
        static_bin.to_str().unwrap(),
        "-o",
        root.to_str().unwrap(),
        "--set-runpath",
        "$ORIGIN",
        "--no-find-fallback",
    ]);
    assert!(ok, "pack failed\nstdout:\n{out}\nstderr:\n{err}");

    let copied = walk(&root);
    let dyn_dest = copied.iter().find(|p| p.ends_with("/main")).unwrap();
    let static_dest = copied.iter().find(|p| p.ends_with("/static-bin")).unwrap();
    assert_eq!(Command::new(dyn_dest).status().unwrap().code(), Some(6));
    assert_eq!(Command::new(static_dest).status().unwrap().code(), Some(7));

    let _ = std::fs::remove_dir_all(&fix.dir);
    let _ = std::fs::remove_dir_all(&root);
}

fn rd16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn rd32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn rd64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

/// Point DT_RPATH/DT_RUNPATH at an offset far outside DT_STRSZ.
fn corrupt_runpath_offset(path: &Path) {
    let mut b = std::fs::read(path).unwrap();
    let phoff = rd64(&b, 0x20) as usize;
    let phentsize = rd16(&b, 0x36) as usize;
    let phnum = rd16(&b, 0x38) as usize;
    let mut dynamic = None;
    for i in 0..phnum {
        let o = phoff + i * phentsize;
        if rd32(&b, o) == 2 {
            dynamic = Some((rd64(&b, o + 8) as usize, rd64(&b, o + 32) as usize));
        }
    }
    let (off, size) = dynamic.expect("no PT_DYNAMIC");
    for i in 0..size / 16 {
        let o = off + i * 16;
        let tag = rd64(&b, o);
        if tag == 29 || tag == 15 {
            b[o + 8..o + 16].copy_from_slice(&0x00ff_fff0u64.to_le_bytes());
            std::fs::write(path, b).unwrap();
            return;
        }
    }
    panic!("fixture has no DT_RPATH/DT_RUNPATH");
}

/// A corrupted dynstr offset must produce an error, never a panic.
#[test]
fn corrupt_elf_is_an_error_not_a_panic() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    let dir = std::env::temp_dir().join(format!("ldking-corrupt-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("m.c"), "int main(void){return 0;}\n").unwrap();
    let bin = dir.join("a");
    assert!(
        Command::new("cc")
            .arg("-o")
            .arg(&bin)
            .arg(dir.join("m.c"))
            .arg("-Wl,-rpath,/opt/abc")
            .status()
            .unwrap()
            .success()
    );
    corrupt_runpath_offset(&bin);

    let out = Command::new(ldking())
        .args(["patch", bin.to_str().unwrap(), "--runpath", "/x"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "corrupt ELF must be rejected");
    assert!(
        stderr.contains("outside DT_STRSZ"),
        "expected a bounds error, stderr:\n{stderr}"
    );
    assert!(!stderr.contains("panicked"), "patcher panicked:\n{stderr}");

    let _ = std::fs::remove_dir_all(&dir);
}

/// A bundle with no binaries (plugins/data only) is valid.
#[test]
fn pack_accepts_file_only_bundle() {
    let root = unique_dir("file-only");
    let src = std::env::temp_dir().join(format!("ldking-plugin-{}.cfg", std::process::id()));
    std::fs::write(&src, b"plugin config").unwrap();

    let (out, err, ok) = pack_out(&[
        "pack",
        "--file",
        src.to_str().unwrap(),
        "-o",
        root.to_str().unwrap(),
        "--no-find-fallback",
    ]);
    assert!(ok, "pack failed\nstdout:\n{out}\nstderr:\n{err}");
    let copied = walk(&root);
    assert!(
        copied
            .iter()
            .any(|p| p.ends_with(&format!("ldking-plugin-{}.cfg", std::process::id()))),
        "{copied:?}"
    );

    // Nothing at all is still an error.
    let (_, err, ok) = pack_out(&["pack", "-o", root.to_str().unwrap()]);
    assert!(!ok, "pack without inputs must fail");
    assert!(err.contains("nothing to pack"), "stderr:\n{err}");

    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_dir_all(&root);
}

/// --dry-run must surface resolution warnings instead of printing a clean plan.
#[test]
fn dry_run_reports_unresolved_dependencies() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    let fix = build_fixture("dryrun");
    let libdir = unique_dir("dryrun-lib");
    std::fs::create_dir_all(libdir.join("lib")).unwrap();
    std::fs::rename(&fix.lib, libdir.join("lib/libadd3.so")).unwrap();
    let root = unique_dir("dryrun-out");

    let (out, err, ok) = pack_out(&[
        "pack",
        "-b",
        fix.main.to_str().unwrap(),
        "-o",
        root.to_str().unwrap(),
        "--dry-run",
        "--no-find-fallback",
    ]);
    assert!(ok, "dry run failed\nstdout:\n{out}\nstderr:\n{err}");
    assert!(
        err.contains("cannot resolve `libadd3.so`"),
        "dry run hid the unresolved dependency, stderr:\n{err}"
    );
    assert!(out.contains("dry run: nothing written"), "stdout:\n{out}");
    assert!(!root.exists(), "dry run created the output tree");

    let _ = std::fs::remove_dir_all(&fix.dir);
    let _ = std::fs::remove_dir_all(&libdir);
}

/// `verify --root` checks an existing tree, including dangling symlinks.
#[test]
fn verify_root_checks_existing_tree() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    let fix = build_fixture("verify-root");
    let root = unique_dir("verify-root-out");
    let (out, err, ok) = pack_out(&[
        "pack",
        "-b",
        fix.main.to_str().unwrap(),
        "-o",
        root.to_str().unwrap(),
        "--no-find-fallback",
    ]);
    assert!(ok, "pack failed\nstdout:\n{out}\nstderr:\n{err}");

    let (out, err, ok) = pack_out(&["verify", "--root", root.to_str().unwrap()]);
    assert!(
        ok,
        "verify failed on a good tree\nstdout:\n{out}\nstderr:\n{err}"
    );
    assert!(out.contains("all dependencies resolve"), "stdout:\n{out}");

    // Replace the copied library with a dangling symlink: the link exists,
    // its target does not. Verification must not accept it.
    let lib = walk(&root)
        .into_iter()
        .find(|p| p.ends_with("libadd3.so"))
        .expect("copied library");
    std::fs::remove_file(&lib).unwrap();
    std::os::unix::fs::symlink("/nonexistent/libadd3.so", &lib).unwrap();

    let (out, err, ok) = pack_out(&["verify", "--root", root.to_str().unwrap()]);
    assert!(!ok, "verify accepted a dangling symlink\nstdout:\n{out}");
    assert!(err.contains("missing: `libadd3.so`"), "stderr:\n{err}");

    let _ = std::fs::remove_dir_all(&fix.dir);
    let _ = std::fs::remove_dir_all(&root);
}

/// A loader that cannot be spawned (e.g. non-executable interpreter) is a
/// warning by default and a failure with --strict.
#[test]
fn verify_strict_controls_live_check_failures() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let fix = build_fixture("verify-strict");
    let root = unique_dir("verify-strict-out");
    let (out, err, ok) = pack_out(&[
        "pack",
        "-b",
        fix.main.to_str().unwrap(),
        "-o",
        root.to_str().unwrap(),
        "--no-find-fallback",
    ]);
    assert!(ok, "pack failed\nstdout:\n{out}\nstderr:\n{err}");

    let loader = walk(&root)
        .into_iter()
        .find(|p| p.contains("ld-linux"))
        .expect("copied loader");
    std::fs::set_permissions(&loader, std::fs::Permissions::from_mode(0o644)).unwrap();

    let (out, err, ok) = pack_out(&["verify", "--root", root.to_str().unwrap()]);
    assert!(
        ok,
        "a spawn failure must be non-fatal by default\nstdout:\n{out}\nstderr:\n{err}"
    );
    assert!(
        err.contains("could not live-check") || err.contains("approximate"),
        "expected a warning, stderr:\n{err}"
    );

    let (_, err, ok) = pack_out(&["verify", "--root", root.to_str().unwrap(), "--strict"]);
    assert!(!ok, "--strict must fail when the loader cannot run");
    assert!(
        err.contains("verification failed") || err.contains("could not live-check"),
        "stderr:\n{err}"
    );

    let _ = std::fs::remove_dir_all(&fix.dir);
    let _ = std::fs::remove_dir_all(&root);
}

/// The manifest is a versioned contract with the effective options and the
/// verification status.
#[test]
fn manifest_has_schema_and_options() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    let fix = build_fixture("manifest-schema");
    let root = unique_dir("manifest-schema-out");
    let manifest = std::env::temp_dir().join(format!(
        "ldking-manifest-schema-{}.json",
        std::process::id()
    ));

    let (out, err, ok) = pack_out(&[
        "pack",
        "-b",
        fix.main.to_str().unwrap(),
        "-o",
        root.to_str().unwrap(),
        "--manifest",
        manifest.to_str().unwrap(),
        "--no-verify",
        "--no-find-fallback",
    ]);
    assert!(ok, "pack failed\nstdout:\n{out}\nstderr:\n{err}");
    let m = std::fs::read_to_string(&manifest).unwrap();
    for key in [
        "\"schema_version\": 1",
        "\"tool\": {\"name\": \"ldking\"",
        "\"out\":",
        "\"sysroot\":",
        "\"verification\": \"skipped\"",
        "\"options\":",
        "\"no_verify\": true",
        "\"no_find_fallback\": true",
    ] {
        assert!(m.contains(key), "manifest is missing {key}:\n{m}");
    }
    assert!(m.contains("\"mode\": \"patch\""), "manifest:\n{m}");
    assert!(
        !m.contains("\"integrity\""),
        "patch mode must not hash:\n{m}"
    );

    let _ = std::fs::remove_dir_all(&fix.dir);
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_file(&manifest);
}

/// --exclude/--include accept several values after one flag.
#[test]
fn exclude_accepts_multiple_values() {
    let root = unique_dir("multi-exclude");
    let (out, err, ok) = pack_out(&[
        "pack",
        "-b",
        "/bin/true",
        "-o",
        root.to_str().unwrap(),
        "--exclude",
        "libfoo.so",
        "libbar.so",
        "--dry-run",
        "--no-find-fallback",
    ]);
    assert!(ok, "pack failed\nstdout:\n{out}\nstderr:\n{err}");
    assert!(out.contains("dry run"), "stdout:\n{out}");
    let _ = std::fs::remove_dir_all(&root);
}

/// In-place patching is atomic and keeps the file mode.
#[test]
fn patch_preserves_permissions() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let fix = build_fixture_rpath("patch-mode", "/opt/original/path");
    std::fs::set_permissions(&fix.main, std::fs::Permissions::from_mode(0o750)).unwrap();

    let out = Command::new(ldking())
        .args(["patch", fix.main.to_str().unwrap(), "--runpath", "/opt/new"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "patch failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mode = std::fs::metadata(&fix.main).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o750, "mode changed to {mode:o}");
    assert!(show(&fix.main).contains("/opt/new"));

    let _ = std::fs::remove_dir_all(&fix.dir);
}

/// Exit codes distinguish usage errors (2), verification failures (3) and
/// generic runtime errors (1).
#[test]
fn exit_codes_are_distinct() {
    let root = unique_dir("exit-codes");

    let out = Command::new(ldking())
        .args(["pack", "-o", root.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "usage error code");

    let out = Command::new(ldking())
        .args([
            "pack",
            "-b",
            "/nonexistent/ldking-no-such-file",
            "-o",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "runtime error code");

    if have_cc() {
        let fix = build_fixture("exit-verify");
        let (out, err, ok) = pack_out(&[
            "pack",
            "-b",
            fix.main.to_str().unwrap(),
            "-o",
            root.to_str().unwrap(),
            "--no-find-fallback",
        ]);
        assert!(ok, "pack failed\nstdout:\n{out}\nstderr:\n{err}");
        let lib = walk(&root)
            .into_iter()
            .find(|p| p.ends_with("libadd3.so"))
            .unwrap();
        std::fs::remove_file(&lib).unwrap();
        let out = Command::new(ldking())
            .args(["verify", "--root", root.to_str().unwrap(), "--no-live"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(3), "verification error code");
        let _ = std::fs::remove_dir_all(&fix.dir);
    }

    let _ = std::fs::remove_dir_all(&root);
}

/// -q keeps stdout empty while warnings/errors stay on stderr.
#[test]
fn quiet_suppresses_informational_output() {
    let root = unique_dir("quiet");
    let (out, err, ok) = pack_out(&[
        "pack",
        "-b",
        "/bin/true",
        "-o",
        root.to_str().unwrap(),
        "--no-find-fallback",
        "-q",
    ]);
    assert!(ok, "pack failed\nstdout:\n{out}\nstderr:\n{err}");
    assert!(out.trim().is_empty(), "quiet stdout:\n{out}");

    let (out, err, ok) = pack_out(&[
        "verify",
        "--root",
        root.to_str().unwrap(),
        "--no-live",
        "-q",
    ]);
    assert!(ok, "verify failed\nstdout:\n{out}\nstderr:\n{err}");
    assert!(out.trim().is_empty(), "quiet verify stdout:\n{out}");

    let _ = std::fs::remove_dir_all(&root);
}

/// `--no-patch` must copy bytes verbatim: the original broken RUNPATH stays,
/// md5(src) == md5(dest), and the manifest records the as-is integrity block.
#[test]
fn no_patch_preserves_md5_and_manifest() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    let fix = build_fixture("nopatch");
    let root = unique_dir("nopatch-out");
    let manifest = std::env::temp_dir().join(format!(
        "ldking-nopatch-manifest-{}.json",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&manifest);

    let (out, err, ok) = pack_out(&[
        "pack",
        "-b",
        fix.main.to_str().unwrap(),
        "-o",
        root.to_str().unwrap(),
        "--no-patch",
        "--no-env",
        "--manifest",
        manifest.to_str().unwrap(),
    ]);
    assert!(ok, "pack failed\nstdout:\n{out}\nstderr:\n{err}");
    assert!(out.contains("md5:"), "stdout:\n{out}");
    assert!(
        out.contains("verification skipped (--no-patch)"),
        "stdout:\n{out}"
    );

    let copied = walk(&root);
    let main_dest = copied
        .iter()
        .find(|p| p.ends_with("/main"))
        .expect("packed binary")
        .clone();
    let lib_dest = copied
        .iter()
        .find(|p| p.ends_with("libadd3.so"))
        .expect("packed lib")
        .clone();

    assert_eq!(
        std::fs::read(&fix.main).unwrap(),
        std::fs::read(&main_dest).unwrap(),
        "binary bytes changed"
    );
    assert_eq!(
        std::fs::read(&fix.lib).unwrap(),
        std::fs::read(&lib_dest).unwrap(),
        "library bytes changed"
    );

    // The broken build-time RUNPATH must still be there: no repair in as-is mode.
    let s = show(Path::new(&main_dest));
    assert!(s.contains("original/path"), "runpath was modified:\n{s}");

    let m = std::fs::read_to_string(&manifest).unwrap();
    assert!(m.contains("\"mode\": \"as-is\""), "manifest:\n{m}");
    assert!(m.contains("\"algorithm\": \"md5\""), "manifest:\n{m}");
    assert!(m.contains("\"verified\": true"), "manifest:\n{m}");
    assert!(m.contains("\"mismatches\": 0"), "manifest:\n{m}");
    assert!(m.contains("\"md5\":"), "manifest:\n{m}");
    assert!(m.contains("\"patches\": ["), "manifest:\n{m}");
    assert!(!m.contains("\"new_runpath\""), "manifest:\n{m}");

    let _ = std::fs::remove_dir_all(&fix.dir);
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_file(&manifest);
}

#[test]
fn no_patch_rejects_set_runpath() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    let fix = build_fixture("nopatch-setrp");
    let root = unique_dir("nopatch-setrp-out");
    let (out, err, code) = run_code(&[
        "pack",
        "-b",
        fix.main.to_str().unwrap(),
        "-o",
        root.to_str().unwrap(),
        "--no-patch",
        "--set-runpath",
        "$ORIGIN",
    ]);
    assert_eq!(code, 2, "stdout:\n{out}\nstderr:\n{err}");
    assert!(err.contains("cannot be combined"), "stderr:\n{err}");

    let _ = std::fs::remove_dir_all(&fix.dir);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn no_patch_check_fails_on_broken_rpath() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    let fix = build_fixture("nopatch-check");
    let root = unique_dir("nopatch-check-out");
    let (out, err, code) = run_code(&[
        "pack",
        "-b",
        fix.main.to_str().unwrap(),
        "-o",
        root.to_str().unwrap(),
        "--no-patch",
        "--check",
        "--no-env",
    ]);
    assert_eq!(code, 3, "stdout:\n{out}\nstderr:\n{err}");
    assert!(err.contains("does not resolve"), "stderr:\n{err}");

    let _ = std::fs::remove_dir_all(&fix.dir);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn no_patch_no_verify_check_conflict() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    let fix = build_fixture("nopatch-conflict");
    let root = unique_dir("nopatch-conflict-out");
    let (out, err, code) = run_code(&[
        "pack",
        "-b",
        fix.main.to_str().unwrap(),
        "-o",
        root.to_str().unwrap(),
        "--no-patch",
        "--no-verify",
        "--check",
    ]);
    assert_eq!(code, 2, "stdout:\n{out}\nstderr:\n{err}");
    assert!(err.contains("cannot be combined"), "stderr:\n{err}");

    let _ = std::fs::remove_dir_all(&fix.dir);
    let _ = std::fs::remove_dir_all(&root);
}

/// `--no-patch --no-verify` skips even the resolution simulation, but md5 is
/// still computed and verified.
#[test]
fn no_patch_no_verify_skips_resolution_but_keeps_md5() {
    if !have_cc() {
        eprintln!("skipping: no cc");
        return;
    }
    let fix = build_fixture("nopatch-noverify");
    let root = unique_dir("nopatch-noverify-out");
    let manifest = std::env::temp_dir().join(format!(
        "ldking-nopatch-noverify-{}.json",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&manifest);

    let (out, err, ok) = pack_out(&[
        "pack",
        "-b",
        fix.main.to_str().unwrap(),
        "-o",
        root.to_str().unwrap(),
        "--no-patch",
        "--no-verify",
        "--no-env",
        "--manifest",
        manifest.to_str().unwrap(),
    ]);
    assert!(ok, "pack failed\nstdout:\n{out}\nstderr:\n{err}");
    assert!(out.contains("md5:"), "stdout:\n{out}");
    assert!(
        !err.contains("does not resolve"),
        "resolution check ran despite --no-verify:\nstderr:\n{err}"
    );
    let m = std::fs::read_to_string(&manifest).unwrap();
    assert!(m.contains("\"verified\": true"), "manifest:\n{m}");
    assert!(m.contains("\"mode\": \"as-is\""), "manifest:\n{m}");

    let _ = std::fs::remove_dir_all(&fix.dir);
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_file(&manifest);
}
