# Primary artifact: a fully static musl build that runs on any x86_64 Linux
# distribution (Oracle Linux/RHEL, Debian/Ubuntu, Alpine, distroless, scratch).
#
#   make build   -> cargo build --release --target x86_64-unknown-linux-musl
#   make dist    -> dist/ldking-linux-amd64 and dist/ldking-<version>-linux-amd64
#                   (+ one .sha256 next to each)
#   make test    -> full test suite against the static target
#   make check   -> fmt + clippy -D warnings

TARGET  ?= x86_64-unknown-linux-musl
BIN     := target/$(TARGET)/release/ldking
VERSION := $(shell sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
DIST    := dist/ldking-linux-amd64
DISTVER := dist/ldking-$(VERSION)-linux-amd64
CONTAINER ?= podman

# Reproducible builds: do not let the build embed a wall-clock timestamp.
SOURCE_DATE_EPOCH ?= $(shell git log -1 --format=%ct 2>/dev/null || date +%s)
export SOURCE_DATE_EPOCH

.PHONY: all build test check dist verify clean

all: build

build:
	cargo build --release --locked --target $(TARGET)

test:
	cargo test --release --locked --target $(TARGET)

check:
	cargo fmt --all -- --check
	cargo clippy --all-targets -- -D warnings

dist: build
	mkdir -p dist
	install -m 0755 $(BIN) $(DIST)
	install -m 0755 $(BIN) $(DISTVER)
	@file $(DIST)
	@if ldd $(DIST) 2>&1 | grep -q "not a dynamic executable\|statically linked"; then \
		echo "OK: static binary"; \
	else \
		echo "ERROR: $(DIST) is dynamically linked"; exit 1; \
	fi
	@cd dist && sha256sum $(notdir $(DIST)) > $(notdir $(DIST)).sha256
	@cd dist && sha256sum $(notdir $(DISTVER)) > $(notdir $(DISTVER)).sha256
	@cd dist && sha256sum -c $(notdir $(DIST)).sha256 && sha256sum -c $(notdir $(DISTVER)).sha256
	@cat $(DIST).sha256

verify: dist
	$(CONTAINER) run --rm -v "$(PWD)/$(DIST):/ldking:ro" oraclelinux:9 /ldking --version
	$(CONTAINER) run --rm -v "$(PWD)/$(DIST):/ldking:ro" gcr.io/distroless/static-debian12 /ldking --version

clean:
	cargo clean
	rm -rf dist
