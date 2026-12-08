# ldking

[![Crates.io](https://img.shields.io/crates/v/ldking.svg)](https://crates.io/crates/ldking)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.88%2B-orange.svg)](https://www.rust-lang.org)
[![Build](https://github.com/scorsair/ldking/actions/workflows/ci.yml/badge.svg)](https://github.com/scorsair/ldking/actions/workflows/ci.yml)

**ldking** copies an ELF binary with its full dependency closure
(lddtree-style) into a target directory, mirrors absolute paths, repairs
`R[UN]PATH` when needed, and proves the assembled tree resolves. It runs inside
a Docker build container: no daemon, no Dockerfile generation.

## Install

```sh
VERSION=1.0.0
BASE="https://github.com/scorsair/ldking/releases/download/v${VERSION}"
curl -fsSLO "${BASE}/ldking-linux-amd64"
curl -fsSLO "${BASE}/ldking-linux-amd64.sha256"
sha256sum -c ldking-linux-amd64.sha256
install -m 0755 ldking-linux-amd64 /usr/local/bin/ldking
```

Other options: [installation](docs/installation.md).

Release packages (`.deb`, `.rpm`) are attached to every release; see
[Packages](docs/installation.md#packages).

## Quick start

```sh
ldking pack -b /usr/local/bin/mytool -o /out
```

```text
plan:
  + [exe ] /usr/local/bin/mytool
  + [lib ] /usr/lib/x86_64-linux-gnu/libc.so.6
  + [intp] /usr/lib/x86_64-linux-gnu/ld-linux-x86-64.so.2
packed 3 file(s) into /out
verification: all dependencies resolve inside the tree
```

`/out` is an image root: use `COPY --from=build /out/ /`. For distroless,
scratch and CI recipes see [Docker](docs/docker.md).

## Documentation

- [Installation](docs/installation.md)
- [CLI reference](docs/cli.md)
- [Packing a tree](docs/pack.md)
- [Byte-identical transfer](docs/byte-identical.md)
- [Manifest](docs/manifest.md)
- [Docker recipes](docs/docker.md)
- [How it works](docs/how-it-works.md)
- [Troubleshooting](docs/troubleshooting.md)
- [Limitations](docs/limitations.md)
- [Development](docs/development.md)

## License

[MIT](LICENSE)
