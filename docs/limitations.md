# Limitations

ldking is an ELF assembly tool, not an image builder or a security scanner.

## Static analysis

- **`dlopen` plugins are invisible.** Names passed to `dlopen` at runtime cannot
  be derived from ELF headers. Add them with `--file`.
- **A new dynamic entry needs a spare `DT_NULL` slot.** When the slot is absent,
  repair falls back to shrinking `R[UN]PATH` or linking into a default directory.
  An explicit `--set-runpath` may fail with rebuild guidance.
- **Patching is little-endian only.** Big-endian ELF can be parsed but not
  patched.

## Verification

- **Non-root verification is approximate.** Without root, the live loader check
  uses an overlay and warns instead of failing. The in-tree simulation is still
  enforced. Run as root in Docker for the exact `chroot` check, or use
  `--strict-verify`.
- **musl loaders do not implement `--list`.** Simulation still runs; the live
  check is skipped.
- **Static binaries skip the live loader check.** There is no interpreter to run.

## Resolution

- **`LD_LIBRARY_PATH` participates** in resolution unless `--no-env` is given.
  The source is reported as a warning.
- **The whole-tree search is a heuristic.** It is bounded, deterministic and
  validated by ELF machine and `DT_SONAME`, but for strict reproducibility pass
  `--no-find-fallback`.
- **`ld.so.cache` is not copied or regenerated.** If a library was visible only
  through the cache, the as-is tree may not find it. Run `ldconfig` in the final
  image or copy the file explicitly.

## As-is mode

- **Content only.** `--no-patch` preserves file bytes and permission bits.
  xattrs (including `security.capability`), mtime, owner and hardlinks are not
  preserved.
- **Symlink targets are relative.** Links are recreated to resolve inside the
  tree, so `readlink` may differ from the source.
- **md5 is not a signature.** It detects accidental changes, not a malicious
  substitution. Sign the manifest if the transport is untrusted.
- **The tree may not run.** If the original `R[UN]PATH` was broken, byte-identical
  output stays broken; use `--check` to detect it.

## Scope

- ldking does not build images or generate Dockerfiles.
- It does not set runtime security: `USER`, capabilities, seccomp, read-only
  rootfs and network policy are configured elsewhere.
- It does not patch application code, language packages or `dlopen` graphs.

For practical fixes see [troubleshooting.md](troubleshooting.md).
