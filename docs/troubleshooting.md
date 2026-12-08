# Troubleshooting

Start with the symptom, then use the diagnostic commands.

| Symptom | Likely cause | Fix |
|---|---|---|
| `No such file or directory` for an existing binary | `PT_INTERP` path is missing | Copy the loader to the exact path |
| `libfoo.so.1: cannot open shared object file` | Soname or symlink missing from the tree | Re-run pack; check `show`; add with `--file` |
| `version 'GLIBC_2.34' not found` | Build glibc is newer than runtime | Pin build and runtime to the same generation |
| `GLIBC_PRIVATE` mismatch | Loader and libc are from different builds | Use one libc/loader pair |
| Library is found only on the host | It is visible through `ld.so.cache` or `LD_LIBRARY_PATH` | `--ld-library-path`, `--sysroot`, or copy the cache |
| `dlopen` plugin is missing | Static analysis cannot see runtime plugin names | `--file /path/plugin.so` |
| Works on host, fails in image | Host paths or environment leaked into resolution | `--no-env`, inspect `show`, use `--sysroot` |
| Non-root verification warning | Live `chroot` needs root | Run as root in Docker, or use `--strict-verify` |
| musl loader ignores `--list` | musl does not implement it | Rely on simulation; that is expected |
| `--no-patch` tree does not run | Original `R[UN]PATH` was broken | Expected; use `--check` or drop `--no-patch` |
| md5 mismatch in as-is mode | Short write, full disk, source changed during read | Check the manifest and filesystem |

## Diagnose a binary

```sh
ldking show /out/usr/local/bin/mytool
ldking tree /out/usr/local/bin/mytool
readelf -l /out/usr/local/bin/mytool   # PT_INTERP
readelf -d /out/usr/local/bin/mytool   # NEEDED, RPATH, RUNPATH
readelf -V /out/usr/local/bin/mytool   # GLIBC versions
```

`show` is usually enough: it prints the interpreter path, every `DT_NEEDED`
entry, `R[UN]PATH` and the required glibc symbols.

## Missing interpreter

The kernel reads `PT_INTERP` and loads that exact path. A missing loader produces
`ENOENT`, which shells report as `No such file or directory` even when the binary
exists.

Check the path:

```sh
readelf -l /out/app | grep -A1 INTERP
```

Copy the loader to the mirrored path. `ldking pack` already does this for the
closure; a manually assembled tree often misses it.

## Missing library or soname

`DT_NEEDED` records the soname, not the real file name. A tree can contain
`libfoo.so.1.2.3` and still fail because `libfoo.so.1` is missing.

```sh
ldking show /out/app | grep -A10 needed
find /out -name 'libfoo.so*'
```

Re-run `pack`; it recreates soname symlinks. For a plugin or a vendor library,
add it explicitly:

```sh
ldking pack -b /opt/app/bin/app -o /out --file /opt/vendor/libfoo.so.1
```

## GLIBC version errors

```text
version `GLIBC_2.34' not found
```

The binary was built against a newer glibc than the runtime. Pin both stages to
the same distribution generation, or build against the older runtime.

`GLIBC_PRIVATE` is stricter: the loader and libc must come from the same build.
Do not mix a newer loader with an older libc.

## Cache-only libraries

A library registered in `ld.so.cache` but absent from `R[UN]PATH` is invisible to
a naive copy. ldking queries `ldconfig -p`, so it can still find and copy it.

If you assemble the tree without ldking, pass the directory explicitly:

```sh
ldking pack -b /opt/app/bin/tool -o /out \
  --ld-library-path /usr/local/lib64
```

Copying `/etc/ld.so.cache` from the build host is usually wrong: it contains host
paths. Run `ldconfig` in the final image instead.

## Plugins loaded with dlopen

Static analysis cannot see names passed to `dlopen`. Add every plugin:

```sh
ldking pack -b /opt/app/bin/server -o /out \
  --file /opt/app/plugins/auth.so \
  --file /opt/app/plugins/tls.so
```

If the plugin itself is ELF, its dependencies are closed too.

## Verification works differently without root

The exact check runs the loader inside the tree with `chroot`. Without root,
ldking uses an overlay approximation and emits a warning. The in-tree simulation
is still enforced. To make approximate loader failures fatal:

```sh
ldking pack ... --strict-verify
ldking verify --root /out --strict
```

## As-is mode does not run

That is expected. `--no-patch` intentionally leaves `R[UN]PATH` untouched, so a
tree with a broken path stays broken. Use `--check` to detect it:

```sh
ldking pack ... --no-patch --check
```

Exit 3 means the bytes are identical but the tree is not runnable as-is.

## Exit codes

| Code | Meaning |
|---|---|
| `2` | Invalid arguments or conflicting flags |
| `3` | Unresolved dependency, loader failure or md5 mismatch |
| `1` | Runtime or I/O failure |

For flag conflicts see [byte-identical.md](byte-identical.md#flag-conflicts).
