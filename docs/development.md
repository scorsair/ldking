# Development

## Toolchain

Rust **1.88** (edition 2024). CI builds and tests on the minimum version.

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --all -- --check
cargo build --release
```

Integration tests compile small C fixtures with `cc` and skip gracefully when no
C compiler is available.

## Make targets

| Target | What it does |
|---|---|
| `make build` | Release build for `x86_64-unknown-linux-musl` |
| `make test` | Release tests on the musl target |
| `make check` | `cargo fmt --check` and `cargo clippy -D warnings` |
| `make dist` | Static artifact, versioned copy and SHA-256 files in `dist/` |
| `make packages` | `.deb` and `.rpm` via nfpm, with SHA-256 files |
| `make verify` | Runs the artifact in Oracle Linux 9 and distroless/static |
| `make verify-packages` | Installs deb/rpm in `debian:12` and `oraclelinux:9` |
| `make release` | `dist` + `packages` |
| `make clean` | Removes build output and `dist/` |

`make build` needs the musl target:

```sh
rustup target add x86_64-unknown-linux-musl
```

## Packaging

`make packages` renders `packaging/nfpm.yaml` with the version from `Cargo.toml`
and builds:

```text
dist/ldking_<version>-1_amd64.deb
dist/ldking-<version>-1.x86_64.rpm
```

It uses nfpm 2.49.0. If it is not on `PATH`, pass `NFPM=/path/to/nfpm`.
`make verify-packages` installs both packages in containers and runs
`ldking --version`; set `CONTAINER=docker` on machines without podman.

The packages are unsigned; their `.sha256` files are published next to them.

## Oracle Linux 9 / RHEL 9

Oracle Linux 9 ships Rust and glibc 2.34:

```sh
dnf install -y rust cargo gcc
cargo build --release --locked
cargo test --release --locked
```

For the static artifact:

```sh
dnf install -y rust cargo gcc musl-gcc
rustup target add x86_64-unknown-linux-musl
cargo build --release --locked --target x86_64-unknown-linux-musl
```

Red Hat-family distributions use a merged-usr layout. `/lib64`, `/lib` and `/bin`
are recreated as directory symlinks, so `PT_INTERP` paths such as
`/lib64/ld-linux-x86-64.so.2` resolve.

## CI jobs

- `ci` — fmt, clippy, tests, release build, smoke pack.
- `msrv` — build and test on Rust 1.88.
- `oraclelinux9` — build and test inside `oraclelinux:9`.
- `static-musl` — `make dist`, musl tests, static assertion, deb/rpm build and
  install smoke tests, manifest schema, run in Oracle Linux 9 and distroless/static.
- `docs` — markdownlint for `README.md` and `docs/`.

## Project layout

| Path | Responsibility |
|---|---|
| `src/main.rs` | CLI, command flow, verification orchestration, manifest |
| `src/planner.rs` | Closure BFS, plan items, patches |
| `src/resolver.rs` | `ld.so` search order, sysroot and cache lookup |
| `src/elfinfo.rs` | ELF parsing: interpreter, needed, runpath, versions |
| `src/patcher.rs` | In-place `R[UN]PATH` and `PT_INTERP` surgery |
| `src/copier.rs` | Materialise files, symlinks and md5 hashes |
| `src/paths.rs` | Image-path mapping and normalisation |
| `src/ldconf.rs` | `ld.so.conf` and `ldconfig -p` handling |
| `src/brace.rs` | Brace expansion for CLI arguments |
| `packaging/nfpm.yaml` | deb/rpm package template |
| `tests/cli.rs` | End-to-end tests with compiled fixtures |

## Adding a test

Integration tests build fixtures with `cc` and run the binary through
`CARGO_BIN_EXE_ldking`. For a new flag, add a case to `tests/cli.rs` that asserts
both behaviour and exit code. Prefer a real fixture over mocking ELF internals.

## Docs

```sh
npx --yes markdownlint-cli2@0.14.0
```

Configuration lives in `.markdownlint-cli2.jsonc`. Line length is disabled for
tables and commands; every fenced block needs a language.

## Release

1. `make dist packages` builds the static artifact and both packages with checksums.
2. `make verify` runs the binary in Oracle Linux 9 and distroless/static.
3. `make verify-packages` installs the deb/rpm in `debian:12` and `oraclelinux:9`.
4. Tag the release. The Release workflow uploads `dist/ldking*`, including the
   binary, `.deb`, `.rpm` and their `.sha256` files.
