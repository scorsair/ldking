# ldking documentation

`ldking` assembles a self-contained ELF tree for a minimal container image. It
finds the full dependency closure, mirrors absolute paths, repairs broken
`R[UN]PATH` values when needed, and verifies that the result resolves.

## Start here

1. [Install ldking](installation.md) and run the smoke check.
2. [Pack your first binary](pack.md).
3. Put the tree into an image with [Docker recipes](docker.md).
4. Gate it in CI with the [manifest](manifest.md).

## Find what you need

| I want to... | Read |
|---|---|
| Install and verify the binary | [installation.md](installation.md) |
| Look up a command, flag or exit code | [cli.md](cli.md) |
| Understand the pack workflow | [pack.md](pack.md) |
| Copy files without touching ELF bytes | [byte-identical.md](byte-identical.md) |
| Parse or assert the JSON manifest | [manifest.md](manifest.md) |
| Build a distroless or scratch image | [docker.md](docker.md) |
| Understand resolution and repairs | [how-it-works.md](how-it-works.md) |
| Fix a missing library or version error | [troubleshooting.md](troubleshooting.md) |
| Check what ldking does not do | [limitations.md](limitations.md) |
| Build, test or release ldking | [development.md](development.md) |

## The 30-second model

```text
analyse → resolve → materialise → verify
```

- **Analyse** reads `PT_INTERP`, `DT_NEEDED`, `R[UN]PATH` and glibc versions from ELF.
- **Resolve** follows the `ld.so` search order and builds the dependency closure.
- **Materialise** mirrors absolute paths and recreates symlink chains.
- **Verify** simulates resolution inside the tree, repairs `R[UN]PATH` when
  needed, and runs the real loader.

For the full pipeline see [how-it-works.md](how-it-works.md).
