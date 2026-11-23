# ldking

[![Crates.io](https://img.shields.io/crates/v/ldking.svg)](https://crates.io/crates/ldking)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.88%2B-orange.svg)](https://www.rust-lang.org)
[![Build](https://github.com/scorsair/ldking/actions/workflows/ci.yml/badge.svg)](https://github.com/scorsair/ldking/actions/workflows/ci.yml)

**ldking** copies an ELF binary together with its *full dependency closure* into a target
directory — [lddtree](https://wiki.gentoo.org/wiki/Hardened/PaX_Utilities)-style — and repairs
`R[UN]PATH` when needed. It is designed to run *inside* a Docker build container: it does not
build images or generate Dockerfiles, it just guarantees that the assembled tree resolves
every dependency and exits non-zero if it does not.

```
$ ldking pack -b /usr/local/bin/mytool -o /out
plan:
  + [exe ] /usr/local/bin/mytool                                  <- /usr/local/bin/mytool
  + [lib ] /usr/lib/x86_64-linux-gnu/libfoo.so.1                  -> /usr/lib/x86_64-linux-gnu/libfoo.so.1.0.0
  + [lib ] /usr/lib/x86_64-linux-gnu/libfoo.so.1.0.0              <- /usr/lib/x86_64-linux-gnu/libfoo.so.1.0.0
  + [intp] /usr/lib/x86_64-linux-gnu/ld-linux-x86-64.so.2         <- /usr/lib/x86_64-linux-gnu/ld-linux-x86-64.so.2
  + [lib ] /lib64/ld-linux-x86-64.so.2                            -> /usr/lib/x86_64-linux-gnu/ld-linux-x86-64.so.2
  + [lib ] /usr/lib/x86_64-linux-gnu/libc.so.6                    <- /usr/lib/x86_64-linux-gnu/libc.so.6
packed 6 file(s) into /out
verification: all dependencies resolve inside the tree
```

## Why

Distroless images contain no shell, no package manager and no ldconfig — you cannot "just run
ldd and copy". ldking solves the last-mile problem of minimal container images:

- **Pure Rust ELF parsing** ([goblin](https://crates.io/crates/goblin)) instead of executing
  `ldd` — safe for untrusted binaries and architecture-independent.
- **Loader-faithful resolution**: it reproduces the glibc/musl `ld.so` search order
  (`DT_RPATH` → `LD_LIBRARY_PATH` (also taken from the environment) → `DT_RUNPATH` →
  `ld.so.cache` → `ld.so.conf` → default dirs, with `$ORIGIN` expansion). The cache is
  queried through the stable `ldconfig -p` text interface instead of parsing the binary
  cache file, whose format is an implementation detail that changed between glibc releases.
  This finds libraries reachable only through the cache (e.g. `/usr/local/lib64` registered
  by `ldconfig`). As a last resort, a bounded whole-tree search finds a soname that no
  loader rule can see (custom prefixes, stale caches); candidates are validated by ELF
  machine and `DT_SONAME`, picked in a deterministic preference order and reported as a
  warning.
- **Verifiable contract**: after packing, ldking *simulates* the target-tree resolution for
  every copied object, repairs broken search rules, then runs the real loader
  (`chroot <out> <interp> --list <dest>`) — exit 0 means the tree is self-contained.
  With `--no-verify` the loader/simulation check is skipped, but rpath repair still runs.

## Features

- **Full closure**: binary + all recursive dependencies, including libc and the dynamic
  loader. Paths are mirrored, so the tree merges into `/` of the target image as is.
- **rpath repair**: during verification, `R[UN]PATH` directories that do not exist in the
  target tree are dropped (like `patchelf --shrink-rpath`) and missing directories are added
  (`$ORIGIN` when the library sits next to the object). All edits are in-place ELF surgery —
  the file is never rebuilt. When the repaired value cannot fit into the ELF (no spare
  dynstr space), ldking falls back to exposing the library from a loader default directory
  through a relative symlink, so the tree still works without touching the binary.
- **`DF_1_ORIGIN` safety**: when a repaired `R[UN]PATH` uses `$ORIGIN`, ldking sets the
  `DF_1_ORIGIN` flag in `DT_FLAGS_1` so the token also expands in secure-execution mode
  (setuid transitions).
- **Symlink contracts**: every path you specify through a symlink (binary `-b`, extra file
  `--file`) resolves to the real file and preserves the structure — the whole symlink chain
  is recreated with relative targets that always resolve inside the tree, robust to
  merged-usr layouts (`/lib → usr/lib`).
- **`--file SRC[:DEST]`**: extra files and plugins; if the payload is a dynamic ELF object,
  its dependencies are closed too. Non-ELF payloads are copied as plain files.
- **JSON manifest** (`--manifest`): machine-readable record of every copy, symlink, patch
  and warning for CI pipelines.
- **32/64-bit, glibc/musl/uClibc awareness**, glibc symbol-version report
  (`GLIBC_2.34` max) from `.gnu.version_r`.

## Install

### Prebuilt static binary (recommended)

Releases ship `ldking-linux-amd64` (plus a versioned `ldking-<version>-linux-amd64`)
— a **fully static musl build with no glibc
dependency** that runs on any x86_64 Linux distribution: Oracle Linux/RHEL,
Debian/Ubuntu, Alpine, distroless and `scratch`. Download it, verify the
checksum and run it — no runtime libraries required.

```sh
VERSION=0.1.0
BASE="https://github.com/scorsair/ldking/releases/download/v${VERSION}"
curl -fsSLO "${BASE}/ldking-linux-amd64"
curl -fsSLO "${BASE}/ldking-linux-amd64.sha256"
sha256sum -c ldking-linux-amd64.sha256   # both files in the same directory
chmod +x ldking-linux-amd64
```

### From source

```sh
cargo install ldking          # host-native build (links the system's glibc)
```

### Static build (same as release artifacts)

```sh
git clone https://github.com/scorsair/ldking
cd ldking
make build                    # target/x86_64-unknown-linux-musl/release/ldking
make dist                     # dist/ldking-linux-amd64, dist/ldking-<ver>-linux-amd64, .sha256
make verify                   # runs the artifact in oraclelinux:9 + distroless
```

A glibc-linked build is tied to the glibc of the machine that compiled it
(modern Rust std uses glibc 2.39 `pidfd_*` symbols, for example), which is why
the release artifact is built against musl. Use `make build` (or the CI
artifact) whenever the binary must run on a different distribution.

## Usage

```
ldking pack [-b BIN...] [--file SRC...] -o DIR [OPTIONS]
ldking verify --root DIR [--no-live] [--strict]
ldking tree|show|patch ...
```

### pack

```sh
ldking pack -b /usr/local/bin/mytool -o /out
```

Several binaries can be packed in one run, either as repeated flags, as values
after a single flag, or with brace expressions. Brace expansion is performed by
ldking itself because `RUN` executes commands through `/bin/sh`, which does not
expand braces:

```sh
ldking pack -b /usr/bin/bash -b /usr/bin/less -o /out
ldking pack -b /usr/bin/bash /usr/bin/less -o /out
ldking pack -b /usr/bin/{bash,less,env,logger,sed} -o /out
ldking pack -b /usr/lib/foo/{libfoo,libbar}.so.1 -o /out
# plugins/data only, no binary:
ldking pack --file /opt/app/plugins/{a.so,b.so} -o /out
```

| Option | Description |
|--------|-------------|
| `-b, --binary <PATH>...` | Binaries to pack; repeat the flag, list several values, or use braces |
| `-o, --out <DIR>` | Target directory (becomes an image root) |
| `--sysroot <DIR>` | Resolve dependencies against this tree instead of `/` |
| `--ld-library-path <DIRS>` | Extra search dirs, like `LD_LIBRARY_PATH` |
| `--exclude <SONAME>...` | Never copy a library with this soname; several values/repeated flags |
| `--include <SONAME>...` | Cancel `--exclude` for this soname (it does not add new dependencies) |
| `--set-runpath <VALUE>` | Explicit `RUNPATH` override on every dynamically linked binary; static ones are skipped and the value is authoritative |
| `--file SRC[:DEST]...` | Extra file/plugin; ELF dependencies are closed. Several values and braces are accepted |
| `--manifest <PATH>` | Write a JSON manifest |
| `--no-verify` | Skip the final simulation/loader check (repair still runs) |
| `--no-find-fallback` | Disable the last-resort whole-tree soname search |
| `--no-env` | Ignore `LD_LIBRARY_PATH` from the process environment |
| `--strict-verify` | Treat approximate (non-root) loader failures as fatal |
| `--dry-run` | Print the plan (including warnings) and exit without writing |
| `-q, --quiet` | Suppress informational output; warnings/errors stay on stderr |

### verify

`verify --root` re-checks a tree that already exists (for example after several
`pack` runs into the same directory). It is read-only: it walks every ELF file,
simulates ld.so resolution and optionally runs the loader. Dangling symlinks are
reported as missing, and `--strict` makes non-root loader failures fatal.

```sh
ldking verify --root /out
ldking verify --root /out --no-live    # simulation only
ldking verify --root /out -q           # exit status only
```

### tree / show / patch

```sh
ldking tree /usr/bin/objdump              # recursive dependency tree
ldking show /usr/bin/objdump              # interp, arch, needed, R[UN]PATH, glibc versions
ldking patch ./tool --runpath '$ORIGIN'   # in-place R[UN]PATH surgery
```

## Docker recipes

### Distroless (recommended)

```dockerfile
# Pin both stages to the same Debian release: the packed libc/loader must match
# the runtime base.
FROM rust:1-bookworm AS build
COPY . /src
WORKDIR /src
RUN cargo build --release

# Static ldking release binary, checksum-verified (pin the version in real builds).
ARG LDKING_VERSION=0.1.0
RUN curl -fsSLo /tmp/ldking-linux-amd64 \
      "https://github.com/scorsair/ldking/releases/download/v${LDKING_VERSION}/ldking-linux-amd64" \
 && curl -fsSLo /tmp/ldking-linux-amd64.sha256 \
      "https://github.com/scorsair/ldking/releases/download/v${LDKING_VERSION}/ldking-linux-amd64.sha256" \
 && cd /tmp && sha256sum -c ldking-linux-amd64.sha256 \
 && install -m 0755 ldking-linux-amd64 /usr/local/bin/ldking

RUN ldking pack -b /src/target/release/mytool -o /out

FROM gcr.io/distroless/base-debian12
COPY --from=build /out/ /
# Paths are mirrored: the binary stays at /src/target/release/mytool unless you
# move it with `--file SRC:/usr/local/bin/mytool`.
ENTRYPOINT ["/src/target/release/mytool"]
```

The tree mirrors absolute paths (`/out/usr/lib/...`), so `COPY /out/ /` merges it into `/`
and the loader's default search paths find everything without any patching in the common
case.

### FROM scratch

Reuse the `build` stage from above; the closure already includes libc and the loader:

```dockerfile
# ...same `FROM rust:1-bookworm AS build` stage as above...
FROM scratch
COPY --from=build /out/ /
ENTRYPOINT ["/src/target/release/mytool"]
```

### In CI

```sh
ldking pack -b ./mytool -o /out --manifest manifest.json
```

Failures exit non-zero with the exact missing dependency, so `docker build` stops at the
offending layer. Exit codes are stable:

| Code | Meaning |
|------|---------|
| `0` | success |
| `1` | runtime/I/O failure |
| `2` | invalid arguments (clap also uses 2 for parse errors) |
| `3` | verification failed |

Raw loader diagnostics (`ld.so --list`) go to stderr, so stdout stays limited to the plan,
patch list and verification summary.

## How it works

```
            ┌────────────┐   1. analyse (goblin): PT_INTERP, DT_NEEDED,
 binary ───►│  analyse   │      DT_RPATH/RUNPATH, e_machine, .gnu.version_r
            └─────┬──────┘
                  ▼
            ┌────────────┐   2. resolve: ld.so search order against the
            │  resolve   │      sysroot (rpath/$ORIGIN → LDLP → runpath →
            └─────┬──────┘      ld.so.conf → default dirs), BFS + dedupe
                  ▼
            ┌────────────┐   3. materialise: mirror paths, symlink chains
            │ materialise│      (relative targets), permissions preserved
            └─────┬──────┘
                  ▼
            ┌────────────┐   4. verify: simulate ld.so inside the tree,
            │   verify   │      repair R[UN]PATH (shrink + $ORIGIN),
            └─────┬──────┘      chroot + real loader `--list`
                  ▼
            /out  ──►  COPY into any image
```

### Verification contract

1. **Simulation** — for every copied ELF object, every `DT_NEEDED` entry must resolve
   inside the assembled tree (using the object's own `R[UN]PATH` with `$ORIGIN` mapped to
   its destination directory, the tree's `ld.so.conf`, and the loader's default dirs).
2. **Repair** — otherwise, directories that do not exist in the tree are dropped from the
   object's `R[UN]PATH` and the missing directory is added (`$ORIGIN` when the library sits
   next to the object). All edits are in-place: strings are replaced when they fit or moved
   into unused `dynstr` space found via referenced-interval tracking; new dynamic entries
   only use spare `DT_NULL` slots. If nothing fits, the library is linked into a default
   search directory of the tree instead (relative symlink), leaving the ELF untouched.
3. **Re-simulation** — the repair loop repeats until everything resolves.
4. **Live check** — the real loader runs inside the tree
   (`chroot <out> <interp> --list <dest>`, or an overlay approximation without root) and the
   output is scanned for missing-library reports.

Static binaries skip the live check. musl loaders do not implement `--list`; for those the
simulation is still enforced and a note is printed.

## Manifest

```json
{
  "schema_version": 1,
  "tool": { "name": "ldking", "version": "0.1.0" },
  "out": "/out",
  "sysroot": "/",
  "verification": "ok",
  "options": {
    "ld_library_path": null,
    "set_runpath": null,
    "exclude": [],
    "include": [],
    "no_verify": false,
    "no_find_fallback": false,
    "no_env": false,
    "strict_verify": false
  },
  "glibc_required": "2.34",
  "binaries":  [ { "src": "/usr/local/bin/mytool", "dest": "/usr/local/bin/mytool" } ],
  "files":     [ { "src": "/usr/lib/x86_64-linux-gnu/libc.so.6", "dest": "/usr/lib/x86_64-linux-gnu/libc.so.6", "kind": "lib" } ],
  "symlinks":  [ { "dest": "/lib64/ld-linux-x86-64.so.2", "target": "../usr/lib/x86_64-linux-gnu/ld-linux-x86-64.so.2" } ],
  "patches":   [ { "dest": "/usr/local/bin/mytool", "old_runpath": "/opt/broken", "new_runpath": "$ORIGIN" } ],
  "warnings":  []
}
```

`out`/`sysroot` are canonical paths, `schema_version` is bumped on breaking
changes, `verification` is `ok` or `skipped` (`--no-verify`), and `options`
records the effective inputs. CI can therefore assert:

```sh
jq -e '.verification == "ok" and (.warnings | length) == 0' manifest.json
```

## Limitations

- `dlopen`-ed plugins are invisible to static analysis — add them with `--file`.
- Adding a *new* dynamic entry requires a spare `DT_NULL` slot; when absent, repairs fall
  back to shrinking / default-dir symlinks, and explicit `--set-runpath` may fail with
  rebuild guidance.
- Patching supports little-endian ELF only (big-endian parsing works, patching refuses).
- The non-root verification runs the loader with a host overlay and is approximate: it
  emits a warning instead of failing (the in-tree simulation is still enforced). Run as
  root in Docker for the exact `chroot` check, or pass `--strict-verify`.
- `LD_LIBRARY_PATH` from the environment participates in resolution (as it does for
  `ld.so`) unless `--no-env` is given; the source is reported as a warning.
- The last-resort whole-tree search is a heuristic: it is bounded, deterministic and
  validated, but for strict reproducibility pass `--no-find-fallback` in CI.

## Development

```sh
cargo test          # unit + integration tests (fixtures are compiled with cc when available)
cargo clippy --all-targets
cargo build --release
```

MSRV is **1.88** (edition 2024 + let-chains), enforced by the CI `msrv` job.

### Building on Oracle Linux 9 / RHEL 9

Oracle Linux 9 ships Rust 1.97 in AppStream and glibc 2.34:

```sh
dnf install -y rust cargo gcc
cargo build --release --locked
cargo test --release --locked
```

For a binary that runs everywhere, build the static musl artifact instead
(`make build`); this needs the `x86_64-unknown-linux-musl` target:

```sh
dnf install -y rust cargo gcc musl-gcc
rustup target add x86_64-unknown-linux-musl   # if using rustup; dnf rust ships no rustup
cargo build --release --locked --target x86_64-unknown-linux-musl
```

Distributions with a merged-usr layout (RHEL/Oracle Linux/Fedora, Debian 12+)
are fully supported: `/lib64`, `/lib` and `/bin` directory symlinks are
recreated in the packed tree, so `PT_INTERP` paths such as
`/lib64/ld-linux-x86-64.so.2` resolve. CI builds and tests in `oraclelinux:9`
on every change and verifies the static artifact there.

## License

[MIT](LICENSE)
