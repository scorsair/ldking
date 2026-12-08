# Packing a tree

`pack` copies one or more binaries, their full dependency closure and the
required symlinks into an output directory. The result is an image root: copying
`/out/` into `/` of a container image is enough.

## First pack

```sh
ldking pack -b /usr/local/bin/mytool -o /out
```

```text
plan:
  + [exe ] /usr/local/bin/mytool                          <- /usr/local/bin/mytool
  + [lib ] /usr/lib/x86_64-linux-gnu/libc.so.6            <- /usr/lib/x86_64-linux-gnu/libc.so.6
  + [intp] /usr/lib/x86_64-linux-gnu/ld-linux-x86-64.so.2 <- /usr/lib/x86_64-linux-gnu/ld-linux-x86-64.so.2
packed 3 file(s) into /out
verification: all dependencies resolve inside the tree
```

The plan is printed before anything is written, so `--dry-run` is useful for
reviewing closure changes in a pull request.

## Path mirroring

Absolute paths are preserved inside `--out`. A dependency at
`/usr/lib/x86_64-linux-gnu/libc.so.6` becomes
`/out/usr/lib/x86_64-linux-gnu/libc.so.6`. This is why the tree can be merged
into `/` without rewriting loader paths.

Symlink chains are recreated as relative links that resolve inside the tree,
including merged-usr layouts such as `/lib64 -> usr/lib64`.

## Several binaries

```sh
ldking pack -b /usr/bin/bash -b /usr/bin/less -o /out
ldking pack -b /usr/bin/bash /usr/bin/less -o /out
ldking pack -b /usr/bin/{bash,less,env,logger,sed} -o /out
```

ldking expands braces itself because `RUN` executes commands through `/bin/sh`,
which does not perform brace expansion.

## Extra files and plugins

`--file` copies non-ELF payloads and closes ELF dependencies when the payload is
an object:

```sh
ldking pack -b /usr/local/bin/app -o /out \
  --file /opt/app/config.yaml:/etc/app/config.yaml \
  --file /opt/app/plugins/{auth.so,tls.so}
```

`dlopen`-ed plugins cannot be discovered statically. List them with `--file`.

## Excludes and includes

```sh
ldking pack -b /usr/bin/mytool -o /out --exclude libnss_systemd.so.2
ldking pack -b /usr/bin/mytool -o /out \
  --exclude libfoo.so.1 --include libfoo.so.1
```

`--include` cancels an exclude for that soname. It does not add a dependency
that was never in the closure.

## Alternate sysroot and search paths

```sh
ldking pack -b /opt/app/bin/tool -o /out --sysroot /tmp/rootfs
ldking pack -b /opt/app/bin/tool -o /out \
  --ld-library-path /opt/app/lib:/usr/local/lib64
```

Use `--no-env` in CI to ignore `LD_LIBRARY_PATH` from the build environment.

## Choose the right mode

| Goal | Mode |
|---|---|
| Build a working tree; repair `R[UN]PATH` if needed | `pack` |
| Copy bytes exactly; md5 must match | `pack --no-patch` |
| Repair paths but skip the loader check | `pack --no-verify` |
| Fail if the as-is tree does not resolve | `pack --no-patch --check` |

`--no-verify` still repairs ELF files. For byte-identical output read
[byte-identical.md](byte-identical.md).

## Dry run and quiet output

```sh
ldking pack -b /usr/local/bin/mytool -o /out --dry-run
ldking pack -b /usr/local/bin/mytool -o /out -q
```

`--dry-run` writes nothing and exits 0 even when dependencies are unresolved.
Warnings still explain what would fail.

## Next steps

- [Byte-identical transfer](byte-identical.md)
- [Manifest and CI checks](manifest.md)
- [Docker recipes](docker.md)
- [CLI reference](cli.md)
