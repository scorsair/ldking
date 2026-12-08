# Manifest

`--manifest` writes a machine-readable record of what was copied, linked,
patched or skipped. The manifest is designed for CI: it contains the effective
options, the resolution result and optional integrity hashes.

## Schema

`schema_version` is `1`. New fields are additive; the version changes only for
breaking changes.

```json
{
  "schema_version": 1,
  "tool": { "name": "ldking", "version": "1.0.0" },
  "out": "/out",
  "sysroot": "/",
  "verification": "ok",
  "mode": "patch",
  "options": {
    "ld_library_path": null,
    "set_runpath": null,
    "exclude": [],
    "include": [],
    "no_verify": false,
    "no_find_fallback": false,
    "no_env": false,
    "strict_verify": false,
    "no_patch": false,
    "check": false
  },
  "glibc_required": "2.34",
  "binaries": [
    { "src": "/usr/local/bin/mytool", "dest": "/usr/local/bin/mytool" }
  ],
  "files": [
    {
      "src": "/usr/lib/x86_64-linux-gnu/libc.so.6",
      "dest": "/usr/lib/x86_64-linux-gnu/libc.so.6",
      "kind": "lib"
    }
  ],
  "symlinks": [
    {
      "dest": "/lib64/ld-linux-x86-64.so.2",
      "target": "../usr/lib/x86_64-linux-gnu/ld-linux-x86-64.so.2"
    }
  ],
  "patches": [
    {
      "dest": "/usr/local/bin/mytool",
      "old_runpath": "/opt/broken",
      "new_runpath": "$ORIGIN"
    }
  ],
  "warnings": []
}
```

## Fields

| Field | Meaning |
|---|---|
| `out`, `sysroot` | Canonical paths used by the run |
| `verification` | `ok`, `skipped` (`--no-verify`) or `as-is` (`--no-patch`) |
| `mode` | `patch` or `as-is` |
| `options` | Effective flags; useful for reproducing the run |
| `glibc_required` | Highest required `GLIBC_x.y`, or `null` |
| `binaries` | Executables explicitly packed |
| `files` | Libraries, interpreters and extra files |
| `symlinks` | Recreated links and their relative targets |
| `patches` | ELF edits applied; empty in `as-is` mode |
| `warnings` | Non-fatal notes from planning and verification |

`kind` is `lib`, `interp` or `bin`.

## As-is mode

With `--no-patch` the manifest gains an integrity block and per-file hashes:

```json
{
  "schema_version": 1,
  "verification": "as-is",
  "mode": "as-is",
  "integrity": {
    "algorithm": "md5",
    "verified": true,
    "files": 8,
    "mismatches": 0
  },
  "binaries": [
    {
      "src": "/bin/ls",
      "dest": "/bin/ls",
      "size": 11807104,
      "md5": "56aced94aca2aeebb4ac0bf8f40a18f6"
    }
  ],
  "patches": []
}
```

If md5 verification fails, the manifest is still written with
`"verified": false`, `"mismatches"` greater than zero, and the command exits 3.

## CI assertions

Patch mode:

```sh
jq -e '.schema_version == 1
       and .verification == "ok"
       and (.warnings | length) == 0' manifest.json
```

As-is mode:

```sh
jq -e '.schema_version == 1
       and .mode == "as-is"
       and .integrity.verified == true
       and .integrity.mismatches == 0' manifest.json
```

Check that no ELF surgery happened:

```sh
jq -e '.patches == []' manifest.json
```

Check the glibc ceiling:

```sh
jq -r '.glibc_required' manifest.json
```

## Notes

- Symlinks do not carry md5 values; they have no file content.
- `files` includes non-ELF payloads copied with `--file`.
- `verification` is `skipped` only in patch mode with `--no-verify`.
- Manifest write happens after verification. A failed `--check` exits before a
  manifest is written; an md5 mismatch writes the manifest first and then exits 3.
