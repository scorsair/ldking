# Byte-identical transfer

`--no-patch` copies the closure without touching ELF files. Use it when the
bytes must survive the transfer: signed binaries, vendor artefacts, forensic
copies, or any pipeline that compares `md5sum` before and after.

## Command

```sh
ldking pack -b /usr/local/sbin/ocserv -o /out \
  --no-patch --manifest /out/manifest.json
```

```text
packed 12 file(s) into /out
verification skipped (--no-patch): no repairs, loader not run
md5: 12/12 identical
manifest written: /out/manifest.json
```

## What changes

Nothing inside regular files. ldking still:

- analyses ELF headers and builds the closure;
- mirrors absolute paths;
- recreates symlink chains with relative targets;
- writes the plan and an optional manifest.

It does **not**:

- shrink or extend `R[UN]PATH`;
- add `$ORIGIN`;
- set `DF_1_ORIGIN`;
- create fallback symlinks in loader default directories;
- call `patch` or rewrite `PT_INTERP`.

## Integrity

Every regular file is read once, hashed with md5 while it is written, and
recorded in the manifest:

```json
{
  "mode": "as-is",
  "verification": "as-is",
  "integrity": {
    "algorithm": "md5",
    "verified": true,
    "files": 12,
    "mismatches": 0
  },
  "patches": []
}
```

A byte-count mismatch (for example, the source changed while it was being read)
sets `"verified": false`; the manifest is still written and the process exits 3.
A read or write error aborts the run before a manifest is written. The manifest
md5 matches `md5sum` of the destination file.

md5 is an integrity check against accidental changes, not a collision-resistant
signature. Sign the manifest if the transport is untrusted.

## Preserved and not preserved

| Property | Preserved |
|---|---|
| File content | Yes |
| Unix permission bits | Yes |
| Absolute paths | Yes |
| Relative layout | Yes |
| Symlink target strings | No; links are recreated as relative |
| xattrs, including `security.capability` | No |
| mtime, owner, hardlinks | No |
| `ld.so.cache` | No; not copied or regenerated |

If the application depends on file capabilities, set them in the image layer or
add an explicit build step. If it depends on `ld.so.cache`, run `ldconfig` in
the final image or copy the cache explicitly with `--file`.

## Resolution check

By default, unresolved dependencies are warnings and the command exits 0. That
is expected: the original `R[UN]PATH` may be broken without repair.

Use `--check` to make unresolved dependencies fatal:

```sh
ldking pack -b /usr/local/sbin/ocserv -o /out --no-patch --check
```

Exit 3 means the tree is byte-identical but would not resolve as-is. Choose one:

- keep `--no-patch` and accept that the tree is not runnable;
- add the missing directory with `--ld-library-path` or `--file`;
- drop `--no-patch` and let ldking repair `R[UN]PATH`.

## Flag conflicts

| Combination | Result |
|---|---|
| `--no-patch --set-runpath` | Exit 2: `--set-runpath` would modify ELF |
| `--no-patch --no-verify` | Allowed; resolution simulation is skipped, md5 is still checked |
| `--no-patch --check` | Allowed; unresolved dependencies exit 3 |
| `--no-patch --no-verify --check` | Exit 2: contradictory |
| `--check` without `--no-patch` | Exit 2 |
| `--no-patch --strict-verify` | Exit 2; use `--check` |

## CI example

```sh
ldking pack -b ./mytool -o /out --no-patch --manifest manifest.json
jq -e '.mode == "as-is" and .integrity.verified == true' manifest.json
```

For the full schema see [manifest.md](manifest.md).
