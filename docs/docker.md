# Docker recipes

ldking runs in a build stage and produces an image root. The runtime stage only
needs `COPY --from=build /out/ /`.

## Distroless

Pin the build and runtime stages to the same distribution generation: the packed
libc and loader must match the runtime base.

```dockerfile
FROM rust:1-bookworm AS build
COPY . /src
WORKDIR /src
RUN cargo build --release

ARG LDKING_VERSION=1.0.0
RUN curl -fsSLo /tmp/ldking \
      "https://github.com/scorsair/ldking/releases/download/v${LDKING_VERSION}/ldking-linux-amd64" \
 && curl -fsSLo /tmp/ldking.sha256 \
      "https://github.com/scorsair/ldking/releases/download/v${LDKING_VERSION}/ldking-linux-amd64.sha256" \
 && cd /tmp && sha256sum -c ldking.sha256 \
 && install -m 0755 ldking /usr/local/bin/ldking

RUN ldking pack -b /src/target/release/mytool -o /out \
      --manifest /out/manifest.json

FROM gcr.io/distroless/base-debian12
COPY --from=build /out/ /
ENTRYPOINT ["/src/target/release/mytool"]
```

The binary keeps its absolute build path unless you move it explicitly:

```dockerfile
RUN ldking pack -b /src/target/release/mytool \
      --file /src/target/release/mytool:/usr/local/bin/mytool \
      -o /out
ENTRYPOINT ["/usr/local/bin/mytool"]
```

## FROM scratch

A dynamic binary needs libc and the loader; the closure already contains both.
A fully static binary needs only itself.

```dockerfile
# ...same build stage as above...
FROM scratch
COPY --from=build /out/ /
ENTRYPOINT ["/src/target/release/mytool"]
```

For a static Go or Rust binary, `ldking pack --file /src/app:/app -o /out` copies
just the payload and closes any ELF dependencies if present.

## CI

```sh
ldking pack -b ./mytool -o /out --manifest manifest.json
ldking verify --root /out --no-live
jq -e '.verification == "ok" and (.warnings | length) == 0' manifest.json
```

`docker build` stops at the offending layer because ldking exits non-zero with
the exact missing dependency.

## Byte-identical images

For signed or vendor binaries, use `--no-patch` and assert integrity:

```dockerfile
RUN ldking pack -b /src/vendor/tool -o /out \
      --no-patch --manifest /out/manifest.json
```

```sh
jq -e '.mode == "as-is" and .integrity.verified == true' /out/manifest.json
```

Remember that the image may not run if the original `R[UN]PATH` was broken. See
[byte-identical.md](byte-identical.md).

## Runtime security

ldking only assembles files. It does not set `USER`, capabilities, seccomp,
read-only rootfs or network policy. Configure those in Kubernetes or the runtime:

- run as non-root;
- drop all capabilities and add only what the service needs;
- set `readOnlyRootFilesystem: true` and mount `tmpfs` for `/tmp` and `/run`;
- use `allowPrivilegeEscalation: false` and `seccompProfile: RuntimeDefault`.

## Multi-arch

Release artefacts are static x86_64 binaries. For other architectures, build
ldking from source in the matching build stage; the closure and manifest format
are architecture-independent.
