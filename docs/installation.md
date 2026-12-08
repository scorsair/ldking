# Installation

## Requirements

- Linux, x86_64.
- The prebuilt binary is static: no glibc, no package manager, no shell needed.
- It can run inside a build stage based on Debian, Ubuntu, Oracle Linux, Alpine
  or distroless/scratch.

ldking does not need root for normal packing. A precise live loader check uses
`chroot`; without root it falls back to an approximate overlay check (see
[Limitations](limitations.md)).

## Prebuilt static binary (recommended)

```sh
VERSION=1.0.0
BASE="https://github.com/scorsair/ldking/releases/download/v${VERSION}"
curl -fsSLO "${BASE}/ldking-linux-amd64"
curl -fsSLO "${BASE}/ldking-linux-amd64.sha256"
sha256sum -c ldking-linux-amd64.sha256
install -m 0755 ldking-linux-amd64 /usr/local/bin/ldking
```

Pin `VERSION` in real builds. Verify the checksum before installing.

## Packages

Every release includes an unsigned `.deb` and `.rpm`. The binary is static, so
the packages have no dependencies:

```sh
# Debian / Ubuntu
sudo dpkg -i ldking_1.0.0-1_amd64.deb

# Oracle Linux / RHEL / Fedora
sudo rpm -i ldking-1.0.0-1.x86_64.rpm

ldking --version
```

Each package has a matching `.sha256` file next to it:

```sh
sha256sum -c ldking_1.0.0-1_amd64.deb.sha256
```

Packages are not GPG-signed. Verify the checksum, or build from source if your
policy requires a signed artefact.

## Verify the installation

```sh
ldking --version
ldking show /bin/ls
```

`show` should print the interpreter, architecture, `DT_NEEDED`, `R[UN]PATH` and
glibc symbol requirements.

## From source

```sh
cargo install --locked ldking
```

A source build links the host glibc. It is fine for local use, but the binary is
tied to the glibc of the machine that compiled it.

## Static build (same as release artifacts)

```sh
git clone https://github.com/scorsair/ldking
cd ldking
make build     # target/x86_64-unknown-linux-musl/release/ldking
make dist      # dist/ldking-linux-amd64, versioned copy, SHA-256 files
make verify    # runs the artifact in Oracle Linux 9 and distroless/static
```

`make build` needs the `x86_64-unknown-linux-musl` target:

```sh
rustup target add x86_64-unknown-linux-musl
```

## Supported platforms

- **Debian 12+ / Ubuntu 22.04+**: merged-usr layout (`/lib`, `/lib64`, `/bin`
  symlinks) is recreated in the tree.
- **Oracle Linux 9 / RHEL 9 / Fedora**: supported; see
  [development](development.md#oracle-linux-9--rhel-9) for the toolchain.
- **distroless / scratch**: the packed tree contains libc, the loader and the
  interpreter path, so `COPY /out/ /` is enough.
- **musl targets**: resolution and closure work; the live `--list` check is not
  available because musl loaders do not implement it.

## MSRV

Rust **1.88** (edition 2024). CI builds and tests on 1.88 on every change.
