# How it works

ldking assembles a tree that `ld.so` can resolve inside a minimal image. It does
not run `ldd`; it parses ELF and reproduces the loader rules itself.

## Pipeline

```text
binary
  │
  ▼
analyse      goblin: PT_INTERP, DT_NEEDED, R[UN]PATH,
  │          e_machine, .gnu.version_r
  ▼
resolve      ld.so search order against the sysroot,
  │          BFS over dependencies, dedupe by real path
  ▼
materialise  mirror absolute paths, recreate symlink chains,
  │          copy files and preserve permissions
  ▼
verify       simulate resolution inside the tree,
  │          repair R[UN]PATH when needed,
  │          run the real loader when possible
  ▼
/out
```

## Analyse

For every ELF object ldking reads:

- `PT_INTERP` — the absolute path to the loader;
- `DT_NEEDED` — sonames, not file names;
- `DT_RPATH` / `DT_RUNPATH`;
- `e_machine` and ELF class;
- `.gnu.version_r` — required `GLIBC_x.y` / `GLIBC_PRIVATE` symbols;
- `DT_SONAME` for libraries.

32-bit and 64-bit ELF are supported, as are glibc, musl and uClibc objects.
Parsing is safe for untrusted binaries and does not execute them.

## Resolve

The search order follows `ld.so`:

1. `DT_RPATH`, when `DT_RUNPATH` is absent;
2. `LD_LIBRARY_PATH` (unless `--no-env`);
3. `DT_RUNPATH`;
4. `ld.so.cache`;
5. `ld.so.conf` directories;
6. loader default directories.

`$ORIGIN`, `$LIB` and `$PLATFORM` are expanded. The cache is queried through
`ldconfig -p` instead of parsing the binary cache format, which changed between
glibc releases.

Resolution is breadth-first. Each dependency is deduplicated by canonical path,
so hard-linked or repeatedly referenced libraries are copied once.

If no loader rule finds a soname, a bounded whole-tree search runs. Candidates
are validated by ELF machine and `DT_SONAME`, selected deterministically and
reported as warnings. Disable it with `--no-find-fallback` for strict CI.

## Materialise

Paths are mirrored: `/usr/lib/...` becomes `/out/usr/lib/...`. Symlinks are
recreated as relative links that resolve inside the tree, including merged-usr
layouts such as `/lib64 -> usr/lib64`.

Directory symlinks are created before files so that paths such as
`/lib64/ld-linux-x86-64.so.2` exist before the loader is written.

## Verify and repair

1. **Simulate** every `DT_NEEDED` against the assembled tree, using the object's
   own `R[UN]PATH`, the tree's `ld.so.conf` and loader defaults.
2. **Repair** when a dependency does not resolve:
   - remove `R[UN]PATH` directories that do not exist in the tree, similar to
     `patchelf --shrink-rpath`;
   - add the missing directory (`$ORIGIN` when the library sits next to the
     object);
   - write strings in place when they fit, or into unused `dynstr` space found by
     referenced-interval tracking;
   - use spare `DT_NULL` slots for new dynamic entries;
   - set `DF_1_ORIGIN` when `$ORIGIN` is used, so it also expands in
     secure-execution mode;
   - if nothing fits, link the library into a default search directory with a
     relative symlink and leave the ELF untouched.
3. **Re-simulate** after repairs.
4. **Live check** with the real loader:
   `chroot <out> <interp> --list <dest>`. Without root ldking uses an overlay
   approximation and warns instead of failing; `--strict-verify` makes that
   fatal.

Static binaries skip the live check. musl loaders do not implement `--list`; the
in-tree simulation is still enforced.

## Why not ldd

`ldd` executes the loader and resolves paths relative to the host. Inside a
distroless or scratch build stage there is no `ldd`, no shell and often no
loader at the expected path. It also cannot distinguish a target-tree path from
a host path. ldking parses the same metadata and evaluates it against the
explicit sysroot instead.

## As-is mode

`--no-patch` skips the repair phase entirely: steps 1 and 3 still run unless
`--no-verify` is given, but step 2 and the live loader check do not. md5 is
computed while files are copied. See [byte-identical.md](byte-identical.md).

## Limits

The boundaries of this model are listed in [limitations.md](limitations.md);
the practical failure modes are in [troubleshooting.md](troubleshooting.md).
