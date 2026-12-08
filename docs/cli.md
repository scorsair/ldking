# CLI reference

Verified against ldking 1.0.0. The built-in help is authoritative:

```sh
ldking --help
ldking <command> --help
```

## Synopsis

```text
ldking pack   [OPTIONS] --out <DIR>
ldking verify [OPTIONS] --root <DIR>
ldking tree   [OPTIONS] <PATH>
ldking show   [OPTIONS] <PATH>
ldking patch  [OPTIONS] <PATH>
```

## Exit codes

| Code | Meaning |
|---|---|
| `0` | Success |
| `1` | Runtime or I/O failure |
| `2` | Invalid arguments, conflicting flags (clap also uses 2 for parse errors) |
| `3` | Verification failed: unresolved dependency, loader check, or md5 mismatch |

`stdout` carries the plan, patch list, hash summary and manifest path. Warnings
and loader diagnostics go to `stderr`. With `--quiet`, informational output is
suppressed but warnings and errors remain.

## `pack`

```text
ldking pack -b <BIN>... -o <DIR> [OPTIONS]
```

| Option | Description |
|---|---|
| `-b, --binary <PATH>...` | Binaries to pack. Repeat the flag, pass several values, or use braces |
| `-o, --out <DIR>` | Target directory; becomes an image root (`/usr`, `/lib`, ...) |
| `--sysroot <DIR>` | Resolve dependencies against this tree instead of `/` |
| `--ld-library-path <DIRS>` | Extra search directories, like `LD_LIBRARY_PATH` |
| `--exclude <SONAME>...` | Never copy a library with this soname. Several values or repeated flags |
| `--include <SONAME>...` | Cancel `--exclude` for this soname; does not add new dependencies |
| `--set-runpath <VALUE>` | Authoritative `RUNPATH` override on every dynamic binary; static binaries are skipped |
| `--file <SRC[:DEST]>...` | Extra files or plugins. ELF dependencies are closed. Braces are accepted |
| `--manifest <PATH>` | Write a JSON manifest |
| `--no-patch` | Copy bytes exactly: no `R[UN]PATH` repair, no ELF edits; md5 is verified |
| `--check` | With `--no-patch`: fail if dependencies do not resolve without repair |
| `--no-verify` | Skip the final simulation/loader check; rpath repair still runs |
| `--no-find-fallback` | Disable the last-resort whole-tree soname search |
| `--no-env` | Ignore `LD_LIBRARY_PATH` from the process environment |
| `--strict-verify` | Treat approximate non-root loader failures as fatal |
| `--dry-run` | Print the plan and warnings, then exit without writing |
| `-q, --quiet` | Suppress informational output |

Flag interactions:

- `--no-patch` + `--set-runpath` → exit 2.
- `--check` requires `--no-patch`.
- `--no-verify` + `--check` → exit 2.
- `--no-patch` + `--strict-verify` → exit 2; use `--check` instead.

See [pack.md](pack.md) for workflows and [byte-identical.md](byte-identical.md)
for `--no-patch`.

## `verify`

```text
ldking verify --root <DIR> [OPTIONS]
```

| Option | Description |
|---|---|
| `--root <DIR>` | Tree root to check |
| `--no-live` | Skip the live loader check; simulation only |
| `--strict` | Treat approximate non-root loader failures as fatal |
| `-q, --quiet` | Suppress informational output; missing dependencies remain on stderr |

`verify` is read-only. It walks every ELF object, simulates `ld.so` resolution
and optionally runs the loader. Dangling symlinks count as missing.

## `tree`

```text
ldking tree <PATH> [OPTIONS]
```

| Option | Description |
|---|---|
| `--sysroot <DIR>` | Tree root the paths are resolved against (default `/`) |
| `--ld-library-path <DIRS>` | Extra search directories |

Prints the recursive dependency tree with resolved paths.

## `show`

```text
ldking show <PATH> [OPTIONS]
```

| Option | Description |
|---|---|
| `--sysroot <DIR>` | Tree root the paths are resolved against (default `/`) |

Prints interpreter, architecture, libc flavor, `DT_NEEDED`, `R[UN]PATH`, SONAME
and the required glibc symbol versions.

## `patch`

```text
ldking patch <PATH> [OPTIONS]
```

| Option | Description |
|---|---|
| `--runpath <VALUE>` | New `R[UN]PATH`; in-place surgery, shorter values always fit |
| `--interp <PATH>` | New `PT_INTERP`; must not be longer than the current value |
| `-o, --output <PATH>` | Write a new file instead of patching in place |

Use `patch` for one-off repairs. `pack` performs the same surgery automatically
for the copied tree.

## Environment

| Variable | Effect |
|---|---|
| `LD_LIBRARY_PATH` | Participates in resolution unless `--no-env` is given |
| `SOURCE_DATE_EPOCH` | Used by the project build and release targets, not by ldking itself |

Resolution from the environment is reported as a warning so CI can pass
`--no-env` for reproducible results.
